import SwiftUI

private extension SourceState {
    var appearance: (symbol:String, color:Color) {
        switch self {
        case .empty: return ("minus.circle",.secondary)
        case .complete: return ("checkmark.circle.fill",.green)
        case .failed,.timedOut: return ("xmark.circle.fill",.red)
        case .partial,.limited: return ("exclamationmark.triangle.fill",.orange)
        case .skipped: return ("forward.end",.secondary)
        case .searching,.retrying: return ("arrow.triangle.2.circlepath",.blue)
        case .queued: return ("clock",.secondary)
        case .stopped: return ("stop.circle",.secondary)
        }
    }
}

private struct SourceProgressRow: View {
    let sources: [String]
    let snapshot: SourceSnapshot
    let complete: Bool
    private var finished: Set<String> { snapshot.finishedSources(in:sources) }
    private var checked: Int { snapshot.checkedCount(in:sources) }
    private var success: Bool { checked == sources.count }
    private var summary: String {
        if success { return "Search complete" }
        return sources.count == 1 ? "Check incomplete" : "\(checked) of \(sources.count) sources checked"
    }
    private var tint: Color {
        success ? .green : (sources.contains { snapshot.status[$0]?.state == .failed || snapshot.status[$0]?.state == .timedOut } ? .red : .orange)
    }
    private func segment(_ source:String) -> Color {
        guard let report = snapshot.status[source] else { return .clear }
        if !report.finished { return report.state == .queued ? .clear : .blue }
        if report.checked { return .green }
        return report.state.appearance.color
    }
    @Environment(\.accessibilityReduceMotion) private var reduceMotion
    @Environment(\.dynamicTypeSize) private var typeSize

    var body: some View {
        let layout = typeSize.isAccessibilitySize
            ? AnyLayout(VStackLayout(alignment:.leading,spacing:6))
            : AnyLayout(HStackLayout(spacing:8))
        VStack(alignment:.leading,spacing:12) {
            layout {
                ZStack(alignment:.leading) {
                    Text("Searching…").font(.title3.bold())
                        .opacity(complete ? 0 : 1)
                    Label(summary,systemImage:success ? "checkmark.circle.fill" : "exclamationmark.triangle.fill")
                        .font(.subheadline.weight(.semibold))
                        .foregroundStyle(tint)
                        .padding(.horizontal,11).padding(.vertical,7)
                        .background(tint.opacity(0.13),in:Capsule())
                        .scaleEffect(complete || reduceMotion ? 1 : 0.88,anchor:.leading)
                        .opacity(complete ? 1 : 0)
                }
                .frame(maxWidth:.infinity,alignment:.leading)
                if !complete || success {
                    HStack(alignment:.firstTextBaseline,spacing:4) {
                        Text("\(finished.count)").font(.title2.bold())
                            .foregroundStyle(complete ? Color.green : .blue)
                            .contentTransition(.numericText())
                        Text("/ \(sources.count)").font(.headline)
                            .foregroundStyle(complete ? Color.green : .secondary)
                    }.monospacedDigit().fixedSize()
                }
            }
            HStack(spacing:4) {
                ForEach(sources,id:\.self) { source in
                    let filled = finished.contains(source)
                    Capsule().fill(Color(uiColor:.tertiarySystemFill))
                        .overlay {
                            Capsule().fill(segment(source).gradient)
                                .scaleEffect(x:filled ? 1 : 0.32,y:1,anchor:.leading)
                                .animation(reduceMotion ? nil : Motion.disclosure,value:filled)
                        }
                }
            }
            .frame(height:10)
            .overlay {
                if !reduceMotion && finished.count < sources.count {
                    SourceSweep()
                        .mask {
                            HStack(spacing:4) {
                                ForEach(sources,id:\.self) { source in
                                    Capsule().opacity(finished.contains(source) ? 0 : 1)
                                }
                            }
                        }
                }
            }
        }
        .animation(reduceMotion ? nil : Motion.success.delay(complete ? 0.25 : 0),value:complete)
        .animation(reduceMotion ? nil : Motion.disclosure,value:finished.count)
        .accessibilityElement(children:.ignore)
        .accessibilityLabel(complete ? summary : "Searching")
        .accessibilityValue("\(finished.count) of \(sources.count) sources finished")
    }
}

