import SwiftUI
import WebKit

enum SourceSite: String, CaseIterable, Identifiable {
    case seed = "SeedHub", lime = "LimeTorrents", torrentela = "Torrentela"
    var id: String { rawValue }
    func searchURL(_ term:String) -> URL {
        let slug = term.split(whereSeparator:{ $0.isWhitespace }).joined(separator:"-")
        let letters = CharacterSet.alphanumerics.union(CharacterSet(charactersIn:"-_"))
        let path:String
        switch self {
        case .seed: path = "/s/" + (term.addingPercentEncoding(withAllowedCharacters:letters) ?? "") + "/"
        case .lime: path = "/search/all/" + (slug.addingPercentEncoding(withAllowedCharacters:letters) ?? "") + "/size/1/"
        case .torrentela: path = "/all/torrents/" + (slug.lowercased().addingPercentEncoding(withAllowedCharacters:letters) ?? "") + ".html"
        }
        return URL(string:"https://\(host)" + path) ?? URL(string:"https://\(host)/")!
    }
    var host: String {
        switch self {
        case .seed: return "sidhub.cc"
        case .lime: return "www.limetorrents.fun"
        case .torrentela: return "torrentela.com"
        }
    }
    func allows(_ url:URL?) -> Bool {
        guard let url else { return false }
        return SourceNavigation.allows(url,host:host,mainFrame:true)
    }
    // Verification widgets can live in HTTPS subframes. Keep top-level navigation on this source.
    func allows(_ action:WKNavigationAction) -> Bool {
        guard let frame = action.targetFrame, let url = action.request.url else { return false }
        return SourceNavigation.allows(url,host:host,mainFrame:frame.isMainFrame)
    }
    // Keep cookies inside WebKit. Each source has a separate persistent profile.
    @MainActor private static var stores = [SourceSite:WKWebsiteDataStore]()
    @MainActor func configuration() -> WKWebViewConfiguration {
        let config = WKWebViewConfiguration()
        let key = "webProfile." + host
        let profile = UserDefaults.standard.string(forKey:key).flatMap { UUID(uuidString:$0) } ?? UUID()
        let store = Self.stores[self] ?? WKWebsiteDataStore(forIdentifier:profile)
        UserDefaults.standard.set(profile.uuidString,forKey:key)
        Self.stores[self] = store
        config.websiteDataStore = store
        return config
    }
}

// Display only the site's expiry hint, never the cookie contents.
struct SessionHint: View {
    let source: String
    @State private var expiration: Date?
    @State private var login = false
    var body: some View {
        VStack(alignment:.leading,spacing:2) {
            if source == MiniSession.source && MiniSession.needsAttention {
                Text("Automatic sign-in paused. Open Mini4K to finish signing in.")
            }
            if let expiration, expiration > Date() {
                Text(login ? "Login cookie expires \(expiration.formatted())" : "Verification cookie expires \(expiration.formatted())")
            }
        }.font(.caption).foregroundStyle(.secondary)
        .task(id:source) {
            let store: WKWebsiteDataStore
            let host: String
            if source == MiniSession.source {
                store = .default()
                host = "mini4k.io"
            } else if let site = SourceSite(rawValue:source) {
                store = site.configuration().websiteDataStore
                host = site.host
            } else { return }
            let cookies = await store.httpCookieStore.allCookies().filter { cookie in
                let domain = cookie.domain.trimmingCharacters(in:CharacterSet(charactersIn:"."))
                return host == domain || host.hasSuffix("." + domain)
            }
            let session = cookies.first { $0.name.hasPrefix("SSESS") || $0.name.hasPrefix("SESS") }
            login = source == MiniSession.source && session?.expiresDate != nil
            expiration = login ? session?.expiresDate : cookies.first { $0.name == "cf_clearance" }?.expiresDate
        }
    }
}

