import Foundation

enum SourceNavigation {
    static func allows(_ url: URL, host: String, mainFrame: Bool) -> Bool {
        // Turnstile may create inline frames. Never allow them as top-level destinations.
        if !mainFrame && ["about:blank", "about:srcdoc"].contains(url.absoluteString) { return true }
        guard url.scheme == "https", url.user == nil, url.password == nil else { return false }
        return !mainFrame || (url.host == host && (url.port ?? 443) == 443)
    }
}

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

enum TitleSearchPhase: Equatable {
    case home, blank, loading, results

    init(active:Bool, term:String, displayedTerm:String) {
        if term.isEmpty {
            self = active ? .blank : .home
        } else {
            self = term == displayedTerm ? .results : .loading
        }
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

    var inlineSize: String {
        formattedSize.replacingOccurrences(of:" ",with:"\u{00a0}")
    }

    // Allow long release names to wrap at punctuation without changing the copied or saved name.
    var wrappingName: String {
        var text = ""
        for character in name {
            text.append(character)
            if character == "." || character == "_" || character == "-" { text.append("\u{200b}") }
        }
        return text
    }
}

struct ReleaseGroups {
    private(set) var recommended = [Release]()
    private(set) var uncertain = [Release]()

    var ids: Set<String> { Set(recommended.map(\.id) + uncertain.map(\.id)) }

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

    mutating func includePrevious(_ previous:ReleaseGroups) {
        var ids = Set((recommended + uncertain).map(\.id))
        var links = Set((recommended + uncertain).map(\.link).filter { !$0.isEmpty })
        func missing(_ row:Release) -> Bool {
            guard !ids.contains(row.id), row.link.isEmpty || !links.contains(row.link) else { return false }
            ids.insert(row.id)
            links.insert(row.link)
            return true
        }
        recommended += previous.recommended.filter(missing)
        uncertain += previous.uncertain.filter(missing)
        recommended.sort { $0.size > $1.size }
        uncertain.sort { $0.size > $1.size }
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
    case complete = "Completed", empty = "No results", failed = "Failed", partial = "Partial"
    case timedOut = "Timed out", limited = "Rate limited", skipped = "Skipped"
    case stopped = "Stopped", searching = "Searching", queued = "Waiting", retrying = "Retrying"

    init(_ source:Object) {
        let status = source.str("status").lowercased()
        let coverage = source["coverage"] as? Object ?? [:]
        let errors = source.rows("errors").filter { $0["retrying"] as? Bool != true }
        let kind = source.str("lastErrorKind")
        let found = (Int(source.str("found")) ?? 0) > 0
        if coverage["skipped"] as? Bool == true { self = .skipped; return }
        if status == "failed" || status == "error" {
            if found { self = .partial; return }
            if kind == "rate_limited" { self = .limited; return }
            if kind == "not_configured" { self = .skipped; return }
        }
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
                self = source.str("found") == "0" ? .empty : .complete
            } else {
                self = .queued
            }
        }
    }
}

struct SourceReport {
    let state: SourceState
    let detail: String
    let finished: Bool
    var checked: Bool { finished && (state == .complete || state == .empty) }

