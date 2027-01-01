import SwiftUI
import Foundation

struct Failure: LocalizedError {
    let message: String
    let status: Int?
    let retryAfter: String?
    let session: String?
    init(_ s: String, status:Int? = nil, retryAfter:String? = nil, session:String? = nil) {
        message = s
        self.status = status
        self.retryAfter = retryAfter
        self.session = session
    }
    var errorDescription: String? { message }
}
func escape(_ s: String) -> String {
    s.addingPercentEncoding(withAllowedCharacters: CharacterSet.alphanumerics.union(CharacterSet(charactersIn: "-._~"))) ?? ""
}
enum Engine {
    static func boot() async throws {
        let fm = FileManager.default
        var directory = try fm.url(for: .applicationSupportDirectory, in: .userDomainMask, appropriateFor: nil, create: true).appendingPathComponent("Library", isDirectory: true)
        try fm.createDirectory(at: directory, withIntermediateDirectories: true, attributes: [.protectionKey:FileProtectionType.completeUntilFirstUserAuthentication])
        var flags = URLResourceValues()
        flags.isExcludedFromBackup = true
        try directory.setResourceValues(flags)
        await MiniSession.importSavedLogin(from:directory)
        let path = directory.path
        let ok: Bool = await withCheckedContinuation { c in
            DispatchQueue.global(qos: .userInitiated).async { c.resume(returning: tbot_start(path)) }
        }
        if !ok { throw Failure("Couldn’t open the on-device library.") }
    }
    @discardableResult
    static func call(_ route: String, _ query: [String:String] = [:], post: Object? = nil) async throws -> Object {
        let path = route + (query.isEmpty ? "" : "?" + query.map { escape($0.key) + "=" + escape($0.value) }.joined(separator:"&"))
        let content = post?.json ?? ""
        let data: Data = try await withCheckedThrowingContinuation { c in
            DispatchQueue.global(qos: .userInitiated).async {
                guard let p = tbot_call(path,content) else { c.resume(throwing: Failure("No response from the library.")); return }
                defer { tbot_free(p) }
                c.resume(returning: Data(bytes:p,count:strlen(p)))
            }
        }
        let response = try JSONSerialization.jsonObject(with:data) as? Object ?? [:]
        if let error = response["error"] as? String {
            throw Failure(error,status:response["status"] as? Int,retryAfter:response["retryAfter"] as? String,session:response["session"] as? String)
        }
        guard let value = response["value"] as? Object else { throw Failure("The library returned an unreadable response.") }
        return value
    }
}

enum Catalog {
    static func feedPage(_ page:Int,existing:[Title],profile:TasteProfile) async throws -> (rows:[Title],next:Int?,warning:String) {
        var params = ["media":"all","sort":"recommended","page":String(page),
                      "refresh":page == 1 && !existing.isEmpty ? "1" : "0"]
        params["person"] = profile.person(page:page)
        let data = try await Engine.call("/api/discovery/feed",params)
        let rows = data.rows("items").compactMap(Title.tmdb)
        let next = Int(data.str("nextPage"))
        let warning = data["stale"] as? Bool == true ? "Showing cached titles." : data.str("warning")
        return (rows,!rows.isEmpty && (next ?? 0) > page ? next : nil,warning)
    }

