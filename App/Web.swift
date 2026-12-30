import SwiftUI
import WebKit
import Observation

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
        if self == .seed {
            config.defaultWebpagePreferences.preferredContentMode = .mobile
            config.defaultWebpagePreferences.allowsContentJavaScript = true
        }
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

// Start the verification document in its actual on-screen viewport. An attached
// window alone is insufficient because SwiftUI may still be sizing the view.
@MainActor private final class SeedWebView: WKWebView {
    private var pending: ((Bool) -> Void)?

    func whenPresented(_ action: @escaping (Bool) -> Void) {
        cancelPresentation()
        pending = action
        setNeedsLayout()
    }

    func cancelPresentation() {
        let action = pending
        pending = nil
        action?(false)
    }

    override func didMoveToWindow() {
        super.didMoveToWindow()
        if window != nil && pending != nil { setNeedsLayout() }
    }

    override func layoutSubviews() {
        super.layoutSubviews()
        guard window != nil, !bounds.isEmpty, let action = pending else { return }
        pending = nil
        action(true)
    }
}

// Only retain status and counts. Never log request URLs, cookies or page content.
private struct SeedDiagnostic {
    var error: String?
    private(set) var checks = 0
    private(set) var lastWasCheck = false
    private var code: Int?

    mutating func record(_ response: HTTPURLResponse, challenge: Bool) {
        code = response.statusCode
        lastWasCheck = challenge
        if challenge { checks += 1 }
    }

    var stallReason: String {
        guard let code else { return "No response arrived from SeedHub." }
        if !lastWasCheck { return "SeedHub returned HTTP \(code) but the expected page did not open." }
        if checks > 1 { return "SeedHub returned the verification page \(checks) times." }
        return "Cloudflare opened one check but never returned to the requested page."
    }
}

private struct VerificationPage: UIViewRepresentable {
    let site: SourceSite
    let term: String
    let home: Bool
    @Binding var failed: Bool
    @Binding var diagnostic: SeedDiagnostic
    let onSeedReady: () -> Void
    @MainActor final class Coordinator: NSObject, WKNavigationDelegate {
        let parent: VerificationPage
        private var readyPath: String?
        init(_ parent:VerificationPage) { self.parent = parent }
        func webView(_ webView:WKWebView, decidePolicyFor action:WKNavigationAction,
                     decisionHandler:@escaping (WKNavigationActionPolicy) -> Void) {
            let allowed = parent.site.allows(action)
            if !allowed && parent.site == .seed && action.targetFrame?.isMainFrame == true {
                parent.diagnostic.error = "The page tried to leave the secure SeedHub site."
                parent.failed = true
            }
            decisionHandler(allowed ? .allow : .cancel)
        }
        func webView(_ webView:WKWebView, decidePolicyFor response:WKNavigationResponse,
                     decisionHandler:@escaping (WKNavigationResponsePolicy) -> Void) {
            if response.isForMainFrame {
                guard parent.site.allows(response.response.url) else {
                    parent.diagnostic.error = "The response came from outside the selected site."
                    parent.failed = true
                    decisionHandler(.cancel)
                    return
                }
                let http = response.response as? HTTPURLResponse
                let check = http?.value(forHTTPHeaderField:"cf-mitigated")?.lowercased() == "challenge"
                readyPath = nil
                if parent.site == .seed, let http {
                    parent.diagnostic.record(http, challenge:check)
                    if !check, http.statusCode == 200, http.mimeType == "text/html",
                              let url = http.url, url.path == (parent.home ? "/" : parent.site.searchURL(parent.term).path) {
                        readyPath = url.path
                    }
                }
            }
            decisionHandler(.allow)
        }
        func webView(_ webView:WKWebView, didCommit navigation:WKNavigation!) {
            // A successful main document is enough. Ads and images can keep
            // isLoading true, and the page may remove temporary query parameters.
            guard let readyPath, let url = webView.url, parent.site.allows(url),
                  url.path == readyPath else { return }
            self.readyPath = nil
            parent.onSeedReady()
        }
        func webViewWebContentProcessDidTerminate(_ webView: WKWebView) {
            parent.diagnostic.error = "The browser process stopped."
            parent.failed = true
        }
        private func navigationFailed(_ error:Error) {
            let failure = error as NSError
            guard failure.code != NSURLErrorCancelled else { return }
            if parent.site == .seed {
                parent.diagnostic.error = "WebKit could not load SeedHub (error \(failure.code))."
            }
            parent.failed = true
        }
        func webView(_ webView:WKWebView, didFailProvisionalNavigation navigation:WKNavigation!, withError error:Error) {
            navigationFailed(error)
        }
        func webView(_ webView:WKWebView, didFail navigation:WKNavigation!, withError error:Error) {
            navigationFailed(error)
        }
    }
    func makeCoordinator() -> Coordinator { Coordinator(self) }
    func makeUIView(context:Context) -> WKWebView {
        let view = SeedWebView(frame:.zero,configuration:site.configuration())
        view.navigationDelegate = context.coordinator
        let target = home ? URL(string:"https://\(site.host)/")! : site.searchURL(term)
        let request = URLRequest(url:target,cachePolicy:.reloadIgnoringLocalCacheData)
        if site == .seed {
            view.whenPresented { [weak view] visible in
                if visible { view?.load(request) }
            }
        } else {
            view.load(request)
        }
        return view
    }
    func updateUIView(_ view:WKWebView,context:Context) {}
    static func dismantleUIView(_ view: WKWebView, coordinator: Coordinator) {
        view.navigationDelegate = nil
        (view as? SeedWebView)?.cancelPresentation()
        view.stopLoading()
    }
}

