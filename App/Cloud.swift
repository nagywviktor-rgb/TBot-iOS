import SwiftUI
import CoreImage.CIFilterBuiltins

extension CloudFile {
    @MainActor private static let sizes = WorkQueue(limit:2)
    @MainActor private static let artwork = WorkQueue(limit:3)

    @MainActor func findArtwork() async -> CloudArt? {
        guard await Self.artwork.acquire() else { return nil }
        defer { Self.artwork.release() }
        guard !Task.isCancelled, needsArtwork else { return nil }
        var params = ["name":name,"cloud":provider.rawValue,"cloudSession":session]
        params["item"] = id
        if provider == .yun && folder { params["folder"] = id }
        if !hash.isEmpty { params["hash"] = hash }
        var partial:CloudArt?
        for attempt in 0..<3 {
            if attempt > 0 {
                do { try await Task.sleep(for:.seconds(attempt)) } catch { return nil }
            }
            guard !Task.isCancelled else { return nil }
            guard let result = try? await Engine.call("/api/115/poster",params) else { continue }
            let path = result.str("posterPath")
            let art = CloudArt(title:result.str("title"),poster:path,
                               mediaType:result.str("mediaType"),mediaID:result.str("id"),
                               imageKey:result["cloudPosterKey"] as? String)
            if !artURL(path).isEmpty { return art }
            if !art.title.isEmpty { partial = art }
            if result["retryable"] as? Bool != true { break }
        }
        guard !Task.isCancelled, release.tv || !release.years.isEmpty || release.title != name,
              let data = try? await Engine.call("/api/suggestions",["q":release.title,"envelope":"1"]) else { return partial }
        let rows = data.rows("results")
        if let art = release.fallback(rows) { return art }
        // A translated title can collide with an original title. Check both
        // leading movies for an undated disc release before choosing either.
        if release.years.isEmpty, !release.tv,
           name.range(of:#"(?i)blu[ .-]?ray|remux|uhd"#,options:.regularExpression) != nil {
            let films = release.candidates(rows).filter { CloudArt.candidate($0)?.mediaType == "movie" }
            guard films.count >= 2, CloudRelease.score(films[1]) > 0,
                  films.count == 2 || CloudRelease.score(films[1]) > 2 * CloudRelease.score(films[2]) else { return partial }
            var exact = [CloudArt]()
            for film in films.prefix(2) {
                guard !Task.isCancelled, let number = Int(film.str("id")), number > 0,
                      let detail = try? await Engine.call("/api/discovery/title/movie/\(number)"),
                      !detail.str("originalTitle").isEmpty else { return partial }
                if release.matchesTitle(detail.str("originalTitle")), let art = CloudArt.candidate(film) { exact.append(art) }
            }
            if exact.count == 1 { return exact[0] }
        }
        return partial
    }

    @MainActor func fetchSize() async {
        guard size == nil, !sizeFailed, !loadingSize else { return }
        guard folder, !id.isEmpty, !session.isEmpty else { sizeFailed = true; return }
        guard await Self.sizes.acquire() else { return }
        defer { Self.sizes.release() }
        guard !loadingSize, size == nil, !Task.isCancelled else { return }
        loadingSize = true
        defer { loadingSize = false }
        if let data = try? await Engine.call(provider.base+"folder-size",["cid":id]),
           data.str("session") == session, let total = Int64(data.str("size")), total >= 0 {
            size = total
        } else if !Task.isCancelled { sizeFailed = true }
    }
}

struct CloudProviderPicker: View {
    @Binding var provider: Provider
    let controls: CloudControls
    let iconOnly: Bool
    @State private var showingCapacity = false

