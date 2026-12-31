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

private actor MiniVault {
    static let shared = MiniVault()
    func migrate(from directory:URL) {
        let url = directory.appending(path:"engine/source-credentials.json")
        guard let data = try? Data(contentsOf:url),
              let cleaned = MiniAccount.migrate(data,storeAndVerify:{ account in
                  if MiniAccount.read() == nil { try? account.save(replace:false) }
                  return MiniAccount.read() == account
              }) else { return }
        try? cleaned.write(to:url,options:[.atomic,.completeFileProtectionUntilFirstUserAuthentication])
    }
    func read() -> MiniAccount? { MiniAccount.read() }
    func store(_ account:MiniAccount?) throws {
        if let account { try account.save() }
        else if !MiniAccount.remove() { throw Failure("Couldn’t remove the saved Mini4K login.") }
    }
}

@MainActor enum MiniSession {
    nonisolated static let source = "Mini4k"
    static let loginURL = URL(string:"https://mini4k.io/user/login")!
    private static var nextCheck = Date.distantPast
    private static var checking = false
    private static var renewal: Task<Void,Never>?
    nonisolated private static let optedOut = "mini4k.noLegacyImport"

    // Runs before the engine opens the account file. Never replace an existing
    // Keychain login or re-enable one the user explicitly forgot.
    nonisolated static func importSavedLogin(from directory:URL) async {
        guard !UserDefaults.standard.bool(forKey:optedOut) else { return }
        await MiniVault.shared.migrate(from:directory)
    }

    private static let paused = "mini4k.pauseAutomaticLogin"
    // Keychain reads can block. Never perform one from a SwiftUI view body.
    static func savedAccount() async -> MiniAccount? { await MiniVault.shared.read() }
    static func hasLogin() async -> Bool { await savedAccount() != nil }
    static var needsAttention: Bool { UserDefaults.standard.bool(forKey:paused) }

    private static func stopRenewal() async {
        renewal?.cancel()
        await renewal?.value
    }

    static func forget(clearSession:Bool = false) async throws {
        await stopRenewal()
        guard !checking else { throw Failure("Wait for the current sign-in to finish.") }
        checking = true
        defer { checking = false }
        try await MiniVault.shared.store(nil)
        UserDefaults.standard.set(true,forKey:optedOut)
        UserDefaults.standard.removeObject(forKey:paused)
        nextCheck = .distantPast
        guard clearSession else { return }
        let store = WKWebsiteDataStore.default()
        let types = WKWebsiteDataStore.allWebsiteDataTypes()
        let records = await store.dataRecords(ofTypes:types).filter {
            $0.displayName.lowercased() == "mini4k.io" || $0.displayName.lowercased().hasSuffix(".mini4k.io")
        }
        await store.removeData(ofTypes:types,for:records)
        await replaceBrowserCookies([])
        try await Engine.call("/mobile/mini4k/clear",post:[:])
    }

    private static func replaceBrowserCookies(_ cookies:[HTTPCookie]) async {
        let store = WKWebsiteDataStore.default().httpCookieStore
        for old in await store.allCookies() {
            let domain = old.domain.lowercased()
            if domain == "mini4k.io" || domain.hasSuffix(".mini4k.io") { await store.deleteCookie(old) }
        }
        for cookie in cookies { await store.setCookie(cookie) }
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
        await stopRenewal()
        guard !checking else { throw Failure("A sign-in is already in progress.") }
        checking = true
        defer { checking = false }
        try await publish(web,account:nil,submitted:false)
    }

