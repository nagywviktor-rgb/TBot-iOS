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

struct Release: Identifiable {
    let id: String
    let name: String
    let link: String
    let size: Int64

    init(_ o: Object) {
        id = o.str("id")
        name = o.str("title")
        link = o.str("magnet_link")
        size = (o["size_bytes"] as? NSNumber)?.int64Value ?? 0
    }

    var formattedSize: String {
        size > 0 ? ByteCountFormatter.string(fromByteCount:size,countStyle:.file) : "Size unknown"
    }
}

struct ReleaseGroups {
    private(set) var recommended = [Release]()
    private(set) var uncertain = [Release]()

    // Keep the engine's size order within each confidence group.
    init(_ rows:[Object] = [], seasonLimit:Int? = nil) {
        for row in rows {
            let release = Release(row)
            if row["less_certain"] as? Bool == true || Self.conflictingSeason(release.name,limit:seasonLimit) {
                uncertain.append(release)
            } else {
                recommended.append(release)
            }
        }
    }

    private static func conflictingSeason(_ title:String,limit:Int?) -> Bool {
        guard let limit, limit > 0 else { return false }
        for match in title.matches(of:#/(?i)(?:^|[^a-z0-9])s(?:eason[ ._-]*)?([0-9]{1,4})(?=e[0-9]|[^a-z0-9]|$)/#) {
            if let n = Int(match.1), n > limit, !(1900...2099).contains(n) { return true }
        }
        return false
    }
}

struct ReleasePage {
    static let step = 10
    private(set) var limit = step

    mutating func extend() { limit += Self.step }
    mutating func collapse() { limit = Self.step }
}

enum SourceState: String {
    case complete = "Completed", failed = "Failed", partial = "Partial"
    case timedOut = "Timed out", limited = "Rate limited", skipped = "Skipped"
    case stopped = "Stopped", searching = "Searching", queued = "Waiting", retrying = "Retrying"

    init(_ source:Object) {
        let status = source.str("status").lowercased()
        let coverage = source["coverage"] as? Object ?? [:]
        let errors = source.rows("errors").filter { $0["retrying"] as? Bool != true }
        let kind = source.str("lastErrorKind")
        let found = (Int(source.str("found")) ?? 0) > 0
        if coverage["skipped"] as? Bool == true { self = .skipped; return }
        switch status {
        case "waiting","queued","pending": self = .queued
        case "searching","running": self = .searching
        case "retrying": self = .retrying
        case "cancelled","canceled","stopped": self = .stopped
        case "timeout","timed_out","timedout","timed out": self = .timedOut
        case "failed","error": self = source["timedOut"] as? Bool == true ? .timedOut : .failed
        case "skipped": self = .skipped
        case "cooldown","rate_limited": self = .limited
        case "partial","incomplete": self = .partial
        default:
            if source["timedOut"] as? Bool == true || errors.contains(where:{ $0["timedOut"] as? Bool == true }) {
                self = .timedOut
            } else if kind == "rate_limited" {
                self = .limited
            } else if source["partial"] as? Bool == true || coverage["partial"] as? Bool == true {
                self = .partial
            } else if !errors.isEmpty || kind == "failed" {
                self = found ? .partial : .failed
            } else if ["completed","finished","done","success"].contains(status) {
                self = .complete
            } else {
                self = .queued
            }
        }
    }
}