private struct VerificationPage: UIViewRepresentable {
    let site: SourceSite
    let term: String
    let home: Bool
    @Binding var failed: Bool
    @Binding var challenged: Bool
    @MainActor final class Coordinator: NSObject, WKNavigationDelegate {
        let parent: VerificationPage
        init(_ parent:VerificationPage) { self.parent = parent }
        func webView(_ webView:WKWebView, decidePolicyFor action:WKNavigationAction,
                     decisionHandler:@escaping (WKNavigationActionPolicy) -> Void) {
            decisionHandler(parent.site.allows(action) ? .allow : .cancel)
        }
        func webView(_ webView:WKWebView, decidePolicyFor response:WKNavigationResponse,
                     decisionHandler:@escaping (WKNavigationResponsePolicy) -> Void) {
            if response.isForMainFrame {
                guard parent.site.allows(response.response.url) else {
                    parent.failed = true
                    decisionHandler(.cancel)
                    return
                }
                let http = response.response as? HTTPURLResponse
                parent.challenged = http?.value(forHTTPHeaderField:"cf-mitigated")?.lowercased() == "challenge"
            }
            decisionHandler(.allow)
        }
        func webViewWebContentProcessDidTerminate(_ webView: WKWebView) {
            parent.failed = true
        }
        func webView(_ webView:WKWebView, didFailProvisionalNavigation navigation:WKNavigation!, withError error:Error) {
            if (error as NSError).code != NSURLErrorCancelled { parent.failed = true }
        }
        func webView(_ webView:WKWebView, didFail navigation:WKNavigation!, withError error:Error) {
            if (error as NSError).code != NSURLErrorCancelled { parent.failed = true }
        }
    }
    func makeCoordinator() -> Coordinator { Coordinator(self) }
    func makeUIView(context:Context) -> WKWebView {
        let view = WKWebView(frame:.zero,configuration:site.configuration())
        view.navigationDelegate = context.coordinator
        let target = home ? URL(string:"https://\(site.host)/")! : site.searchURL(term)
        view.load(URLRequest(url:target,cachePolicy:.reloadIgnoringLocalCacheData))
        return view
    }
    func updateUIView(_ view:WKWebView,context:Context) {}
}

struct VerificationSheet: View {
    let site: SourceSite
    let term: String
    let retry: () -> Void
    @State private var failed = false
    @State private var loadID = UUID()
    @State private var home = false
    @State private var showRecovery = false
    @State private var challenged = false
    @State private var confirmReset = false
    var body: some View {
        NavigationStack {
            VStack(spacing:0) {
                if failed {
                    ContentUnavailableView {
                        Label("Page unavailable",systemImage:"wifi.exclamationmark")
                    } description: {
                        Text("Check your connection and try again.")
                    } actions: {
                        Button("Reload") { loadID = UUID(); failed = false }
                    }
                } else {
                    VStack(spacing:6) {
                        if challenged && showRecovery {
                            Text("Cloudflare is still verifying. Keep the same network and VPN connection. Try the homepage if the check keeps repeating.")
                        } else {
                            Text("Complete any verification on this site, then tap Retry.")
                        }
                        if showRecovery {
                            HStack {
                                Button("Reload") { loadID = UUID() }
                                Spacer()
                                Button("Open Homepage") { home = true; loadID = UUID() }
                                Spacer()
                                Button("Reset Site",role:.destructive) { confirmReset = true }
                            }
                        }
                    }.font(.subheadline).padding()
                    VerificationPage(site:site,term:term,home:home,failed:$failed,challenged:$challenged).id(loadID)
                        .task(id:loadID) {
                            showRecovery = false
                            do { try await Task.sleep(for:.seconds(12)) } catch { return }
                            showRecovery = true
                        }
                }
            }
            .confirmationDialog("Clear cookies and website data for \(site.host)?",isPresented:$confirmReset,titleVisibility:.visible) {
                Button("Clear Site Data",role:.destructive) {
                    Task { @MainActor in
                        let store = site.configuration().websiteDataStore
                        await store.removeData(ofTypes:WKWebsiteDataStore.allWebsiteDataTypes(),modifiedSince:.distantPast)
                        home = true
                        failed = false
                        loadID = UUID()
                    }
                }
            }
            .navigationTitle(site.host).navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement:.cancellationAction) { Close() }
                ToolbarItem(placement:.confirmationAction) {
                    Button("Retry") { tbot_web_use_session(site.rawValue); retry() }.disabled(failed)
                }
            }
        }
    }
}

