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
        VStack(spacing:24) {
            ForEach(0..<6,id:\.self) { _ in
                HStack(spacing:12) {
                    RoundedRectangle(cornerRadius:8).frame(width:52,height:78)
                    VStack(alignment:.leading,spacing:10) {
                        Capsule().frame(height:14)
                        Capsule().frame(width:80,height:10)
                    }
                    .padding(.trailing,32)
                }
            }
        }
        .modifier(Skeleton())
        .padding(.vertical,12)
        .accessibilityElement(children:.ignore)
        .accessibilityLabel("Loading Cloud")
    }
}

private extension CloudListing {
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
}

struct Cloud: View {
    @Environment(Library.self) private var library
    @State private var activeSession = ""
    @Binding var provider: Provider
    @Bindable var controls: CloudControls
    let editing: Bool
    let goBack: () -> Void
    let edges:BrowseEdges
    @Environment(\.accessibilityReduceMotion) private var reduced
    @State private var listing = CloudListing()
    private var items: [CloudFile] { listing.items }
    @State private var filtered: (id:UUID,term:String,results:CloudListing)?
    @State private var expandedSeries = Set<String>()
    @State private var collapsedMatches = Set<String>()
    @State private var busy = true
    @State private var message = ""
    @State private var pendingDelete: CloudFile?
    @State private var deleting: CloudFile?
    @State private var deleteError: String?
    @State private var requestID = UUID()

