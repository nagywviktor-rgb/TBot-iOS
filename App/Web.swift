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
        case .seed: return "www.seedhub.cc"
        case .lime: return "www.limetorrents.fun"
        case .torrentela: return "torrentela.com"
        }
    }
    func allows(_ url:URL?) -> Bool {
        guard let url, url.scheme == "https", (url.port ?? 443) == 443,
              url.user == nil, url.password == nil else { return false }
        return url.host == host || (self == .seed && url.host == "seedhub.cc")
    }
    // Keep cookies inside WebKit. Each source has a separate, in-memory store.
    @MainActor private static var stores = [SourceSite:WKWebsiteDataStore]()
    @MainActor func configuration() -> WKWebViewConfiguration {
        let config = WKWebViewConfiguration()
        let store = Self.stores[self] ?? WKWebsiteDataStore.nonPersistent()
        Self.stores[self] = store
        config.websiteDataStore = store
        return config
    }
}

private struct VerificationPage: UIViewRepresentable {
    let site: SourceSite
    let term: String
    @Binding var failed: Bool
    @MainActor final class Coordinator: NSObject, WKNavigationDelegate {
        let parent: VerificationPage
        init(_ parent:VerificationPage) { self.parent = parent }
        func webView(_ webView:WKWebView, decidePolicyFor action:WKNavigationAction,
                     decisionHandler:@escaping (WKNavigationActionPolicy) -> Void) {
            let url = action.request.url
            if action.targetFrame?.isMainFrame == false {
                decisionHandler(url?.scheme == "https" || url?.absoluteString == "about:blank" ? .allow : .cancel)
                return
            }
            let allowed = action.targetFrame != nil && parent.site.allows(url)
            decisionHandler(allowed ? .allow : .cancel)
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
        view.load(URLRequest(url:site.searchURL(term)))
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
                    Text("Complete any verification on this site, then tap Retry.").font(.subheadline).padding()
                    VerificationPage(site:site,term:term,failed:$failed).id(loadID)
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
        view.load(URLRequest(url:url,timeoutInterval:10))
        Task { [weak self] in
            try? await Task.sleep(for:.seconds(12))
            self?.finish("",failure:NSURLErrorTimedOut)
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
        let allow = site.allows(url)
        decisionHandler(allow ? .allow : .cancel)
    }
    func webView(_ webView: WKWebView, decidePolicyFor response: WKNavigationResponse, decisionHandler: @escaping (WKNavigationResponsePolicy) -> Void) {
        if response.isForMainFrame, let http = response.response as? HTTPURLResponse, http.statusCode >= 400 {
            decisionHandler(.cancel)
            finish("",failure:http.statusCode)
        } else {
            decisionHandler(.allow)
        }
    }
    func webView(_ webView: WKWebView, didFinish navigation: WKNavigation!) {
        Task { [weak self] in
            guard let self, !done else { return }
            if mode == "tabs" {
                _ = try? await view.evaluateJavaScript("""
                document.querySelectorAll('.nav-tabs a,[role=tab],.resource-tab,.tab-item,.el-tabs__item').forEach(t=>t.click()); void 0
                """)
            }
            try? await Task.sleep(for:.milliseconds(1000))
            let script = mode == "link" ? "document.querySelector('a[href^=\"magnet:\"]')?.href || ''" : "document.documentElement.outerHTML"
            let result = (try? await view.evaluateJavaScript(script)) as? String ?? ""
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
        web.load(URLRequest(url:URL(string:"https://mini4k.io/user/login")!))
        return web
    }
    func updateUIView(_ uiView:WKWebView,context:Context) {}
}
struct MiniLogin: View {
    @Environment(\.dismiss) var dismiss
    @State private var web = WKWebView()
    @State private var error = ""
    var body: some View {
        NavigationStack {
            VStack {
                if !error.isEmpty { Text(error).font(.footnote) }
                LoginPage(web:web)
            }.navigationTitle("Mini4K").navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement:.cancellationAction) { Close() }
                ToolbarItem(placement:.confirmationAction) {
                    Button("Use Session") { Task { await save() } }
                }
            }
        }
    }
    func save() async {
        guard let url = web.url, url.scheme == "https", let host = url.host,
              host == "mini4k.io" || host.hasSuffix(".mini4k.io") else { error = "Return to Mini4K after signing in."; return }
        let all = await web.configuration.websiteDataStore.httpCookieStore.allCookies()
        let cookies = all.filter { ["mini4k.io",".mini4k.io"].contains($0.domain.lowercased()) }
        guard !cookies.isEmpty else { error = "Sign in before saving."; return }
        let agent = (try? await web.evaluateJavaScript("navigator.userAgent")) as? String ?? ""
        let header = cookies.map { $0.name+"="+$0.value }.joined(separator:"; ")
        do {
            try await Engine.call("/mobile/mini4k",post:["cookie":header,"agent":agent])
            dismiss()
        } catch { self.error = error.localizedDescription }
    }
}