    var body: some View {
        Group {
            if controls.signedIn {
                Button { showingCapacity = true } label: { providerLabel }
                    .popover(isPresented:$showingCapacity,arrowEdge:.bottom) {
                        VStack(alignment:.leading,spacing:0) {
                            ForEach(Provider.allCases) { option in
                                Button {
                                    showingCapacity = false
                                    provider = option
                                } label: {
                                    HStack(spacing:8) {
                                        Image(systemName:"checkmark").font(.body.weight(.semibold))
                                            .opacity(option == provider ? 1 : 0)
                                            .accessibilityHidden(true)
                                        Text(option.name)
                                    }
                                    .frame(maxWidth:.infinity,minHeight:44,alignment:.leading)
                                    .contentShape(Rectangle())
                                }
                                .buttonStyle(.plain)
                                .accessibilityAddTraits(option == provider ? .isSelected : [])
                            }
                            Divider().padding(.top,6)
                            CapacityRing(capacity:controls.capacity)
                                .padding(.vertical,16)
                        }
                        .padding(.horizontal,18).padding(.top,8)
                        .frame(width:246)
                        .presentationCompactAdaptation(.popover)
                    }
            } else {
                Menu {
                    Picker("Storage",selection:$provider) {
                        ForEach(Provider.allCases) { p in Text(p.name).tag(p) }
                    }
                    Button("Sign In",systemImage:"person.crop.circle") { controls.login = provider }
                } label: { providerLabel }
            }
        }
        .accessibilityLabel("\(provider.name) Cloud storage")
        .onChange(of:controls.signedIn) { _,_ in showingCapacity = false }
    }

    private var providerLabel: some View {
        HStack(spacing:5) {
            Image(systemName:controls.signedIn ? "checkmark.icloud.fill" : "icloud")
                .font(.title3)
                .foregroundStyle(controls.signedIn ? Color.green : Color.secondary)
            if !iconOnly {
                Text(provider.name).font(.subheadline.weight(.semibold))
                    .lineLimit(1).minimumScaleFactor(0.72)
                    .transition(.opacity)
            }
            Image(systemName:"chevron.up.chevron.down").font(.caption2.bold())
        }
        .padding(.horizontal,10)
        .frame(maxWidth:.infinity,minHeight:AppLayout.actionHeight)
        .contentShape(Capsule())
    }
}

private struct CapacityRing: View {
    let capacity: CloudCapacity
    @Environment(\.accessibilityReduceMotion) private var reduced
    @State private var drawn = false

    var body: some View {
        switch capacity {
        case .checking:
            ProgressView("Checking storage…").font(.subheadline)
                .frame(maxWidth:.infinity,minHeight:54)
        case .unavailable:
            Label("Storage unavailable",systemImage:"icloud.slash")
                .font(.subheadline).foregroundStyle(.secondary).frame(minHeight:54)
        case let .available(fraction,remaining,total):
            HStack(spacing:14) {
                ZStack {
                    Circle().stroke(Color(uiColor:.tertiarySystemFill),lineWidth:5)
                    Circle().trim(from:0,to:drawn || reduced ? CGFloat(fraction) : 0)
                        .stroke(Color.blue,lineWidth:5)
                        .rotationEffect(.degrees(-90))
                        .onAppear { withAnimation(reduced ? nil : Motion.success) { drawn = true } }
                        .onDisappear { drawn = false }
                    Image(systemName:"icloud.fill").font(.title3).foregroundStyle(.blue)
                }
                .frame(width:48,height:48).padding(3)
                VStack(alignment:.leading,spacing:3) {
                    HStack(alignment:.firstTextBaseline,spacing:4) {
                        Text(fraction,format:.percent.precision(.fractionLength(0...1)))
                            .font(.title2.bold()).monospacedDigit()
                        Text("free").font(.subheadline.weight(.medium))
                    }
                    Text("\(remaining) left").font(.subheadline).foregroundStyle(.secondary)
                }
                .fixedSize(horizontal:false,vertical:true)
            }
            .accessibilityElement(children:.ignore)
            .accessibilityLabel("Cloud storage")
            .accessibilityValue("\(remaining) free of \(total)")
        }
    }
}

private struct CloudSkeleton: View {
    var body: some View {
        VStack(spacing:12) {
            ForEach(0..<6,id:\.self) { _ in
                HStack(spacing:14) {
                    RoundedRectangle(cornerRadius:12).frame(width:76,height:112)
                    VStack(alignment:.leading,spacing:10) {
                        Capsule().frame(height:14)
                        Capsule().frame(width:80,height:10)
                    }
                    .padding(.trailing,32)
                }
                .padding(12)
                .background(Color(uiColor:.secondarySystemGroupedBackground),in:.rect(cornerRadius:AppLayout.cardRadius))
            }
        }
        .modifier(Skeleton())
        .padding(.horizontal,AppLayout.margin).padding(.vertical,8)
        .accessibilityElement(children:.ignore)
        .accessibilityLabel("Loading Cloud")
    }
}

// Parse filenames and group series once per listing, outside the view update.
private struct CloudListing {
    let id = UUID()
    let items: [CloudFile]
    let groups: [CloudGroup]

