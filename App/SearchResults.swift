import Foundation
import CoreFoundation
import Observation

// Browsing only needs a release row for exceptions. Checking is transient
// and should not move the next poster row as each batch finishes.
enum BrowseReleaseStyle {
    case hidden, warning, secondary

    init(status:String) {
        switch status {
        case "digital", "recorded", "checking": self = .hidden
        case "listed", "upcoming", "unconfirmed": self = .warning
        default: self = .secondary
        }
    }
}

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

enum CloudReceipt: Equatable {
    case confirmed, duplicate, pending, unknown, rejected

    private static func flag(_ object:Object,_ key:String) -> Bool? {
        guard let value = object[key] as? NSNumber, CFGetTypeID(value) == CFBooleanGetTypeID() else { return nil }
        return value.boolValue
    }

    init(_ object:Object, session:String, operation:String? = nil) {
        guard !session.isEmpty, object["session"] as? String == session else { self = .unknown; return }
        if let operation {
            guard !operation.isEmpty, object["operationId"] as? String == operation else { self = .unknown; return }
        }
        if Self.flag(object,"pending") == true { self = .pending; return }
        guard ["pending","uncertain"].allSatisfy({ object[$0] == nil || Self.flag(object,$0) == false }),
              let success = Self.flag(object,"success") else { self = .unknown; return }
        guard success else { self = .rejected; return }
        let duplicate = Self.flag(object,"duplicate")
        guard object["duplicate"] == nil || duplicate != nil else { self = .unknown; return }
        self = duplicate == true ? .duplicate : .confirmed
    }
}

enum TitleFilter: String, CaseIterable {
    case all = "All", movies = "Movies", shows = "TV Shows"