    static func matches(_ query:String) async -> (rows:[Title],notice:String) {
        if let result = try? await Engine.call("/api/suggestions",["q":query,"envelope":"1"]),
           let items = result["results"] as? [Object] {
            let rows = unique(items.compactMap(Title.tmdb))
            let degraded = result["degraded"] as? Bool == true
            if !rows.isEmpty { return (rows,degraded ? "Some title suggestions are unavailable." : "") }
            if items.isEmpty && !degraded { return ([],"") }
        }
        guard !Task.isCancelled else { return ([],"") }
        let alternate = await fallback(query)
        if !alternate.rows.isEmpty { return (alternate.rows,"Showing titles from the alternate catalog.") }
        return ([],alternate.complete ? "" : "Title suggestions are temporarily unavailable.")
    }
    static func unique(_ titles:[Title]) -> [Title] {
        var seen = Set<String>()
        return titles.filter { seen.insert($0.key).inserted }
    }
    static func fallback(_ query:String) async -> (rows:[Title],complete:Bool) {
        async let m = list("movie",query:query)
        async let s = list("series",query:query)
        let movieResult = try? await m
        let seriesResult = try? await s
        let movies = movieResult ?? []
        let shows = seriesResult ?? []
        var titles = [Title]()
        for i in 0..<max(movies.count,shows.count) {
            if i < movies.count { titles.append(movies[i]) }
            if i < shows.count { titles.append(shows[i]) }
        }
        return (unique(titles),movieResult != nil && seriesResult != nil)
    }
    static func read(_ route: String) async throws -> Object {
        guard let url = URL(string:"https://v3-cinemeta.strem.io/" + route + ".json") else { throw Failure("Invalid title.") }
        let (d,r) = try await URLSession.shared.data(for:URLRequest(url:url,timeoutInterval:14))
        guard (r as? HTTPURLResponse)?.statusCode == 200, let obj = try JSONSerialization.jsonObject(with:d) as? Object else { throw Failure("Catalog unavailable.") }
        return obj
    }
    static func list(_ kind: String, query: String = "") async throws -> [Title] {
        let route = "catalog/\(kind)/top" + (query.isEmpty ? "" : "/search="+escape(query))
        let response = try await read(route)
        guard let data = response["metas"] as? [Object] else { throw Failure("Invalid catalog reply.") }
        let parsed = data.compactMap(Title.parse)
        guard data.isEmpty || !parsed.isEmpty else { throw Failure("Invalid catalog titles.") }
        return parsed
    }
}

@Observable @MainActor final class Library {
    var feed = [Title]()
    let taste = TasteStore()
    @ObservationIgnored private var related = [String:[Title]]()
    @ObservationIgnored private var suggestionsTask:Task<Void,Never>?
    @ObservationIgnored private var rankingTask:Task<Void,Never>?
    @ObservationIgnored private var visited = Set<String>()

    func replaceTaste(_ profile:TasteProfile) {
        suggestionsTask?.cancel()
        rankingTask?.cancel()
        related = [:]
        visited = []
        taste.replace(with:profile)
        loadID = UUID()
        refreshing = false
        feed = []
        nextPage = nil
        Task { await reload() }
    }

    func saw(_ title:Title) {
        visited.insert(title.key)
        taste.record(.seen,title)
    }

    func learn(_ action:TasteAction,from title:Title,onStored:((Bool) -> Void)? = nil) {
        guard title.id != "query" else { onStored?(false); return }
        taste.record(action,title,onStored:onStored)
        if action == .hide {
            // Keep the current grid still while the selected poster fades.
            rankingTask?.cancel()
            return
        }
        if action == .more || action == .like || action == .saved { expandPool(prefer:title.key) }
        adjustUnseen()
    }

    func dismissHidden(_ key:String) {
        guard taste.profile.entries[key]?.hidden == true else { return }
        feed.removeAll { $0.key == key }
        adjustUnseen()
    }

    func details(_ title:Title, data:Object) {
        guard taste.profile.entries[title.key] != nil else { return }
        let matches = data.rows("related").compactMap(Title.tmdb)
        if data["stale"] as? Bool != true { taste.enrich(title,related:matches) }
        if related.count >= 10 { related = [:] }
        related[title.key] = matches + (taste.profile.entries[title.key]?.returning == true ? [title] : [])
        adjustUnseen()
    }

    // Use a handful of cached or asynchronously loaded detail responses. A slow
    // recommendation lookup must never hold up the first page or a tap.
    private func expandPool(prefer:String? = nil) {
        suggestionsTask?.cancel()
        suggestionsTask = Task {
            let profile = taste.profile
            var keys = await Task.detached(priority:.utility) { profile.seeds(at:Date()) }.value
            if let prefer, prefer.contains(":") { keys = [prefer] + keys.filter { $0 != prefer } }
            for key in keys.prefix(4) {
                guard !Task.isCancelled else { return }
                guard TasteProfile.validKey(key), related[key] == nil else { continue }
                let path = key.replacingOccurrences(of:":",with:"/")
                guard let data = try? await Engine.call("/api/discovery/title/" + path),
                      !Task.isCancelled, let title = Title.tmdb(data), title.key == key else { continue }
                details(title,data:data)
            }
        }
    }

    private var extraCandidates:[Title] {
        related.flatMap { key,items -> [Title] in
            guard let interest = taste.profile.entries[key], interest.strength(Date()) > 0 else { return [] }
            return items
        }
    }

