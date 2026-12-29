import SwiftUI
import WebKit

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
                    let page = SeedPage(id:id,mode:job.str("kind")) { [weak self] in self?.jobs[id] = nil }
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
    init(id:UInt64, mode:String,remove:@escaping () -> Void) {
        self.id = id
        self.mode = mode
        self.remove = remove
        let config = WKWebViewConfiguration()
        config.websiteDataStore = .nonPersistent()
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
        let allow = url?.scheme == "https" && ["www.seedhub.cc","seedhub.cc"].contains(url?.host ?? "") && (url?.port ?? 443) == 443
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