    func accepts(series:Bool) -> Bool {
        self == .all || (self == .shows) == series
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

struct Release: Identifiable, Equatable {
    let id: String
    let name: String
    let link: String
    let sources: Set<String>
    let size: Int64
    let uncertainty: String

    init(_ o: Object) {
        switch o.str("uncertainty_reason") {
        case "season_outside_known_range": uncertainty = "Season exceeds the current series listing."
        case "alternate_title": uncertainty = "Possible alternate title."
        case "shortened_title": uncertainty = "Only the shortened title matches."
        default: uncertainty = ""
        }
        id = o.str("id")
        name = o.str("title")
        link = o.str("magnet_link")
        sources = Set(o.str("source").split(separator:",").map { $0.trimmingCharacters(in:.whitespacesAndNewlines) })
        size = (o["size_bytes"] as? NSNumber)?.int64Value ?? 0
    }

    var readyLink: String? {
        guard !link.isEmpty, !link.hasPrefix("/"), !link.lowercased().hasPrefix("pending:") else { return nil }
        return link
    }

    var formattedSize: String {
        size > 0 ? ByteCountFormatter.string(fromByteCount:size,countStyle:.file) : "Size unknown"
    }

    var inlineSize: String {
        formattedSize.replacingOccurrences(of:" ",with:"\u{00a0}")
    }

    var wrappingName: String { name.wrappingFilename }
}

extension String {
    // Break at punctuation only for display. Share, search and save the original string.
    var wrappingFilename: String {
        var text = ""
        for character in self {
            text.append(character)
            if character == "." || character == "_" || character == "-" { text.append("\u{200b}") }
        }
        return text
    }
}

// A disclosure inserts a sibling. The title cell never changes height as the
// link progresses through preparation, verification and save controls.
enum ReleaseListItem: Identifiable {
    case title(Release)
    case actions(String)

    var id: String {
        switch self {
        case .title(let row): return row.id
        case .actions(let id): return "actions:" + id
        }
    }

    static func items(_ rows:ArraySlice<Release>, expanded:String?) -> [Self] {
        var items = rows.map(Self.title)
        if let expanded, let index = items.firstIndex(where:{ $0.id == expanded }) {
            items.insert(.actions(expanded),at:index + 1)
        }
        return items
    }
}

// Owned by the results sheet, independent of row reuse. A fresh identity
// also distinguishes a quick close/reopen of the same pending link.
@MainActor @Observable final class ReleaseActions {
    private(set) var id = UUID()
    func retryPreparation() {
        guard link.isEmpty, !message.isEmpty, destination == nil else { return }
        message = ""
        needsMiniLogin = false
        needsFreshResults = false
        id = UUID()
    }
    var isMiniLink: Bool { release.link.lowercased().hasPrefix("pending:mini4k:") }
    private(set) var needsMiniLogin = false
    private(set) var needsFreshResults = false
    func preparationFailed(_ reason:String, status:Int?) {
        needsMiniLogin = status == 401 && isMiniLink
        needsFreshResults = status == 404
        message = reason
    }
    let release: Release
    var link: String
    var message = ""
    private(set) var destination: Provider?
    private(set) var saved = false
    private(set) var duplicate = false
    var saving: Bool { destination != nil && !saved }
    var isMagnet: Bool { link.lowercased().hasPrefix("magnet:?") }
    @ObservationIgnored var operations = [String:String]()

    init(_ release:Release) {
        self.release = release
        link = release.readyLink ?? ""
    }

    func beginSave(_ provider:Provider) -> Bool {
        guard isMagnet, destination == nil else { return false }
        message = ""
        destination = provider
        return true
    }

    func confirm(duplicate:Bool) {
        self.duplicate = duplicate
        saved = true
    }

    func fail(_ reason:String) {
        destination = nil
        message = reason
    }
}

enum ReleaseBucket:String, CaseIterable { case recommended, uncertain }

struct ReleaseGroups: Equatable {
    private(set) var recommended = [Release]()
    private(set) var uncertain = [Release]()

    private(set) var version = ""
    private(set) var query = [String:String]()
    private(set) var next = [ReleaseBucket:String]()
    private(set) var totals = [ReleaseBucket:Int]()
    // Rows carried through a retry are provisional until the matching new page arrives.
    private var carried = Set<String>()
    private(set) var limited = false
    var total:Int {
        max(recommended.count,totals[.recommended] ?? 0) + max(uncertain.count,totals[.uncertain] ?? 0)
    }

    var ids: Set<String> { Set(recommended.map(\.id) + uncertain.map(\.id)) }

    // Keep the engine's size order within each confidence group.
    init(_ rows:[Object] = []) {
        for row in rows {
            let release = Release(row)
            if row["less_certain"] as? Bool == true {
                uncertain.append(release)
            } else {
                recommended.append(release)
            }
        }
    }

    init(window:Object, query:[String:String]) {
        self.init()
        self.query = query
        version = window.str("version")
        limited = window["scanLimited"] as? Bool == true
        for bucket in ReleaseBucket.allCases { append(window,to:bucket) }
    }

    mutating func append(_ window:Object,to bucket:ReleaseBucket) {
        guard window.str("version") == version, let page = window[bucket.rawValue] as? Object else { return }
        let cursor = page.str("next")
        next[bucket] = cursor.isEmpty ? nil : cursor
        totals[bucket] = Int(page.str("total"))
        let incoming = page.rows("items").map(Release.init).filter { !$0.id.isEmpty }
        let merging = !carried.isEmpty
        if merging {
            let incomingIDs = Set(incoming.map(\.id))
            let links = Set(incoming.map(\.link).filter { !$0.isEmpty })
            let old = carried
            func superseded(_ row:Release) -> Bool {
                old.contains(row.id) && (incomingIDs.contains(row.id) || links.contains(row.link))
            }
            recommended.removeAll(where:superseded)
            uncertain.removeAll(where:superseded)
            carried.formIntersection(ids)
        }
        var seen = ids
        let fresh = incoming.filter { seen.insert($0.id).inserted }
        switch bucket {
        case .recommended:
            recommended += fresh
            if merging { recommended.sort { $0.size > $1.size } }
        case .uncertain:
            uncertain += fresh
            if merging { uncertain.sort { $0.size > $1.size } }
        }
    }

    mutating func invalidateWindow() {
        version = ""
        carried.removeAll()
        next.removeAll()
        totals.removeAll()
        query.removeAll()
        limited = false
    }

    mutating func removeSources(_ sources:Set<String>, includingMerged:Bool = false) {
        func obsolete(_ row:Release) -> Bool {
            !row.sources.isEmpty && (includingMerged ? !row.sources.isDisjoint(with:sources) : row.sources.isSubset(of:sources))
        }
        recommended.removeAll(where:obsolete)
        uncertain.removeAll(where:obsolete)
        if !carried.isEmpty { carried.formIntersection(ids) }
    }

    mutating func includePrevious(_ previous:ReleaseGroups) {
        var ids = self.ids
        var links = Set(recommended.lazy.map(\.link).filter { !$0.isEmpty })
        links.formUnion(uncertain.lazy.map(\.link).filter { !$0.isEmpty })
        func missing(_ row:Release) -> Bool {
            guard !ids.contains(row.id), row.link.isEmpty || !links.contains(row.link) else { return false }
            ids.insert(row.id)
            links.insert(row.link)
            return true
        }
        let added = previous.recommended.filter(missing)
        let tentative = previous.uncertain.filter(missing)
        carried.formUnion(added.map(\.id))
        carried.formUnion(tentative.map(\.id))
        recommended += added
        uncertain += tentative
        recommended.sort { $0.size > $1.size }
        uncertain.sort { $0.size > $1.size }
    }


}

struct ReleasePage {
    static let step = 10
    private(set) var limit = step

    mutating func extend() { limit += Self.step }
    mutating func collapse() { limit = Self.step }
}

enum SourceState: String {
    case complete = "Completed", empty = "No results", failed = "Failed"
    case timedOut = "Timed out", limited = "Rate limited", skipped = "Skipped"
    case stopped = "Stopped", searching = "Searching", queued = "Waiting", retrying = "Retrying"

    init(_ source:Object) {
        let status = source.str("status").lowercased()
        let coverage = source["coverage"] as? Object ?? [:]
        let errors = source.rows("errors").filter { $0["retrying"] as? Bool != true }
        let kind = source.str("lastErrorKind")
        if coverage["skipped"] as? Bool == true { self = .skipped; return }
        switch status {
        case "waiting","queued","pending": self = .queued
        case "searching","running": self = .searching
        case "retrying": self = .retrying
        case "cancelled","canceled","stopped": self = .stopped
        case "timeout","timed_out","timedout","timed out": self = .timedOut
        case "skipped": self = .skipped
        case "cooldown","rate_limited": self = .limited
        default:
            // A provider's listing limit is informational. A failed page or title
            // query still matters even when another query returned usable rows.
            let reason = coverage.str("reason")
            let capped = reason.range(of: #"^(Torrentela|BT4G) shows up to [0-9]+ results per search, (most-seeded|biggest) first\.$"#,
                                      options:.regularExpression) != nil
            let incomplete = ["partial","incomplete"].contains(status)
                || source["partial"] as? Bool == true || coverage["partial"] as? Bool == true
            let failedPages = !coverage.rows("failedPages").isEmpty
                || (Int(coverage.str("pagesFailed")) ?? 0) > 0 || (Int(coverage.str("failedRequests")) ?? 0) > 0
                || (Int(coverage.str("pagesRequested")) ?? 0) > (Int(coverage.str("pagesFetched")) ?? Int.max)
            if source["timedOut"] as? Bool == true || errors.contains(where:{ $0["timedOut"] as? Bool == true }) {
                self = .timedOut
            } else if kind == "rate_limited" {
                self = .limited
            } else if kind == "not_configured" {
                self = .skipped
            } else if ["failed","error"].contains(status) || !errors.isEmpty || kind == "failed"
                        || (kind != "retryable" && !source.str("error").isEmpty)
                        || failedPages || (incomplete && !capped) {
                self = .failed
            } else if capped || ["completed","finished","done","success"].contains(status) {
                self = source.str("found") == "0" ? .empty : .complete
            } else {
                self = .queued
            }
        }
    }
}

struct SourceReport: Equatable {
    let state: SourceState
    let detail: String
    let finished: Bool
    let storageFailure: Bool
    let retryAfter: Date?
    var checked: Bool { finished && (state == .complete || state == .empty) }

    init(_ source:Object) {
        let coverage = source["coverage"] as? Object ?? [:]
        let terminal = source.rows("errors").last { $0["retrying"] as? Bool != true }
        let error = source.str("lastErrorKind") == "retryable" ? "" : source.str("error")
        let message = [terminal?.str("message") ?? "",error,source.str("skippedReason"),
                       coverage.str("reason"),coverage.rows("failedPages").first?.str("message") ?? ""]
            .joined(separator:" ").lowercased()
        let initial = SourceState(source)
        storageFailure = source.str("lastErrorKind") == "local_storage" || (Int(source.str("storageFailed")) ?? 0) > 0
        let until = source.str("cooldownUntil")
        let parsed = (try? Date(until, strategy:.iso8601)) ?? (try? Date(until, strategy:.iso8601.time(includingFractionalSeconds:true)))
        retryAfter = parsed.flatMap { $0 > Date() ? $0 : nil }
        // One task can report an error while another is still checking this source.
        let active = (source["activeTasks"] as? NSNumber)?.intValue ?? 0
        finished = active == 0 && ![.queued,.searching,.retrying].contains(initial)
        guard storageFailure || [.failed,.skipped,.limited,.timedOut].contains(initial) else {
            state = initial
            detail = ""
            return
        }
        // Use fixed descriptions only. A provider response may contain account data or URLs.
        let found = (Int(source.str("found")) ?? 0) > 0
        var result = initial
        let reason:String
        if storageFailure {
            let count = Int(source.str("storageFailed")) ?? 0
            reason = count == 1 ? "One result couldn’t be stored. Check free space and retry."
                : "Some results couldn’t be stored. Check free space and retry."
            result = .failed
        } else if initial == .limited || message.contains("429") || message.contains("rate limit") {
            reason = "Too many requests. Try again later."
            result = .limited
        } else if message.contains("neither its api nor its website answered in time") {
            reason = "BitSearch’s API and website both timed out. Try again later."
            result = .timedOut
        } else if message.contains("bitsearch unavailable") {
            reason = "BitSearch’s API and website are unavailable. Try again later."
        } else if initial == .timedOut || ["timeout","timed out","deadline exceeded","etimedout"].contains(where:{ message.contains($0) }) {
            reason = "The source didn’t respond in time."
            result = .timedOut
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
            if let fetched = Int(coverage.str("pagesFetched")),
               let requested = Int(coverage.str("pagesRequested")), fetched > 0, fetched < requested {
                reason = "Loaded \(fetched) of \(requested) pages. The server couldn’t return the rest."
            } else if found {
                reason = "Some results loaded, but the server couldn’t return the rest."
            } else {
                reason = "The source server is temporarily unavailable."
            }
        } else if ["network","connection","dns","offline","proxy","could not connect","unreachable","could not be reached","site address"].contains(where:{ message.contains($0) }) {
            reason = "Couldn’t connect to the source."
        } else if ["401","login","sign in","sign-in","authentication","unauthorized"].contains(where:{ message.contains($0) }) {
            reason = message.contains("mini4k") ? "Sign in to Mini4K below." : "Check this account in Settings."
        } else if ["layout","invalid bitsearch api","invalid response","non-json","non-html","unrecognized"].contains(where:{ message.contains($0) }) {
            reason = "The response format wasn’t recognized."
        } else if message.contains("did not return a page") {
            reason = "The source page didn’t load."
        } else if initial == .skipped {
            reason = source.str("lastErrorKind") == "no_keyword" ? "No suitable search term." : "This search didn’t run."
        } else if message.contains("request limit reached") {
            reason = "The search reached its request limit before all pages loaded."
        } else if message.contains("some release details") {
            reason = "Some release details couldn’t be loaded."
        } else if message.contains("malformed") || message.contains("unrecognized release") {
            reason = "Some releases couldn’t be read."
        } else if message.contains("search page unavailable") || !coverage.rows("failedPages").isEmpty {
            reason = "Some pages couldn’t be searched."
        } else if found {
            reason = "The search failed before it finished. Results already loaded were kept."
        } else {
            reason = "The request failed. Try Search Again."
        }
        state = result
        if let retryAfter, !storageFailure {
            detail = reason + " Retry after " + retryAfter.formatted(date:.abbreviated,time:.shortened) + "."
        } else {
            detail = reason
        }
    }
}

struct SourceKey: Hashable {
    let title: String
    let sources: [String]

    let privateVersion:UInt
    let seasonCount:Int?
    init(id:String, name:String, sources:[String], privateVersion:UInt = 0, seasonCount:Int? = nil) {
        self.seasonCount = seasonCount
        self.privateVersion = sources.contains("AList") ? privateVersion : 0
        title = id == "query" ? "query:" + name.trimmingCharacters(in:.whitespacesAndNewlines).lowercased() : id
        self.sources = sources.sorted()
    }
}

// Receipts belong to a provider session and a stable release, independently
// of the current filter, source retry or page window. No links go to disk.
struct CloudReceipts {
    private struct Entry {
        let title: String
        let id: String
        let isPrivate: Bool
    }
    private struct Account {
        let session: String
        var entries: [Entry] = []
    }
    private var accounts = [Provider:Account]()

    mutating func activate(_ provider:Provider, session:String) {
        if session.isEmpty { accounts[provider] = nil }
        else if accounts[provider]?.session != session { accounts[provider] = Account(session:session) }
    }

    func session(for provider:Provider) -> String? { accounts[provider]?.session }

    mutating func record(_ release:Release, for key:SourceKey, provider:Provider, session:String) {
        guard !release.id.isEmpty, !session.isEmpty else { return }
        // A save completed after sign-out must never reactivate its old session.
        guard var account = accounts[provider], account.session == session else { return }
        account.entries.removeAll { $0.title == key.title && $0.id == release.id }
        account.entries.append(Entry(title:key.title,id:release.id,isPrivate:release.sources.contains("AList")))
        if account.entries.count > 1_024 { account.entries.removeFirst() }
        accounts[provider] = account
    }

    func destinations(for key:SourceKey) -> [String:[Provider]] {
        var result = [String:[Provider]]()
        for provider in Provider.allCases {
            guard let account = accounts[provider] else { continue }
            for entry in account.entries where entry.title == key.title {
                result[entry.id,default:[]].append(provider)
            }
        }
        return result
    }

    func ids(for key:SourceKey) -> Set<String> { Set(destinations(for:key).keys) }

    mutating func invalidatePrivateResults() {
        for provider in Provider.allCases {
            accounts[provider]?.entries.removeAll { $0.isPrivate }
        }
    }
}

// A source button and its explanation have distinct, stable List identities.
struct SourceStatusRow: Hashable {
    let source: String
    let isDetail: Bool
}

struct SourceSnapshot {
    var groups = ReleaseGroups()
    var updated = Date()
    var status = [String:SourceReport]()
    var searchIDs = [String:String]()
    var cachedRowCount:Int { groups.recommended.count + groups.uncertain.count }
    func isFresh(at date:Date) -> Bool {
        let age = date.timeIntervalSince(updated)
        let transient = !error.isEmpty || status.values.contains { !$0.checked }
        return age >= 0 && age < (transient ? 300 : 86_400)
    }
    var isEmpty:Bool { groups.recommended.isEmpty && groups.uncertain.isEmpty }
    var emptySources:Set<String> {
        Set(status.compactMap { source, report in report.finished && report.state == .empty ? source : nil })
    }

    mutating func refresh() {
        // Keep the last good results and their visible depth until a replacement arrives.
        status.removeAll()
        expanded = false
        error = ""
    }

    var hasResponse:Bool { status.values.contains { $0.state == .complete || $0.state == .empty } }

    func statusRows(for sources:[String], expandedSources:Set<String>) -> [SourceStatusRow] {
        guard expanded else { return [] }
        var rows = [SourceStatusRow]()
        for source in sources {
            rows.append(SourceStatusRow(source:source,isDetail:false))
            if expandedSources.contains(source) {
                rows.append(SourceStatusRow(source:source,isDetail:true))
            }
        }
        return rows
    }

    func finishedSources(in sources:[String]) -> Set<String> {
        Set(sources.filter { status[$0]?.finished == true })
    }

    func checkedCount(in sources:[String]) -> Int {
        sources.filter { status[$0]?.checked == true }.count
    }

    func canShowCompletion(for sources:[String]) -> Bool {
        error.isEmpty && !sources.isEmpty && finishedSources(in:sources).count == sources.count
    }

    mutating func removePrivateResults() {
        groups.removeSources(["AList"],includingMerged:true)
        groups.invalidateWindow()
        searchIDs["AList"] = nil
        status["AList"] = nil
        error = ""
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