private struct SourceSweep: View {
    @State private var moving = false
    var body: some View {
        GeometryReader { proxy in
            LinearGradient(colors:[.clear,.blue.opacity(0.22),.clear],startPoint:.leading,endPoint:.trailing)
                .frame(width:proxy.size.width * 0.55)
                .offset(x:proxy.size.width * (moving ? 1 : -0.55))
                .onAppear {
                    withAnimation(.linear(duration:1.9).repeatForever(autoreverses:false)) { moving = true }
                }
        }
    }
}

private struct ReleaseRow: View {
    let release: Release
    let saved: Bool
    let open: () -> Void
    @Environment(\.dynamicTypeSize) private var typeSize
    @Environment(\.accessibilityReduceMotion) private var reduced

    var body: some View {
        let size = Text(verbatim:release.inlineSize).font(.callout.bold().monospacedDigit())
        // Keep the divider inline so wrapped filenames can use the full row width.
        let divider = Text(verbatim:"\u{00a0}│\u{00a0}")
            .font(.callout.weight(.light)).foregroundColor(.secondary.opacity(0.65))
        let name = Text(verbatim:release.wrappingName).font(.callout).foregroundColor(.primary.opacity(0.84))
        let layout = typeSize.isAccessibilitySize
            ? AnyLayout(VStackLayout(alignment:.leading,spacing:8))
            : AnyLayout(HStackLayout(alignment:.center,spacing:12))
        layout {
            Text("\(size)\(divider)\(name)")
                .lineSpacing(2)
                .fixedSize(horizontal:false,vertical:true)
                .frame(maxWidth:.infinity,alignment:.leading)
                .accessibilityLabel(Text(verbatim:release.formattedSize + ", " + release.name))
            Button(action:open) {
                Group {
                    if saved {
                        HStack(spacing:3) {
                            Image(systemName:"checkmark")
                            Text("Saved")
                        }.font(.footnote.weight(.semibold)).foregroundStyle(.green)
                    } else {
                        Text("Save").font(.subheadline.weight(.semibold))
                            .foregroundStyle(.primary)
                            .frame(minWidth:65,minHeight:34)
                            .glassEffect(.clear.interactive(),in:.capsule)
                    }
                }
                .frame(minWidth:65,minHeight:44)
                .contentShape(Rectangle())
            }
            .buttonStyle(.plain).fixedSize()
            .animation(reduced ? nil : Motion.success,value:saved)
            .accessibilityLabel(saved ? "Saved, view options for \(release.name)" : "Save \(release.name)")
        }
        .listRowInsets(EdgeInsets(top:15,leading:16,bottom:15,trailing:16))
        .alignmentGuide(.listRowSeparatorLeading) { _ in 0 }
        .alignmentGuide(.listRowSeparatorTrailing) { $0.width }
        .listRowSeparatorTint(Color(uiColor:.separator))
        .contextMenu {
            Button("Save to Cloud",systemImage:"icloud.and.arrow.down",action:open)
            Button("Copy Release Name",systemImage:"doc.on.doc") { UIPasteboard.general.string = release.name }
        }
    }
}

private struct ReleaseSection: View {
    let heading: String
    let rows: [Release]
    let savedIDs: Set<String>
    @Binding var page: ReleasePage
    @Binding var selected: Release?