@MainActor final class SeedReader {
    private var jobs = [UInt64:SeedPage]()
    func serve() async {
        defer { for page in Array(jobs.values) { page.finish("") } }
        while !Task.isCancelled {
            if jobs.count < 3, let pointer = tbot_web_next() {
                let data = Data(bytes:pointer,count:strlen(pointer))
                tbot_free(pointer)
                if let job = (try? JSONSerialization.jsonObject(with:data)) as? Object,
                   let id = UInt64(job.str("id")), let url = URL(string:job.str("url")) {
                    guard let site = SourceSite.allCases.first(where:{ $0.allows(url) }) else {
                        tbot_web_fail(id,403)
                        continue
                    }
                    let page = SeedPage(id:id,mode:job.str("kind"),site:site) { [weak self] in self?.jobs[id] = nil }
                    jobs[id] = page
                    page.load(url)
                }
            }
            try? await Task.sleep(for:.milliseconds(160))
        }
    }
}
@MainActor final class SeedPage: NSObject, WKNavigationDelegate {
    let id: UInt64
    let mode: String
    let remove: () -> Void
    private var done = false
    private var responseStatus = 0
    private var challenge = false
    private var documentID = 0
    private let view: WKWebView
    let site: SourceSite
    init(id:UInt64, mode:String,site:SourceSite,remove:@escaping () -> Void) {
        self.site = site
        self.id = id
        self.mode = mode
        self.remove = remove
        let config = site.configuration()
        view = WKWebView(frame:CGRect(x:0,y:0,width:390,height:820),configuration:config)
        super.init()
        view.navigationDelegate = self
    }
    func load(_ url:URL) {
        let slowListing = mode == "torrentela" || mode == "page"
        view.load(URLRequest(url:url,timeoutInterval:slowListing ? 18 : 10))
        Task { [weak self] in
            try? await Task.sleep(for:.seconds(slowListing ? 21 : 11))
            guard let self else { return }
            finish("",failure:challenge ? -20001 : NSURLErrorTimedOut)
        }
    }
    func finish(_ s:String,failure:Int? = nil) {
        guard !done else { return }
        done = true
        view.stopLoading()
        if let failure { tbot_web_fail(id,Int32(clamping:failure)) }
        else { tbot_web_finish(id,s) }
        remove()
    }
    func webView(_ webView: WKWebView, decidePolicyFor action: WKNavigationAction, decisionHandler: @escaping (WKNavigationActionPolicy) -> Void) {
        let url = action.request.url
        if mode == "link", let url, url.scheme == "magnet" {
            decisionHandler(.cancel)
            finish(url.absoluteString)
            return
        }
        let allow = site.allows(action)
        decisionHandler(allow ? .allow : .cancel)
    }
    func webView(_ webView: WKWebView, decidePolicyFor response: WKNavigationResponse, decisionHandler: @escaping (WKNavigationResponsePolicy) -> Void) {
        guard response.isForMainFrame, let http = response.response as? HTTPURLResponse else {
            decisionHandler(.allow)
            return
        }
        documentID += 1
        responseStatus = http.statusCode
        guard site.allows(http.url) else {
            decisionHandler(.cancel)
            finish("",failure:403)
            return
        }
        challenge = http.value(forHTTPHeaderField:"cf-mitigated")?.lowercased() == "challenge"
        if http.mimeType == "text/html" && (challenge || (site == .seed && http.statusCode == 403)) {
            decisionHandler(.allow)
        } else if http.statusCode >= 400 {
            decisionHandler(.cancel)
            finish("",failure:http.statusCode)
        } else {
            decisionHandler(.allow)
        }
    }
    // A slow image or ad should not hold up an already parsed results table.
    func webView(_ webView:WKWebView, didCommit navigation:WKNavigation!) {
        guard mode == "torrentela", !challenge, responseStatus == 200 else { return }
        let current = documentID
        Task { [weak self] in
            guard let self else { return }
            while !done, documentID == current, view.isLoading {
                try? await Task.sleep(for:.milliseconds(350))
                guard !done, current == documentID, view.isLoading else { return }
                let script = """
                document.readyState !== 'loading' && document.querySelector('tr td a[href^="/torrent/"]')
                    ? document.documentElement.outerHTML : ''
                """
                if let html = try? await view.evaluateJavaScript(script) as? String,
                   !html.isEmpty, current == documentID, !done {
                    finish(html)
                    return
                }
            }
        }
    }
    func webView(_ webView: WKWebView, didFinish navigation: WKNavigation!) {
        let current = documentID
        Task { [weak self] in
            guard let self, !done, current == documentID else { return }
            if responseStatus == 403 || challenge {
                try? await Task.sleep(for:.seconds(7))
                if current == documentID && !view.isLoading { finish("",failure:challenge ? -20001 : 403) }
                return
            }
            if mode == "tabs" {
                _ = try? await view.evaluateJavaScript("""
                document.querySelectorAll('.nav-tabs a,[role=tab],.resource-tab,.tab-item,.el-tabs__item').forEach(t=>t.click()); void 0
                """)
            }
            try? await Task.sleep(for:.milliseconds(1000))
            guard !done, current == documentID, !view.isLoading else { return }
            let script = mode == "link" ? "document.querySelector('a[href^=\"magnet:\"]')?.href || ''" : "document.documentElement.outerHTML"
            let result = (try? await view.evaluateJavaScript(script)) as? String ?? ""
            guard current == documentID, !view.isLoading else { return }
            if mode != "link" || !result.isEmpty { finish(result) }
        }
    }
    func webView(_ webView: WKWebView, didFailProvisionalNavigation navigation: WKNavigation!, withError error: Error) {
        navigationFailed(error)
    }
    func webView(_ webView: WKWebView, didFail navigation: WKNavigation!, withError error: Error) {
        navigationFailed(error)
    }
    private func navigationFailed(_ error:Error) {
        let code = (error as NSError).code
        if code != NSURLErrorCancelled { finish("",failure:code) }
    }
}

