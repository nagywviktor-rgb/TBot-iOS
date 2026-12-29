import SwiftUI
import WebKit
import Security

extension MiniAccount {
    private static var query: Object {
        [kSecClass as String:kSecClassGenericPassword,
         kSecAttrService as String:"TBot.mini4k.io",
         kSecAttrAccount as String:"automatic-sign-in"]
    }
    static func read() -> Self? {
        var request = query
        request[kSecReturnData as String] = true
        var item: CFTypeRef?
        guard SecItemCopyMatching(request as CFDictionary,&item) == errSecSuccess,
              let data = item as? Data else { return nil }
        return try? JSONDecoder().decode(Self.self,from:data)
    }
    func save(replace:Bool = true) throws {
        let attributes: Object = [kSecValueData as String:try JSONEncoder().encode(self),
                                  kSecAttrAccessible as String:kSecAttrAccessibleWhenUnlockedThisDeviceOnly]
        var result = replace ? SecItemUpdate(Self.query as CFDictionary,attributes as CFDictionary) : errSecItemNotFound
        if result == errSecItemNotFound {
            result = SecItemAdd(Self.query.merging(attributes) { _,new in new } as CFDictionary,nil)
        }
        if result != errSecSuccess { throw Failure("Couldn’t save this login to Keychain.") }
    }
    static func remove() -> Bool {
        let result = SecItemDelete(query as CFDictionary)
        return result == errSecSuccess || result == errSecItemNotFound
    }
}

@MainActor enum MiniSession {
    nonisolated static let source = "Mini4k"
    static let loginURL = URL(string:"https://mini4k.io/user/login")!
    private static var nextCheck = Date.distantPast
    private static var checking = false
    private static var renewal: Task<Void,Never>?
    private static let optedOut = "mini4k.noLegacyImport"

    // Runs before the engine opens the account file. Never replace an existing
    // Keychain login or re-enable one the user explicitly forgot.
    static func importSavedLogin(from directory:URL) {
        guard !UserDefaults.standard.bool(forKey:optedOut) else { return }
        let url = directory.appending(path:"engine/source-credentials.json")
        guard let data = try? Data(contentsOf:url),
              let cleaned = MiniAccount.migrate(data,storeAndVerify:{ account in
                  if MiniAccount.read() == nil { try? account.save(replace:false) }
                  return MiniAccount.read() == account
              }) else { return }
        try? cleaned.write(to:url,options:[.atomic,.completeFileProtectionUntilFirstUserAuthentication])
    }

