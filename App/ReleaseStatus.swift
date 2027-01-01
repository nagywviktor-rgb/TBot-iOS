import SwiftUI

struct Availability {
    let value: Object
    var status: String { value.str("status") }
    var refreshing: Bool { value["checking"] as? Bool == true || status == "checking" }
    var label: String {
        if status == "digital" || status == "recorded" { return "Released" }
        let yearMonth = [value.str("listedReleaseDate"),value.str("nextReleaseDate")].first { !$0.isEmpty }
        var suffix = ""
        if let raw = yearMonth {
            let pieces = raw.split(separator:"-")
            if pieces.count >= 2, let month = Int(pieces[1]), (1...12).contains(month) {
                let months = Calendar(identifier:.gregorian).shortMonthSymbols
                suffix = " \(months[month - 1]) \(pieces[0])"
            }
        }
        switch status {
        case "listed": return "Listed" + suffix
        case "upcoming": return suffix.isEmpty ? "Upcoming" : "Coming" + suffix
        case "unconfirmed": return "Not confirmed"
        case "checking": return "Checking…"
        case "unavailable": return "Status unavailable"
        default: return "Check incomplete"
        }
    }
    var symbol: String {
        switch status {
        case "digital","recorded": return "checkmark.circle.fill"
        case "listed","upcoming": return "calendar"
        case "checking": return "clock"
        default: return "questionmark.circle"
        }
    }
    var tint: Color {
        switch status {
        case "digital","recorded": return .green
        case "listed","upcoming": return .orange
        default: return .secondary
        }
    }
}

// Coalesce cards that appear together. The engine owns the long-lived evidence cache.
@Observable @MainActor final class ReleaseChecks {
    // Observing the dictionary itself redraws every visible badge on each batch.
    @Observable fileprivate final class Record {
        var availability: Availability?
    }
    @ObservationIgnored private var records = [String:Record]()
    @ObservationIgnored private var checked = [String:Date]()
    @ObservationIgnored private var pending = [String:Object]()
    @ObservationIgnored private var active = Set<String>()
    @ObservationIgnored private var draining = false
    @ObservationIgnored private var forced = Set<String>()
    @ObservationIgnored private var visible = [String:Int]()
    private(set) var version:UInt = 0

    func credentialsChanged() {
        version &+= 1
        pending.removeAll()
        forced.removeAll()
        active.removeAll()
        checked.removeAll()
        records.removeAll()
    }

    func visibility(_ key:String, _ visibleNow:Bool) {
        let count = (visible[key] ?? 0) + (visibleNow ? 1 : -1)
        visible[key] = count > 0 ? count : nil
    }

    private func trim() {
        guard records.count > 320 else { return }
        let eviction = records.keys.filter { visible[$0] == nil && pending[$0] == nil && !active.contains($0) }
        let now = Date()
        func expiry(_ key:String) -> Date {
            let ttl:TimeInterval = records[key]?.availability?.status == "incomplete" ? 45 : 900
            return (checked[key] ?? .distantPast).addingTimeInterval(ttl)
        }
        for key in eviction.sorted(by:{ expiry($0) < expiry($1) }) {
            if records.count <= 256 && expiry(key) > now { break }
            records[key] = nil
            checked[key] = nil
        }
    }

    private func entry(_ key:String) -> Record {
        if let record = records[key] { return record }
        let record = Record()
        records[key] = record
        return record
    }
    func record(_ title:Title) -> Availability {
        entry(title.key).availability ?? Availability(value:["status":title.tmdbID == nil ? "unavailable" : "checking"])
    }
    func watch(_ title:Title,force:Bool = false) async {
        guard let n = title.tmdbID else { return }
        let key = title.key
        let record = entry(key)
        let generation = version
        if force {
            forced.insert(key)
            var value = record.availability?.value ?? [:]
            value["checking"] = true
            record.availability = Availability(value:value)
        }
        for attempt in 0..<24 {
            if Task.isCancelled || version != generation { return }
            if let previous = record.availability, !previous.refreshing, !(force && attempt == 0) {
                let age = Date().timeIntervalSince(checked[key] ?? .distantPast)
                if age < (previous.status == "incomplete" ? 45 : 900) { return }
            }
            if !active.contains(key) || (force && attempt == 0) {
                pending[key] = ["mediaType":title.media,"id":n]
                if !draining {
                    draining = true
                    Task { await drain() }
                }
            }
            do { try await Task.sleep(for:.seconds(attempt < 4 ? 1 : 2)) } catch { return }
        }
        if record.availability?.refreshing == true && version == generation { record.availability = Availability(value:["status":"incomplete"]) }
    }
    private func drain() async {
        defer { draining = false }
        while !pending.isEmpty {
            try? await Task.sleep(for:.milliseconds(130))
            let generation = version
            let keys = Array(pending.keys.prefix(32))
            let refresh = keys.filter { forced.remove($0) != nil }
            let payload = keys.compactMap { pending.removeValue(forKey:$0) }
            active.formUnion(keys)
            let data = try? await Engine.call("/api/release-check/batch",post:["titles":payload,"forceKeys":refresh])
            guard version == generation else { continue }
            let rows = Dictionary((data?.rows("items") ?? []).map { ($0.str("key"),$0) },
                                  uniquingKeysWith:{ first,_ in first })
            for key in keys {
                active.remove(key)
                guard !forced.contains(key) else { continue }
                entry(key).availability = Availability(value:rows[key] ?? ["status":"incomplete"])
                checked[key] = Date()
            }
            trim()
        }
    }
}