    init(_ files:[CloudFile] = []) {
        items = files
        groups = CloudGroup.collect(files)
    }

    static func fetch(_ provider:Provider,session:String) async throws -> CloudListing {
        let result = try await Engine.call(provider.base+"yun-list",["readOnly":"1"])
        guard !session.isEmpty, result.str("session") == session else {
            throw Failure("The Cloud account changed. Refresh to continue.",status:409)
        }
        if provider == .guangya && result["complete"] as? Bool != true {
            throw Failure("Guangyapan returned a partial listing. Refresh Cloud before making changes.")
        }
        let cached = await CloudArtCache.shared.snapshot()
        try Task.checkCancellation()
        let files = try result.rows("items").map { row in
            try Task.checkCancellation()
            return CloudFile(row,provider:provider,listing:result,art:cached)
        }
        return CloudListing(files)
    }

    // Filtering reads only immutable names, never the live size/artwork fields.
    func matching(_ term:String) async throws -> [CloudGroup] {
        try groups.filter {
            try Task.checkCancellation()
            return $0.matches(term)
        }
    }

    func removing(_ key:String) async -> CloudListing {
        CloudListing(items.filter { $0.key != key })
    }
}

struct Cloud: View {
    @Environment(Library.self) private var library
    @State private var activeSession = ""
    @Binding var provider: Provider
    @Bindable var controls: CloudControls
    let editing: Bool
    let goBack: () -> Void
    @Environment(\.layoutDirection) private var direction
    @Environment(\.accessibilityReduceMotion) private var reduced
    @State private var listing = CloudListing()
    private var items: [CloudFile] { listing.items }
    @State private var filtered: (id:UUID,term:String,groups:[CloudGroup])?
    @State private var busy = true
    @State private var message = ""
    @State private var info: CloudFile?
    @State private var deletedKey: String?
    @State private var requestID = UUID()

