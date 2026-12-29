import SwiftUI

struct Availability {
    let value: Object
    var status: String { value.str("status") }
    var refreshing: Bool { value["checking"] as? Bool == true || status == "checking" }
    var label: String {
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
        case "digital","recorded": return "Released"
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
    private var records = [String:Availability]()
    @ObservationIgnored private var checked = [String:Date]()
    @ObservationIgnored private var pending = [String:Object]()
    @ObservationIgnored private var active = Set<String>()
    @ObservationIgnored private var draining = false

    func record(_ title:Title) -> Availability {
        records[title.key] ?? Availability(value:["status":title.tmdbID == nil ? "unavailable" : "checking"])
    }
    func watch(_ title:Title,force:Bool = false) async {
        guard let n = title.tmdbID else { return }
        let key = title.key
        for attempt in 0..<24 {
            if Task.isCancelled { return }
            if let previous = records[key], !previous.refreshing, !(force && attempt == 0) {
                let age = Date().timeIntervalSince(checked[key] ?? .distantPast)
                if age < (previous.status == "incomplete" ? 45 : 900) { return }
            }
            if !active.contains(key) {
                pending[key] = ["mediaType":title.media,"id":n]
                if !draining {
                    draining = true
                    Task { await drain() }
                }
            }
            do { try await Task.sleep(for:.seconds(attempt < 4 ? 1 : 2)) } catch { return }
        }
        if records[key]?.status == "checking" { records[key] = Availability(value:["status":"incomplete"]) }
    }
    private func drain() async {
        defer { draining = false }
        while !pending.isEmpty {
            try? await Task.sleep(for:.milliseconds(130))
            let keys = Array(pending.keys.prefix(32))
            let payload = keys.compactMap { pending.removeValue(forKey:$0) }
            active.formUnion(keys)
            let data = try? await Engine.call("/api/release-check/batch",post:["titles":payload])
            let rows = data?.rows("items") ?? []
            for key in keys {
                let row = rows.first { $0.str("key") == key }
                records[key] = Availability(value:row ?? ["status":"incomplete"])
                checked[key] = Date()
                active.remove(key)
            }
        }
    }
}

struct ReleaseBadge: View {
    @Environment(Library.self) private var library
    let title: Title
    var body: some View {
        let check = library.checks.record(title)
        HStack(spacing:4) {
            Image(systemName:check.symbol).foregroundStyle(check.tint)
            Text(check.label).lineLimit(2).minimumScaleFactor(0.85)
        }
        .accessibilityElement(children:.ignore)
        .font(.caption.weight(.semibold))
        .accessibilityLabel("Release status, \(check.label)")
        .task(id:title.key) { await library.checks.watch(title) }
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
