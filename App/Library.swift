import SwiftUI
import Foundation

typealias Object = [String: Any]
extension Dictionary where Key == String, Value == Any {
    func str(_ key: String) -> String {
        if let n = self[key] as? NSNumber { return n.stringValue }
        return self[key] as? String ?? ""
    }
    func rows(_ key: String) -> [Object] { self[key] as? [Object] ?? [] }
    var json: String {
        guard let d = try? JSONSerialization.data(withJSONObject: self) else { return "{}" }
        return String(decoding: d, as: UTF8.self)
    }
}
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
    var image: String { poster.isEmpty ? "https://images.metahub.space/poster/small/\(id)/img" : poster }
    var subtitle: String { [year,genre,duration].filter { !$0.isEmpty }.joined(separator:"  ·  ") }
    static let featured = [
        Title(id:"tt16311594", name:"F1 The Movie",year:"2025",genre:"Drama",duration:"2h 35m",artwork:"https://is1-ssl.mzstatic.com/image/thumb/ZBJu4aifHuc_51WYSqdk4w/640x1138nr.webp",logo:"https://is1-ssl.mzstatic.com/image/thumb/RHO4MKL0MT0Daq-hINei5w/432x162.png"),
        Title(id:"tt11280740",name:"Severance",kind:"series",year:"2022",genre:"Sci-Fi",artwork:"https://is1-ssl.mzstatic.com/image/thumb/_705uGqVmFkkNIXfLCXHRw/640x1138nr.webp",logo:"https://is1-ssl.mzstatic.com/image/thumb/l9HZvLGoIYC_wGWFjIniIA/500x150.png"),
        Title(id:"tt15239678",name:"Dune: Part Two",year:"2024",genre:"Sci-Fi",duration:"2h 46m")
    ]
    static func parse(_ o: Object) -> Title? {
        let id = o.str("id")
        guard id.range(of:"^tt[0-9]+$",options:.regularExpression) != nil, !o.str("name").isEmpty else { return nil }
        let seasonList = Set(o.rows("videos").compactMap { Int($0.str("season")) }.filter { $0 > 0 })
        let genres = (o["genres"] ?? o["genre"]) as? [String]
        return Title(id:id,name:o.str("name"),kind:o.str("type"),year:String((o.str("releaseInfo").isEmpty ? o.str("year") : o.str("releaseInfo")).prefix(4)),genre:genres?.first ?? "",duration:o.str("runtime"),overview:o.str("description"),artwork:o.str("background"),logo:o.str("logo"),poster:o.str("poster"),seasons:seasonList.sorted())
    }
}
enum Catalog {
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
    var movies = [Title]()
    var shows = [Title]()
    var likes = (try? JSONDecoder().decode([Title].self,from:UserDefaults.standard.data(forKey:"likes") ?? Data())) ?? []
    var sources = [String]()
    var disabled = Set(UserDefaults.standard.stringArray(forKey:"disabled") ?? []) {
        didSet { UserDefaults.standard.set(Array(disabled),forKey:"disabled") }
    }
    var selected: [String] { sources.filter { !disabled.contains($0) } }
    var ready = false
    var error = ""
    var loading = false
    func boot() async {
        error = ""
        do {
            try await Engine.boot()
            sources = try await Engine.call("/mobile/sources")["sources"] as? [String] ?? []
            ready = true
            await reload()
        } catch { self.error = error.localizedDescription }
    }
    func reload() async {
        loading = true
        defer { loading = false }
        async let m = Catalog.list("movie")
        async let s = Catalog.list("series")
        if let result = try? await m { movies = result }
        if let result = try? await s { shows = result }
    }
    func liked(_ t: Title) -> Bool { likes.contains {$0.id == t.id} }
    func toggle(_ t: Title) {
        if liked(t) { likes.removeAll { $0.id == t.id } } else { likes.insert(t,at:0) }
        UserDefaults.standard.set(try? JSONEncoder().encode(likes),forKey:"likes")
    }
}