    var body: some View {
        let waiting = busy && items.isEmpty
        let term = controls.filter.trimmingCharacters(in:.whitespacesAndNewlines)
        // Keep the current list mounted until its replacement is ready.
        let hasFilter = !term.isEmpty && filtered?.id == listing.id && filtered?.term == term
        let groups = term.isEmpty ? listing.groups : (hasFilter ? (filtered?.groups ?? []) : [])
        return ScrollView {
            if controls.signedIn, case let .available(_,remaining,total) = controls.capacity {
                Label("\(remaining) free of \(total)",systemImage:"internaldrive")
                    .font(.footnote.monospacedDigit()).foregroundStyle(.secondary)
                    .frame(maxWidth:.infinity,alignment:.leading).padding(.horizontal,20)
            }
            if !message.isEmpty && !items.isEmpty {
                HStack {
                    Label("Refresh failed. Showing previous files.",systemImage:"exclamationmark.triangle")
                    Spacer()
                    if controls.signedIn {
                        Button("Retry") { Task { await load(provider) } }
                    } else {
                        Button("Sign In") { controls.login = provider }
                    }
                }
                .font(.subheadline).padding().background(.regularMaterial)
            }
            if waiting {
                CloudSkeleton()
            } else {
                LazyVStack(spacing:12) {
                    ForEach(groups) { group in
                        CloudCard(group:group,info:$info).id(group.first.key)
                            .transition(reduced ? .opacity : .opacity.combined(with:.scale(scale:0.95)))
                    }
                }.padding(.horizontal,AppLayout.margin).padding(.vertical,8)
            }
        }
        .animation(reduced ? nil : Motion.fade,value:waiting)
        .id(provider)
        .modifier(BrowseControls(compact:$controls.compact,enabled:!editing && controls.filter.isEmpty && !items.isEmpty))
        .background(Color(uiColor:.systemGroupedBackground))
        .overlay {
            if waiting { EmptyView() }
            else if !message.isEmpty && items.isEmpty {
                ContentUnavailableView {
                    Label("Cloud Unavailable",systemImage:"icloud.slash")
                } description: { Text(message) } actions: {
                    Button("Try Again") { Task { await load(provider) } }
                    if !controls.signedIn { Button("Sign In to \(provider.name)") { controls.login = provider }.buttonStyle(.glassProminent) }
                }
            } else if items.isEmpty {
                ContentUnavailableView {
                    Label("No Saved Files",systemImage:"icloud")
                } description: { Text("Items saved to \(provider.name) will appear here.") }
                actions: { Button("Back to Titles",action:goBack).buttonStyle(.glass) }
            } else if !term.isEmpty && !hasFilter { ProgressView("Filtering…") }
            else if groups.isEmpty && hasFilter {
                ContentUnavailableView {
                    Label("No Matching Files",systemImage:"magnifyingglass")
                } description: { Text("Try another name or episode number.") }
                actions: { Button("Clear Filter") { controls.filter = "" } }
            }
        }
        .task(id:listing.id.uuidString + term) { [listing] in
            guard !term.isEmpty else { filtered = nil; return }
            guard let matches = try? await listing.matching(term), !Task.isCancelled else { return }
            guard controls.filter.trimmingCharacters(in:.whitespacesAndNewlines) == term else { return }
            filtered = (listing.id,term,matches)
        }
        .navigationTitle("Cloud").navigationBarTitleDisplayMode(.inline)
        .toolbar(.hidden,for:.navigationBar)
        .scrollDismissesKeyboard(.immediately)
        .contentMargins(.top,26,for:.scrollContent)
        .contentMargins(.bottom, 74, for:.scrollContent)
        .safeAreaInset(edge:.top,spacing:0) {
            BrowseHeader(compact:controls.compact) {
                Button("Back",systemImage:"chevron.backward",action:goBack)
            } heading: { Text("Cloud") } trailing: {
                Button { Task { await load(provider) } } label: {
                    if busy { ProgressView() } else { Image(systemName:"arrow.clockwise") }
                }.accessibilityLabel("Refresh Cloud").disabled(busy)
            }
        }
        .accessibilityAction(.escape,goBack)
        .gesture(CloudBackSwipe(rightToLeft:direction == .rightToLeft,goBack:goBack))
        .sensoryFeedback(.selection,trigger:provider)
        .task(id:provider) {
            controls.compact = false
            controls.filter = ""
            withAnimation(reduced ? nil : Motion.fade) { listing = CloudListing() }
            controls.signedIn = false
            activeSession = ""
            await load(provider)
        }
        .refreshable { await load(provider) }
        .task(id: controls.signedIn ? activeSession + requestID.uuidString : nil) {
            guard controls.signedIn, !activeSession.isEmpty else { return }
            let p = provider, current = requestID
            let response = try? await Engine.call(p.base+"storage")
            guard !Task.isCancelled, current == requestID, provider == p else { return }
            controls.capacity = CloudCapacity(response?.str("session") == activeSession ? response : nil)
        }
        .tbotSheet(item:$controls.login) { requested in
            CloudLogin(provider:requested) {
                // A poll can finish after the sheet was dismissed. Recheck
                // the actual account and never publish the old poll's data.
                guard requested == provider else { return }
                Task { await load(requested) }
            }
        }
        .tbotSheet(item:$info,onDismiss:{
            guard let key = deletedKey else { return }
            deletedKey = nil
            Task {
                let current = listing
                let updated = await current.removing(key)
                guard current.id == listing.id else { return }
                withAnimation(reduced ? nil : Motion.disclosure) { listing = updated }
            }
        }) { file in
            FileInfo(file:file,stale:!message.isEmpty || busy) {
                deletedKey = file.key
                Task { await CloudArtCache.shared.store(nil,for:file.key) }
            }
        }
    }

    private func selectedAccountChanged(_ p:Provider,session:String) {
        activeSession = session
        info = nil
        filtered = nil
        controls.filter = ""
        library.receipts.activate(p,session:session)
    }

    func load(_ p:Provider) async {
        guard provider == p else { return }
        let id = UUID()
        requestID = id
        controls.capacity = .checking
        message = ""
        busy = true
        defer { if id == requestID { busy = false } }
        var authenticated = false
        do {
            let auth = try await Engine.call(p.base+"auth-status")
            guard !Task.isCancelled, id == requestID, provider == p else { return }
            let session = auth.str("session")
            guard !session.isEmpty else { throw Failure("Sign in to Cloud again.",status:401) }
            if activeSession != session {
                listing = CloudListing()
                selectedAccountChanged(p,session:session)
            }
            authenticated = true
            controls.signedIn = true
            let updated = try await CloudListing.fetch(p,session:session)
            try Task.checkCancellation()
            if id == requestID && provider == p {
                listing = updated
            }
        } catch is CancellationError {
            return
        } catch {
            if !Task.isCancelled && id == requestID && provider == p {
                let issue = error as? Failure
                if issue?.status == 401 || issue?.status == 409 ||
                    (!authenticated && issue?.status == 200) ||
                    (issue?.session != nil && issue?.session != activeSession) {
                    listing = CloudListing()
                    selectedAccountChanged(p,session:"")
                    authenticated = false
                }
                controls.signedIn = authenticated
                message = error.localizedDescription
            }
        }
    }
}

