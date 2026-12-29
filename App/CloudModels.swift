import Foundation
import CryptoKit
import Observation

enum Provider: String, CaseIterable, Identifiable {
    case yun = "115", guangya
    var id: String { rawValue }
    var name: String { self == .yun ? "115" : "Guangyapan" }
    var base: String { "/api/\(rawValue)/" }
}

// Derive a stable heading before the first frame. Never rewrite the storage name.
struct CloudRelease {
    let title: String
    let years: [String]
    let tv: Bool

    private static let marker = try! NSRegularExpression(pattern:
        #"(?i)(?:[._\s\[(]+)(S\d{1,3}(?:E\d{1,4})?|season[._\s]*\d+|(?:19|20)\d{2}|(?:2160|1080|720)[pi]|4K|UHD|Blu[ .-]?Ray|WEB[ .-]?(?:DL|Rip)|REMUX|HDTV|x26[45])(?=$|[._\s\])\-])"#)
    init(_ name: String) {
        let stem = name.replacingOccurrences(of:#"(?i)\.(?:mkv|mp4|m4v|avi|mov|webm|iso|m2ts|ts|wmv)$"#,with:"",options:.regularExpression)
        let matches = Self.marker.matches(in:stem,range:NSRange(stem.startIndex...,in:stem))
        let tokens = matches.map { (stem as NSString).substring(with:$0.range(at:1)) }
        years = tokens.filter { $0.count == 4 && Int($0) != nil }
        tv = tokens.contains { $0.lowercased().hasPrefix("s") }
        guard let marker = matches.first, let cut = Range(marker.range,in:stem) else {
            title = stem.isEmpty ? name : stem
            return
        }
        var base = String(stem[..<cut.lowerBound])
            .replacingOccurrences(of:#"[._\s]+"#,with:" ",options:.regularExpression)
            .trimmingCharacters(in:.whitespaces.union(CharacterSet(charactersIn:"-")))
        // A bilingual release can carry a localized prefix before the original title.
        if let english = base.range(of:#"^\p{Han}[\p{Han}\s·：:，-]*\s+(?=[A-Za-z])"#,options:.regularExpression) {
            base.removeSubrange(english)
        }
        title = base.isEmpty ? name : base
    }

    func fallback(_ rows:[Object]) -> CloudArt? {
        func normalized(_ text:String) -> String {
            text.lowercased().filter { $0.isLetter || $0.isNumber }
        }
        let key = normalized(title)
        guard !key.isEmpty else { return nil }
        let matches = rows.filter { row in
            let kind = row.str("mediaType").isEmpty ? row.str("type") : row.str("mediaType")
            let show = ["TV Shows","tv"].contains(kind)
            return (show || (!tv && ["Movies","movie"].contains(kind)))
                && (years.isEmpty || years.contains(row.str("year")))
                && normalized(row.str("title")) == key
        }
        guard matches.count == 1, let row = matches.first else { return nil }
        let path = row.str("posterPath").isEmpty ? row.str("poster") : row.str("posterPath")
        guard path.hasPrefix("/") || path.hasPrefix("https://image.tmdb.org/") else { return nil }
        return CloudArt(title:row.str("title"),poster:path)
    }
}

struct CloudArt: Codable {
    let title: String
    let poster: String
    var saved = Date()
}

// Apply metadata only when creating a listing. A lookup that finishes during
// scrolling can fill the poster, but it never changes a visible card's label.
actor CloudArtCache {
    static let shared = CloudArtCache()
    private let url = URL.cachesDirectory.appending(path:"CloudArtwork.json")
    private var entries: [String:CloudArt] = [:]
    private var pending = false

    init() {
        if let data = try? Data(contentsOf:url), let cache = try? JSONDecoder().decode([String:CloudArt].self,from:data) {
            entries = cache.filter { Date().timeIntervalSince($0.value.saved) < 30 * 86400 }
        }
    }
    func snapshot() -> [String:CloudArt] { entries }
    func store(_ art:CloudArt?,for key:String) {
        entries[key] = art
        guard !pending else { return }
        pending = true
        Task {
            try? await Task.sleep(for:.milliseconds(400))
            persist()
        }
    }
    private func persist() {
        pending = false
        if entries.count > 1500 {
            entries = Dictionary(uniqueKeysWithValues:entries.sorted { $0.value.saved > $1.value.saved }.prefix(1200).map { ($0.key,$0.value) })
        }
        if let data = try? JSONEncoder().encode(entries) {
            #if os(iOS)
            try? data.write(to:url,options:[.atomic,.completeFileProtectionUntilFirstUserAuthentication])
            #else
            try? data.write(to:url,options:.atomic)
            #endif
        }
    }
}

@Observable final class CloudFile: Identifiable {
    let id: String
    let name: String
    let folder: Bool
    let provider: Provider
    let session: String
    let parent: String
    let key: String
    let displayName: String
    let release: CloudRelease
    var posterPath: String
    var size: Int64?
    var sizeFailed = false
    var loadingSize = false
    let series: String?
    let episode: String?
    let hash: String

    init(_ o:Object,provider:Provider,listing:Object,art:[String:CloudArt]) {
        self.provider = provider
        session = listing.str("session")
        parent = o.str("parentCid").isEmpty ? listing.str("cid") : o.str("parentCid")
        let account = listing.str("account").isEmpty ? listing.str("session") : listing.str("account")
        let fields = [provider.rawValue,account,o.str("id"),o.str("name")]
        let cacheID = Data(SHA256.hash(data:Data(fields.joined(separator:"\u{0}").utf8))).base64EncodedString()
        key = cacheID
        let cached = art[cacheID]
        posterPath = cached?.poster ?? ""
        id = o.str("id")
        name = o.str("name")
        hash = o.str("hash")
        folder = o["isFolder"] as? Bool == true
        size = Int64(o.str("totalSize")) ?? (o["isFolder"] as? Bool == true ? nil : Int64(o.str("size")))
        let raw = o.str("name")
        let parsed = CloudRelease(raw)
        release = parsed
        var heading = parsed.title
        if let range = raw.range(of:#"(?i)(?<![a-z0-9])S\d{1,3}E\d{1,4}(?!\d)"#,options:.regularExpression) {
            let base = String(raw[..<range.lowerBound]).replacingOccurrences(of:#"[._\s]+"#,with:" ",options:.regularExpression)
                .trimmingCharacters(in:.whitespaces.union(CharacterSet(charactersIn:"-")))
            series = base.isEmpty ? nil : base
            episode = String(raw[range]).uppercased()
        } else { series = nil; episode = nil }
        if let cached, !cached.title.isEmpty { heading = cached.title }
        displayName = heading
    }

    var deleteBody: Object? {
        guard !session.isEmpty, !id.isEmpty, id != "0", !parent.isEmpty, parent != "0", parent != id else { return nil }
        return ["confirmed":true,"id":id,"parentCid":parent,"cloudSession":session]
    }

    var bytes: String {
        if let size { return ByteCountFormatter.string(fromByteCount:size,countStyle:.file) }
        return sizeFailed ? "Size unavailable" : "Calculating size…"
    }
}

struct CloudGroup: Identifiable {
    let id: String
    let first: CloudFile
    var files: [CloudFile]
    var bytes: String {
        if files.count == 1 { return first.bytes }
        if files.contains(where:{ $0.sizeFailed }) { return "Size unavailable" }
        let sizes = files.compactMap(\.size)
        guard sizes.count == files.count else { return "Calculating size…" }
        return ByteCountFormatter.string(fromByteCount:sizes.reduce(0,+),countStyle:.file)
    }
    static func collect(_ rows:[CloudFile]) -> [CloudGroup] {
        var groups = [CloudGroup]()
        var index = [String:Int]()
        for row in rows {
            let key = row.series.map { "tv:" + $0.lowercased() } ?? "file:" + row.id
            if let i = index[key] { groups[i].files.append(row) }
            else {
                index[key] = groups.count
                groups.append(CloudGroup(id:key,first:row,files:[row]))
            }
        }
        return groups
    }
}
