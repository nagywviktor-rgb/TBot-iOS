import SwiftUI

struct Release: Identifiable {
    let id: String
    let name: String
    let source: String
    let link: String
    let size: Int64
    var quality: String {
        let s = name.uppercased()
        if s.contains("2160") || s.contains("4K") || s.contains("UHD") { return "4K" }
        if s.contains("1080") { return "1080p" }
        return ""
    }
    init(_ o: Object) {
        id = o.str("id")
        name = o.str("title")
        source = o.str("source")
        link = o.str("magnet_link")
        size = (o["size_bytes"] as? NSNumber)?.int64Value ?? 0
    }
    var summary: String {
        let s = name.uppercased()
        let format = ["BluRay","Blu-Ray","WEB-DL","WEBRip","REMUX","Dolby Vision","HDR10","HEVC"].filter { s.contains($0.uppercased()) }
        var parts = quality.isEmpty ? [] : [quality]
        parts += format
        if size > 0 { parts.append(ByteCountFormatter.string(fromByteCount:size,countStyle:.file)) }
        return parts.joined(separator:" · ")
    }
}

struct Results: View {
    @Environment(Library.self) var library
    let title: Title
    let season: Int
    @State private var searchID = UUID().uuidString
    @State private var releases = [Release]()
    @State private var filter = ""
    @State private var quality = "All"
    @State private var source = "All"
    @State private var status = [String:String]()
    @State private var progress = 0.0
    @State private var running = true
    @State private var selected: Release?
    @State private var error = ""
    @State private var browser = SeedReader()
    private var filtered: [Release] {
        releases.filter { (filter.isEmpty || $0.name.localizedCaseInsensitiveContains(filter) || $0.source.localizedCaseInsensitiveContains(filter)) && (quality == "All" || $0.quality == quality) && (source == "All" || $0.source.contains(source)) }
    }
    var body: some View {
        NavigationStack {
            List {
                Section {
                    Text(title.name).font(.headline)
                    if title.id != "query" { ReleaseBadge(title:title) }
                    if season > 0 { Text("Season \(season)").font(.subheadline).foregroundStyle(.secondary) }
                    Picker("Resolution", selection:$quality) {
                        ForEach(["All","4K","1080p"],id:\.self) { Text($0) }
                    }.pickerStyle(.segmented)
                    if running {
                        ProgressView(value:progress,total:100) { Text("Searching…").font(.caption) }
                    }
                    if !status.isEmpty {
                        DisclosureGroup("Source status") {
                            ForEach(status.keys.sorted(),id:\.self) { key in
                                LabeledContent(key,value:status[key] ?? "").font(.caption)
                            }
                        }
                    }
                    if !error.isEmpty { Text(error).foregroundStyle(.secondary) }
                }
                Section("\(filtered.count) results") {
                    ForEach(filtered) { row in
                        HStack {
                            VStack(alignment:.leading,spacing:5) {
                                Text(row.source).font(.headline)
                                Text(row.summary).foregroundStyle(.secondary).font(.subheadline)
                                Text(row.name).font(.caption).foregroundStyle(.secondary).lineLimit(2)
                            }
                            Spacer()
                            Button("Save") { selected = row }.buttonStyle(.bordered).buttonBorderShape(.capsule)
                        }.padding(.vertical,3)
                        .contextMenu {
                            Button("Save to Cloud",systemImage:"icloud.and.arrow.down") { selected = row }
                            Button("Copy Release Name",systemImage:"doc.on.doc") { UIPasteboard.general.string = row.name }
                            Button("Only \(row.source)",systemImage:"line.3.horizontal.decrease.circle") { source = row.source }
                        }
                    }
                    if !running && filtered.isEmpty {
                        Text("No matching releases. Check the selected sources or try a shorter title.").foregroundStyle(.secondary)
                    }
                }
            }.navigationTitle("Sources").navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement:.cancellationAction) { Close() }
                ToolbarItem(placement:.primaryAction) {
                    Menu {
                        Picker("Source",selection:$source) { ForEach(["All"]+library.selected,id:\.self) { Text($0) } }
                        Button("Search Again",systemImage:"arrow.clockwise") { searchID = UUID().uuidString }.disabled(running)
                    } label: { Image(systemName:"line.3.horizontal.decrease") }
                }
            }
            .searchable(text:$filter,prompt:"Filter releases")
            .sensoryFeedback(.selection,trigger:quality)
            .sensoryFeedback(.selection,trigger:source)
            .sheet(item:$selected) { SaveRelease(release:$0) }
            .task(id:searchID) { await run(searchID) }
            .task { await browser.serve() }
            .onDisappear {
                if running {
                    let id = searchID
                    Task { _ = try? await Engine.call("/api/live-search/cancel",post:["searchId":id]) }
                }
            }
        }.presentationDetents([.fraction(0.70),.large]).presentationDragIndicator(.visible)
    }
    func update(_ id:String) async {
        guard let value = try? await Engine.call("/api/live-search/status",["searchId":id]),id == searchID else { return }
        progress = (value["progress"] as? NSNumber)?.doubleValue ?? 0
        if let src = value["sources"] as? [String:Object] { status = src.mapValues { $0.str("status") == "failed" ? "Failed · check access or sign-in" : $0.str("status") } }
    }
    func run(_ id: String) async {
        running = true
        releases = []
        status = [:]
        error = ""
        progress = 0
        defer { running = false }
        let enabled = library.selected
        guard !enabled.isEmpty else { error = "Enable a source in Settings."; return }
        var term = title.name
        if season > 0 { term += String(format:" S%02d",season) }
        else if !title.series && !title.year.isEmpty { term += " (" + title.year + ")" }
        var params = ["query":term,"searchId":id,"category":"All","sources":enabled.joined(separator:",")]
        if title.id != "query" {
            var pick: Object = ["title":title.name,"mediaType":title.series ? "tv" : "movie","year":title.year]
            if let n = title.tmdbID { pick["id"] = n }
            params["pick"] = pick.json
        }
        var lookup = params
        lookup.merge(["source":enabled.joined(separator:","),"order":"DESC","sortBy":"size_bytes","limit":"1000","enrich":"0","allCached":"1"]) { _,n in n }
        let monitor = Task {
            var ticks = 0
            while !Task.isCancelled {
                do { try await Task.sleep(for:.seconds(1)) } catch { return }
                await update(id)
                ticks += 1
                if ticks % 3 == 0, let data = try? await Engine.call("/api/torrents",lookup),
                   !Task.isCancelled, running, id == searchID {
                    releases = data.rows("items").map(Release.init)
                }
            }
        }
        defer { monitor.cancel() }
        do { try await Engine.call("/api/live-search",params) }
        catch { self.error = error.localizedDescription }
        monitor.cancel()
        guard !Task.isCancelled, id == searchID else { return }
        await update(id)
        do {
            let data = try await Engine.call("/api/torrents",lookup)
            releases = data.rows("items").map(Release.init)
        } catch { self.error = error.localizedDescription }
    }
}

