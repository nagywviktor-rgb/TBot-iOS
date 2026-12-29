import Foundation
import CryptoKit
import Observation

enum Provider: String, CaseIterable, Identifiable {
    case yun = "115", guangya
    var id: String { rawValue }
    var name: String { self == .yun ? "115" : "Guangyapan" }
    var base: String { "/api/\(rawValue)/" }
}

@Observable final class CloudControls {
    var filter = ""
    var compact = false
    var login: Provider?
    var signedIn = false
    var capacity = CloudCapacity.checking
}

enum CloudCapacity: Equatable {
    case checking, unavailable
    case available(fractionFree:Double, remaining:String, total:String)

    init(_ response: Object?) {
        guard let storage = response?["storage"] as? Object,
              let remaining = Int64(storage.str("remainingBytes")), remaining >= 0,
              let total = Int64(storage.str("totalBytes")), total > 0, remaining <= total
        else { self = .unavailable; return }
        self = .available(
            fractionFree:Double(remaining) / Double(total),
            remaining:ByteCountFormatter.string(fromByteCount:remaining,countStyle:.file),
            total:ByteCountFormatter.string(fromByteCount:total,countStyle:.file)
        )
    }
}

// Native counterpart of desktop Cloud's tvPartOf and filenameTvShow.
struct CloudPart {
    let season: Int
    let last: Int
    let number: Int?
    let end: Int?
    let prefix: String
    private static let pattern = try! NSRegularExpression(pattern:
        #"(?i)(?:^|[\s._\-\[(])(?:S(\d{1,3})(?:[._\s-]*E(\d{1,4})(?:[._\s]*[-~]?[._\s]*E?(\d{1,4})(?!\d|p|bit|fps|k))?|\s*[-~]\s*S?(\d{1,3})(?!\d|p|bit|fps|k))?|seasons?[\s._-]*(\d{1,3})(?:\s*(?:[-~+,&]|to|and)\s*(\d{1,3}))?|(\d{1,2})x(\d{1,3})|第\s*([0-9一二三四五六七八九十]+)\s*季|(complete[\s._-]+series))(?=[\s._\-\])/]|$)"#)
    private static func value(_ text:String) -> Int? {
        if let n = Int(text) { return n }
        let digits = Array("零一二三四五六七八九")
        let parts = text.components(separatedBy:"十")
        if parts.count == 2 {
            let tens = parts[0].first.flatMap { digits.firstIndex(of:$0) } ?? 1
            let ones = parts[1].first.flatMap { digits.firstIndex(of:$0) } ?? 0
            return tens * 10 + ones
        }
        return text.first.flatMap { digits.firstIndex(of:$0) }
    }
    init?(_ name:String) {
        guard let match = Self.pattern.firstMatch(in:name,range:NSRange(name.startIndex...,in:name)),
              let cut = Range(match.range,in:name) else { return nil }
        let raw = name as NSString
        func n(_ index:Int) -> Int? {
            let r = match.range(at:index)
            return r.location == NSNotFound ? nil : Self.value(raw.substring(with:r))
        }
        prefix = String(name[..<cut.lowerBound])
        let start = n(1) ?? n(5) ?? n(7) ?? n(9) ?? Int.max
        season = start
        last = max(start,n(4) ?? n(6) ?? start)
        number = n(2) ?? n(8)
        end = n(3)
    }
    var label: String {
        if season == Int.max { return "Complete Series" }
        if let number {
            let tag = String(format:"S%02dE%02d",season,number)
            if let end, end > number { return tag + String(format:"–E%02d",end) }
            return tag
        }
        return last > season ? "Seasons \(season)–\(last)" : "Season \(season)"
    }
    var rank:Int { last > season ? 0 : number == nil ? 1 : 2 }
}

// Derive a stable heading before the first frame. Never rewrite the storage name.
struct CloudRelease {
    let title: String
    let years: [String]
    let part: CloudPart?
    var tv:Bool { part != nil }

