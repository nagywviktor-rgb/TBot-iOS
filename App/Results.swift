import SwiftUI

private extension SourceState {
    var appearance: (symbol:String, color:Color) {
        switch self {
        case .complete: return ("checkmark.circle.fill",.green)
        case .failed,.timedOut: return ("xmark.circle.fill",.red)
        case .partial,.limited,.skipped: return ("exclamationmark.triangle.fill",.orange)
        case .searching,.retrying: return ("arrow.triangle.2.circlepath",.blue)
        case .queued: return ("clock",.secondary)
        case .stopped: return ("stop.circle",.secondary)
        }
    }
}

private struct ReleaseSection: View {
    let heading: String
    let rows: [Release]
    @Binding var page: ReleasePage
    @Binding var selected: Release?
    @Environment(\.dynamicTypeSize) private var typeSize

    var body: some View {
        Section {
            ForEach(rows.prefix(page.limit)) { row in
                let layout = typeSize.isAccessibilitySize ? AnyLayout(VStackLayout(alignment:.leading)) : AnyLayout(HStackLayout(alignment:.center,spacing:12))
                layout {
                    VStack(alignment:.leading,spacing:6) {
                        Text(verbatim:row.name).fixedSize(horizontal:false,vertical:true)
                        Text(row.formattedSize).monospacedDigit()
                    }
                    .font(.subheadline).foregroundStyle(.primary)
                    .frame(maxWidth:.infinity,alignment:.leading)
                    Button("Save") { selected = row }
                        .buttonStyle(.bordered).buttonBorderShape(.capsule)
                        .fixedSize().accessibilityLabel("Save \(row.name)")
                }
                .padding(.vertical,4)
                .contextMenu {
                    Button("Save to Cloud",systemImage:"icloud.and.arrow.down") { selected = row }
                    Button("Copy Release Name",systemImage:"doc.on.doc") { UIPasteboard.general.string = row.name }
                }
            }
            if rows.count > page.limit || page.limit > ReleasePage.step {
                HStack {
                    if rows.count > page.limit {
                        Button("Show More",systemImage:"chevron.down") { page.extend() }
                    }
                    if page.limit > ReleasePage.step {
                        Spacer()
                        Button("Show Less",systemImage:"chevron.up") { page.collapse() }
                    }
                }.buttonStyle(.borderless).font(.subheadline)
            }
        } header: {
            Text(heading).font(.headline).foregroundStyle(.primary).textCase(nil)
        }
    }
}

struct Results: View {
    @Environment(Library.self) var library
    let title: Title
    @State private var searchID = UUID().uuidString
    @State private var groups = ReleaseGroups()
    @State private var recommendedPage = ReleasePage()
    @State private var uncertainPage = ReleasePage()
    @State private var status = [String:SourceState]()
    @State private var progress = 0.0
    @State private var running = true
    @State private var selected: Release?
    @State private var error = ""
    @State private var browser = SeedReader()

    var body: some View {
        NavigationStack {
            List {
                if running {
                    ProgressView(value:progress,total:100) { Text("Searching…").font(.caption) }
                }
                if !status.isEmpty {
                    DisclosureGroup("Source Status") {
                        ForEach(status.keys.sorted(),id:\.self) { key in
                            if let state = status[key] {
                                LabeledContent(key) {
                                    HStack(spacing:5) {
                                        Image(systemName:state.appearance.symbol)
                                        Text(state.rawValue)
                                    }.foregroundStyle(state.appearance.color)
                                }.font(.subheadline)
                            }
                        }
                    }
                }
                if !error.isEmpty { Text(error).foregroundStyle(.secondary) }
                if !groups.recommended.isEmpty {
                    ReleaseSection(heading:"Recommended",rows:groups.recommended,page:$recommendedPage,selected:$selected)
                }
                if !groups.uncertain.isEmpty {
                    ReleaseSection(heading:"Less Certain",rows:groups.uncertain,page:$uncertainPage,selected:$selected)
                }
                if !running && groups.recommended.isEmpty && groups.uncertain.isEmpty && error.isEmpty {
                    Text("No matching releases. Try a shorter title.").foregroundStyle(.secondary)
                }
            }
            .navigationTitle("Sources").navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement:.cancellationAction) { Close() }
                ToolbarItem(placement:.topBarTrailing) {
                    Button("Search Again") { searchID = UUID().uuidString }
                        .disabled(running)
                }
            }
            .sheet(item:$selected) { SaveRelease(release:$0) }
            .task(id:searchID) { await run(searchID) }
            .task { await browser.serve() }
            .onDisappear {
                if running {
                    let id = searchID
                    Task { _ = try? await Engine.call("/api/live-search/cancel",post:["searchId":id]) }
                }
            }
        }.presentationDetents([.large]).presentationDragIndicator(.visible)
    }
    func update(_ id:String) async {
        guard let value = try? await Engine.call("/api/live-search/status",["searchId":id]),!Task.isCancelled, id == searchID else { return }
        progress = (value["progress"] as? NSNumber)?.doubleValue ?? 0
        if let src = value["sources"] as? [String:Object] { status = src.mapValues { SourceState($0) } }
    }
    func run(_ id: String) async {
        running = true
        groups = ReleaseGroups()
        recommendedPage.collapse()
        uncertainPage.collapse()
        status = [:]
        error = ""
        progress = 0
        defer { running = false }
        let enabled = library.selected
        guard !enabled.isEmpty else { error = "Enable a source in Settings."; return }
        var term = title.name
        if !title.series && !title.year.isEmpty { term += " (" + title.year + ")" }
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
                    groups = ReleaseGroups(data.rows("items"),seasonLimit:title.series ? title.seasons.max() : nil)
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
            groups = ReleaseGroups(data.rows("items"),seasonLimit:title.series ? title.seasons.max() : nil)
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
                Section { Text(release.name).textSelection(.enabled) }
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