struct LoginPage: UIViewRepresentable {
    let web: WKWebView
    func makeUIView(context:Context) -> WKWebView {
        web.load(URLRequest(url:MiniSession.loginURL))
        return web
    }
    func updateUIView(_ uiView:WKWebView,context:Context) {}
}
struct MiniLogin: View {
    var onSaved: (() -> Void)? = nil
    @State private var setupSaved = false
    @State private var setup = false
    @State private var remembered = MiniSession.hasLogin
    @State private var saving = false
    @Environment(\.dismiss) var dismiss
    @State private var web = WKWebView()
    @State private var error = ""
    var body: some View {
        NavigationStack {
            VStack {
                if !error.isEmpty { Text(error).font(.footnote) }
                if remembered {
                    Button("Forget Automatic Login",role:.destructive) {
                        if MiniSession.forget() { remembered = false; error = "" }
                        else { error = "Couldn’t remove the saved login." }
                    }
                } else {
                    Button("Set Up Automatic Sign-In") { setup = true }
                }
                LoginPage(web:web)
            }.navigationTitle("Mini4K").navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement:.cancellationAction) { Close() }
                ToolbarItem(placement:.confirmationAction) {
                    Button("Use Session") { Task { await save() } }.disabled(saving)
                }
            }
        }
        .tbotSheet(isPresented:$setup,onDismiss:{
            if setupSaved { onSaved?(); dismiss() }
        }) {
            MiniSetup { setupSaved = true }
        }
    }
    func save() async {
        guard !saving else { return }
        saving = true
        defer { saving = false }
        do {
            try await MiniSession.accept(web)
            onSaved?()
            dismiss()
        } catch { self.error = error.localizedDescription }
    }
}
