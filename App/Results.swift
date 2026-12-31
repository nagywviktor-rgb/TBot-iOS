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

// Keep the disabled state for interaction and VoiceOver without dimming live progress.
private struct SourceStatusButtonStyle: ButtonStyle {
    func makeBody(configuration: Configuration) -> some View {
        configuration.label.opacity(configuration.isPressed ? 0.65 : 1)
    }
}

private struct SourceStatusHeader: View {
    enum Phase { case searching, completion, status }

    let sources: [String]
    let snapshot: SourceSnapshot
    let phase: Phase
    let retrying: String?
    @Environment(\.accessibilityReduceMotion) private var reduceMotion
    @Environment(\.dynamicTypeSize) private var typeSize

    private var issues: Int { sources.count - snapshot.checkedCount(in:sources) }
    private var summary: String {
        if issues == 0 { return "Search complete" }
        return issues == 1 ? "1 source needs attention" : "\(issues) sources need attention"
    }
    private var tint: Color { issues == 0 ? .green : .orange }
    private var results: String {
        let count = snapshot.groups.total
        return count == 1 ? "1 result" : "\(count.formatted()) results"
    }
    private func segment(_ source:String) -> Color {
        guard let report = snapshot.status[source] else { return .clear }
        if !report.finished {
            if source == retrying { return .blue }
            return phase == .searching && report.state != .queued ? .blue : .clear
        }
        if report.checked { return .green }
        return report.state.appearance.color
    }

    // Reserve both layouts so the progress bar and first result stay anchored.
    private func heading(finished:Int) -> some View {
        let complete = phase != .searching
        let layout = typeSize >= .xxLarge
            ? AnyLayout(VStackLayout(alignment:.leading,spacing:6))
            : AnyLayout(HStackLayout(spacing:8))
        return ZStack(alignment:.leading) {
            layout {
                ZStack(alignment:.leading) {
                    Text("Searching…").font(.title3.bold())
                        .opacity(complete ? 0 : 1)
                    Label(summary,systemImage:issues == 0 ? "checkmark.circle.fill" : "exclamationmark.triangle.fill")
                        .font(.subheadline.weight(.semibold))
                        .foregroundStyle(tint)
                        .padding(.horizontal,11).padding(.vertical,7)
                        .background(tint.opacity(0.13),in:Capsule())
                        .scaleEffect(complete || reduceMotion ? 1 : 0.94,anchor:.leading)
                        .opacity(complete ? 1 : 0)
                }
                .frame(maxWidth:.infinity,alignment:.leading)
                HStack(alignment:.firstTextBaseline,spacing:4) {
                    Text("\(finished)").font(.title2.bold())
                        .foregroundStyle(complete ? tint : .blue)
                        .contentTransition(.numericText())
                    Text("/ \(sources.count)").font(.headline)
                        .foregroundStyle(complete ? tint : .secondary)
                }.monospacedDigit().fixedSize()
            }
            .opacity(phase == .status ? 0 : 1)
            .blur(radius:phase == .status && !reduceMotion ? 3 : 0)

            layout {
                Text("Source Status").font(.title3.bold())
                    .frame(maxWidth:.infinity,alignment:.leading)
                HStack(spacing:6) {
                    Text(results).font(.subheadline)
                    Image(systemName:"chevron.down").font(.footnote.bold())
                        .rotationEffect(.degrees(snapshot.expanded ? 180 : 0))
                }.foregroundStyle(.secondary)
            }
            .opacity(phase == .status ? 1 : 0)
            .blur(radius:phase == .status || reduceMotion ? 0 : 3)
            .offset(y:phase == .status || reduceMotion ? 0 : 5)
        }
        .lineLimit(typeSize.isAccessibilitySize ? nil : 1)
        .minimumScaleFactor(0.8)
        .animation(reduceMotion ? nil : Motion.disclosure,value:phase)
    }