    private func adjustUnseen() {
        rankingTask?.cancel()
        rankingTask = Task {
            do { try await Task.sleep(for:.milliseconds(320)) } catch { return }
            guard !loading, !feed.isEmpty else { return }
            // Freeze every poster through the last visible row plus a buffer.
            let start = min(feed.count,(feed.lastIndex { visited.contains($0.key) } ?? 0) + 7)
            let prefix = Array(feed.prefix(start))
            let tail = Array(feed.dropFirst(start))
            let pool = Array(tail.prefix(240)) + extraCandidates
            let keep = Set((prefix + Array(tail.dropFirst(240))).map(\.key))
            let profile = taste.profile
            let rows = await Task.detached(priority:.utility) { profile.rank(pool,excluding:keep) }.value
            guard !Task.isCancelled, !loading, feed.count == start + tail.count else { return }
            let fresh = rows.prefix(min(240,tail.count) + 16)
            guard !tail.prefix(fresh.count).contains(where:{ visited.contains($0.key) }) else { return }
            feed = prefix + Array(fresh) + Array(tail.dropFirst(240))
        }
    }
    var nextPage: Int?
    var pageNeedsRetry = false
    var feedWarning = ""
    private var loadID = UUID()
    private var refreshing = false
    private(set) var recentSearches = UserDefaults.standard.stringArray(forKey:"recentTitleSearches") ?? []

    func remember(_ query:String) {
        let term = query.trimmingCharacters(in:.whitespacesAndNewlines)
        guard !term.isEmpty else { return }
        recentSearches.removeAll { $0.localizedCaseInsensitiveCompare(term) == .orderedSame }
        recentSearches.insert(term,at:0)
        recentSearches = Array(recentSearches.prefix(8))
        UserDefaults.standard.set(recentSearches,forKey:"recentTitleSearches")
    }
    func removeRecentSearch(_ name:String) {
        recentSearches.removeAll { $0 == name }
        UserDefaults.standard.set(recentSearches,forKey:"recentTitleSearches")
    }
    func clearRecentSearches() {
        recentSearches = []
        UserDefaults.standard.removeObject(forKey:"recentTitleSearches")
    }
    let checks = ReleaseChecks()
    var likeChange = 0
    private(set) var likes: [Title]
    private var likedKeys: Set<String>
    private var likedIDs: Set<String>
    private let likeWrites = DispatchQueue(label:"app.tbot.likes",qos:.utility)