struct ReleaseBadge: View {
    @Environment(Library.self) private var library
    let title: Title
    enum Placement { case details, home, search, likes }
    var placement: Placement = .details

    var body: some View {
        let check = library.checks.record(title)
        Group {
            if placement == .details {
                badge(check)
            } else {
                // Keep checks attached to the caption even when the status row is absent.
                VStack(alignment:.leading,spacing:placement == .search ? 4 : 2) {
                    Text(title.caption)
                        .font(placement == .search ? .subheadline : .caption)
                        .foregroundStyle(.secondary)
                    if placement == .likes {
                        badge(check)
                    } else {
                        let style = BrowseReleaseStyle(status:check.status)
                        if style != .hidden {
                            badge(check,warning:style == .warning)
                        }
                    }
                }
            }
        }
        .onAppear { library.checks.visibility(title.key,true) }
        .onDisappear { library.checks.visibility(title.key,false) }
        .onChange(of:title.key) { old,new in
            library.checks.visibility(old,false)
            library.checks.visibility(new,true)
        }
        .task(id:"\(title.key):\(library.checks.version)") { await library.checks.watch(title) }
    }

    private func badge(_ check:Availability,warning:Bool = false) -> some View {
        let label = check.label
        return Group {
            if placement == .likes && (check.status == "digital" || check.status == "recorded") {
                Text(label).font(.caption2).foregroundStyle(.secondary)
            } else {
                HStack(spacing:4) {
                    Image(systemName:check.symbol).foregroundStyle(warning ? Color.orange : check.tint)
                    if warning {
                        Text(label).foregroundStyle(.orange)
                    } else {
                        Text(label)
                    }
                }
                .lineLimit(2).minimumScaleFactor(0.85)
            }
        }
        .accessibilityElement(children:.ignore)
        .font(.caption.weight(.semibold))
        .accessibilityLabel("Release status, \(label)")
    }
}

struct ReleaseInfo: View {
    @Environment(Library.self) private var library
    let title: Title
    @State private var refresh = 0
    var body: some View {
        let record = library.checks.record(title)
        let data = record.value
        NavigationStack {
            List {
                Section {
                    Text(title.name).font(.headline)
                    ReleaseBadge(title:title)
                    if title.tmdbID != nil {
                        Button("Check Again",systemImage:"arrow.clockwise") { refresh += 1 }
                            .disabled(record.refreshing)
                    }
                } footer: {
                    Text(title.tmdbID == nil || record.status == "incomplete"
                         ? "A full release check needs a matched TMDB title, an internet connection and a TMDB read token in Settings."
                         : "Availability varies by country. A listed date alone doesn’t confirm a digital release.")
                }.listRowBackground(SheetSurface.row)
                ForEach(["offers","releases","upcoming"],id:\.self) { key in
                    let rows = data.rows(key)
                    if !rows.isEmpty {
                        Section(key == "offers" ? "Providers" : key.capitalized) {
                            ForEach(rows.indices,id:\.self) { i in
                                let row = rows[i]
                                let providers = row["providers"] as? [String] ?? []
                                VStack(alignment:.leading) {
                                    Text([row.str("country"),row.str("format"),row.str("date")].filter { !$0.isEmpty }.joined(separator:" · "))
                                    if !providers.isEmpty { Text(providers.joined(separator:", ")).font(.caption).foregroundStyle(.secondary) }
                                }
                            }
                        }.listRowBackground(SheetSurface.row)
                    }
                }
            }
            .navigationTitle("Release Status").navigationBarTitleDisplayMode(.inline)
            .toolbar { Close() }
            .task(id:refresh) { if refresh > 0 { await library.checks.watch(title,force:true) } }
        }.presentationDetents([.medium,.large])
    }
}