private struct CloudThumbnail: View {
    let file: CloudFile
    @Environment(\.accessibilityReduceMotion) private var reduced
    @State private var loaded: (id:String, image:UIImage)?
    private var identity:String { [file.key,file.imageKey ?? "",file.posterPath].joined(separator:"|") }
    var body: some View {
        ZStack {
            if let loaded, loaded.id == identity {
                Image(uiImage:loaded.image).resizable().scaledToFill()
            } else {
                Image(systemName:file.folder ? "folder.fill" : "film").font(.title2).foregroundStyle(.secondary)
            }
        }
        .animation(reduced ? nil : Motion.artwork,value:loaded?.id == identity)
        .task(id:identity) {
            let current = identity
            guard loaded?.id != current, let image = await thumbnail(key:file.imageKey,path:file.posterPath),
                  !Task.isCancelled, current == identity else { return }
            loaded = (current,image)
        }
    }

    private func thumbnail(key:String?,path:String) async -> UIImage? {
        if let key, let result = try? await Engine.call("/api/115/poster-image",["key":key]),
           let image = try? await ArtworkLoader.shared.cloudImage(result.str("image")) { return image }
        let relative = path.replacingOccurrences(of:#"^https://image\.tmdb\.org/t/p/(?:w\d+|original)/"#,with:"/",options:.regularExpression)
        guard relative.hasPrefix("/") else { return nil }
        for size in ["w342","w185"] {
            guard !Task.isCancelled, let url = URL(string:artURL(relative,size:size)) else { return nil }
            if let image = try? await ArtworkLoader.shared.image(at:url,pixels:360,timeout:8,
                                                                cachePolicy:.returnCacheDataElseLoad) { return image }
        }
        return nil
    }
}

private struct PosterPicker: View {
    let files: [CloudFile]
    @Environment(\.dismiss) private var dismiss
    @State private var query: String
    @State private var titles = [Title]()
    @State private var searching = true
    @State private var saving = false
    @State private var saveFailed = false
    init(files:[CloudFile]) {
        self.files = files
        _query = State(initialValue:files.first?.release.title ?? "")
    }
    var body: some View {
        NavigationStack {
            List(titles) { title in
                Button {
                    Task {
                        guard !saving else { return }
                        saving = true
                        defer { saving = false }
                        let art = CloudArt(title:title.name,poster:title.poster,mediaType:title.media,
                                           mediaID:title.tmdbID.map { String($0) },selected:true)
                        do { try await CloudArtCache.shared.choose(art,for:files.map(\.key)) }
                        catch { saveFailed = true; return }
                        for item in files {
                            item.needsArtwork = false
                            item.imageKey = nil
                            item.posterPath = title.poster
                        }
                        dismiss()
                    }
                } label: {
                    HStack(spacing:12) {
                        Artwork(url:URL(string:title.poster),pixels:270) { phase in
                            if let image = phase.image { image.resizable().scaledToFill() }
                            else { Color.secondary.opacity(0.1) }
                        }.frame(width:58,height:87).clippedSurface(.rect(cornerRadius:8))
                        VStack(alignment:.leading,spacing:4) {
                            Text(title.name).font(.headline)
                            Text(title.caption).font(.subheadline).foregroundStyle(.secondary)
                        }
                    }
                }.buttonStyle(.plain)
            }
            .overlay {
                if searching { ProgressView() }
                else if titles.isEmpty { ContentUnavailableView.search(text:query) }
            }
            .disabled(saving)
            .alert("Couldn’t save this poster. Try again.",isPresented:$saveFailed) { Button("OK") {} }
            .searchable(text:$query,prompt:"Movie or TV show")
            .navigationTitle("Choose Poster").navigationBarTitleDisplayMode(.inline)
            .toolbar { ToolbarItem(placement:.cancellationAction) { Close() } }
            .task(id:query) {
                titles = []
                let term = query.trimmingCharacters(in:.whitespacesAndNewlines)
                searching = !term.isEmpty
                guard searching else { return }
                do { try await Task.sleep(for:.milliseconds(300)) } catch { return }
                let result = try? await Engine.call("/api/suggestions",["q":term,"envelope":"1"])
                guard !Task.isCancelled else { return }
                titles = Catalog.unique((result?.rows("results") ?? []).compactMap(Title.tmdb)).filter { !$0.poster.isEmpty }
                searching = false
            }
        }
    }
}

private struct CloudCard: View {
    @Environment(\.accessibilityReduceMotion) private var reduced
    let group: CloudGroup
    @Binding var info: CloudFile?
    @State private var expanded = false
    @State private var choosingPoster = false
    private var file: CloudFile { group.first }
    private var multiple: Bool { group.files.count > 1 }
    private struct GroupWork:Equatable {
        let ids:[ObjectIdentifier]
        let expanded:Bool
    }
    private var work:GroupWork { GroupWork(ids:group.fileIDs,expanded:expanded) }
    private var artwork: CloudFile {
        group.files.first { $0.imageKey != nil } ?? group.files.first { !$0.posterPath.isEmpty } ?? file
    }
    var body: some View {
        VStack(spacing:12) {
            Button {
                if multiple { toggleGroup() } else { info = file }
            } label: {
                HStack(spacing:14) {
                    CloudThumbnail(file:artwork)
                        .frame(width:76,height:112).background(.quaternary).clippedSurface(.rect(cornerRadius:12))
                    VStack(alignment:.leading,spacing:7) {
                        Text(file.displayName).font(.headline).lineLimit(3)
                        Text(group.bytesForDisplay(expanded:expanded)).font(.subheadline.monospacedDigit()).foregroundStyle(.secondary)
                        if multiple {
                            Label(group.summary,systemImage:"rectangle.stack").font(.subheadline).foregroundStyle(.tint)
                        } else if let ep = file.episode {
                            Text(ep).font(.caption.monospacedDigit()).foregroundStyle(.secondary)
                        }
                    }.frame(maxWidth:.infinity,alignment:.leading)
                    Image(systemName:"chevron.right").font(.caption.bold()).foregroundStyle(.tertiary)
                        .rotationEffect(.degrees(multiple && expanded ? 90 : 0))
                }.contentShape(Rectangle())
            }.buttonStyle(.plain)
            .contextMenu {
                if multiple {
                    Button(expanded ? "Collapse" : "Show " + group.summary,systemImage:"rectangle.stack",action:toggleGroup)
                } else { fileMenu(file) }
                Button("Choose Poster",systemImage:"photo") { choosingPoster = true }
            }
            if expanded && multiple {
                let sections = group.sections
                ForEach(sections) { section in
                    VStack(spacing:12) {
                        Divider()
                        if let season = section.seasonLabel {
                            let heading = VStack(alignment:.leading,spacing:3) {
                                Text(season).font(.subheadline.bold())
                                Text("\(section.countLabel) · \(section.bytes)")
                                    .font(.caption.monospacedDigit()).foregroundStyle(.secondary)
                            }.frame(maxWidth:.infinity,alignment:.leading)
                            if section.rows.count > 1 && sections.count > 1 {
                                DisclosureGroup { episodes(section.rows) } label: { heading }
                            } else {
                                heading
                                episodes(section.rows)
                            }
                        } else {
                            episodes(section.rows)
                        }
                    }
                }
            }
        }
        .padding(12).background(Color(uiColor:.secondarySystemGroupedBackground),in:.rect(cornerRadius:AppLayout.cardRadius))
        .sensoryFeedback(.selection,trigger:expanded)
        .tbotSheet(isPresented:$choosingPoster) { PosterPicker(files:group.files) }
        .task(id:work) {
            do { try await Task.sleep(for:.milliseconds(120)) } catch { return }
            for row in group.files.prefix(expanded ? group.files.count : 1) {
                guard !Task.isCancelled else { return }
                await row.fetchSize()
            }
        }
        .task(id:work) {
            do { try await Task.sleep(for:.milliseconds(220)) } catch { return }
            // Only the representative thumbnail is displayed when collapsed.
            let candidates = expanded ? group.files : [artwork]
            for item in candidates where item.needsArtwork {
                guard !Task.isCancelled else { return }
                if let art = await item.findArtwork(), !Task.isCancelled, item.needsArtwork {
                    if !art.poster.isEmpty || item.posterPath.isEmpty {
                        item.needsArtwork = art.poster.isEmpty
                        item.imageKey = art.imageKey
                        item.posterPath = art.poster
                        await CloudArtCache.shared.store(art,for:item.key)
                    }
                }
            }
        }
    }
    private func toggleGroup() {
        withAnimation(reduced ? nil : Motion.disclosure) { expanded.toggle() }
    }
    private func episodes(_ rows:[CloudFile]) -> some View {
        ForEach(Array(rows.enumerated()),id:\.element.key) { index,row in
            itemButton(row)
                .transition(reduced ? AnyTransition.opacity : .asymmetric(
                    insertion:.opacity.combined(with:.offset(y:-6))
                        .animation(Motion.disclosure.delay(Double(min(index,4)) * 0.035)),
                    removal:.opacity))
        }
    }
    private func itemButton(_ row:CloudFile) -> some View {
        Button { info = row } label: {
            HStack {
                VStack(alignment:.leading,spacing:4) {
                    if let label = row.episode { Text(label).font(.subheadline.bold().monospacedDigit()) }
                    Text(row.name).lineLimit(2).font(.caption).foregroundStyle(.secondary)
                }
                Spacer()
                Text(row.bytes).font(.caption).foregroundStyle(.secondary)
            }.frame(minHeight:44).contentShape(Rectangle())
        }.buttonStyle(.plain).contextMenu { fileMenu(row) }
    }
    @ViewBuilder private func fileMenu(_ row:CloudFile) -> some View {
        Button(row.folder ? "Folder Info" : "File Info",systemImage:"info.circle") { info = row }
        ShareLink(item:row.name) { Label("Share Name",systemImage:"square.and.arrow.up") }
    }
}

private struct FileInfo: View {
    let file: CloudFile
    let stale: Bool
    let onDeleted: () -> Void
    @Environment(\.dismiss) private var dismiss
    @State private var confirm = false
    @State private var deleting = false
    @State private var error = ""

