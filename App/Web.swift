import SwiftUI
import WebKit
import Observation

enum SourceSite: String, CaseIterable, Identifiable {
    case seed = "SeedHub", lime = "LimeTorrents", torrentela = "Torrentela"
    var id: String { rawValue }
    func searchURL(_ term:String) -> URL {
        let letters = CharacterSet.alphanumerics.union(CharacterSet(charactersIn:"-_"))
        let path:String
        switch self {
        case .seed: path = "/s/" + (term.addingPercentEncoding(withAllowedCharacters:letters) ?? "") + "/"
        case .lime:
            // Match the engine's search term for titles with a subtitle.
            let query = term.split(whereSeparator:{ $0.isWhitespace || $0 == ":" }).joined(separator:"-")
            path = "/search/all/" + (query.addingPercentEncoding(withAllowedCharacters:letters) ?? "") + "/size/1/"
        case .torrentela:
            let slug = term.replacingOccurrences(of:#"\s*\((19|20)[0-9]{2}\)\s*$"#,with:"",options:.regularExpression)
                .split(whereSeparator:{ $0.isWhitespace || $0 == ":" }).joined(separator:"-")
            path = "/all/torrents/" + (slug.lowercased().addingPercentEncoding(withAllowedCharacters:letters) ?? "") + ".html"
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

// Hand a successful listing to the next matching request. Keep only the
// table and pagination in memory, never cookies.
@MainActor final class BrowserListing {
    weak var view: WKWebView?
    private var listing: (url:URL, html:String, expires:ContinuousClock.Instant)?

    func capture(for target:URL) async -> String? {
        guard let view, let url = view.url, SourceSite.lime.allows(url), url.path == target.path,
              url.path.hasPrefix("/search/all/"), url.lastPathComponent == "1",
              url.deletingLastPathComponent().lastPathComponent == "size" else { return nil }
        let script = """
        (() => {
            if (document.readyState === 'loading') return '';
            const table = document.querySelector('table.table2');
            if (!table || !Array.from(table.rows).some(row =>
                row.querySelector('a[href*="-torrent-"]') &&
                row.querySelector('a[href*="itorrents.net/torrent/"],a[href^="magnet:?" i]'))) return '';
            const pages = document.querySelectorAll('a[href*="/size/"], [rel=next], .pagination, .pager');
            const markup = table.outerHTML + Array.from(pages, node => node.outerHTML).join('');
          return markup.length <= 4194304 ? markup : '';
        })()
        """
        guard let html = try? await view.evaluateJavaScript(script) as? String,
              !Task.isCancelled, !html.isEmpty, html.utf8.count <= 4 * 1024 * 1024,
              view.url == url, self.view === view else { return nil }
        return html
    }

    func stage(_ html:String?, for target:URL) {
        listing = html.map { (target,$0,ContinuousClock().now.advanced(by:.seconds(20))) }
    }
    func take(for url:URL) -> String? {
        guard let listing else { return nil }
        guard listing.expires > ContinuousClock().now else { self.listing = nil; return nil }
        guard listing.url.host == url.host, listing.url.path == url.path,
              listing.url.query == url.query else { return nil }
        self.listing = nil
        return listing.html
    }
}

private struct VerificationPage: UIViewRepresentable {
    let site: SourceSite
    let listing: BrowserListing
    let term: String
    let home: Bool
    @Binding var failed: Bool
    @Binding var diagnostic: SeedDiagnostic
    let onReady: () -> Void
    @MainActor final class Coordinator: NSObject, WKNavigationDelegate {
        let parent: VerificationPage
        private var readyPath: String?
        var reader: Task<Void,Never>?
        init(_ parent:VerificationPage) { self.parent = parent }
        func webView(_ webView:WKWebView, didStartProvisionalNavigation navigation:WKNavigation!) {
            reader?.cancel()
            readyPath = nil
        }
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
                if let http, parent.site == .seed || (parent.site == .torrentela && !parent.home) {
                    if parent.site == .seed { parent.diagnostic.record(http, challenge:check) }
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
            if parent.site == .seed { parent.onReady(); return }
            // Torrentela can finish loading without prompting the user.
            // Resume only with the requested listing, never a landing page.
            let target = parent.site.searchURL(parent.term)
            guard parent.site == .torrentela, url.query == target.query else { return }
            reader = Task { [weak self, weak webView] in
                let script = #"""
                if (document.readyState === 'loading' || !document.body) return '';
                const tables = Array.from(document.querySelectorAll('table')).filter(table =>
                    Array.from(table.querySelectorAll('tr td a[href]')).some(a =>
                        a.origin === location.origin && /^\/torrent\/\d+\/[^/]+\.html$/.test(a.pathname)));
                if (!tables.length) return /no (?:matching )?(?:torrents|results)(?: were)? found|nothing found|\b0 torrents\b/i.test(document.body.innerText) ? '0 torrents' : '';
                const pages = document.querySelectorAll('a[href*="/all/torrents/"], .pagination, select[name]');
                const html = [...tables, ...pages].map(node => node.outerHTML).join('');
                return html.length <= 4194304 ? html : '';
                """#
                for _ in 0..<60 {
                    guard !Task.isCancelled, let webView, webView.url == url else { return }
                    let result = try? await webView.callAsyncJavaScript(script,arguments:[:],in:nil,contentWorld:.defaultClient) as? String
                    guard !Task.isCancelled, webView.url == url else { return }
                    if let result, !result.isEmpty, result.utf8.count <= 4 * 1024 * 1024 {
                        self?.parent.listing.stage(result,for:target)
                        self?.parent.onReady()
                        return
                    }
                    do { try await Task.sleep(for:.milliseconds(200)) } catch { return }
                }
            }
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
        if site == .lime { listing.view = view }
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
        coordinator.reader?.cancel()
        if coordinator.parent.listing.view === view { coordinator.parent.listing.view = nil }
        view.navigationDelegate = nil
        (view as? SeedWebView)?.cancelPresentation()
        view.stopLoading()
    }
}

struct VerificationSheet: View {
    let site: SourceSite
    let term: String
    let listing: BrowserListing
    let retry: (_ pageAvailable:Bool) -> Void
    @State private var failed = false
    @State private var loadID = UUID()
    @State private var home = false
    @State private var showRecovery = false
    @State private var diagnostic = SeedDiagnostic()
    @State private var confirmReset = false
    @State private var stalled = false
    @State private var resumed = false
    @State private var captureID: UUID?

    private func resumeSearch() {
        guard !resumed else { return }
        resumed = true
        tbot_web_use_session(site.rawValue)
        if site == .lime {
            captureID = loadID
        } else {
            retry(true)
        }
    }

    // A timed-out or dismissed sheet must never publish a late document.
    private func finishCapture(_ id:UUID, _ html:String?) {
        guard !Task.isCancelled, captureID == id, loadID == id else { return }
        captureID = nil
        listing.stage(html,for:site.searchURL(term))
        retry(html != nil)
    }

    private func reload() {
        captureID = nil
        resumed = false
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
                        } else if site == .torrentela && !home {
                            Text("Search will resume when the results load.")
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
                    VerificationPage(site:site,listing:listing,term:term,home:home,failed:$failed,diagnostic:$diagnostic) { [loadID] in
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
        .task(id:captureID) { [captureID] in
            guard let captureID else { return }
            let html = await listing.capture(for:site.searchURL(term))
            finishCapture(captureID,html)
        }
        .task(id:captureID) { [captureID] in
            guard let captureID else { return }
            do { try await Task.sleep(for:.seconds(2)) } catch { return }
            finishCapture(captureID,nil)
        }
        .onDisappear { captureID = nil }
    }
}

// Present the existing verification page without loading it again or copying cookies.
struct SeedVerificationView: UIViewRepresentable {
    let page: WKWebView
    func makeUIView(context:Context) -> WKWebView { page }
    func updateUIView(_ view:WKWebView,context:Context) {}
}

// Keep the original page mounted through redirects, including when the user
// expands it. Only position the top-level document. The site handles all taps.
struct LinkVerificationView: View {
    let title: String
    let page: WKWebView
    @State private var expanded = false
    @State private var positioned = false

    var body: some View {
        VStack(spacing:8) {
            HStack {
                Label(title,systemImage:"checkmark.shield").font(.subheadline.weight(.semibold))
                Spacer()
                Button(expanded ? "Compact" : "Show Page") {
                    expanded.toggle()
                    if expanded {
                        page.scrollView.setContentOffset(.zero,animated:false)
                    }
                }
                .buttonStyle(.borderless).font(.subheadline)
                .frame(minHeight:44)
            }
            SeedVerificationView(page:page)
                .frame(maxWidth:.infinity).frame(height:expanded ? 440 : 180)
                .clipShape(RoundedRectangle(cornerRadius:14,style:.continuous))
            Text(positioned && !expanded
                 ? "Complete the check to continue."
                 : "Scroll if needed to complete the check.")
                .font(.footnote).foregroundStyle(.secondary)
                .multilineTextAlignment(.center)
                .fixedSize(horizontal:false,vertical:true)
        }
        .task(id:expanded) {
            guard !expanded else { return }
            positioned = false
            await positionCheck()
        }
    }

    @MainActor private func positionCheck() async {
        // The widget can arrive well after the challenge document commits.
        // Stop once it has settled, or as soon as the user starts scrolling.
        let script = #"""
        const selectors = [
            'iframe[src^="https://challenges.cloudflare.com/"]',
            'iframe[id^="cf-chl-widget-"]', '.cf-turnstile', '#turnstile-wrapper',
            'iframe[src*="/recaptcha/"]', 'iframe[src*="hcaptcha.com/"]',
            '#challenge-stage'
        ];
        for (const selector of selectors) {
            for (const element of document.querySelectorAll(selector)) {
                const rect = element.getBoundingClientRect();
                const style = getComputedStyle(element);
                if (rect.width < 80 || rect.height < 40 || rect.height > 240 ||
                    style.visibility === 'hidden' || style.opacity === '0') continue;
                element.scrollIntoView({block:'center', inline:'center', behavior:'instant'});
                return selector;
            }
        }
        return '';
        """#
        var previous = ""
        for attempt in 0..<50 {
            do { try await Task.sleep(for:.milliseconds(160)) } catch { return }
            let scroll = page.scrollView
            guard !scroll.isTracking, !scroll.isDragging, !scroll.isDecelerating, !scroll.isZooming else { return }
            guard page.window != nil, let url = page.url,
                  MiniSession.accepts(url) || SourceSite.seed.allows(url) || SourceSite.torrentela.allows(url) else { continue }
            let match = try? await page.callAsyncJavaScript(script,arguments:[:],in:nil,contentWorld:.defaultClient) as? String
            guard !Task.isCancelled, !expanded else { return }
            if let match, !match.isEmpty {
                // A broad stage container can be present before its checkbox.
                if match == previous && (match != "#challenge-stage" || attempt >= 12) {
                    positioned = true
                    return
                }
                previous = match
            }
        }
    }
}

@MainActor @Observable final class SeedReader {
    let listing = BrowserListing()
    @ObservationIgnored private var jobs = [UInt64:SeedPage]()
    // Keep the first presented check in place even if another job reaches verification.
    private var checks: [(id:UInt64, title:String, resolution:Bool, page:WKWebView)] = []
    private(set) var seedIssue: String?
    func beginSeedSearch() { seedIssue = nil }
    var activeCheck: (title:String, page:WKWebView)? {
        checks.first(where:{ !$0.resolution }).map { ($0.title,$0.page) }
    }
    var activeResolutionCheck: (title:String, page:WKWebView)? {
        checks.first(where:{ $0.resolution }).map { ($0.title,$0.page) }
    }
    func cancelResolutionChecks() {
        let ids = checks.filter(\.resolution).map(\.id)
        for id in ids { jobs[id]?.cancel() }
    }
    func endSeedSearch() {
        // Rust owns each search's job lifetime. A late completion must never
        // cancel a replacement search or an unrelated link resolution.
        retireInactivePages()
    }
    private func retireInactivePages() {
        for page in Array(jobs.values) where !tbot_web_active(page.id) {
            page.cancel()
        }
    }
    @ObservationIgnored private var generation:UInt64 = 0
    func serve() async {
        tbot_web_use_session(MiniSession.source)
        generation &+= 1
        let owner = generation
        defer {
            if generation == owner { for page in Array(jobs.values) { page.cancel() } }
        }
        while !Task.isCancelled && owner == generation {
            let revision = tbot_web_revision()
            retireInactivePages()
            var drained = 0
            while !Task.isCancelled, jobs.count < 3, drained < 6, let pointer = tbot_web_next() {
                drained += 1
                let data = Data(bytes:pointer,count:strlen(pointer))
                tbot_free(pointer)
                if let job = (try? JSONSerialization.jsonObject(with:data)) as? Object,
                   let id = UInt64(job.str("id")), let url = URL(string:job.str("url")) {
                    guard tbot_web_active(id) else { continue }
                    let kind = job.str("kind")
                    let isMini = kind == "mini4k" && MiniSession.accepts(url)
                    let site = isMini ? nil : SourceSite.allCases.first(where:{ $0.allows(url) })
                    guard isMini || site != nil else {
                        tbot_web_fail(id,403)
                        continue
                    }
                    if site == .lime || site == .torrentela, let html = listing.take(for:url) {
                        tbot_web_finish(id,html)
                        continue
                    }
                    let title = site?.rawValue ?? "Mini4K"
                    let resolution = isMini || kind == "link" || (site == .torrentela && url.path.hasPrefix("/torrent/"))
                    let page = SeedPage(id:id,mode:kind,site:site,showCheck:{ [weak self] view in
                        guard let self, !checks.contains(where:{ $0.id == id }) else { return }
                        checks.append((id,title,resolution,view))
                    }, onStall:{ [weak self] reason in
                        self?.seedIssue = reason
                    }, hideCheck:{ [weak self] in
                        self?.checks.removeAll { $0.id == id }
                    }) { [weak self] in
                        self?.checks.removeAll { $0.id == id }
                        self?.jobs[id] = nil
                        tbot_web_wake()
                    }
                    jobs[id] = page
                    page.load(url)
                }
            }
            if drained == 6 { await Task.yield(); continue }
            // Capture the revision before draining so a release between the last
            // pop and this wait cannot get lost. Never block the main actor.
            await withTaskCancellationHandler {
                await withCheckedContinuation { (continuation:CheckedContinuation<Void,Never>) in
                    DispatchQueue.global(qos:.userInitiated).async {
                        tbot_web_wait(revision)
                        continuation.resume()
                    }
                }
            } onCancel: {
                tbot_web_wake()
            }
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
    private var isMini: Bool { mode == "mini4k" }
    private var seedSearch: Bool { site == .seed && (mode == "page" || mode == "tabs") }
    private var isLinkCheck: Bool { isMini || (site == .seed && mode == "link") }
    private var done = false
    private var responseStatus = 0
    private var challenge = false
    private var documentID = 0
    private var readiness:Task<Void,Never>?
    private var verification:Task<Void,Never>?
    private var retryAfter = ""
    private let hideCheck: () -> Void
    private let view: SeedWebView
    let site: SourceSite?
    init(id:UInt64, mode:String,site:SourceSite?,showCheck:@escaping (WKWebView) -> Void,
         onStall:@escaping (String) -> Void,hideCheck:@escaping () -> Void,remove:@escaping () -> Void) {
        self.hideCheck = hideCheck
        self.onStall = onStall
        self.showCheck = showCheck
        self.site = site
        self.id = id
        self.mode = mode
        self.remove = remove
        let config: WKWebViewConfiguration
        if let site {
            config = site.configuration()
        } else {
            config = WKWebViewConfiguration()
            config.websiteDataStore = .default()
            config.defaultWebpagePreferences.preferredContentMode = .mobile
            config.defaultWebpagePreferences.allowsContentJavaScript = true
        }
        view = SeedWebView(frame:CGRect(x:0,y:0,width:390,height:820),configuration:config)
        super.init()
        view.navigationDelegate = self
    }
    private func allows(_ url:URL?) -> Bool {
        if let site { return site.allows(url) }
        return isMini && MiniSession.accepts(url)
    }
    private func allows(_ action:WKNavigationAction) -> Bool {
        if let site { return site.allows(action) }
        guard isMini, let frame = action.targetFrame, let url = action.request.url else { return false }
        return SourceNavigation.allows(url,host:"mini4k.io",mainFrame:frame.isMainFrame)
    }
    func load(_ url:URL) {
        let slowListing = mode == "torrentela" || mode == "page" || isMini
        // Rust owns the active page and source deadlines.
        var request = URLRequest(url:url,timeoutInterval:slowListing ? 18 : (seedSearch ? 14 : 10))
        if seedSearch || mode == "link" || mode == "torrentela" || mode == "lime" || isMini {
            request.cachePolicy = .reloadIgnoringLocalCacheData
        }
        view.load(request)
    }
    private func beginCheck() {
        guard !done, verification == nil else { return }
        tbot_web_verifying(id,true)
        showCheck(view)
        verification = Task { [weak self] in
            do { try await Task.sleep(for:.seconds(90)) } catch { return }
            self?.finish("",failure:-20001)
        }
    }
    private func endCheck() {
        guard verification != nil else { return }
        verification?.cancel()
        verification = nil
        tbot_web_verifying(id,false)
        hideCheck()
    }
    func cancel() { finish("",failure:NSURLErrorCancelled) }
    func finish(_ s:String,failure:Int? = nil) {
        guard !done else { return }
        done = true
        readiness?.cancel()
        endCheck()
        if seedSearch && diagnostic.lastWasCheck && failure == -20001 {
            onStall(diagnostic.stallReason)
        }
        view.navigationDelegate = nil
        view.cancelPresentation()
        view.stopLoading()
        if let failure { tbot_web_fail_retry(id,Int32(clamping:failure),retryAfter) }
        else { tbot_web_finish(id,s) }
        remove()
    }
    func webView(_ webView: WKWebView, decidePolicyFor action: WKNavigationAction, decisionHandler: @escaping (WKNavigationActionPolicy) -> Void) {
        let url = action.request.url
        if mode == "link", let url, url.scheme?.lowercased() == "magnet" {
            decisionHandler(.cancel)
            finish(url.absoluteString)
            return
        }
        let allow = allows(action)
        decisionHandler(allow ? .allow : .cancel)
    }
    func webView(_ webView: WKWebView, didStartProvisionalNavigation navigation: WKNavigation!) {
        documentID += 1
        responseStatus = 0
        readiness?.cancel()
    }
    func webView(_ webView: WKWebView, decidePolicyFor response: WKNavigationResponse, decisionHandler: @escaping (WKNavigationResponsePolicy) -> Void) {
        guard response.isForMainFrame, let http = response.response as? HTTPURLResponse else {
            decisionHandler(.allow)
            return
        }
        documentID += 1
        readiness?.cancel()
        retryAfter = String((http.value(forHTTPHeaderField:"Retry-After") ?? "").prefix(100))
        responseStatus = http.statusCode
        guard allows(http.url) else {
            decisionHandler(.cancel)
            finish("",failure:403)
            return
        }
        let cfMitigated = http.value(forHTTPHeaderField:"cf-mitigated")?.lowercased() == "challenge"
        let cfBlock = http.statusCode == 403 && http.mimeType == "text/html" &&
            (http.value(forHTTPHeaderField:"Server")?.lowercased().contains("cloudflare") == true ||
             http.value(forHTTPHeaderField:"cf-ray") != nil)
        // A Cloudflare-served refusal alone doesn't imply a user check.
        challenge = cfMitigated || (site != .torrentela && cfBlock)
        if seedSearch { diagnostic.record(http,challenge:challenge) }
        if (((seedSearch || site == .torrentela) && cfMitigated) || (isLinkCheck && challenge)) && http.mimeType == "text/html" {
            // Hold the response before the challenge document starts. The same
            // web view stays mounted across site redirects until the job ends.
            beginCheck()
            view.whenPresented { visible in decisionHandler(visible ? .allow : .cancel) }
            return
        }
        endCheck()
        if challenge || http.statusCode >= 400 {
            decisionHandler(.cancel)
            finish("",failure:challenge ? -20001 : http.statusCode)
        } else {
            decisionHandler(.allow)
        }
    }

    // Read only when a listing has actual links or an explicit empty state.
    // Inspect the rendered text, so hidden templates cannot satisfy this check.
    private var evidence:String {
        switch mode {
        case "mini4k": return #"""
            if (location.pathname.includes('/user/login') || document.querySelector('body.role-anonymous')) return true;
            return !!document.querySelector('a[href^="magnet:?" i], a[href*=".torrent"], a[href*="/download/"], .buttons-group a[href], h1');
            """#
        case "link": return #"""
            const a = document.querySelector('a[href^="magnet:?" i]');
            if (a && a.href) return a.href;
            for (const el of document.querySelectorAll('input,textarea,[data-clipboard-text],[data-url],[data-href]')) {
                const v = el.value || el.getAttribute('data-clipboard-text') || el.getAttribute('data-url') || el.getAttribute('data-href') || '';
                const m = v.match(/magnet:\?[^\s"'<>]+/i);
                if (m) return m[0];
            }
            const inline = document.body.innerText.match(/magnet:\?xt=urn:btih:[^\s"'<>]+/i);
            return inline ? inline[0] : '';
            """#
        case "lime": return #"""
            return empty() || Array.from(document.querySelectorAll('table.table2 tr')).some(row =>
                row.querySelector('a[href*="-torrent-"]') &&
                row.querySelector('a[href*="itorrents.net/torrent/"],a[href^="magnet:?" i]'));
            """#
        case "torrentela": return #"""
            if (location.pathname.startsWith('/torrent/')) return !!document.querySelector('a[href^="magnet:?"]');
            return empty() || !!document.querySelector('tr td a[href*="/torrent/"]');
            """#
        case "tabs": return #"""
            const links = new Set();
            for (const a of document.querySelectorAll('a[href*="link_start"]')) {
                const href = a.getAttribute('href');
                let decoded;
                try { decoded = decodeURIComponent(href); } catch { continue; }
                const key = href.match(/[?&](?:seed_id|redirect_to)=([^&]+)/);
                if (!key || !/磁力|magnet/i.test(decoded)) continue;
                if (a.parentElement?.querySelector('code.size')?.textContent.trim() ||
                    /\[\s*[\d.]+\s*[TGMK]i?B?\]/i.test(a.title || a.textContent)) links.add(key[1]);
            }
            const count = Array.from(document.querySelectorAll('a.seed-tab'))
                .map(t => t.innerText.match(/磁力\s*[(（]\s*(\d+)\s*[)）]/)).find(Boolean);
            return count ? links.size >= Number(count[1]) : links.size > 0 || empty();
            """#
        default: return #"""
            return empty() || !!document.querySelector('a[href*="/movies/"]');
            """#
        }
    }

    private func captureMini4k() async -> String? {
        let script = #"""
        const html = document.documentElement.outerHTML;
        if (location.pathname.includes('/user/login') || document.querySelector('form#user-login-form')) {
            return JSON.stringify({ loginRequired: true });
        }
        if (document.querySelector('body.role-anonymous') ||
            document.querySelector('a[href^="magnet:?" i]')) {
            return JSON.stringify({ html });
        }
        let torrentHref = '';
        for (const a of document.querySelectorAll('a[href]')) {
            const href = a.getAttribute('href') || '';
            if (href.includes('.torrent') || href.includes('/download/')) torrentHref = href;
        }
        if (!torrentHref) return JSON.stringify({ html });
        const url = new URL(torrentHref, location.href);
        if (url.origin !== location.origin) return JSON.stringify({ html });
        const resp = await fetch(url.href, {
            credentials: 'include',
            headers: { 'Accept': 'application/x-bittorrent,*/*' }
        });
        if (resp.status === 401 || (resp.url && new URL(resp.url).pathname.includes('/user/login'))) {
            return JSON.stringify({ loginRequired: true });
        }
        if (!resp.ok) return JSON.stringify({ html });
        const buf = new Uint8Array(await resp.arrayBuffer());
        if (!buf.length || buf.length > 10 * 1024 * 1024) return JSON.stringify({ html });
        let binary = '';
        const chunk = 0x8000;
        for (let i = 0; i < buf.length; i += chunk) {
            binary += String.fromCharCode.apply(null, buf.subarray(i, i + chunk));
        }
        return JSON.stringify({ html, torrentBase64: btoa(binary) });
        """#
        return (try? await view.callAsyncJavaScript(script,arguments:[:],in:nil,contentWorld:.page)) as? String
    }

    func webView(_ webView:WKWebView, didCommit navigation:WKNavigation!) {
        guard !done, !challenge, responseStatus == 200 else { return }
        let current = documentID
        let script = #"""
        (() => {
          if (document.readyState === 'loading' || !document.body) return '';
          const hasData = () => {
            const empty = () => /no (?:matching )?(?:torrents|results|records|resources)(?: were)? found|nothing found|\b0 torrents\b|暂无资源|没有找到|未找到相关|暂无搜索结果|没有相关/i.test(document.body.innerText);
            \#(evidence)
          };
          const result = hasData();
          if (typeof result === 'string') return result;
          return result ? document.documentElement.outerHTML : '';
        })()
        """#
        readiness?.cancel()
        readiness = Task { [weak self] in
            guard let self else { return }
            var inspected = false
            var settled:ContinuousClock.Instant?
            let grace:Duration = mode == "link" ? .seconds(4) : .seconds(3)
            var delay = 60
            while !Task.isCancelled, !done, documentID == current, tbot_web_active(id) {
                if mode == "tabs" && !inspected && !view.isLoading {
                    inspected = true
                    _ = try? await view.evaluateJavaScript(#"""
                        document.querySelectorAll('.nav-tabs a,[role=tab],.resource-tab,.tab-item,.el-tabs__item').forEach(t=>t.click()); void 0
                        """#)
                }
                let inspection = try? await view.evaluateJavaScript(script) as? String
                guard !Task.isCancelled, current == documentID, !done, tbot_web_active(id) else { return }
                if let html = inspection, !html.isEmpty {
                    if isMini {
                        let payload = await captureMini4k() ?? html
                        guard !Task.isCancelled, current == documentID, !done, tbot_web_active(id) else { return }
                        finish(payload)
                    } else {
                        finish(html)
                    }
                    return
                }
                if !view.isLoading && inspection != nil {
                    // Give asynchronous redirects a short window on a settled page.
                    // A failed JS evaluation is not evidence of a missing link.
                    let now = ContinuousClock.now
                    if let settled, now - settled >= grace {
                        if (mode == "tabs" || mode == "link" || isMini),
                           let page = try? await view.evaluateJavaScript("document.documentElement.outerHTML") as? String,
                           !page.isEmpty {
                            guard !Task.isCancelled, current == documentID, !done, tbot_web_active(id) else { return }
                            // Rust can extract script/base64 links or preserve valid rows on an incomplete page.
                            finish(page)
                        } else if !Task.isCancelled, current == documentID {
                            finish("",failure:mode == "link" ? -20003 : -20002)
                        }
                        return
                    }
                    if settled == nil { settled = now }
                } else {
                    settled = nil
                }
                do { try await Task.sleep(for:.milliseconds(delay)) } catch { return }
                delay = min(220,delay + 40)
            }
        }
    }
    func webView(_ webView: WKWebView, didFailProvisionalNavigation navigation: WKNavigation!, withError error: Error) {
        navigationFailed(error)
    }
    func webView(_ webView: WKWebView, didFail navigation: WKNavigation!, withError error: Error) {
        navigationFailed(error)
    }
    func webViewWebContentProcessDidTerminate(_ webView: WKWebView) {
        finish("",failure:NSURLErrorNetworkConnectionLost)
    }
    private func navigationFailed(_ error:Error) {
        let code = (error as NSError).code
        // WebKit also cancels intermediate navigations during redirects.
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
    @State private var remembered: Bool?
    @State private var saving = false
    @Environment(\.dismiss) var dismiss
    @State private var web = WKWebView()
    @State private var error = ""
    var body: some View {
        NavigationStack {
            VStack {
                if !error.isEmpty { Text(error).font(.footnote) }
                if remembered == true {
                    Button("Forget Automatic Login",role:.destructive) {
                        saving = true
                        Task {
                            defer { saving = false }
                            do {
                                try await MiniSession.forget()
                                remembered = false
                                error = ""
                            } catch { self.error = error.localizedDescription }
                        }
                    }
                } else {
                    Button("Set Up Automatic Sign-In") { setup = true }
                        .disabled(remembered == nil).opacity(remembered == nil ? 0 : 1)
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
        .task { remembered = await MiniSession.hasLogin() }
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