    var body: some View {
        Section {
            ForEach(rows.prefix(page.limit)) { row in
                ReleaseRow(release:row,saved:savedIDs.contains(row.id)) { selected = row }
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

private enum Recovery: Identifiable {
    case mini4k
    case website(SourceSite)
    case account(String,String)
    var id: String {
        switch self {
        case .mini4k: return MiniSession.source
        case let .website(site): return site.id
        case let .account(source,_): return source
        }
    }
    static func accountID(_ source:String) -> String? {
        if source == "AList" { return "alist" }
        if source.hasPrefix("Torrent Claw") { return "torrentclaw" }
        if source == "BitSearch API" { return "bitsearch" }
        return nil
    }
}

struct Results: View {
    @Environment(Library.self) var library
    let title: Title
    let key:SourceKey
    @State private var searchID:String?
    @State private var snapshot:SourceSnapshot
    @State private var showCompletion = false
    @State private var awayFromTop = false
    @State private var reading: ReleaseGroups?
    @State private var newCount = 0
    private var visibleGroups: ReleaseGroups { reading ?? snapshot.groups }
    @Environment(\.accessibilityReduceMotion) private var reduceMotion
    @State private var selected: Release?
    @State private var browser = SeedReader()
    @State private var recovery: Recovery?
    @State private var pendingRetry: String?
    @State private var retrySource: String?
    private var running:Bool { searchID != nil }
    private var activeSources:[String] { retrySource.map { [$0] } ?? key.sources }
    private var resultCount:Int { snapshot.groups.recommended.count + snapshot.groups.uncertain.count }

    @MainActor init(title:Title, library:Library) {
        self.title = title
        let key = library.sourceKey(for:title)
        self.key = key
        let cached = library.searches[key]
        _snapshot = State(initialValue:cached ?? SourceSnapshot())
        _searchID = State(initialValue:cached == nil ? UUID().uuidString : nil)
    }

    var body: some View {
        NavigationStack {
            ScrollViewReader { proxy in
                resultList
                    .onScrollGeometryChange(for:Bool.self) { $0.contentOffset.y + $0.contentInsets.top > 8 } action: { _,away in
                        awayFromTop = away
                        if !away { resumeUpdates() }
                    }
                    .overlay(alignment:.top) {
                        if reading != nil {
                            Button {
                                withAnimation(reduceMotion ? nil : Motion.disclosure) {
                                    resumeUpdates()
                                    proxy.scrollTo(running || showCompletion ? "sourceProgress" : "sourceStatus",anchor:.top)
                                }
                            } label: {
                                Label(newCount == 0 ? "Updated results" : (newCount == 1 ? "1 new result" : "\(newCount) new results"),
                                      systemImage:"arrow.up")
                                    .font(.subheadline.bold())
                            }
                            .buttonStyle(.glassProminent)
                            .padding(.top,8)
                            .transition(.opacity)
                        }
                    }
            }
            .navigationTitle("Sources").navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement:.cancellationAction) { Close() }
                ToolbarItem(placement:.topBarTrailing) {
                    Button("Search Again") {
                        retrySource = nil
                        resumeUpdates()
                        snapshot = SourceSnapshot()
                        showCompletion = false
                        searchID = UUID().uuidString
                    }.disabled(running)
                }
            }
            .tbotSheet(item:$selected) { release in
                SaveRelease(release:release,title:title) {
                    snapshot.savedIDs.insert(release.id)
                    if !running { library.searches[key] = snapshot }
                }
            }
            .tbotSheet(item:$recovery,onDismiss:resumeRetry) { item in
                switch item {
                case .mini4k:
                    MiniLogin(onSaved:{ pendingRetry = MiniSession.source })
                case .website(let site):
                    VerificationSheet(site:site,term:title.name) {
                        pendingRetry = site.rawValue
                        recovery = nil
                    }
                case .account(let source,let accountID):
                    SourceAccountSheet(accountID:accountID) { saved in
                        if saved { pendingRetry = source }
                    }
                }
            }
            .task(id:searchID) {
                if let searchID { await run(searchID) }
            }
            .task(id:showCompletion && !awayFromTop) {
                guard showCompletion && !awayFromTop else { return }
                do { try await Task.sleep(for:.seconds(2.8)) } catch { return }
                withAnimation(reduceMotion ? nil : Motion.disclosure) { showCompletion = false }
            }
            .task { await browser.serve() }
            .onDisappear {
                if let id = searchID {
                    Task { _ = try? await Engine.call("/api/live-search/cancel",post:["searchId":id]) }
                } else {
                    library.searches[key] = snapshot
                }
            }
        }.presentationDetents([.large]).presentationDragIndicator(.visible)
    }

    private var resultList: some View {
        List {
            if (running || showCompletion) && !activeSources.isEmpty {
                SourceProgressRow(sources:activeSources,snapshot:snapshot,complete:showCompletion)
                    .listRowInsets(EdgeInsets(top:14,leading:16,bottom:18,trailing:16))
                    .id("sourceProgress")
            }
            if !snapshot.status.isEmpty {
                DisclosureGroup(isExpanded:$snapshot.expanded) {
                    ForEach(snapshot.status.keys.sorted(),id:\.self) { key in
                        if let report = snapshot.status[key] {
                            VStack(alignment:.leading,spacing:4) {
                                LabeledContent(key) {
                                    HStack(spacing:5) {
                                        Image(systemName:report.state.appearance.symbol)
                                        Text(report.state.rawValue)
                                    }.foregroundStyle(report.state.appearance.color)
                                }.font(.subheadline)
                                if key == SourceSite.seed.rawValue, !running,
                                   [.failed,.partial,.timedOut].contains(report.state), let reason = browser.seedIssue {
                                    Text(reason).font(.footnote).foregroundStyle(.secondary)
                                } else if !report.detail.isEmpty {
                                    Text(report.detail).font(.footnote).foregroundStyle(.secondary)
                                }
                                if !running { SessionHint(source:key) }
                                if !running && [.failed,.partial,.timedOut,.skipped,.stopped].contains(report.state) {
                                    recoveryButtons(key)
                                }
                            }
                        }
                    }
                } label: {
                    HStack {
                        Text("Source Status")
                        Spacer()
                        if resultCount > 0 {
                            Text(resultCount == 1 ? "1 result" : "\(resultCount) results")
                                .font(.subheadline).foregroundStyle(.secondary)
                        }
                    }
                }
                .id("sourceStatus")
            }
            if !snapshot.error.isEmpty { Text(snapshot.error).foregroundStyle(.secondary) }
            if !visibleGroups.recommended.isEmpty {
                ReleaseSection(heading:"Recommended",rows:visibleGroups.recommended,savedIDs:snapshot.savedIDs,page:$snapshot.recommendedPage,selected:$selected)
            }
            if !visibleGroups.uncertain.isEmpty {
                ReleaseSection(heading:"Less Certain",rows:visibleGroups.uncertain,savedIDs:snapshot.savedIDs,page:$snapshot.uncertainPage,selected:$selected)
            }
            if !running && reading == nil && snapshot.isEmpty && snapshot.error.isEmpty {
                Text(snapshot.hasResponse ? "No matching releases. Try a shorter title." : "No results available. Check Source Status.")
                    .foregroundStyle(.secondary)
            }
        }
        // A List row can be recycled or never appear while scrolled down.
        .safeAreaInset(edge:.top,spacing:0) {
            if running, let page = browser.activeCheck {
                VStack(spacing:6) {
                    Text("Verifying SeedHub…").font(.subheadline.weight(.semibold))
                    Text("Search continues automatically when the site is ready.")
                        .font(.footnote).foregroundStyle(.secondary)
                    SeedVerificationView(page:page).id(ObjectIdentifier(page))
                        .frame(maxWidth:.infinity).frame(height:260)
                }
                .padding(.top,6).background(.background)
            }
        }
    }

    // Cache the latest response immediately, but keep the rows being read in place.
    private func publish(_ groups:ReleaseGroups) {
        if awayFromTop && !snapshot.isEmpty && reading == nil &&
            (groups.recommended.map(\.id) != snapshot.groups.recommended.map(\.id) ||
             groups.uncertain.map(\.id) != snapshot.groups.uncertain.map(\.id)) {
            reading = snapshot.groups
        }
        snapshot.groups = groups
        if let reading { newCount = groups.ids.subtracting(reading.ids).count }
    }

    private func resumeUpdates() {
        reading = nil
        newCount = 0
    }

    private func recoveryButtons(_ source:String) -> some View {
        HStack(spacing:16) {
            if source == MiniSession.source {
                Button(MiniSession.hasLogin && !MiniSession.needsAttention ? "Manage Sign-In" : "Sign In to Mini4K") { recovery = .mini4k }
            } else if let site = SourceSite(rawValue:source) {
                Button("Open Website") { recovery = .website(site) }
            } else if let accountID = Recovery.accountID(source) {
                Button("Edit Account") { recovery = .account(source,accountID) }
            }
            Button("Retry") { retry(source) }.accessibilityLabel("Retry \(source)")
        }.buttonStyle(.borderless).font(.subheadline).padding(.vertical,5)
    }
    private func resumeRetry() {
        if let pendingRetry { retry(pendingRetry) }
        pendingRetry = nil
    }
    private func retry(_ source:String) {
        guard !running, key.sources.contains(source) else { return }
        retrySource = source
        snapshot.status[source] = SourceReport(["status":"queued"])
        snapshot.error = ""
        showCompletion = false
        searchID = UUID().uuidString
    }
    func update(_ id:String) async {
        guard let value = try? await Engine.call("/api/live-search/status",["searchId":id]),!Task.isCancelled, id == searchID else { return }
        if let src = value["sources"] as? [String:Object] { snapshot.updateReports(src,retry:retrySource) }
    }
    func run(_ id: String) async {
        let enabled = activeSources
        defer {
            if !Task.isCancelled && id == searchID {
                browser.endSeedSearch()
                if let retrySource, let report = snapshot.status[retrySource],
                   [.queued,.searching,.retrying].contains(report.state) {
                    snapshot.status[retrySource] = SourceReport(["status":"failed"])
                }
                if snapshot.isEmpty && (!snapshot.error.isEmpty || !snapshot.hasResponse),
                   let previous = library.searches[key], !previous.isEmpty {
                    publish(previous.groups)
                    snapshot.error = "Refresh failed. Showing your previous results."
                }
                library.searches[key] = snapshot
                showCompletion = snapshot.canShowCompletion(for:enabled)
                searchID = nil
            }
        }
        guard !enabled.isEmpty else { snapshot.error = "Enable a source in Settings."; return }
        if enabled.contains(SourceSite.seed.rawValue) { browser.beginSeedSearch() }
        // Render these searches in the same WebKit profiles as Open Website.
        for site in SourceSite.allCases where enabled.contains(site.rawValue) {
            tbot_web_use_session(site.rawValue)
        }
        if enabled.contains(MiniSession.source) {
            await MiniSession.prepare()
            guard !Task.isCancelled, id == searchID else { return }
        }
        var term = title.name
        if !title.series && !title.year.isEmpty { term += " (" + title.year + ")" }
        var params = ["query":term,"searchId":id,"category":"All","sources":enabled.joined(separator:",")]
        if title.id != "query" {
            var pick: Object = ["title":title.name,"mediaType":title.series ? "tv" : "movie","year":title.year]
            if let n = title.tmdbID { pick["id"] = n }
            params["pick"] = pick.json
        }
        var lookup = params
        let all = key.sources.joined(separator:",")
        lookup.merge(["source":all,"sources":all,"order":"DESC","sortBy":"size_bytes","limit":"1000","enrich":"0","allCached":"1"]) { _,n in n }
        let monitor = Task {
            var ticks = 0
            while !Task.isCancelled {
                do { try await Task.sleep(for:.seconds(1)) } catch { return }
                await update(id)
                ticks += 1
                if retrySource == nil, ticks % 3 == 0, let data = try? await Engine.call("/api/torrents",lookup),
                   !Task.isCancelled, running, id == searchID {
                    publish(ReleaseGroups(data.rows("items"),seasonLimit:title.series ? title.seasons.max() : nil))
                }
            }
        }
        defer { monitor.cancel() }
        do { try await Engine.call("/api/live-search",params) }
        catch { snapshot.error = "Couldn’t load results. Try Search Again." }
        monitor.cancel()
        guard !Task.isCancelled, id == searchID else { return }
        await update(id)
        if let retrySource, let report = snapshot.status[retrySource],
           ![.complete,.partial].contains(report.state) { return }
        do {
            let data = try await Engine.call("/api/torrents",lookup)
            guard !Task.isCancelled, id == searchID else { return }
            var groups = ReleaseGroups(data.rows("items"),seasonLimit:title.series ? title.seasons.max() : nil)
            if retrySource != nil { groups.includePrevious(snapshot.groups) }
            publish(groups)
        } catch { snapshot.error = "Couldn’t load results. Try Search Again." }
    }
}

struct SaveRelease: View {
    let release: Release
    let title: Title
    let onSaved: () -> Void
    @Environment(\.dismiss) private var dismiss
    @Environment(\.accessibilityReduceMotion) private var reduceMotion
    @Environment(\.accessibilityVoiceOverEnabled) private var voiceOver
    @State private var link = ""
    @State private var message = ""
    @State private var busy = false
    @State private var saved = false
    @State private var destination: Provider?
    var body: some View {
        NavigationStack {
            List {
                Group {
                    Section { Text(release.name).textSelection(.enabled) }
                    if busy && destination == nil { ProgressView("Preparing link…") }
                    if !message.isEmpty { Text(message) }
                    if !link.isEmpty {
                        if link.lowercased().hasPrefix("magnet:?") {
                            Section("Save to Cloud") {
                                ForEach(Provider.allCases) { p in
                                    if destination == p && saved {
                                        Label("Sent to \(p.name)",systemImage:"checkmark.circle.fill")
                                            .foregroundStyle(.green).fontWeight(.semibold)
                                            .transition(.opacity)
                                    } else {
                                        Button { Task { await save(p) } } label: {
                                            HStack {
                                                Label(p.name,systemImage:"icloud.and.arrow.down")
                                                Spacer()
                                                if destination == p && busy { ProgressView() }
                                            }
                                        }.disabled(busy || saved)
                                    }
                                }
                            }
                        }
                        Button("Copy Link",systemImage:"doc.on.doc") { UIPasteboard.general.string = link; message = "Link copied." }
                        ShareLink(item:link)
                    }
                }.listRowBackground(SheetSurface.row)
            }.navigationTitle("Save").navigationBarTitleDisplayMode(.inline)
            .toolbar { Close().disabled(destination != nil && busy) }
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
        .interactiveDismissDisabled(destination != nil && busy)
        .task(id:saved) {
            guard saved, !voiceOver else { return }
            do { try await Task.sleep(for:.milliseconds(1050)) } catch { return }
            dismiss()
        }
        .sensoryFeedback(.success,trigger:saved)
        .sensoryFeedback(.error,trigger:message) { _,text in !text.isEmpty && !saved && text != "Link copied." }
    }
    func save(_ p:Provider) async {
        guard !busy && !saved else { return }
        message = ""
        destination = p
        busy = true
        defer { busy = false }
        do {
            let auth = try await Engine.call(p.base+"auth-status")
            let session = auth.str("session")
            guard !session.isEmpty else { throw Failure("Sign in to Cloud first.") }
            var body:Object = ["cloudSession":session,"magnet":link,"title":release.name,"operationId":UUID().uuidString]
            if let id = title.tmdbID, id > 0 {
                var identity:Object = ["title":title.name,"mediaType":title.media,"tmdbId":id]
                if let year = Int(title.year) { identity["year"] = year }
                if let url = URL(string:title.poster), url.host == "image.tmdb.org", !url.lastPathComponent.isEmpty {
                    identity["posterPath"] = "/" + url.lastPathComponent
                }
                body["searchIdentity"] = identity
            } else if title.id == "query" {
                body["searchQuery"] = title.name
            }
            try await Engine.call(p.base+"offline-add",post:body)
            withAnimation(reduceMotion ? nil : Motion.success) { saved = true }
            onSaved()
        } catch {
            destination = nil
            message = error.localizedDescription
        }
    }
}