    private var action: String { file.folder ? "Delete Folder" : "Delete File" }
    var body: some View {
        NavigationStack {
            List {
                Section {
                    VStack(alignment:.leading,spacing:8) {
                        Label(file.displayName,systemImage:file.folder ? "folder" : "doc")
                            .font(.headline)
                        if file.displayName != file.name {
                            Text(file.name).font(.subheadline).foregroundStyle(.secondary)
                                .fixedSize(horizontal:false,vertical:true)
                        }
                    }.textSelection(.enabled).padding(.vertical,4)
                    LabeledContent("Storage",value:file.provider.name)
                    LabeledContent("Size",value:file.bytes)
                }.listRowBackground(SheetSurface.row)
                Section {
                    Button(role:.destructive) { confirm = true } label: {
                        if deleting { ProgressView("Moving to Recycle Bin…") }
                        else { Label(action,systemImage:"trash") }
                    }
                    .disabled(deleting || stale || file.deleteBody == nil)
                    .confirmationDialog("\(action)?",isPresented:$confirm,titleVisibility:.visible) {
                        Button(action,role:.destructive) { Task { await remove() } }
                        Button("Cancel",role:.cancel) {}
                    } message: {
                        Text(file.folder
                            ? "Move “\(file.name)” and everything inside it to the \(file.provider.name) Recycle Bin?"
                            : "Move “\(file.name)” to the \(file.provider.name) Recycle Bin?")
                    }
                } footer: {
                    if !error.isEmpty { Text(error).foregroundStyle(.red) }
                    else if stale || file.deleteBody == nil { Text("Refresh Cloud before deleting this item.") }
                }.listRowBackground(SheetSurface.row)
            }
            .navigationTitle(file.folder ? "Folder Info" : "File Info").navigationBarTitleDisplayMode(.inline)
            .toolbar { Close().disabled(deleting) }
            .task { await file.fetchSize() }
        }
        .interactiveDismissDisabled(deleting)
        .presentationDetents([.medium,.large])
        .sensoryFeedback(.error,trigger:error) { _,message in !message.isEmpty }
    }