    var body: some View {
        let finished = snapshot.finishedSources(in:sources)
        return VStack(alignment:.leading,spacing:12) {
            heading(finished:finished.count)
            HStack(spacing:4) {
                ForEach(sources,id:\.self) { source in
                    let filled = finished.contains(source)
                    Capsule().fill(Color(uiColor:.tertiarySystemFill))
                        .overlay {
                            Capsule().fill(segment(source).gradient)
                                .scaleEffect(x:filled ? 1 : 0.32,y:1,anchor:.leading)
                        }
                }
            }
            .frame(height:10)
            .overlay {
                if !reduceMotion && (phase == .searching || retrying != nil) && finished.count < sources.count {
                    SourceSweep()
                        .mask {
                            HStack(spacing:4) {
                                ForEach(sources,id:\.self) { source in
                                    let active = retrying == nil || retrying == source
                                    Capsule().opacity(active && !finished.contains(source) ? 1 : 0)
                                }
                            }
                        }
                }
            }
        }
        .animation(reduceMotion ? nil : Motion.disclosure,value:finished)
        .accessibilityElement(children:.ignore)
        .accessibilityLabel(phase == .status ? "Source Status" : (phase == .completion ? summary : "Searching"))
        .accessibilityValue(phase == .status
            ? "\(results), \(retrying == nil ? summary : "Retrying"), \(snapshot.expanded ? "expanded" : "collapsed")"
            : "\(finished.count) of \(sources.count) sources finished")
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

    private var savedBadge: some View {
        HStack(spacing:3) {
            Image(systemName:"checkmark")
            Text("Saved")
        }
        .font(.footnote.weight(.semibold))
        .foregroundStyle(.green)
        .fixedSize()
    }

    private var accessibilityText: String {
        [release.formattedSize, release.name, release.uncertainty, saved ? "Saved" : ""]
            .filter { !$0.isEmpty }
            .joined(separator:", ")
    }

    var body: some View {
        Button(action:open) {
            HStack(alignment:.center,spacing:12) {
                VStack(alignment:.leading,spacing:4) {
                    Text(verbatim:release.inlineSize)
                        .font(.callout.bold().monospacedDigit())
                        .foregroundStyle(Color.primary)
                    Text(verbatim:release.wrappingName)
                        .font(.subheadline)
                        .foregroundStyle(Color.primary.opacity(0.78))
                        .lineSpacing(2)
                        .fixedSize(horizontal:false,vertical:true)
                    if !release.uncertainty.isEmpty {
                        Text(release.uncertainty)
                            .font(.caption)
                            .foregroundStyle(Color(uiColor:.secondaryLabel))
                    }
                    if saved && typeSize.isAccessibilitySize {
                        savedBadge.padding(.top,2)
                    }
                }
                .frame(maxWidth:.infinity,alignment:.leading)

                HStack(spacing:7) {
                    if saved && !typeSize.isAccessibilitySize {
                        savedBadge
                    }
                    Image(systemName:"chevron.right")
                        .font(.footnote.weight(.semibold))
                        .foregroundStyle(Color(uiColor:.tertiaryLabel))
                }
                .fixedSize()
                .animation(reduced ? nil : Motion.success,value:saved)
            }
            .foregroundStyle(Color.primary)
            .contentShape(Rectangle())
        }
        .tint(.primary)
        .accessibilityLabel(accessibilityText)
        .accessibilityHint("Opens save options")
        .listRowInsets(EdgeInsets(top:14,leading:16,bottom:14,trailing:16))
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
    let hasNext: Bool
    let loading: Bool
    let requestPage: () -> Void

    var body: some View {
        Section {
            ForEach(rows.prefix(page.limit)) { row in
                ReleaseRow(release:row,saved:savedIDs.contains(row.id)) { selected = row }
            }
            if rows.count > page.limit || hasNext || page.limit > ReleasePage.step {
                HStack {
                    if rows.count > page.limit || hasNext {
                        Button("Show More",systemImage:"chevron.down") {
                            if rows.count > page.limit { page.extend() }
                            else { requestPage() }
                        }.disabled(loading)
                    }
                    if page.limit > ReleasePage.step {
                        Spacer()
                        Button("Show Less",systemImage:"chevron.up") { page.collapse() }.disabled(loading)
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

private extension ReleaseGroups {
    static func load(_ query:[String:String], retaining previous:ReleaseGroups? = nil) async throws -> ReleaseGroups {
        let data = try await Engine.call("/api/torrents",query)
        try Task.checkCancellation()
        guard !data.str("version").isEmpty else { throw Failure("This search has expired.") }
        var groups = ReleaseGroups(window:data,query:query)
        if let previous { groups.includePrevious(previous) }
        return groups
    }

    func extended(_ bucket:ReleaseBucket) async throws -> ReleaseGroups {
        var result = self
        let current = bucket == .recommended ? recommended.count : uncertain.count
        var restarted = false
        while let cursor = result.next[bucket] {
            try Task.checkCancellation()
            var request = result.query
            request["cursor"] = cursor
            let data = try await Engine.call("/api/torrents",request)
            try Task.checkCancellation()
            if data["stale"] as? Bool == true, !restarted {
                // A cached sheet can outlive its Rust window. Reopen from the catalog
                // and replay only the requested group, keeping already visible ids.
                restarted = true
                var fresh = query
                fresh["liveOnly"] = nil
                fresh["limit"] = "200"
                result = try await Self.load(fresh,retaining:self)
            } else {
                guard data.str("version") == result.version,
                      let page = data[bucket.rawValue] as? Object, page.str("next") != cursor
                else { throw Failure("The result list changed. Try again.") }
                result.append(data,to:bucket)
            }
            if (bucket == .recommended ? result.recommended.count : result.uncertain.count) > current { break }
        }
        return result
    }
}

struct Results: View {
    @Environment(Library.self) var library
    let title: Title
    @State private var key:SourceKey
    @State private var searchID:String?
    @State private var snapshot:SourceSnapshot
    @State private var showCompletion = false
    @State private var expandedSources = Set<String>()
    @State private var awayFromTop = false
    @State private var reading: ReleaseGroups?
    @State private var paging: ReleaseBucket?
    @State private var pageError = ""
    @State private var newCount = 0
    private var visibleGroups: ReleaseGroups { reading ?? snapshot.groups }
    @Environment(\.accessibilityReduceMotion) private var reduceMotion
    @State private var selected: Release?
    @State private var browser = SeedReader()
    @State private var recovery: Recovery?
    @State private var hasMiniLogin = false
    @State private var pendingRetry: String?
    @State private var limeFallback = false
    @State private var retrySource: String?
    private var running:Bool { searchID != nil }
    private var activeSources:[String] { retrySource.map { [$0] } ?? key.sources }
    private var phase: SourceStatusHeader.Phase {
        if running && retrySource == nil { return .searching }
        return showCompletion ? .completion : .status
    }

    @MainActor init(title:Title, library:Library) {
        self.title = title
        let key = library.sourceKey(for:title)
        _key = State(initialValue:key)
        let cached = library.cachedSearch(for:key)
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
                    .safeAreaInset(edge:.top,spacing:0) {
                        if reading != nil {
                            Button {
                                withAnimation(reduceMotion ? nil : Motion.disclosure) {
                                    resumeUpdates()
                                    proxy.scrollTo("sourceStatus",anchor:.top)
                                }
                            } label: {
                                Label(newCount == 0 ? "Updated results" : (newCount == 1 ? "1 new result" : "\(newCount) new results"),
                                      systemImage:"arrow.up")
                                    .font(.subheadline.bold())
                            }
                            .buttonStyle(.glassProminent)
                            .padding(.vertical,6)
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
                        expandedSources.removeAll()
                        resumeUpdates()
                        paging = nil
                        pageError = ""
                        snapshot.refresh()
                        showCompletion = false
                        searchID = UUID().uuidString
                    }.disabled(running)
                }
            }
            .tbotSheet(item:$recovery,onDismiss:resumeRetry) { item in
                switch item {
                case .mini4k:
                    MiniLogin(onSaved:{ pendingRetry = MiniSession.source })
                case .website(let site):
                    VerificationSheet(site:site,term:title.name,lime:browser.lime) { pageAvailable in
                        limeFallback = !pageAvailable
                        pendingRetry = site.rawValue
                        recovery = nil
                    }
                case .account(let source,let accountID):
                    SourceAccountSheet(accountID:accountID) { saved in
                        if accountID == "alist" {
                            paging = nil
                            snapshot.removePrivateResults()
                            resumeUpdates()
                            selected = nil
                            key = library.sourceKey(for:title)
                        }
                        if saved { pendingRetry = source }
                    }
                }
            }
            .task(id:searchID) {
                if let searchID { await run(searchID) }
            }
            .task(id:paging) {
                guard let bucket = paging else { return }
                let prior = visibleGroups
                let account = key
                defer { if !Task.isCancelled && paging == bucket { paging = nil } }
                do {
                    let groups = try await prior.extended(bucket)
                    guard !Task.isCancelled, account == key, prior.version == visibleGroups.version else { return }
                    if reading != nil { reading = groups } else { snapshot.groups = groups }
                    if bucket == .recommended { snapshot.recommendedPage.extend() }
                    else { snapshot.uncertainPage.extend() }
                    pageError = ""
                } catch {
                    if !Task.isCancelled && account == key { pageError = "Couldn’t load the next page. Tap Show More to retry." }
                }
            }
            .task(id:showCompletion) {
                guard showCompletion else { return }
                do { try await Task.sleep(for:.milliseconds(1200)) } catch { return }
                showCompletion = false
            }
            .task { await browser.serve() }
            .onDisappear {
                if let id = searchID {
                    Task { _ = try? await Engine.call("/api/live-search/cancel",post:["searchId":id]) }
                } else {
                    library.storeSearch(snapshot,for:key)
                }
            }
        }
        .allowsHitTesting(selected == nil)
        .accessibilityHidden(selected != nil)
        .overlay {
            if let release = selected {
                SaveRelease(release:release,title:title,browser:browser,close:{ selected = nil }) { provider,session in
                    guard !release.sources.contains("AList") || key.privateVersion == library.privateVersion else { return }
                    library.receipts.record(release,for:key,provider:provider,session:session)
                }
                .id(release.id)
                .zIndex(1)
            }
        }
        .animation(reduceMotion ? nil : Motion.disclosure,value:selected?.id)
        .interactiveDismissDisabled(selected != nil)
        .presentationDetents([.large]).presentationDragIndicator(.visible)
    }

    private func changeDisclosure(_ change: () -> Void) {
        var transaction = Transaction(animation:reduceMotion ? nil : Motion.disclosure)
        transaction.scrollContentOffsetAdjustmentBehavior = .disabled
        withTransaction(transaction,change)
    }

    // Keep the tapped controls in stable list rows. Only insert/remove rows below them.
    private var sourceCard: some View {
        Section {
            Button {
                changeDisclosure {
                    snapshot.expanded.toggle()
                    expandedSources.removeAll()
                }
            } label: {
                SourceStatusHeader(sources:key.sources,snapshot:snapshot,phase:phase,
                                   retrying:running ? retrySource : nil)
                    .padding(.top,16).padding(.bottom,18)
                    .contentShape(Rectangle())
            }
            .buttonStyle(SourceStatusButtonStyle())
            .disabled(phase != .status)
            .id("sourceStatus")

            if limeFallback && retrySource == SourceSite.lime.rawValue && running {
                Text("Couldn’t read the open page. Retrying LimeTorrents over the network…")
                    .font(.footnote).foregroundStyle(.secondary).padding(.bottom,10)
            }
            ForEach(snapshot.statusRows(for:key.sources,expandedSources:expandedSources),id:\.self) { row in
                sourceRow(row)
            }
        }
    }

    @ViewBuilder private func sourceRow(_ row:SourceStatusRow) -> some View {
        let source = row.source
        let report = snapshot.status[source]
        let retrying = running && retrySource == source && report?.finished != true
        let state = report.flatMap { $0.finished ? $0.state : nil } ?? (retrying ? .retrying : .stopped)
        if !row.isDetail {
            let expanded = expandedSources.contains(source)
            Button {
                changeDisclosure {
                    if expanded { expandedSources.remove(source) }
                    else { expandedSources.insert(source) }
                }
            } label: {
                HStack(spacing:9) {
                    if retrying {
                        ProgressView().controlSize(.small).frame(width:20)
                    } else {
                        Image(systemName:state.appearance.symbol)
                            .foregroundStyle(state.appearance.color).frame(width:20)
                    }
                    Text(source).font(.subheadline.weight(.medium)).multilineTextAlignment(.leading)
                    Spacer(minLength:0)
                    Text(state.rawValue).font(.footnote.weight(.medium))
                        .foregroundStyle(state.appearance.color).multilineTextAlignment(.trailing)
                    Image(systemName:"chevron.right").font(.caption2.bold()).foregroundStyle(.secondary)
                        .rotationEffect(.degrees(expanded ? 90 : 0))
                }
                .frame(minHeight:44).contentShape(Rectangle())
            }
            .buttonStyle(.plain)
            .accessibilityLabel("\(source), \(state.rawValue)")
            .accessibilityValue(expanded ? "Expanded" : "Collapsed")
            .listRowSeparator(expanded ? .hidden : .automatic,edges:.bottom)
        } else {
            VStack(alignment:.leading,spacing:5) {
                if retrying {
                    Text("Checking this source again…")
                } else if report?.storageFailure != true, source == SourceSite.seed.rawValue,
                          [.failed,.partial,.timedOut].contains(state), let reason = browser.seedIssue {
                    Text(reason)
                } else if let detail = report?.detail, !detail.isEmpty {
                    Text(detail)
                } else if state == .complete {
                    Text("Search completed for \(title.name).")
                } else if state == .empty {
                    Text("No matches for \(title.name).")
                } else {
                    Text("This source didn’t finish.")
                }
                if !retrying && report?.storageFailure != true { SessionHint(source:source) }
                if !running && [.failed,.partial,.timedOut,.skipped,.stopped,.limited].contains(state) {
                    recoveryButtons(source)
                }
            }
            .font(.footnote).foregroundStyle(.secondary)
            .padding(.leading,29).padding(.bottom,12)
            .listRowSeparator(.hidden,edges:.top)
        }
    }

    private var resultList: some View {
        List {
            if !key.sources.isEmpty {
                sourceCard
                    .listRowInsets(EdgeInsets(top:0,leading:16,bottom:0,trailing:16))
            }
            if !snapshot.error.isEmpty { Text(snapshot.error).foregroundStyle(.secondary) }
            if !pageError.isEmpty { Text(pageError).foregroundStyle(.secondary) }
            if visibleGroups.limited { Text("Only part of the library was searched. Try a more specific title.").foregroundStyle(.secondary) }
            if !visibleGroups.recommended.isEmpty {
                ReleaseSection(heading:"Recommended",rows:visibleGroups.recommended,savedIDs:library.receipts.ids(for:key),
                               page:$snapshot.recommendedPage,selected:$selected,hasNext:visibleGroups.next[.recommended] != nil,
                               loading:paging != nil) { paging = .recommended }
            }
            if !visibleGroups.uncertain.isEmpty {
                ReleaseSection(heading:"Less Certain",rows:visibleGroups.uncertain,savedIDs:library.receipts.ids(for:key),
                               page:$snapshot.uncertainPage,selected:$selected,hasNext:visibleGroups.next[.uncertain] != nil,
                               loading:paging != nil) { paging = .uncertain }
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
                    Text("Complete the check within 90 seconds. Search will resume automatically.")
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
        guard groups != snapshot.groups else { return }
        if awayFromTop && !snapshot.isEmpty && reading == nil &&
            (groups.recommended != snapshot.groups.recommended || groups.uncertain != snapshot.groups.uncertain) {
            reading = snapshot.groups
        }
        snapshot.groups = groups
        if let reading { newCount = max(0,groups.total - reading.total) }
    }

    private func resumeUpdates() {
        reading = nil
        newCount = 0
    }

    private func recoveryButtons(_ source:String) -> some View {
        HStack(spacing:16) {
            if snapshot.status[source]?.storageFailure == true {
                EmptyView()
            } else if source == MiniSession.source {
                Button(hasMiniLogin && !MiniSession.needsAttention ? "Manage Sign-In" : "Sign In to Mini4K") { recovery = .mini4k }
                    .task { hasMiniLogin = await MiniSession.hasLogin() }
            } else if let site = SourceSite(rawValue:source) {
                Button("Open Website") { recovery = .website(site) }
            } else if let accountID = Recovery.accountID(source) {
                Button("Edit Account") { recovery = .account(source,accountID) }
            }
            Spacer(minLength:0)
            if let date = snapshot.status[source]?.retryAfter {
                TimelineView(.explicit([Date(), date])) { _ in
                    retryButton(source).disabled(Date() < date)
                }
            } else {
                retryButton(source)
            }
        }.buttonStyle(.borderless).foregroundStyle(Color.accentColor).font(.subheadline).padding(.vertical,5)
    }
    private func retryButton(_ source:String) -> some View {
        Button("Retry",systemImage:"arrow.clockwise") { retry(source) }
            .buttonStyle(.bordered).buttonBorderShape(.capsule)
            .accessibilityLabel("Retry \(source)")
    }

    private func resumeRetry() {
        if let pendingRetry { retry(pendingRetry) }
        pendingRetry = nil
    }
    private func retry(_ source:String) {
        guard !running, key.sources.contains(source) else { return }
        if pendingRetry != source { limeFallback = false }
        retrySource = source
        snapshot.status[source] = SourceReport(["status":"queued"])
        snapshot.error = ""
        showCompletion = false
        searchID = UUID().uuidString
    }
    func update(_ id:String) async -> Int? {
        guard let value = try? await Engine.call("/api/live-search/status",["searchId":id,"compact":"1"]),
              !Task.isCancelled, id == searchID, !value.str("resultsRevision").isEmpty else { return nil }
        if let src = value["sources"] as? [String:Object] {
            var updated = snapshot
            updated.updateReports(src,retry:retrySource)
            if updated.status != snapshot.status { snapshot.status = updated.status }
        }
        return Int(value.str("resultsRevision"))
    }

    func run(_ id: String) async {
        let enabled = activeSources
        let previous = snapshot.groups
        defer {
            if !Task.isCancelled && id == searchID {
                browser.endSeedSearch()
                for source in enabled where snapshot.status[source]?.finished != true {
                    snapshot.status[source] = SourceReport(["status":"failed"])
                }
                snapshot.updated = Date()
                library.storeSearch(snapshot,for:key)
                showCompletion = retrySource == nil && snapshot.canShowCompletion(for:enabled)
                retrySource = nil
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
        if let retrySource, let prior = snapshot.searchIDs[retrySource] { params["retryOf"] = prior }
        for source in enabled { snapshot.searchIDs[source] = id }
        if title.id != "query" {
            var pick: Object = ["title":title.name,"mediaType":title.series ? "tv" : "movie","year":title.year]
            if let n = title.tmdbID { pick["id"] = n }
            if let n = key.seasonCount { pick["seasonCount"] = n }
            params["pick"] = pick.json
        }
        var lookup = params
        let all = key.sources.joined(separator:",")
        lookup.merge(["source":all,"sources":all,"order":"DESC","sortBy":"size_bytes","limit":"40","enrich":"0","grouped":"1"]) { _,n in n }
        let liveRequest = lookup.merging(["liveOnly":"1"]) { _,n in n }
        let monitor = Task {
            var lastRevision = 0
            while !Task.isCancelled {
                do { try await Task.sleep(for:.seconds(1)) } catch { return }
                guard let revision = await update(id), revision != lastRevision, !Task.isCancelled,
                      let groups = try? await ReleaseGroups.load(liveRequest,retaining:previous),
                      !Task.isCancelled, id == searchID else { continue }
                lastRevision = revision
                publish(groups)
            }
        }
        defer { monitor.cancel() }
        do {
            let answer = try await Engine.call("/api/live-search",params)
            guard !Task.isCancelled, id == searchID else { return }
            if answer.str("code") == "query_too_short" {
                snapshot.error = "Select a title or enter at least two characters."
                return
            }
        }
        catch {
            guard !Task.isCancelled, id == searchID else { return }
            snapshot.error = "Couldn’t finish the search. Try Search Again."
        }
        monitor.cancel()
        guard !Task.isCancelled, id == searchID else { return }
        _ = await update(id)
        guard !Task.isCancelled, id == searchID else { return }
        let empty = snapshot.emptySources
        var retained = previous
        retained.removeSources(empty)
        // An incomplete provider must not erase another provider’s rows or receipts.
        // Only an explicit, terminal empty response retires that provider's cached rows.
        lookup["emptySources"] = empty.sorted().joined(separator:",")
        let failed = enabled.contains { snapshot.status[$0]?.checked != true }
        if !retained.ids.isEmpty && failed && !enabled.contains(where:{ snapshot.status[$0]?.state == .complete }) {
            snapshot.error = "Some sources couldn’t refresh. Showing previous results where available."
        }
        do {
            let groups = try await ReleaseGroups.load(lookup,retaining:failed || retrySource != nil ? retained : nil)
            guard !Task.isCancelled, id == searchID else { return }
            publish(groups)
        } catch {
            guard !Task.isCancelled, id == searchID else { return }
            var fallback = snapshot.groups
            fallback.removeSources(empty)
            fallback.includePrevious(retained)
            if !empty.isEmpty { fallback.invalidateWindow() }
            publish(fallback)
            snapshot.error = "Couldn’t load all results. Try Search Again."
        }
    }
}

struct SaveRelease: View {
    @Environment(Library.self) private var library
    let release: Release
    let title: Title
    let browser: SeedReader
    let close: () -> Void
    let onSaved: (Provider,String) -> Void
    @Environment(\.accessibilityReduceMotion) private var reduceMotion
    @Environment(\.accessibilityVoiceOverEnabled) private var voiceOver
    @AppStorage("saveCloudProvider") private var selectedProvider = Provider.yun
    @State private var link = ""
    @State private var message = ""
    @State private var busy = false
    @State private var saved = false
    @State private var copied = false
    @State private var destination: Provider?
    @State private var operations: [String:String] = [:]
    @State private var duplicate = false
    private var locked: Bool { destination != nil && busy }

    var body: some View {
        GeometryReader { proxy in
            ZStack {
                Color.black.opacity(0.45)
                    .ignoresSafeArea()
                    .contentShape(Rectangle())
                    .onTapGesture { if !locked { close() } }
                    .transition(.opacity)

                VStack(spacing:0) {
                    ZStack {
                        Text("Save").font(.headline)
                        HStack {
                            Spacer()
                            Button("Close",systemImage:"xmark") { close() }
                                .labelStyle(.iconOnly)
                                .buttonStyle(.glass)
                                .buttonBorderShape(.circle)
                                .controlSize(.regular)
                                .disabled(locked)
                        }
                    }
                    .padding(.horizontal,18).padding(.top,16).padding(.bottom,12)

                    ViewThatFits(in:.vertical) {
                        popupContent
                        ScrollView { popupContent }
                            .scrollIndicators(.hidden)
                    }
                }
                .frame(maxWidth:400)
                .background(SheetSurface.background,in:RoundedRectangle(cornerRadius:28,style:.continuous))
                .overlay {
                    RoundedRectangle(cornerRadius:28,style:.continuous)
                        .strokeBorder(Color.primary.opacity(0.08),lineWidth:1)
                        .allowsHitTesting(false)
                }
                .shadow(color:.black.opacity(0.32),radius:28,y:12)
                .padding(.horizontal,20)
                // Constrain the maximum height outside the card surface so short
                // popups shrink-wrap tightly instead of stretching with empty margins.
                .frame(maxHeight:proxy.size.height * 0.78)
                .transition(reduceMotion ? .opacity : .scale(scale:0.94).combined(with:.opacity))
            }
            .frame(width:proxy.size.width,height:proxy.size.height)
        }
        .accessibilityAddTraits(.isModal)
        .accessibilityAction(.escape) { if !locked { close() } }
        .task {
            busy = true
            defer { busy = false }
            do {
                var result = release.link
                if result.isEmpty || result.hasPrefix("/") || result.lowercased().hasPrefix("pending:") {
                    let response = try await Engine.call("/api/torrents/\(release.id)/resolve-magnet",post:[:])
                    guard !Task.isCancelled else { return }
                    result = (response["torrent"] as? Object)?.str("magnet_link") ?? ""
                }
                guard !result.isEmpty else { throw Failure("No resolved link was returned.") }
                link = result
            } catch {
                if !Task.isCancelled { message = error.localizedDescription }
            }
        }
        .task(id:saved) {
            guard saved, !voiceOver else { return }
            do { try await Task.sleep(for:.milliseconds(1050)) } catch { return }
            close()
        }
        .task(id:copied) {
            guard copied else { return }
            do { try await Task.sleep(for:.milliseconds(1600)) } catch { return }
            copied = false
        }
        .sensoryFeedback(.success,trigger:saved)
        .sensoryFeedback(.selection,trigger:copied) { _,active in active }
        .sensoryFeedback(.error,trigger:message) { _,text in !text.isEmpty && !saved }
        .onDisappear { browser.cancelResolutionChecks() }
    }

    private var popupContent: some View {
        VStack(spacing:14) {
            Text(release.name)
                .font(.subheadline)
                .foregroundStyle(Color.primary.opacity(0.84))
                .multilineTextAlignment(.leading)
                .frame(maxWidth:.infinity,alignment:.leading)
                .fixedSize(horizontal:false,vertical:true)
                .textSelection(.enabled)
                .padding(14)
                .background(SheetSurface.row,in:RoundedRectangle(cornerRadius:16,style:.continuous))

            if busy && destination == nil {
                if let check = browser.activeResolutionCheck {
                    VStack(spacing:6) {
                        Text("Verifying \(check.title)…").font(.subheadline.weight(.semibold))
                        Text("Complete the check if prompted. Link preparation will continue automatically.")
                            .font(.footnote).foregroundStyle(.secondary)
                            .multilineTextAlignment(.center)
                            .fixedSize(horizontal:false,vertical:true)
                        SeedVerificationView(page:check.page).id(ObjectIdentifier(check.page))
                            .frame(maxWidth:.infinity).frame(height:260)
                            .clipShape(RoundedRectangle(cornerRadius:14,style:.continuous))
                    }
                } else {
                    HStack(spacing:10) {
                        ProgressView()
                        Text("Preparing link…").font(.subheadline).foregroundStyle(.secondary)
                    }
                    .frame(maxWidth:.infinity,minHeight:52)
                }
            }

            if !message.isEmpty {
                Text(message)
                    .font(.footnote)
                    .foregroundStyle(.red)
                    .frame(maxWidth:.infinity,alignment:.leading)
                    .fixedSize(horizontal:false,vertical:true)
                    .padding(12)
                    .background(Color.red.opacity(0.12),in:RoundedRectangle(cornerRadius:14,style:.continuous))
            }

            if !link.isEmpty {
                if link.lowercased().hasPrefix("magnet:?") {
                    let working = destination != nil && busy
                    let done = saved
                    VStack(spacing:10) {
                        Picker("Cloud",selection:$selectedProvider) {
                            ForEach(Provider.allCases) { p in
                                Text(p.name).tag(p)
                            }
                        }
                        .pickerStyle(.segmented)
                        .disabled(busy || saved)

                        Button { Task { await save(selectedProvider) } } label: {
                            HStack(spacing:8) {
                                if working {
                                    ProgressView().tint(.white)
                                } else {
                                    Image(systemName:done ? "checkmark.circle.fill" : "icloud.and.arrow.down")
                                        .contentTransition(.symbolEffect(.replace))
                                }
                                Text(done
                                    ? (duplicate ? "Already in \((destination ?? selectedProvider).name)" : "Sent to \((destination ?? selectedProvider).name)")
                                    : (working ? "Saving…" : "Save to Cloud"))
                                    .lineLimit(1).minimumScaleFactor(0.85)
                            }
                            .font(.headline)
                            .foregroundStyle(.white)
                            .frame(maxWidth:.infinity,minHeight:50)
                            .background(done ? Color.green : Color.accentColor,in:Capsule())
                            .contentShape(Capsule())
                        }
                        .buttonStyle(.plain)
                        .glassEffect(.regular.interactive(),in:.capsule)
                        .disabled(busy || saved)
                        .animation(reduceMotion ? nil : Motion.success,value:done)
                    }
                }

                VStack(spacing:0) {
                    Button {
                        UIPasteboard.general.string = link
                        copied = true
                    } label: {
                        HStack(spacing:10) {
                            Image(systemName:copied ? "checkmark" : "doc.on.doc")
                                .frame(width:22)
                                .foregroundStyle(copied ? Color.green : Color.primary)
                                .contentTransition(.symbolEffect(.replace))
                            Text(copied ? "Link Copied" : "Copy Link")
                                .foregroundStyle(copied ? Color.green : Color.primary)
                            Spacer()
                        }
                        .font(.body)
                        .padding(.horizontal,16)
                        .frame(minHeight:48)
                        .contentShape(Rectangle())
                    }
                    .buttonStyle(.plain)
                    .animation(reduceMotion ? nil : Motion.symbol,value:copied)

                    Divider().padding(.leading,16)

                    ShareLink(item:link) {
                        HStack(spacing:10) {
                            Image(systemName:"square.and.arrow.up")
                                .frame(width:22)
                            Text("Share…")
                            Spacer()
                        }
                        .font(.body)
                        .foregroundStyle(Color.primary)
                        .padding(.horizontal,16)
                        .frame(minHeight:48)
                        .contentShape(Rectangle())
                    }
                    .buttonStyle(.plain)
                }
                .background(SheetSurface.row,in:RoundedRectangle(cornerRadius:16,style:.continuous))
            }
        }
        .padding(.horizontal,18).padding(.bottom,18)
    }
    func save(_ p:Provider) async {
        guard !busy && !saved else { return }
        message = ""
        destination = p
        busy = true
        defer { busy = false }
        do {
            let before = library.receipts.session(for:p)
            let auth = try await Engine.call(p.base+"auth-status")
            let session = auth.str("session")
            guard !session.isEmpty else { throw Failure("Sign in to Cloud first.") }
            guard before == library.receipts.session(for:p) || library.receipts.session(for:p) == session else {
                throw Failure("The Cloud account changed. Check the account and try again.")
            }
            library.receipts.activate(p,session:session)
            let key = p.rawValue + ":" + session
            let operation = operations[key] ?? UUID().uuidString
            operations[key] = operation
            var body:Object = ["cloudSession":session,"magnet":link,"title":release.name,"operationId":operation]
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
            let receipt = try await Engine.call(p.base+"offline-add",post:body)
            guard library.receipts.session(for:p) == session else {
                throw Failure("The Cloud account changed. Check Cloud before trying again.")
            }
            switch CloudReceipt(receipt,session:session,operation:operation) {
            case .confirmed: duplicate = false
            case .duplicate: duplicate = true
            case .pending: throw Failure("Save pending. Check Cloud for confirmation.")
            case .unknown: throw Failure("Save unconfirmed. Check Cloud before trying again.")
            case .rejected:
                operations[key] = nil
                let reason = receipt.str("error")
                throw Failure(reason.isEmpty ? "Cloud rejected this save." : reason)
            }
            withAnimation(reduceMotion ? nil : Motion.success) { saved = true }
            onSaved(p,session)
        } catch {
            destination = nil
            message = error.localizedDescription
        }
    }
}