struct VerificationSheet: View {
    let site: SourceSite
    let term: String
    let retry: () -> Void
    @State private var failed = false
    @State private var loadID = UUID()
    @State private var home = false
    @State private var showRecovery = false
    @State private var diagnostic = SeedDiagnostic()
    @State private var confirmReset = false
    @State private var stalled = false
    @State private var resumed = false

    private func resumeSearch() {
        guard !resumed else { return }
        resumed = true
        tbot_web_use_session(site.rawValue)
        retry()
    }

    private func reload() {
        failed = false
        stalled = false
        diagnostic = SeedDiagnostic()
        loadID = UUID()
    }

    var body: some View {
        NavigationStack {
            VStack(spacing:0) {
                if stalled {
                    ContentUnavailableView {
                        Label("SeedHub verification stalled",systemImage:"clock.badge.exclamationmark")
                    } description: {
                        Text(diagnostic.stallReason + " Your external browser uses a separate session.")
                    } actions: {
                        Button("Reload") { reload() }
                        Button("Reset Site",role:.destructive) { confirmReset = true }
                        Link("Open in Browser",destination:site.searchURL(term))
                    }
                } else if failed {
                    ContentUnavailableView {
                        Label("Page unavailable",systemImage:"wifi.exclamationmark")
                    } description: {
                        Text(diagnostic.error ?? "Check your connection and try again.")
                    } actions: {
                        Button("Reload") { reload() }
                    }
                } else {
                    VStack(spacing:6) {
                        if site == .seed {
                            Text("Search will resume automatically when SeedHub finishes verification.")
                        } else {
                            Text("Complete any verification on this site, then tap Retry.")
                        }
                        if site == .seed || showRecovery {
                            HStack {
                                Button("Reload") { reload() }
                                Spacer()
                                Button("Open Homepage") { home = true; reload() }
                                Spacer()
                                Button("Reset Site",role:.destructive) { confirmReset = true }
                            }
                        }
                    }.font(.subheadline).padding()
                    VerificationPage(site:site,term:term,home:home,failed:$failed,diagnostic:$diagnostic) { [loadID] in
                        if loadID == self.loadID && !stalled && !failed { resumeSearch() }
                    }.id(loadID)
                        .task(id:loadID) { [loadID] in
                            showRecovery = false
                            // Do not resize or restart the check while WebKit is working.
                            do { try await Task.sleep(for:.seconds(site == .seed ? 40 : 12)) } catch { return }
                            guard loadID == self.loadID, !resumed, !failed else { return }
                            if site == .seed { stalled = true } else { showRecovery = true }
                        }
                }
            }
            .confirmationDialog("Clear cookies and website data for \(site.host)?",isPresented:$confirmReset,titleVisibility:.visible) {
                Button("Clear Site Data",role:.destructive) {
                    Task { @MainActor in
                        let store = site.configuration().websiteDataStore
                        await store.removeData(ofTypes:WKWebsiteDataStore.allWebsiteDataTypes(),modifiedSince:.distantPast)
                        home = true
                        reload()
                    }
                }
            }
            .navigationTitle(site.host).navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement:.cancellationAction) { Close() }
                ToolbarItem(placement:.confirmationAction) {
                    Button("Retry") { resumeSearch() }.disabled(failed || resumed)
                }
            }
        }
    }
}