    init(_ source:Object) {
        let coverage = source["coverage"] as? Object ?? [:]
        let terminal = source.rows("errors").last { $0["retrying"] as? Bool != true }
        let message = [terminal?.str("message") ?? "",source.str("error"),source.str("skippedReason"),
                       coverage.str("reason"),coverage.rows("failedPages").first?.str("message") ?? ""]
            .joined(separator:" ").lowercased()
        let initial = SourceState(source)
        // One task can report an error while another is still checking this source.
        let active = (source["activeTasks"] as? NSNumber)?.intValue ?? 0
        finished = active == 0 && ![.queued,.searching,.retrying].contains(initial)
        guard [.failed,.skipped,.partial,.limited,.timedOut].contains(initial) else {
            state = initial
            detail = ""
            return
        }
        // Use fixed descriptions only. A provider response may contain account data or URLs.
        let found = (Int(source.str("found")) ?? 0) > 0
        var result = found ? SourceState.partial : initial
        let reason:String
        if initial == .limited || message.contains("429") || message.contains("rate limit") {
            reason = "Too many requests. Try again later."
            if !found { result = .limited }
        } else if message.contains("neither its api nor its website answered in time") {
            reason = "BitSearch’s API and website both timed out. Try again later."
            if !found { result = .timedOut }
        } else if message.contains("bitsearch unavailable") {
            reason = "BitSearch’s API and website are unavailable. Try again later."
        } else if initial == .timedOut || ["timeout","timed out","deadline exceeded","etimedout"].contains(where:{ message.contains($0) }) {
            reason = "The source didn’t respond in time."
            if !found { result = .timedOut }
        } else if message.contains("invalid alist address") {
            reason = "Enter the AList server address starting with https:// or http://."
        } else if message.contains("alist search index") {
            reason = "Search isn’t enabled or indexed on this AList server."
        } else if message.contains("alist search failed (code 403)") {
            reason = "This AList account doesn’t have search access."
        } else if message.contains("enotfound") || message.contains("getaddrinfo") {
            reason = "The server name couldn’t be resolved. Check DNS or VPN settings."
        } else if message.contains("econnrefused") {
            reason = "The server refused the connection. Check the address and port."
        } else if message.contains("socket hang up") || message.contains("econnreset") {
            reason = "The connection closed before the response arrived."
        } else if message.contains("tls connection failed") || message.contains("secure connection failed") {
            reason = "HTTPS failed. Check whether the port supports HTTPS and has a trusted certificate."
        } else if message.contains("alist authentication failed") && message.contains("direct route") {
            reason = "Couldn’t connect to AList. Check the server address, port and protocol."
        } else if message.contains("not configured") || source.str("lastErrorKind") == "not_configured" {
            reason = "Set up this source in Settings."
        } else if ["challenge","verification","cloudflare","anti-bot","waf block"].contains(where:{ message.contains($0) }) {
            reason = "The site requires verification. Open the website, then retry."
        } else if message.contains("403") {
            reason = "The server refused access (HTTP 403)."
        } else if message.contains("http 5") || message.contains("status code 5") {
            reason = "The source server is temporarily unavailable."
        } else if ["network","connection","dns","offline","proxy","could not connect","unreachable","could not be reached","site address"].contains(where:{ message.contains($0) }) {
            reason = "Couldn’t connect to the source."
        } else if ["401","login","sign in","authentication","unauthorized"].contains(where:{ message.contains($0) }) {
            reason = message.contains("mini4k") ? "Sign in to Mini4K below." : "Check this account in Settings."
        } else if ["layout","invalid bitsearch api","invalid response","non-json","non-html","unrecognized"].contains(where:{ message.contains($0) }) {
            reason = "The response format wasn’t recognized."
        } else if message.contains("did not return a page") {
            reason = "The source page didn’t load."
        } else if initial == .skipped {
            reason = source.str("lastErrorKind") == "no_keyword" ? "No suitable search term." : "This search didn’t run."
        } else if initial == .partial {
            reason = "Some pages couldn’t be searched."
        } else {
            reason = "The request failed. Try Search Again."
        }
        state = result
        detail = reason
    }
}

struct SourceKey: Hashable {
    let title: String
    let sources: [String]

    init(id:String, name:String, sources:[String]) {
        title = id == "query" ? "query:" + name.trimmingCharacters(in:.whitespacesAndNewlines).lowercased() : id
        self.sources = sources.sorted()
    }
}

struct SourceSnapshot {
    var groups = ReleaseGroups()
    var savedIDs = Set<String>()
    var status = [String:SourceReport]()
    var isEmpty:Bool { groups.recommended.isEmpty && groups.uncertain.isEmpty }
    var hasResponse:Bool { status.values.contains { $0.state == .complete || $0.state == .empty } }

    func finishedSources(in sources:[String]) -> Set<String> {
        Set(sources.filter { status[$0]?.finished == true })
    }

    func checkedCount(in sources:[String]) -> Int {
        sources.filter { status[$0]?.checked == true }.count
    }

    func canShowCompletion(for sources:[String]) -> Bool {
        error.isEmpty && !sources.isEmpty && finishedSources(in:sources).count == sources.count
    }

    mutating func updateReports(_ incoming:[String:Object],retry:String?) {
        if let retry {
            if let report = incoming[retry] { status[retry] = SourceReport(report) }
        } else {
            status = incoming.mapValues { SourceReport($0) }
        }
    }
    var recommendedPage = ReleasePage()
    var uncertainPage = ReleasePage()
    var expanded = false
    var error = ""
}
