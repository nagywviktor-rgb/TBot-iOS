import SwiftUI
import Foundation

struct Failure: LocalizedError {
    let message: String
    init(_ s: String) { message = s }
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
        if let error = response["error"] as? String { throw Failure(error) }
        return response["value"] as? Object ?? [:]
    }
}

struct Title: Identifiable, Hashable, Codable {
    let id: String
    var name: String
    var kind = "movie"
    var year = ""
    var genre = ""
    var duration = ""
    var overview = ""
    var artwork = ""
    var logo = ""
    var poster = ""
    var seasons = [Int]()
    var series: Bool { kind == "series" }
    var image: String { poster.isEmpty && id.hasPrefix("tt") ? "https://images.metahub.space/poster/small/\(id)/img" : poster }
    var tmdbID: Int?
    var rating: Double?
    var media: String { series ? "tv" : "movie" }
    var category: String { series ? "TV Show" : "Movie" }
    var caption: String { [year,category].filter { !$0.isEmpty }.joined(separator:" · ") }
    var key: String { tmdbID.map { "\(media):\($0)" } ?? id }

    static func tmdb(_ o: Object) -> Title? {
        let type = o.str("mediaType").isEmpty ? o.str("type") : o.str("mediaType")
        guard let n = Int(o.str("id")), n > 0, !o.str("title").isEmpty,
              ["Movies","TV Shows","movie","tv"].contains(type) else { return nil }
        let tv = type == "tv" || type == "TV Shows"
        let count = min(500,Int(o.str("seasonCount")) ?? 0)
        let genres = (o["genreNames"] as? [String] ?? []).prefix(3).joined(separator:" · ")
        let minutes = Int(o.str("runtime")) ?? 0
        return Title(id:"\(tv ? "tv" : "movie"):\(n)", name:o.str("title"),kind:tv ? "series" : "movie",
                     year:o.str("year"),genre:genres,duration:minutes > 0 ? "\(minutes) min" : "",
                     overview:o.str("overview"),artwork:artURL(o.str("backdropPath"),size:"w780"),
                     poster:artURL(o.str("posterPath")).isEmpty ? artURL(o.str("poster")) : artURL(o.str("posterPath")),
                     seasons:count > 0 ? Array(1...count) : [],tmdbID:n,rating:Double(o.str("rating")))
    }
    static func parse(_ o: Object) -> Title? {
        let id = o.str("id")
        guard id.range(of:"^tt[0-9]+$",options:.regularExpression) != nil, !o.str("name").isEmpty else { return nil }
        let seasonList = Set(o.rows("videos").compactMap { Int($0.str("season")) }.filter { $0 > 0 })
        let genres = (o["genres"] ?? o["genre"]) as? [String]
        return Title(id:id,name:o.str("name"),kind:o.str("type"),year:String((o.str("releaseInfo").isEmpty ? o.str("year") : o.str("releaseInfo")).prefix(4)),genre:genres?.first ?? "",duration:o.str("runtime"),overview:o.str("description"),artwork:o.str("background"),logo:o.str("logo"),poster:o.str("poster"),seasons:seasonList.sorted(),tmdbID:Int(o.str("moviedb_id")),rating:Double(o.str("imdbRating")))
    }
}
func artURL(_ path:String,size:String = "w500") -> String {
    if path.hasPrefix("https://image.tmdb.org/") { return path }
    return path.hasPrefix("/") ? "https://image.tmdb.org/t/p/\(size)\(path)" : ""
}
enum Catalog {
    static func matches(_ query:String) async -> [Title] {
        if let result = try? await Engine.call("/api/suggestions",["q":query,"envelope":"1"]) {
            let rows = unique(result.rows("results").compactMap(Title.tmdb))
            if !rows.isEmpty { return rows }
        }
        guard !Task.isCancelled else { return [] }
        return await fallback(query)
    }
    static func unique(_ titles:[Title]) -> [Title] {
        var seen = Set<String>()
        return titles.filter { seen.insert($0.key).inserted }
    }
    static func fallback(_ query:String) async -> [Title] {
        async let m = list("movie",query:query)
        async let s = list("series",query:query)
        let movies = (try? await m) ?? []
        let shows = (try? await s) ?? []
        var titles = [Title]()
        for i in 0..<max(movies.count,shows.count) {
            if i < movies.count { titles.append(movies[i]) }
            if i < shows.count { titles.append(shows[i]) }
        }
        return unique(titles)
    }
    static func read(_ route: String) async throws -> Object {
        guard let url = URL(string:"https://v3-cinemeta.strem.io/" + route + ".json") else { throw Failure("Invalid title.") }
        let (d,r) = try await URLSession.shared.data(for:URLRequest(url:url,timeoutInterval:14))
        guard (r as? HTTPURLResponse)?.statusCode == 200, let obj = try JSONSerialization.jsonObject(with:d) as? Object else { throw Failure("Catalog unavailable.") }
        return obj
    }
    static func list(_ kind: String, query: String = "") async throws -> [Title] {
        let route = "catalog/\(kind)/top" + (query.isEmpty ? "" : "/search="+escape(query))
        return try await read(route).rows("metas").compactMap(Title.parse)
    }
}