    init() {
        let data = UserDefaults.standard.data(forKey:"likes") ?? Data()
        let saved = (try? JSONDecoder().decode([Title].self,from:data)) ?? []
        likes = saved
        likedKeys = Set(saved.map(\.key))
        likedIDs = Set(saved.map(\.id))
    }
    var sources = [String]()
    var disabled = Set(UserDefaults.standard.stringArray(forKey:"disabled") ?? []) {
        didSet { UserDefaults.standard.set(Array(disabled),forKey:"disabled") }
    }
    var selected: [String] { sources.filter { !disabled.contains($0) } }
    // Kept only for the lifetime of this library. Never write result links to preferences.
    private(set) var privateVersion:UInt = 0
    private var seasonCounts = [String:(count:Int,date:Date)]()
    func rememberSeasons(_ title:Title) {
        if let count = title.trustedSeasonCount, let date = title.seasonSummaryDate {
            seasonCounts[title.key] = (count,date)
            if seasonCounts.count > 128, let oldest = seasonCounts.min(by:{ $0.value.date < $1.value.date }) {
                seasonCounts[oldest.key] = nil
            }
        }
    }
    var receipts = CloudReceipts()
    private(set) var searches = [SourceKey:SourceSnapshot]()
    func storeSearch(_ snapshot:SourceSnapshot,for key:SourceKey) {
        guard !key.sources.contains("AList") || key.privateVersion == privateVersion else { return }
        let now = Date()
        searches = searches.filter { $0.value.isFresh(at:now) }
        searches[key] = snapshot
        // Retain one deep current window. Discard older snapshots first.
        var rows = searches.values.reduce(0) { $0 + $1.cachedRowCount }
        while searches.count > 24 || rows > 12_000 {
            guard let oldest = searches.filter({ $0.key != key }).min(by:{ $0.value.updated < $1.value.updated }) else { break }
            rows -= oldest.value.cachedRowCount
            searches[oldest.key] = nil
        }
    }
    func cachedSearch(for key:SourceKey) -> SourceSnapshot? {
        guard let cached = searches[key], cached.isFresh(at:Date()) else { return nil }
        return cached
    }
    func invalidatePrivateResults() {
        receipts.invalidatePrivateResults()
        privateVersion &+= 1
        searches = searches.filter { !$0.key.sources.contains("AList") }
    }
    func sourceKey(for title:Title) -> SourceKey {
        let recent = seasonCounts[title.key].flatMap { (0...86_400).contains(Date().timeIntervalSince($0.date)) ? $0.count : nil }
        return SourceKey(id:title.key,name:title.name,sources:selected,privateVersion:privateVersion,seasonCount:recent ?? title.trustedSeasonCount)
    }
    func sourceAction(for title:Title) -> String {
        cachedSearch(for:sourceKey(for:title)) == nil ? "Find Sources" : "Show Results"
    }
    var ready = false
    var error = ""
    var loading = false
    func boot() async {
        error = ""
        do {
            try await Engine.boot()
            sources = try await Engine.call("/mobile/sources")["sources"] as? [String] ?? []
            if !sources.isEmpty { disabled.formIntersection(sources) }
            await taste.load(likes:likes)
            ready = true
            await reload()
        } catch { self.error = error.localizedDescription }
    }
    func catalogCredentialsChanged() {
        checks.credentialsChanged()
        // Invalidate any in-flight refresh before queuing its replacement.
        loadID = UUID()
        refreshing = false
        Task { await reload() }
    }
    func reload(page:Int = 1) async {
        guard page == 1 ? !refreshing : (!loading && page == nextPage) else { return }
        let id = UUID()
        loadID = id
        refreshing = page == 1
        loading = true
        defer { if loadID == id { loading = false; refreshing = false } }
        rankingTask?.cancel()
        if page == 1 { suggestionsTask?.cancel() }
        let update = try? await Catalog.feedPage(page,existing:feed,profile:taste.profile)
        guard loadID == id, !Task.isCancelled else { return }
        if let updated = update, !updated.rows.isEmpty {
            feedWarning = updated.warning
            if page == 1 && !feed.isEmpty && !updated.warning.isEmpty { return }
            let profile = taste.profile
            let previous = page == 1 ? [] : feed
            let pool = updated.rows + extraCandidates
            let ranked = await Task.detached(priority:.userInitiated) {
                profile.rank(pool,excluding:Set(previous.map(\.key)))
            }.value
            guard loadID == id, !Task.isCancelled else { return }
            if page == 1 { visited = [] }
            nextPage = updated.next
            // Don't continuously fetch if the next page only repeated existing titles.
            pageNeedsRetry = page > 1 && ranked.isEmpty && nextPage != nil
            feed = (page == 1 ? [] : feed) + ranked.filter { taste.profile.entries[$0.key]?.suppressed != true }
            if page == 1 {
                related = [:]
                expandPool()
            }
            return
        }
        if page == 1 {
            if !feed.isEmpty {
                feedWarning = "Refresh failed. Showing previous titles."
                return
            }
            let alternate = await Catalog.fallback("")
            let titles = alternate.rows
            guard loadID == id, !Task.isCancelled else { return }
            feedWarning = titles.isEmpty ? "Titles are temporarily unavailable." : "Showing alternate catalog results."
            if !titles.isEmpty {
                let profile = taste.profile
                let rows = await Task.detached { profile.rank(titles) }.value
                guard loadID == id, !Task.isCancelled else { return }
                visited = []
                feed = rows.filter { taste.profile.entries[$0.key]?.suppressed != true }
                nextPage = nil
                pageNeedsRetry = false
            }
        } else { pageNeedsRetry = true }
    }
    func liked(_ t: Title) -> Bool { likedIDs.contains(t.id) || likedKeys.contains(t.key) }
    func toggle(_ t: Title) {
        likeChange += 1
        if liked(t) {
            likes.removeAll { $0.key == t.key || $0.id == t.id }
            likedKeys = Set(likes.map(\.key))
            likedIDs = Set(likes.map(\.id))
        } else {
            likes.insert(t,at:0)
            likedKeys.insert(t.key)
            likedIDs.insert(t.id)
        }
        learn(liked(t) ? .like : .unlike,from:t)
        // Serialize writes so rapid taps can't persist an older snapshot last.
        likeWrites.async { [likes] in
            if let data = try? JSONEncoder().encode(likes) {
                UserDefaults.standard.set(data,forKey:"likes")
            }
        }
    }
}