    private static func publish(_ web:WKWebView,account:MiniAccount?,submitted:Bool) async throws {
        guard await signedIn(web) else { throw Failure("Finish signing in to Mini4K first.") }
        let all = await web.configuration.websiteDataStore.httpCookieStore.allCookies()
        let cookies = all.filter { ["mini4k.io",".mini4k.io"].contains($0.domain.lowercased()) && ($0.expiresDate ?? .distantFuture) > Date() }
        let hasSession = cookies.contains { ($0.name.hasPrefix("SESS") || $0.name.hasPrefix("SSESS")) && !$0.value.isEmpty }
        let agent = (try? await web.evaluateJavaScript("navigator.userAgent")) as? String ?? ""
        let authenticated = await signedIn(web)
        guard hasSession, accepts(web.url), authenticated else { throw Failure("No verified Mini4K session found.") }
        let previous = await savedAccount()
        try Task.checkCancellation()
        if let account {
            guard MiniAccount.canReplace(submitted:submitted,authenticated:authenticated,newSession:hasSession,cancelled:Task.isCancelled)
            else { throw Failure("The new Mini4K login could not be verified.") }
            try await MiniVault.shared.store(account)
        }
        do {
            try Task.checkCancellation()
            let header = cookies.map { $0.name+"="+$0.value }.joined(separator:"; ")
            try await Engine.call("/mobile/mini4k",post:["cookie":header,"agent":agent])
        } catch {
            if account != nil { try await MiniVault.shared.store(previous) }
            throw error
        }
        if account != nil { await replaceBrowserCookies(cookies) }
        UserDefaults.standard.removeObject(forKey:paused)
        nextCheck = Date().addingTimeInterval(900)
    }

    // A renewal only holds Mini4K. All other sources can start immediately.
    static func prepare() async {
        guard renewal == nil, Date() >= nextCheck, !checking, !needsAttention else { return }
        nextCheck = Date().addingTimeInterval(300)
        _ = try? await Engine.call("/mobile/mini4k/renew",post:["active":true])
        renewal = Task {
            if !checking, !Task.isCancelled, let account = await savedAccount(), !Task.isCancelled {
                do { try await connect(account,replacing:false) }
                catch { /* Retain any confirmed session on a failed renewal. */ }
            }
            _ = try? await Engine.call("/mobile/mini4k/renew",post:["active":false])
            renewal = nil
        }
    }

    static func enable(user:String,password:String) async throws {
        let account = MiniAccount(user:user.trimmingCharacters(in:.whitespacesAndNewlines),password:password)
        guard account.valid else { throw Failure("Enter a valid username and password.") }
        await stopRenewal()
        try Task.checkCancellation()
        try await connect(account,replacing:true)
    }

    private static func connect(_ account:MiniAccount,replacing:Bool) async throws {
        guard !checking else { throw Failure("A sign-in is already in progress.") }
        checking = true
        defer { checking = false }
        let policy = MiniNavigation()
        let configuration = WKWebViewConfiguration()
        // An edited pair must authenticate from an empty, isolated cookie jar.
        if replacing { configuration.websiteDataStore = .nonPersistent() }
        let web = WKWebView(frame:CGRect(x:0,y:0,width:390,height:820),configuration:configuration)
        web.navigationDelegate = policy
        defer { web.stopLoading(); web.navigationDelegate = nil }
        web.load(URLRequest(url:loginURL,cachePolicy:.reloadIgnoringLocalCacheData,timeoutInterval:8))
        var submitted = false
        for _ in 0..<48 {
            try await Task.sleep(for:.milliseconds(250))
            if policy.failed { break }
            guard !web.isLoading, accepts(web.url) else { continue }
            if await signedIn(web) {
                guard !replacing || submitted else { break }
                try await publish(web,account:replacing ? account : nil,submitted:submitted)
                return
            }
            if submitted { continue }
            try Task.checkCancellation()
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
            if (nameField.value !== username || passwordField.value !== password) return false;
            const submit = form.querySelector('input[type=submit],button[type=submit]');
            if (submit && !submit.hasAttribute('formaction') && !submit.hasAttribute('formmethod')
                && !submit.hasAttribute('formtarget')) form.requestSubmit(submit);
            else form.requestSubmit();
            return true;
            """#
            let sent = try? await web.callAsyncJavaScript(submit,arguments:["username":account.user,"password":account.password],
                                                        in:nil,contentWorld:.defaultClient)
            submitted = sent as? Bool == true
            guard submitted else { break }
            if !replacing && !Task.isCancelled { UserDefaults.standard.set(true,forKey:paused) }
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