    private static let marker = try! NSRegularExpression(pattern:
        #"(?i)(?:[._\s\[(]+)(S\d{1,3}(?:E\d{1,4})?|season[._\s]*\d+|(?:19|20)\d{2}|(?:2160|1080|720)[pi]|4K|UHD|Blu[ .-]?Ray|WEB[ .-]?(?:DL|Rip)|REMUX|HDTV|x26[45])(?=$|[._\s\])\-])"#)
    init(_ name: String) {
        let raw = name.replacingOccurrences(of:#"(?i)\.(?:mkv|mp4|m4v|avi|mov|webm|iso|m2ts|ts|wmv)$"#,with:"",options:.regularExpression)
        // Strip publisher/subtitle tags before deciding where the actual title ends.
        // Preserve bracketed dates and season numbers as matching evidence.
        let untagged = raw.replacingOccurrences(of:#"(?i)[\[【]((?:19|20)\d{2}|S\d{1,3}(?:E\d+)?|第[零一二三四五六七八九十0-9]+季)[\]】]"#,with:" $1 ",options:.regularExpression)
            .replacingOccurrences(of:#"\[[^\]]*\]|【[^】]*】"#,with:" ",options:.regularExpression)
            .trimmingCharacters(in:.whitespacesAndNewlines)
        let clean = untagged.isEmpty ? raw : untagged
        let taggedSeason = CloudPart(clean.replacingOccurrences(of:#"(?<=\p{Han})(?=第[零一二三四五六七八九十0-9]+季)"#,with:" ",options:.regularExpression))
        let stem = clean.replacingOccurrences(of:#"第\s*[零一二三四五六七八九十0-9]+\s*季(?=[\s._-]+[A-Za-z])"#,with:" ",options:.regularExpression)
        let matches = Self.marker.matches(in:stem,range:NSRange(stem.startIndex...,in:stem))
        let tokens = matches.map { (stem as NSString).substring(with:$0.range(at:1)) }
        years = tokens.filter { $0.count == 4 && Int($0) != nil }
        let tvPart = CloudPart(stem) ?? (clean == stem ? taggedSeason : nil)
        part = tvPart ?? taggedSeason
        let beforeMarker = matches.first.flatMap { Range($0.range,in:stem) }.map { String(stem[..<$0.lowerBound]) } ?? stem
        let prefix = tvPart?.prefix ?? stem
        let initial = prefix.count < beforeMarker.count ? prefix : beforeMarker
        guard !matches.isEmpty || taggedSeason != nil || raw != stem else {
            title = stem.isEmpty ? name : stem
            return
        }
        var base = initial
            .replacingOccurrences(of:#"^(?:\s*(?:\[[^\]]+\]|【[^】]+】)\s*)+"#,with:"",options:.regularExpression)
            .replacingOccurrences(of:#"(?<!\d)\.|\.(?!\d)|_"#,with:" ",options:.regularExpression)
            .replacingOccurrences(of:#"\s+"#,with:" ",options:.regularExpression)
            .trimmingCharacters(in:.whitespaces.union(CharacterSet(charactersIn:"-")))
        // A bilingual release can carry a localized prefix before the original title.
        if let english = base.range(of:#"^\p{Han}[\p{Han}\d\s·：:，!！?？、（）()\-]*?\s+(?=[A-Za-z])"#,options:.regularExpression) {
            base.removeSubrange(english)
        }
        title = base.isEmpty ? name : base
    }

    private static func normalize(_ text:String) -> String {
        text.lowercased().filter { $0.isLetter || $0.isNumber }
    }
    func matchesTitle(_ text:String) -> Bool { Self.normalize(text) == Self.normalize(title) }

    func candidates(_ rows:[Object]) -> [Object] {
        guard !Self.normalize(title).isEmpty else { return [] }
        var seen = Set<String>()
        let matches = rows.filter { row in
            guard let art = CloudArt.candidate(row), !tv || art.mediaType == "tv",
                  years.isEmpty || years.contains(row.str("year")),
                  matchesTitle(row.str("title")) else { return false }
            let id = row.str("id")
            return id.isEmpty || seen.insert((art.mediaType ?? "") + id).inserted
        }
        return matches.sorted { Self.score($0) > Self.score($1) }
    }
    static func score(_ row:Object) -> Double { Double(row.str("popularity")) ?? 0 }
    func fallback(_ rows:[Object]) -> CloudArt? {
        let hits = candidates(rows)
        guard let first = hits.first else { return nil }
        if hits.count > 1 {
            // A remake with a similar score is ambiguous. Keep it available for manual selection.
            let second = Self.score(hits[1])
            guard !years.isEmpty, second > 0, Self.score(first) >= max(10,second * 4) else { return nil }
        }
        return CloudArt.candidate(first)
    }
}

struct CloudArt: Codable {
    let title: String
    let poster: String
    var mediaType: String? = nil
    var mediaID: String? = nil
    var imageKey: String? = nil
    var saved = Date()
    var selected:Bool? = nil

    static func candidate(_ row:Object) -> CloudArt? {
        let kind = row.str("mediaType").isEmpty ? row.str("type") : row.str("mediaType")
        let path = row.str("posterPath").isEmpty ? row.str("poster") : row.str("posterPath")
        guard ["Movies","movie","TV Shows","tv"].contains(kind),
              path.hasPrefix("/") || path.hasPrefix("https://image.tmdb.org/t/p/") else { return nil }
        let type = ["TV Shows","tv"].contains(kind) ? "tv" : "movie"
        return CloudArt(title:row.str("title"),poster:path,mediaType:type,mediaID:row.str("id"))
    }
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
            entries = cache.filter { $0.value.selected == true || Date().timeIntervalSince($0.value.saved) < 30 * 86400 }
        }
    }
    func snapshot() -> [String:CloudArt] { entries }
    func store(_ art:CloudArt?,for key:String) {
        if entries[key]?.selected == true, let art, art.selected != true { return }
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
    let seriesID: String?
    var imageKey: String?
    var needsArtwork: Bool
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
        let heading = cached.flatMap { art -> String? in
            guard !art.title.isEmpty else { return nil }
            if art.selected != true && parsed.title != raw &&
                (art.title == raw || art.title.range(of:#"\p{Han}"#,options:.regularExpression) != nil) {
                return nil
            }
            return art.title
        } ?? parsed.title
        displayName = heading
        imageKey = cached?.imageKey
        needsArtwork = cached?.mediaType == nil || cached?.poster.isEmpty != false
        let tv = cached?.mediaType == "tv"
        let identified = tv && (Int(cached?.mediaID ?? "") ?? 0) > 0
        seriesID = identified ? cached?.mediaID : nil
        let hasPrefix = parsed.part?.prefix.trimmingCharacters(in:.whitespacesAndNewlines).isEmpty == false
        series = cached?.mediaType != "movie" && (identified || hasPrefix) ? heading : nil
        episode = cached?.mediaType == "movie" ? nil : parsed.part?.label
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
    var sorted:[CloudFile] {
        files.sorted { a,b in
            let l = a.release.part, r = b.release.part
            let left = (l?.season ?? Int.max,l?.rank ?? 3,l?.number ?? 0,l?.last ?? 0)
            let right = (r?.season ?? Int.max,r?.rank ?? 3,r?.number ?? 0,r?.last ?? 0)
            return left == right ? a.name.localizedStandardCompare(b.name) == .orderedAscending : left < right
        }
    }
    struct Section: Identifiable {
        let id:Int
        var rows:[CloudFile]
    }
    var sections:[Section] {
        var result = [Section]()
        for item in sorted {
            let n = item.release.part?.season ?? Int.max
            if result.last?.id == n {
                result[result.count - 1].rows.append(item)
            } else {
                result.append(Section(id:n,rows:[item]))
            }
        }
        return result
    }

    var summary:String {
        let parts = files.compactMap { $0.release.part }
        if parts.count == files.count && parts.allSatisfy({ $0.number != nil }) {
            return "\(files.count) episodes"
        }
        if parts.count == files.count && parts.allSatisfy({ $0.number == nil && $0.season == $0.last && $0.season != Int.max }) {
            let count = Set(parts.map(\.season)).count
            if count == files.count { return "\(count) seasons" }
        }
        return "\(files.count) items"
    }
    static func collect(_ rows:[CloudFile],filter:String = "") -> [CloudGroup] {
        var groups = [CloudGroup]()
        var index = [String:Int]()
        func norm(_ s:String) -> String { s.lowercased().filter { $0.isLetter || $0.isNumber } }
        var known = [String:Set<String>]()
        for row in rows {
            if let id = row.seriesID {
                for title in [row.displayName,row.release.title] {
                    known[norm(title),default:[]].insert(id)
                }
            }
        }
        for row in rows {
            var key = "file:" + row.id
            if let series = row.series, !norm(series).isEmpty {
                let name = norm(series)
                let ids = known[name] ?? []
                if let id = row.seriesID ?? (ids.count == 1 ? ids.first : nil) {
                    key = "tv:" + id
                } else {
                    key = "tv-name:" + name + (ids.count > 1 ? ":" + (row.release.years.first ?? row.id) : "")
                }
            }
            if let i = index[key] { groups[i].files.append(row) }
            else {
                index[key] = groups.count
                groups.append(CloudGroup(id:key,first:row,files:[row]))
            }
        }
        guard !filter.isEmpty else { return groups }
        return groups.filter { group in
            group.files.contains { row in
                [row.displayName,row.name,row.release.title,row.episode ?? ""].contains { $0.localizedCaseInsensitiveContains(filter) }
            }
        }
    }
}