    private static let paused = "mini4k.pauseAutomaticLogin"
    static var hasLogin: Bool { MiniAccount.read() != nil }
    static var needsAttention: Bool { UserDefaults.standard.bool(forKey:paused) }
    static func forget() -> Bool {
        guard MiniAccount.remove() else { return false }
        renewal?.cancel()
        UserDefaults.standard.set(true,forKey:optedOut)
        UserDefaults.standard.removeObject(forKey:paused)
        return true
    }
    static func accepts(_ url:URL?) -> Bool {
        guard let url else { return false }
        return url.scheme == "https" && url.host == "mini4k.io" && (url.port ?? 443) == 443
            && url.user == nil && url.password == nil
    }
    private static func signedIn(_ web:WKWebView) async -> Bool {
        guard accepts(web.url) else { return false }
        let probe = #"!!document.querySelector('a[href*="/user/logout"],body.role-authenticated,body.user-logged-in')"#
        return (try? await web.evaluateJavaScript(probe)) as? Bool == true
    }
    static func accept(_ web:WKWebView) async throws {
        guard await signedIn(web) else { throw Failure("Finish signing in to Mini4K first.") }
        let all = await web.configuration.websiteDataStore.httpCookieStore.allCookies()
        let cookies = all.filter { ["mini4k.io",".mini4k.io"].contains($0.domain.lowercased()) && ($0.expiresDate ?? .distantFuture) > Date() }
        guard !cookies.isEmpty, accepts(web.url) else { throw Failure("No active Mini4K session found.") }
        let agent = (try? await web.evaluateJavaScript("navigator.userAgent")) as? String ?? ""
        let header = cookies.map { $0.name+"="+$0.value }.joined(separator:"; ")
        try await Engine.call("/mobile/mini4k",post:["cookie":header,"agent":agent])
        UserDefaults.standard.removeObject(forKey:paused)
        nextCheck = Date().addingTimeInterval(900)
    }
    static func prepare() async {
        if let job = renewal { await job.value; return }
        guard Date() >= nextCheck, !checking, !needsAttention, let account = MiniAccount.read() else { return }
        nextCheck = Date().addingTimeInterval(300)
        // A search starting while Home is warming up joins the same attempt.
        let job = Task<Void,Never> {
            do { try await connect(account) }
            catch { /* The engine can still use a previously saved session. */ }
        }
        renewal = job
        await job.value
        renewal = nil
    }
    static func enable(user:String,password:String) async throws {
        let account = MiniAccount(user:user,password:password)
        try await connect(account)
        try account.save()
    }
    private static func connect(_ account:MiniAccount) async throws {
        guard !checking else { throw Failure("A sign-in is already in progress.") }
        checking = true
        defer { checking = false }
        let policy = MiniNavigation()
        let web = WKWebView(frame:CGRect(x:0,y:0,width:390,height:820))
        web.navigationDelegate = policy
        defer { web.stopLoading(); web.navigationDelegate = nil }
        web.load(URLRequest(url:loginURL,cachePolicy:.reloadIgnoringLocalCacheData,timeoutInterval:8))
        var submitted = false
        for _ in 0..<48 {
            try await Task.sleep(for:.milliseconds(250))
            if policy.failed { break }
            guard !web.isLoading, accepts(web.url) else { continue }
            if await signedIn(web) { try await accept(web); return }
            if submitted { continue }
            guard !Task.isCancelled else { return }
            // Use the site's own form and CSRF fields. Never interpolate a login into code.
            let submit = #"""
            if (location.origin !== "https://mini4k.io" || location.pathname !== "/user/login") return false;
            const passwordField = document.querySelector('input[type=password][name=pass]');
            const form = passwordField?.form;
            const nameField = form?.querySelector('input[name=name]');
            if (!form || !nameField || form.method !== 'post' || form.target ||
                document.querySelector('[name*=captcha], .cf-turnstile, iframe[src*=captcha]')) return false;
            const action = new URL(form.action);
            if (action.origin !== location.origin || action.pathname !== '/user/login') return false;
            nameField.value = username;
            passwordField.value = password;
            const submit = form.querySelector('input[type=submit],button[type=submit]');
            if (submit && !submit.hasAttribute('formaction') && !submit.hasAttribute('formmethod')
                && !submit.hasAttribute('formtarget')) form.requestSubmit(submit);
            else form.requestSubmit();
            return true;
            """#
            let sent = try? await web.callAsyncJavaScript(submit,arguments:["username":account.user,"password":account.password],
                                                        in:nil,contentWorld:.defaultClient)
            submitted = sent as? Bool == true
            if submitted { UserDefaults.standard.set(true,forKey:paused) }
            else { break }
        }
        throw Failure("Open Mini4K to finish sign-in or verification. Then tap Use Session.")
    }
}

@MainActor private final class MiniNavigation: NSObject, WKNavigationDelegate {
    var failed = false
    func webView(_ webView:WKWebView, decidePolicyFor action:WKNavigationAction,
                 decisionHandler:@escaping (WKNavigationActionPolicy) -> Void) {
        let allowed = action.targetFrame?.isMainFrame == true && MiniSession.accepts(action.request.url)
        if !allowed && action.targetFrame?.isMainFrame == true { failed = true }
        decisionHandler(allowed ? .allow : .cancel)
    }
}

struct MiniSetup: View {
    let saved: () -> Void
    @Environment(\.dismiss) private var dismiss
    @State private var user = ""
    @State private var password = ""
    @State private var error = ""
    @State private var busy = false
    @State private var task: Task<Void,Never>?
    var body: some View {
        NavigationStack {
            Form {
                Section {
                    TextField("Username or email",text:$user).textContentType(.username)
                        .textInputAutocapitalization(.never).autocorrectionDisabled()
                    TextField("Password",text:$password).textContentType(.password)
                        .textInputAutocapitalization(.never).autocorrectionDisabled()
                } footer: {
                    Text("Use your current Mini4K account. TBot saves these details in Keychain on this iPhone and uses them when a search needs a new session. You may still need to verify in the browser.")
                }
                if !error.isEmpty { Text(error).foregroundStyle(.secondary) }
                Button("Enable Automatic Sign-In") {
                    busy = true
                    task = Task {
                        defer { busy = false }
                        do {
                            try await MiniSession.enable(user:user.trimmingCharacters(in:.whitespacesAndNewlines),password:password)
                            guard !Task.isCancelled else { return }
                            saved()
                            dismiss()
                        } catch { self.error = error.localizedDescription }
                    }
                }.disabled(busy || user.trimmingCharacters(in:.whitespacesAndNewlines).isEmpty || password.isEmpty)
                if busy { ProgressView("Checking Mini4K…") }
            }
            .navigationTitle("Automatic Sign-In").navigationBarTitleDisplayMode(.inline)
            .toolbar { ToolbarItem(placement:.cancellationAction) { Close() } }
            .onDisappear { task?.cancel(); password = "" }
        }
    }
}
