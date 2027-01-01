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

enum SignInWindow {
    // Guangyapan returns an absolute expiry in milliseconds. 115 returns a
    // request timestamp, so display our own 55 x 2 second polling window.
    static func deadline(provider:Provider,time:String,now:Date) -> Date {
        if provider == .guangya, let ms = Double(time), ms.isFinite, ms > 0 {
            return Date(timeIntervalSince1970:ms / 1000)
        }
        return now.addingTimeInterval(110)
    }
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
        #"(?i)(?:^|[\s._\-\[(]|(?=第))(?:S(\d{1,3})(?:[._\s-]*E(\d{1,4})(?:[._\s]*[-~]?[._\s]*E?(\d{1,4})(?!\d|p|bit|fps|k))?|\s*[-~]\s*S?(\d{1,3})(?!\d|p|bit|fps|k))?|seasons?[\s._-]*(\d{1,3})(?:\s*(?:[-~+,&]|to|and)\s*(\d{1,3}))?|(\d{1,2})x(\d{1,3})|第\s*([0-9零〇一二两兩三四五六七八九十百]+)\s*(?:季?\s*[-–—~+&至到、]\s*第?\s*([0-9零〇一二两兩三四五六七八九十百]+)\s*)?季(?:[._\s-]*第([0-9零〇一二两兩三四五六七八九十百]+)[集话話])?|(complete[\s._-]+series))(?=[\s._\-\])/]|$)"#)
    private static func value(_ text:String) -> Int? {
        if let n = Int(text) { return n <= 999 ? n : nil }
        func digit(_ s:String) -> Int? {
            if s == "两" || s == "兩" { return 2 }
            if s == "〇" { return 0 }
            guard s.count == 1, let c = s.first else { return nil }
            return Array("零一二三四五六七八九").firstIndex(of:c)
        }
        func small(_ s:String,implicit:Bool) -> Int? {
            let pair = s.components(separatedBy:"十")
            if pair.count == 1 { return digit(s) }
            guard pair.count == 2, let tens = implicit && pair[0].isEmpty ? 1 : digit(pair[0]),
                  tens > 0, let ones = pair[1].isEmpty ? 0 : digit(pair[1]),
                  pair[1].isEmpty || ones > 0 else { return nil }
            return tens * 10 + ones
        }
        let parts = text.components(separatedBy:"百")
        if parts.count == 1 { return small(text,implicit:true) }
        guard parts.count == 2, let hundreds = digit(parts[0]), hundreds > 0 else { return nil }
        let tail = parts[1]
        if tail.isEmpty { return 100 * hundreds }
        if tail.hasPrefix("零") || tail.hasPrefix("〇") {
            guard let ones = digit(String(tail.dropFirst())), ones > 0 else { return nil }
            return 100 * hundreds + ones
        }
        guard let rest = small(tail,implicit:false), rest >= 10 else { return nil }
        return 100 * hundreds + rest
    }
    init?(_ rawName:String) {
        let name = rawName.precomposedStringWithCompatibilityMapping
        guard let match = Self.pattern.firstMatch(in:name,range:NSRange(name.startIndex...,in:name)),
              let cut = Range(match.range,in:name) else { return nil }
        let raw = name as NSString
        func n(_ index:Int) -> Int? {
            let r = match.range(at:index)
            guard r.location != NSNotFound else { return nil }
            let text = raw.substring(with:r)
            return index < 9 ? Int(text) : Self.value(text)
        }
        prefix = String(name[..<cut.lowerBound])
        for i in 9...11 where match.range(at:i).location != NSNotFound && n(i) == nil { return nil }
        let start = n(1) ?? n(5) ?? n(7) ?? n(9) ?? Int.max
        season = start
        last = max(start,n(4) ?? n(6) ?? n(10) ?? start)
        number = n(2) ?? n(8) ?? n(11)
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
    private static let fileExtension = try! NSRegularExpression(pattern:#"(?i)\.(?:mkv|mp4|m4v|avi|mov|webm|iso|m2ts|ts|wmv)$"#)
    private static let evidence = try! NSRegularExpression(pattern:#"(?i)[\[【]((?:19|20)\d{2}|S\d{1,3}(?:E\d+)?|第\s*[0-9零〇一二两兩三四五六七八九十百]+\s*季(?:第[0-9零〇一二两兩三四五六七八九十百]+[集话話])?)[\]】]"#)
    private static let tags = try! NSRegularExpression(pattern:#"\[[^\]]*\]|【[^】]*】"#)
    private static let localizedSeason = try! NSRegularExpression(pattern:#"第\s*[0-9零〇一二两兩三四五六七八九十百]+\s*季(?=[\s._-]+[A-Za-z])"#)
    private static let separators = try! NSRegularExpression(pattern:#"(?<!\d)\.|\.(?!\d)|_"#)
    private static let spaces = try! NSRegularExpression(pattern:#"\s+"#)
    private static let bilingual = try! NSRegularExpression(pattern:#"^\p{Han}[\p{Han}\d\s·：:，!！?？、（）()\-]*?\s+(?=[A-Za-z])"#)

    init(_ name: String) {
        func replacing(_ regex:NSRegularExpression,_ text:String,with template:String = " ") -> String {
            regex.stringByReplacingMatches(in:text,range:NSRange(text.startIndex...,in:text),withTemplate:template)
        }
        let raw = replacing(Self.fileExtension,name.precomposedStringWithCompatibilityMapping,with:"")
        // Keep dates and season numbers while discarding publisher and subtitle tags.
        let untagged = replacing(Self.tags,replacing(Self.evidence,raw,with:" $1 ")).trimmingCharacters(in:.whitespacesAndNewlines)
        let clean = untagged.isEmpty ? raw : untagged
        let taggedSeason = CloudPart(clean)
        let stem = replacing(Self.localizedSeason,clean)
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
        var base = replacing(Self.spaces,replacing(Self.separators,initial))
            .trimmingCharacters(in:.whitespaces.union(CharacterSet(charactersIn:"-")))
        if let match = Self.bilingual.firstMatch(in:base,range:NSRange(base.startIndex...,in:base)),
           let english = Range(match.range,in:base) {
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
    private let url:URL
    private let selections:URL
    private var entries = [String:CloudArt]()
    private var manual = [String:CloudArt]()
    private var pending = false
    private var loaded = false
    private var writable = false

    init(cache:URL = URL.cachesDirectory.appending(path:"CloudArtwork.json"),
         choices:URL = URL.applicationSupportDirectory.appending(path:"Library/ChosenPosters.json")) {
        url = cache
        selections = choices
    }

    private func write(_ records:[String:CloudArt],to file:URL) throws {
        let data = try JSONEncoder().encode(records)
        #if os(iOS)
        try data.write(to:file,options:[.atomic,.completeFileProtectionUntilFirstUserAuthentication])
        #else
        try data.write(to:file,options:.atomic)
        #endif
    }

    private func load() {
        guard !loaded else { return }
        let cache = (try? JSONDecoder().decode([String:CloudArt].self,from:Data(contentsOf:url))) ?? [:]
        entries = cache.filter { $0.value.selected != true && Date().timeIntervalSince($0.value.saved) < 30 * 86400 }
        let legacy = cache.filter { $0.value.selected == true }
        manual = legacy
        do {
            do {
                let data = try Data(contentsOf:selections)
                let saved = try JSONDecoder().decode([String:CloudArt].self,from:data)
                manual.merge(saved) { _,durable in durable }
            } catch CocoaError.fileReadNoSuchFile {
                // First launch with a separate, non-evictable choices file.
            }
            if !legacy.isEmpty {
                try write(manual,to:selections)
                try write(entries,to:url)
            }
            writable = true
            loaded = true
        } catch {
            // Retry a temporarily protected file. Never trim the only copy.
            writable = false
        }
    }

    func snapshot() -> [String:CloudArt] {
        load()
        return entries.merging(manual) { _,chosen in chosen }
    }

    func choose(_ art:CloudArt?,for keys:[String]) throws {
        load()
        guard writable else { throw CocoaError(.fileWriteUnknown) }
        var updated = manual
        for key in keys { updated[key] = art }
        try write(updated,to:selections)
        manual = updated
        for key in keys { entries[key] = nil }
    }

    func store(_ art:CloudArt?,for key:String) {
        load()
        if art == nil || art?.selected == true {
            try? choose(art,for:[key])
        } else if manual[key] == nil {
            entries[key] = art
        }
        guard writable, !pending else { return }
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
        try? write(entries,to:url)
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
    let savedTitle:Title?
    static func identify(_ art:CloudArt,release:CloudRelease) -> Title? {
        guard let media = art.mediaType, ["movie","tv"].contains(media),
              let id = Int(art.mediaID ?? ""), (1...Int(UInt32.max)).contains(id) else { return nil }
        let season = release.part?.last ?? 0
        return Title(id:"\(media):\(id)",name:art.title,kind:media == "tv" ? "series" : "movie",
                     seasons:(1...999).contains(season) ? [season] : [],tmdbID:id)
    }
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
        savedTitle = cached.flatMap { Self.identify($0,release:parsed) }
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

    func matches(_ filter:String) -> Bool {
        displayName.localizedCaseInsensitiveContains(filter) ||
        name.localizedCaseInsensitiveContains(filter) ||
        release.title.localizedCaseInsensitiveContains(filter) ||
        episode?.localizedCaseInsensitiveContains(filter) == true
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
    let files: [CloudFile]
    let sections: [Section]
    let summary: String
    let fileIDs: [ObjectIdentifier]
    let stackSummary: String?
    let sorted: [CloudFile]

    private init(id:String,files:[CloudFile]) {
        self.id = id
        self.files = files
        first = files[0]
        fileIDs = files.map { ObjectIdentifier($0) }
        sections = Self.makeSections(files)
        sorted = sections.flatMap(\.rows)
        summary = Self.makeSummary(files,sections:sections)
        // A provider bundle is one indivisible item, even if it spans seasons.
        if files.count > 1, sections.count > 1,
           sections.allSatisfy({ $0.seasonLabel != nil }) {
            let seasons = "\(sections.count) seasons"
            stackSummary = sections.allSatisfy { $0.episodeCount != nil } ? seasons + " · " + summary : seasons
        } else {
            stackSummary = nil
        }
    }

    fileprivate func keeping(_ include:(CloudFile) -> Bool) -> CloudGroup? {
        let kept = files.filter(include)
        if kept.count == files.count { return self }
        return kept.isEmpty ? nil : CloudGroup(id:id,files:kept)
    }

    var bytes:String { bytesForDisplay(expanded:true) }

    func bytesForDisplay(expanded:Bool) -> String {
        Self.combinedSize(files,expanded:expanded)
    }

    private static func combinedSize(_ files:[CloudFile],expanded:Bool) -> String {
        if files.count == 1 { return files[0].bytes }
        var total: Int64 = 0
        var pending = false
        for file in files {
            if file.sizeFailed { return "Size unavailable" }
            if let size = file.size {
                let (sum,overflow) = total.addingReportingOverflow(size)
                guard size >= 0, !overflow else { return "Size unavailable" }
                total = sum
            } else { pending = true }
        }
        if pending { return expanded ? "Calculating size…" : "Expand for total size" }
        return ByteCountFormatter.string(fromByteCount:total,countStyle:.file)
    }

    struct Section: Identifiable {
        let id:Int
        var rows:[CloudFile]
        var bytes:String { CloudGroup.combinedSize(rows,expanded:true) }
        var seasonLabel:String? {
            guard id != Int.max, rows.allSatisfy({ $0.release.part?.last == id }) else { return nil }
            return "Season \(id)"
        }
        var episodeCount:Int? {
            var episodes = IndexSet()
            for row in rows {
                guard let part = row.release.part, let number = part.number else {
                    return nil
                }
                episodes.insert(integersIn:number...max(number,part.end ?? number))
            }
            return episodes.count
        }
        var countLabel:String {
            guard let count = episodeCount else { return rows.count == 1 ? "1 item" : "\(rows.count) items" }
            return count == 1 ? "1 episode" : "\(count) episodes"
        }
    }
    private static func makeSections(_ files:[CloudFile]) -> [Section] {
        let sorted = files.sorted { a,b in
            let l = a.release.part, r = b.release.part
            let left = (l?.season ?? Int.max,l?.rank ?? 3,l?.number ?? 0,l?.last ?? 0)
            let right = (r?.season ?? Int.max,r?.rank ?? 3,r?.number ?? 0,r?.last ?? 0)
            return left == right ? a.name.localizedStandardCompare(b.name) == .orderedAscending : left < right
        }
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

    private static func makeSummary(_ files:[CloudFile],sections:[Section]) -> String {
        let parts = files.compactMap { $0.release.part }
        if parts.count == files.count && parts.allSatisfy({ $0.number != nil }) {
            let count = sections.reduce(0) { $0 + ($1.episodeCount ?? 0) }
            return count == 1 ? "1 episode" : "\(count) episodes"
        }
        if parts.count == files.count && parts.allSatisfy({ $0.number == nil && $0.season == $0.last && $0.season != Int.max }) {
            let count = Set(parts.map(\.season)).count
            if count == files.count { return "\(count) seasons" }
        }
        return "\(files.count) items"
    }
    static func collect(_ rows:[CloudFile],filter:String = "") -> [CloudGroup] {
        var buckets = [(key:String,files:[CloudFile])]()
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
            if let name = row.series.map(norm), !name.isEmpty {
                let ids = known[name] ?? []
                if let id = row.seriesID ?? (ids.count == 1 ? ids.first : nil) {
                    key = "tv:" + id
                } else {
                    key = "tv-name:" + name + (ids.count > 1 ? ":" + (row.release.years.first ?? row.id) : "")
                }
            }
            if let i = index[key] { buckets[i].files.append(row) }
            else {
                index[key] = buckets.count
                buckets.append((key,[row]))
            }
        }
        let groups = buckets.map { CloudGroup(id:$0.key,files:$0.files) }
        return filter.isEmpty ? groups : groups.filter { $0.matches(filter) }
    }

    func matches(_ filter:String) -> Bool {
        files.contains { $0.matches(filter) }
    }
}

// Keep the original series identities when filtering or deleting. Removing a
// matching title must never cause two different shows to be merged.
struct CloudListing {
    let id = UUID()
    let groups: [CloudGroup]
    let items: [CloudFile]

    init(_ files:[CloudFile] = []) {
        self.init(groups:CloudGroup.collect(files))
    }

    private init(groups:[CloudGroup]) {
        self.groups = groups
        items = groups.flatMap(\.sorted)
    }

    // Filtering reads only immutable names, never the live size/artwork fields.
    func matching(_ term:String) async throws -> CloudListing {
        let matches = try groups.compactMap { group in
            try Task.checkCancellation()
            return group.keeping { $0.matches(term) }
        }
        return CloudListing(groups:matches)
    }

    func removing(_ key:String) async -> CloudListing {
        CloudListing(groups:groups.compactMap { group in group.keeping { $0.key != key } })
    }
}