@Observable @MainActor final class Library {
    var feed = [Title]()
    var nextPage: Int?
    var pageNeedsRetry = false
    private(set) var recentSearches = UserDefaults.standard.stringArray(forKey:"recentTitleSearches") ?? []

    func remember(_ query:String) {
        let term = query.trimmingCharacters(in:.whitespacesAndNewlines)
        guard !term.isEmpty else { return }
        recentSearches.removeAll { $0.localizedCaseInsensitiveCompare(term) == .orderedSame }
        recentSearches.insert(term,at:0)
        recentSearches = Array(recentSearches.prefix(8))
        UserDefaults.standard.set(recentSearches,forKey:"recentTitleSearches")
    }
    func clearRecentSearches() {
        recentSearches = []
        UserDefaults.standard.removeObject(forKey:"recentTitleSearches")
    }
    let checks = ReleaseChecks()
    var likeChange = 0
    var likes = (try? JSONDecoder().decode([Title].self,from:UserDefaults.standard.data(forKey:"likes") ?? Data())) ?? []
    var sources = [String]()
    var disabled = Set(UserDefaults.standard.stringArray(forKey:"disabled") ?? []) {
        didSet { UserDefaults.standard.set(Array(disabled),forKey:"disabled") }
    }
    var selected: [String] { sources.filter { !disabled.contains($0) } }
    // Kept only for the lifetime of this library. Never write result links to preferences.
    var searches = [SourceKey:SourceSnapshot]()
    func sourceKey(for title:Title) -> SourceKey {
        SourceKey(id:title.key,name:title.name,sources:selected)
    }
    func sourceAction(for title:Title) -> String {
        searches[sourceKey(for:title)] == nil ? "Find Sources" : "Show Results"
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
            ready = true
            await reload()
        } catch { self.error = error.localizedDescription }
    }
    func reload(page:Int = 1) async {
        guard !loading, page == 1 || page == nextPage else { return }
        loading = true
        defer { loading = false }
        let params = ["media":"all","sort":"recommended","page":String(page),"refresh":page == 1 && !feed.isEmpty ? "1" : "0"]
        if let data = try? await Engine.call("/api/discovery/feed",params) {
            let rows = data.rows("items").compactMap(Title.tmdb)
            if !rows.isEmpty || page > 1 {
                let updated = Catalog.unique((page == 1 ? [] : feed) + rows)
                let next = Int(data.str("nextPage"))
                nextPage = !rows.isEmpty && (next ?? 0) > page ? next : nil
                // Don't continuously fetch if the next page only repeated existing titles.
                pageNeedsRetry = page > 1 && updated.count == feed.count && nextPage != nil
                feed = updated
                return
            }
        }
        if page == 1 {
            let titles = await Catalog.fallback("")
            if !titles.isEmpty { feed = titles; nextPage = nil; pageNeedsRetry = false }
        } else { pageNeedsRetry = true }
    }
    func liked(_ t: Title) -> Bool { likes.contains {$0.key == t.key || $0.id == t.id} }
    func toggle(_ t: Title) {
        likeChange += 1
        if liked(t) { likes.removeAll { $0.key == t.key || $0.id == t.id } } else { likes.insert(t,at:0) }
        UserDefaults.standard.set(try? JSONEncoder().encode(likes),forKey:"likes")
    }
}