    private func remove() async {
        guard !deleting, let body = file.deleteBody else { return }
        deleting = true
        defer { deleting = false }
        error = ""
        do {
            let result = try await Engine.call(file.provider.base+"delete",post:body)
            let receipt = CloudReceipt(result,session:file.session)
            if receipt == .pending { throw Failure("Deletion pending. Refresh Cloud to check.") }
            guard receipt == .confirmed else {
                throw Failure("Deletion wasn’t confirmed. Refresh Cloud to check.")
            }
            onDeleted()
            dismiss()
        } catch { self.error = error.localizedDescription }
    }
}

private enum LoginCode {
    static func render(_ value:String) async throws -> UIImage {
        guard !value.isEmpty else { throw Failure("No sign-in code returned.") }
        let filter = CIFilter.qrCodeGenerator()
        filter.message = Data(value.utf8)
        guard let image = filter.outputImage,let render = CIContext().createCGImage(image,from:image.extent) else {
            throw Failure("Unable to draw code.")
        }
        return UIImage(cgImage:render)
    }
}

struct CloudLogin: View {
    let provider: Provider
    let reconcile: () -> Void
    @Environment(\.dismiss) var dismiss
    @State private var qr: UIImage?
    @State private var timer:ClosedRange<Date>?
    @State private var scanned = false
    @State private var message = ""
    @State private var attempt = 0
    var body: some View {
        NavigationStack {
            ScrollView {
                VStack(spacing:18) {
                    if let qr, let timer {
                        Image(uiImage:qr).interpolation(.none).resizable().scaledToFit()
                            .frame(maxWidth:238).padding(20).background(.white,in:.rect(cornerRadius:18))
                            .accessibilityLabel("Sign-in QR code")
                        Label(scanned ? "Waiting for confirmation" : "Waiting for scan",
                              systemImage:scanned ? "checkmark.circle" : "qrcode.viewfinder")
                            .font(.headline)
                        Text(scanned ? "Confirm sign-in on the other device." :
                             "Scan with \(provider.name) on another device, then confirm sign-in.")
                            .foregroundStyle(.secondary)
                        HStack(spacing:5) {
                            Text(provider == .guangya ? "Code expires in" : "Sign-in window ends in")
                            Text(timerInterval:timer,countsDown:true).monospacedDigit().fixedSize()
                        }.font(.subheadline)
                    } else if message.isEmpty {
                        ProgressView("Requesting code…")
                    } else {
                        Label(message,systemImage:"exclamationmark.triangle").foregroundStyle(.secondary)
                        Button("New Code") { attempt += 1 }.buttonStyle(.glassProminent)
                    }
                }
                .frame(maxWidth:.infinity).padding().multilineTextAlignment(.center)
            }
            .navigationTitle("Sign in to \(provider.name)").navigationBarTitleDisplayMode(.inline)
            .toolbar { Close() }
            .task(id:attempt) { [attempt] in await signIn(attempt) }
        }
    }
    func signIn(_ expected:Int) async {
        qr = nil
        timer = nil
        scanned = false
        message = ""
        do {
            let token = try await Engine.call(provider.base+"qr/token")
            guard !Task.isCancelled, expected == attempt else { return }
            let image = try await LoginCode.render(token.str("qrcodeUrl"))
            guard !Task.isCancelled, expected == attempt else { return }
            let start = Date()
            let end = SignInWindow.deadline(provider:provider,time:token.str("time"),now:start)
            guard end > start else { throw Failure("Sign-in code expired.") }
            timer = start...end
            qr = image
            let query = ["uid":token.str("uid"),"time":token.str("time"),"sign":token.str("sign")]
            while end > Date() {
                try await Task.sleep(for:.seconds(max(0,min(2,end.timeIntervalSinceNow))))
                guard !Task.isCancelled, expected == attempt else { return }
                let state:Object
                do {
                    state = try await Engine.call(provider.base+"qr/status",query)
                } catch {
                    // The device may have persisted a session before the poll failed.
                    reconcile()
                    throw error
                }
                if state["authenticated"] as? Bool == true {
                    reconcile()
                    if !Task.isCancelled && expected == attempt { dismiss() }
                    return
                }
                guard !Task.isCancelled, expected == attempt else { return }
                if state.str("status") == "1" { scanned = true }
                if state.str("status").hasPrefix("-") {
                    if !state.str("msg").isEmpty { throw Failure(state.str("msg")) }
                    break
                }
            }
            throw Failure("Sign-in code expired.")
        } catch {
            guard !Task.isCancelled, expected == attempt else { return }
            qr = nil
            message = error.localizedDescription
        }
    }
}