struct SaveRelease: View {
    let release: Release
    @State private var link = ""
    @State private var message = ""
    @State private var busy = false
    @State private var saved = false
    var body: some View {
        NavigationStack {
            List {
                Section(release.source) { Text(release.name) }
                if busy { ProgressView() }
                if !message.isEmpty { Text(message) }
                if !link.isEmpty {
                    if link.lowercased().hasPrefix("magnet:?") && !saved {
                        Section("Save to Cloud") {
                            ForEach(Provider.allCases) { p in
                                Button(p.name,systemImage:"icloud.and.arrow.down") { Task { await save(p) } }.disabled(busy)
                            }
                        }
                    }
                    Button("Copy Link",systemImage:"doc.on.doc") { UIPasteboard.general.string = link; message = "Link copied." }
                    ShareLink(item:link)
                }
            }.navigationTitle("Save").navigationBarTitleDisplayMode(.inline)
            .toolbar { Close() }
            .task {
                busy = true
                defer { busy = false }
                do {
                    var result = release.link
                    if result.isEmpty || result.hasPrefix("/") || result.lowercased().hasPrefix("pending:") {
                        let response = try await Engine.call("/api/torrents/\(release.id)/resolve-magnet",post:[:])
                        result = (response["torrent"] as? Object)?.str("magnet_link") ?? ""
                    }
                    guard !result.isEmpty else { throw Failure("No resolved link was returned.") }
                    link = result
                } catch { message = error.localizedDescription }
            }
        }.presentationDetents([.medium,.large])
        .sensoryFeedback(.success,trigger:saved)
        .sensoryFeedback(.error,trigger:message) { _,text in !text.isEmpty && !saved && text != "Link copied." }
    }
    func save(_ p:Provider) async {
        busy = true
        defer { busy = false }
        do {
            let auth = try await Engine.call(p.base+"auth-status")
            let session = auth.str("session")
            guard !session.isEmpty else { throw Failure("Sign in to Cloud first.") }
            try await Engine.call(p.base+"offline-add",post:["cloudSession":session,"magnet":link,"title":release.name,"operationId":UUID().uuidString])
            saved = true
            message = "Sent to \(p.name)."
        } catch { message = error.localizedDescription }
    }
}