    var body: some View {
        let waiting = busy && items.isEmpty
        let term = controls.filter.trimmingCharacters(in:.whitespacesAndNewlines)
        let hasFilter = !term.isEmpty && filtered?.id == listing.id && filtered?.term == term
        let groups = term.isEmpty ? listing.groups : (hasFilter ? (filtered?.results.groups ?? []) : [])
        return List {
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
                .font(.subheadline).buttonStyle(.borderless)
                .listRowBackground(Color.clear)
            }
            if waiting {
                CloudSkeleton().listRowSeparator(.hidden).listRowBackground(Color.clear)
            } else {
                ForEach(groups) { group in
                    cloudRows(group,searching:hasFilter)
                }
                .listRowBackground(Color.clear)
            }
        }
        .listStyle(.plain)
        .scrollContentBackground(.hidden)
        .animation(reduced ? nil : Motion.fade,value:waiting)
        .id(provider)
        .modifier(BrowseControls(compact:$controls.compact,enabled:!editing && controls.filter.isEmpty && !items.isEmpty))
        .background { AppSurface.canvas.ignoresSafeArea(.all) }
        .overlay {
            if waiting { EmptyView() }
            else if !message.isEmpty && items.isEmpty {
                ContentUnavailableView {
                    Label("Cloud Unavailable",systemImage:"icloud.slash")
                } description: { Text(message) } actions: {
                    Button("Try Again") { Task { await load(provider) } }
                    if !controls.signedIn { Button("Sign In to \(provider.name)") { controls.login = provider }.buttonStyle(PorcelainButtonStyle()) }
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
            if filtered?.term != term { collapsedMatches.removeAll() }
            guard !term.isEmpty else { filtered = nil; return }
            guard let matches = try? await listing.matching(term), !Task.isCancelled else { return }
            guard controls.filter.trimmingCharacters(in:.whitespacesAndNewlines) == term else { return }
            filtered = (listing.id,term,matches)
        }
        .scrollDismissesKeyboard(.immediately)
        .contentMargins(.top,8,for:.scrollContent)
        .contentMargins(.bottom, 74, for:.scrollContent)
        .scrollEdgeEffectHidden(true,for:.vertical)
        .safeAreaInset(edge:.top,spacing:0) {
            BrowseHeader(compact:controls.compact,edges:edges) {
                Button("Back",systemImage:"chevron.backward",action:goBack)
            } heading: { Text("Cloud") } trailing: {
                Button { Task { await load(provider) } } label: {
                    if busy { ProgressView() } else { Image(systemName:"arrow.clockwise") }
                }.accessibilityLabel("Refresh Cloud").disabled(busy || deleting?.provider == provider)
            }
        }
        .accessibilityAction(.escape,goBack)
        .sensoryFeedback(.selection,trigger:provider)
        .task(id:provider) {
            pendingDelete = nil
            deleteError = nil
            expandedSeries.removeAll()
            collapsedMatches.removeAll()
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
        .alert(pendingDelete?.folder == true ? "Delete Folder?" : "Delete File?",
               isPresented:Binding(get:{ pendingDelete != nil },set:{ if !$0 { pendingDelete = nil } }),
               presenting:pendingDelete) { file in
            Button("Cancel",role:.cancel) {}
            Button("Delete",role:.destructive) { Task { await remove(file) } }
        } message: { file in
            let target = file.folder ? "this folder and everything inside it" : "this file"
            Text(verbatim:"\(file.name.wrappingFilename)\n\nMove \(target) to the \(file.provider.name) Recycle Bin?")
        }
        .alert("Couldn’t confirm deletion",
               isPresented:Binding(get:{ deleteError != nil },set:{ if !$0 { deleteError = nil } })) {
            Button("OK") {}
        } message: { Text(deleteError ?? "") }
    }

    @ViewBuilder private func cloudRows(_ group:CloudGroup,searching:Bool) -> some View {
        if let summary = group.stackSummary {
            let expanded = searching ? !collapsedMatches.contains(group.id) : expandedSeries.contains(group.id)
            CloudSeriesHeader(group:group,summary:summary,expanded:expanded) {
                // List owns these swipeable cells. Insert/remove the group
                // atomically so outgoing cells can't fade over their neighbors.
                var transaction = Transaction(animation:nil)
                transaction.scrollContentOffsetAdjustmentBehavior = .disabled
                withTransaction(transaction) {
                    if searching {
                        if expanded { collapsedMatches.insert(group.id) }
                        else { collapsedMatches.remove(group.id) }
                    } else {
                        if expanded { expandedSeries.remove(group.id) }
                        else { expandedSeries.insert(group.id) }
                    }
                }
            }
            .animation(reduced ? nil : Motion.disclosure,value:expanded)
            .listRowInsets(EdgeInsets(top:14,leading:18,bottom:14,trailing:18))
            if expanded {
                ForEach(group.sections) { section in
                    if section.rows.count > 1 || section.episodeCount != nil, let season = section.seasonLabel {
                        SeasonHeading(title:season,count:section.countLabel,size:section.bytes)
                            .accessibilityAddTraits(.isHeader)
                            .listRowInsets(EdgeInsets(top:12,leading:34,bottom:4,trailing:18))
                            .listRowSeparator(.hidden,edges:.bottom)
                    }
                    ForEach(section.rows,id:\.key) { file in
                        fileRow(file,inSeries:true)
                    }
                }
            }
        } else {
            ForEach(group.sorted,id:\.key) { file in
                fileRow(file,inSeries:false)
            }
        }
    }

    private func fileRow(_ file:CloudFile,inSeries:Bool) -> some View {
        CloudFileRow(file:file,deleting:deleting === file,inSeries:inSeries)
            .listRowInsets(EdgeInsets(top:12,leading:inSeries ? 34 : 18,bottom:12,trailing:18))
            .listRowSeparator(.visible,edges:.bottom)
            .swipeActions(edge:.trailing,allowsFullSwipe:true) {
                if canDelete(file) {
                    // Keep the row in place until the provider confirms removal.
                    Button("Delete",systemImage:"trash") { pendingDelete = file }
                        .tint(.red)
                }
            }
    }

    private func canDelete(_ file:CloudFile) -> Bool {
        !busy && message.isEmpty && deleting == nil && controls.signedIn &&
        file.provider == provider && file.session == activeSession && file.deleteBody != nil
    }

    private func remove(_ file:CloudFile) async {
        guard canDelete(file), items.contains(where:{ $0 === file }), let body = file.deleteBody else { return }
        let current = listing
        deleting = file
        defer { if deleting === file { deleting = nil } }
        do {
            let result = try await Engine.call(file.provider.base+"delete",post:body)
            let receipt = CloudReceipt(result,session:file.session)
            if receipt == .pending { throw Failure("Deletion pending. Refresh Cloud to check.") }
            guard receipt == .confirmed else {
                throw Failure("Deletion wasn’t confirmed. Refresh Cloud to check.")
            }
            await CloudArtCache.shared.store(nil,for:file.key)
            let updated = await current.removing(file.key)
            let previousFilter = filtered
            let updatedMatches = await previousFilter?.results.removing(file.key)
            guard provider == file.provider else { return }
            // A round trip through the provider picker may have started a new
            // listing before the server finished deleting the file.
            guard current.id == listing.id, activeSession == file.session else {
                deleting = nil
                await load(file.provider)
                return
            }
            withAnimation(reduced ? nil : Motion.disclosure) {
                if let previousFilter, previousFilter.id == current.id,
                   previousFilter.term == filtered?.term, let updatedMatches {
                    filtered = (updated.id,previousFilter.term,updatedMatches)
                }
                listing = updated
            }
        } catch {
            if provider == file.provider && activeSession == file.session { deleteError = error.localizedDescription }
        }
    }

    private func selectedAccountChanged(_ p:Provider,session:String) {
        activeSession = session
        expandedSeries.removeAll()
        collapsedMatches.removeAll()
        pendingDelete = nil
        filtered = nil
        controls.filter = ""
        library.receipts.activate(p,session:session)
    }

    func load(_ p:Provider) async {
        guard provider == p, deleting?.provider != p || activeSession.isEmpty else { return }
        pendingDelete = nil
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
                for file in updated.items {
                    if let saved = file.savedTitle { library.taste.record(.cloud,saved) }
                }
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
    @Environment(Library.self) private var library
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
        .task(id:ObjectIdentifier(file)) {
            do { try await Task.sleep(for:.milliseconds(220)) } catch { return }
            guard file.needsArtwork, let art = await file.findArtwork(), !Task.isCancelled,
                  file.needsArtwork, !art.poster.isEmpty || file.posterPath.isEmpty else { return }
            file.needsArtwork = art.poster.isEmpty
            file.imageKey = art.imageKey
            file.posterPath = art.poster
            await CloudArtCache.shared.store(art,for:file.key)
            if let saved = CloudFile.identify(art,release:file.release) { library.taste.record(.cloud,saved) }
        }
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

private struct CloudSeriesPoster: View {
    let file: CloudFile
    let expanded: Bool
    @Environment(\.accessibilityReduceTransparency) private var reduceTransparency
    private let shape = RoundedRectangle(cornerRadius:8,style:.continuous)

    var body: some View {
        ZStack(alignment:.leading) {
            // Clip after rotation so the fan can never paint over another row.
            ZStack {
                pane(angle:12,offset:13.5,scale:0.88,opacity:0.78)
                pane(angle:6,offset:7,scale:0.93,opacity:1)
            }
            .frame(width:70,height:78,alignment:.leading)
            .clipped()
            .allowsHitTesting(false)

            CloudThumbnail(file:file)
                .frame(width:52,height:78)
                .background(.quaternary)
                .clippedSurface(shape)
                .shadow(color:.black.opacity(0.18),radius:2,y:1)
        }
        .accessibilityHidden(true)
    }

    private func pane(angle:Double,offset:CGFloat,scale:CGFloat,opacity:Double) -> some View {
        // Draw the highlights inside the poster shape. Native glass adds a
        // separate effect surface that can extend beyond a rotated thumbnail.
        shape.fill(reduceTransparency ? Color(uiColor:.systemGray5) : Color.primary.opacity(0.14))
            .overlay {
                shape.fill(LinearGradient(
                    colors:[.white.opacity(0.28),.white.opacity(0.04),.clear,.white.opacity(0.14)],
                    startPoint:.topTrailing,endPoint:.bottom))
                shape.strokeBorder(
                    LinearGradient(colors:[.white.opacity(0.7),.primary.opacity(0.14),.white.opacity(0.4)],
                                   startPoint:.topTrailing,endPoint:.bottomLeading),lineWidth:0.8)
            }
            .frame(width:52,height:78)
            .scaleEffect(expanded ? 0.88 : scale)
            .rotationEffect(.degrees(expanded ? 0 : angle))
            .offset(x:expanded ? 0 : offset)
            .opacity(expanded ? 0 : opacity)
    }
}

private struct CloudSeriesHeader: View {
    let group: CloudGroup
    let summary: String
    let expanded: Bool
    let toggle: () -> Void
    @State private var choosingPoster = false
    private var artwork: CloudFile {
        group.files.first { $0.imageKey != nil || !$0.posterPath.isEmpty } ?? group.first
    }

    var body: some View {
        Button(action:toggle) {
            HStack(spacing:14) {
                CloudSeriesPoster(file:artwork,expanded:expanded)
                VStack(alignment:.leading,spacing:4) {
                    Text(verbatim:group.first.displayName).font(.headline)
                    Text(summary).font(.footnote).foregroundStyle(.secondary)
                    Text(group.bytes).font(.footnote.monospacedDigit()).foregroundStyle(.secondary)
                }
                .fixedSize(horizontal:false,vertical:true)
                .frame(maxWidth:.infinity,alignment:.leading)
                Image(systemName:"chevron.right").font(.footnote.bold())
                    .foregroundStyle(expanded ? Color.accentColor : Color.secondary)
                    .rotationEffect(.degrees(expanded ? 90 : 0))
                    .accessibilityHidden(true)
            }
            .contentShape(Rectangle())
        }
        .buttonStyle(DisclosureRowStyle())
        .accessibilityValue(expanded ? "Expanded" : "Collapsed")
        .accessibilityHint(expanded ? "Collapse seasons" : "Show seasons")
        .alignmentGuide(.listRowSeparatorLeading) { _ in 0 }
        .sensoryFeedback(.selection,trigger:expanded)
        .contextMenu {
            Button("Choose Poster",systemImage:"photo") { choosingPoster = true }
        }
        .tbotSheet(isPresented:$choosingPoster) { PosterPicker(files:group.files) }
        .task(id:group.fileIDs) {
            do { try await Task.sleep(for:.milliseconds(120)) } catch { return }
            for file in group.files where file.size == nil {
                guard !Task.isCancelled else { return }
                await file.fetchSize()
            }
        }
    }
}

private struct SeasonHeading: View {
    let title: String
    var count: String? = nil
    let size: String

    var body: some View {
        ViewThatFits(in:.horizontal) {
            HStack(alignment:.firstTextBaseline,spacing:8) {
                Text(title).font(.subheadline.weight(.semibold))
                if let count { Text(count).font(.caption).foregroundStyle(.secondary) }
                Spacer(minLength:0)
                Text(size).font(.footnote.monospacedDigit())
            }.lineLimit(1)
            VStack(alignment:.leading,spacing:3) {
                Text(title).font(.subheadline.weight(.semibold))
                Text(count.map { $0 + " · " + size } ?? size)
                    .font(.footnote.monospacedDigit()).foregroundStyle(.secondary)
            }
        }
    }
}

private struct CloudFileRow: View {
    let file: CloudFile
    let deleting: Bool
    let inSeries: Bool
    @State private var choosingPoster = false

    private var filename: some View {
        Text(verbatim:file.name.wrappingFilename)
            .lineLimit(nil).fixedSize(horizontal:false,vertical:true)
            .accessibilityLabel(Text(verbatim:file.name))
    }

    private var progress: some View {
        HStack(spacing:5) {
            ProgressView().controlSize(.small)
            Text("Moving to Recycle Bin…")
        }.font(.footnote).foregroundStyle(.secondary)
    }

    var body: some View {
        Group {
            if inSeries, let label = file.episode {
                VStack(alignment:.leading,spacing:4) {
                    SeasonHeading(title:label,size:file.bytes)
                    filename.font(.subheadline).foregroundStyle(.secondary)
                    if deleting { progress }
                }.frame(maxWidth:.infinity,alignment:.leading)
            } else {
                HStack(spacing:12) {
                    CloudThumbnail(file:file)
                        .frame(width:52,height:78).background(.quaternary).clippedSurface(.rect(cornerRadius:8))
                        .accessibilityHidden(true)
                    VStack(alignment:.leading,spacing:6) {
                        filename.font(.subheadline.weight(.medium))
                        if deleting { progress }
                        else {
                            HStack(spacing:5) {
                                if file.folder { Image(systemName:"folder").accessibilityLabel("Folder") }
                                Text(file.bytes)
                            }.font(.footnote.monospacedDigit()).foregroundStyle(.secondary)
                        }
                    }.frame(maxWidth:.infinity,alignment:.leading)
                }
            }
        }
        .alignmentGuide(.listRowSeparatorLeading) { _ in 0 }
        .contentShape(Rectangle())
        .accessibilityElement(children:.combine)
        .contextMenu {
            ShareLink(item:file.name) { Label("Share Name",systemImage:"square.and.arrow.up") }
            if !inSeries { Button("Choose Poster",systemImage:"photo") { choosingPoster = true } }
        }
        .tbotSheet(isPresented:$choosingPoster) { PosterPicker(files:[file]) }
        .task(id:ObjectIdentifier(file)) {
            do { try await Task.sleep(for:.milliseconds(120)) } catch { return }
            await file.fetchSize()
        }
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
                        Button("New Code") { attempt += 1 }.buttonStyle(PorcelainButtonStyle())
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
