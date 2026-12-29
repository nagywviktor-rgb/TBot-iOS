import Foundation
import CryptoKit
import Observation

enum Provider: String, CaseIterable, Identifiable {
    case yun = "115", guangya
    var id: String { rawValue }
    var name: String { self == .yun ? "115" : "Guangyapan" }
    var base: String { "/api/\(rawValue)/" }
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
        var heading = raw
        if let range = raw.range(of:#"(?i)(?<![a-z0-9])S\d{1,3}E\d{1,4}(?!\d)"#,options:.regularExpression) {
            let base = String(raw[..<range.lowerBound]).replacingOccurrences(of:#"[._\s]+"#,with:" ",options:.regularExpression)
                .trimmingCharacters(in:.whitespaces.union(CharacterSet(charactersIn:"-")))
            series = base.isEmpty ? nil : base
            episode = String(raw[range]).uppercased()
            if !base.isEmpty { heading = base }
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