// Present the existing verification page without loading it again or copying cookies.
struct SeedVerificationView: UIViewRepresentable {
    let page: WKWebView
    func makeUIView(context:Context) -> WKWebView { page }
    func updateUIView(_ view:WKWebView,context:Context) {}
}

@MainActor @Observable final class SeedReader {
    @ObservationIgnored private var jobs = [UInt64:SeedPage]()
    // Keep the first presented check in place even if another job reaches verification.
    private var checks: [(id:UInt64, page:WKWebView)] = []
    private(set) var seedIssue: String?
    func beginSeedSearch() { seedIssue = nil }
    var activeCheck: WKWebView? { checks.first?.page }
    func endSeedSearch() {
        for page in Array(jobs.values) where page.site == .seed && page.mode != "link" {
            page.finish("")
        }
    }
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
                    let page = SeedPage(id:id,mode:job.str("kind"),site:site,showCheck:{ [weak self] view in
                        guard let self, !checks.contains(where:{ $0.id == id }) else { return }
                        checks.append((id,view))
                    }, onStall:{ [weak self] reason in
                        self?.seedIssue = reason
                    }) { [weak self] in
                        if site == .seed { self?.checks.removeAll { $0.id == id } }
                        self?.jobs[id] = nil
                    }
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
    private let showCheck: (WKWebView) -> Void
    private let onStall: (String) -> Void
    private var diagnostic = SeedDiagnostic()
    private var seedSearch: Bool { site == .seed && (mode == "page" || mode == "tabs") }
    private var done = false
    private var responseStatus = 0
    private var challenge = false
    private var documentID = 0
    private let view: SeedWebView
    let site: SourceSite
    init(id:UInt64, mode:String,site:SourceSite,showCheck:@escaping (WKWebView) -> Void,
         onStall:@escaping (String) -> Void,remove:@escaping () -> Void) {
        self.onStall = onStall
        self.showCheck = showCheck
        self.site = site
        self.id = id
        self.mode = mode
        self.remove = remove
        let config = site.configuration()
        view = SeedWebView(frame:CGRect(x:0,y:0,width:390,height:820),configuration:config)
        super.init()
        view.navigationDelegate = self
    }
    func load(_ url:URL) {
        let slowListing = mode == "torrentela" || mode == "page"
        // Leave room for the bridge to report a challenge before its 22s / 16s deadlines.
        let budget = slowListing ? 21 : (seedSearch ? 15 : 11)
        var request = URLRequest(url:url,timeoutInterval:slowListing ? 18 : (seedSearch ? 14 : 10))
        if seedSearch || mode == "torrentela" { request.cachePolicy = .reloadIgnoringLocalCacheData }
        view.load(request)
        Task { [weak self] in
            try? await Task.sleep(for:.seconds(budget))
            guard let self else { return }
            finish("",failure:challenge ? -20001 : NSURLErrorTimedOut)
        }
    }
    func finish(_ s:String,failure:Int? = nil) {
        guard !done else { return }
        done = true
        if seedSearch && diagnostic.lastWasCheck && failure == -20001 {
            onStall(diagnostic.stallReason)
        }
        view.navigationDelegate = nil
        view.cancelPresentation()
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
        if seedSearch { diagnostic.record(http,challenge:challenge) }
        if seedSearch && challenge && http.mimeType == "text/html" {
            // Hold the response before the challenge document starts. The same
            // web view stays mounted across site redirects until the job ends.
            showCheck(view)
            view.whenPresented { visible in decisionHandler(visible ? .allow : .cancel) }
            return
        }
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
        guard !challenge, responseStatus == 200 else { return }
        let selector: String
        if seedSearch && mode == "page" {
            selector = #"a[href*="/movies/"]"#
        } else if mode == "torrentela" {
            selector = #"tr td a[href^="/torrent/"]"#
        } else { return }
        let current = documentID
        Task { [weak self] in
            guard let self else { return }
            while !done, documentID == current, view.isLoading {
                try? await Task.sleep(for:.milliseconds(350))
                guard !done, current == documentID, view.isLoading else { return }
                let script = """
                document.readyState !== 'loading' && document.querySelector('\(selector)')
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
            // Wait for WebKit to navigate from the challenge to the source page.
            if seedSearch && challenge { return }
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
    func webViewWebContentProcessDidTerminate(_ webView: WKWebView) {
        if seedSearch || mode == "torrentela" { finish("",failure:NSURLErrorNetworkConnectionLost) }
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
