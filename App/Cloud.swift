import SwiftUI
import CoreImage.CIFilterBuiltins

extension CloudFile {
    @MainActor private static var fetching = 0

    @MainActor private static var artworkRequests = 0

    @MainActor func findArtwork() async -> CloudArt? {
        while Self.artworkRequests >= 3 {
            do { try await Task.sleep(for:.milliseconds(150)) } catch { return nil }
        }
        guard !Task.isCancelled else { return nil }
        Self.artworkRequests += 1
        defer { Self.artworkRequests -= 1 }
        var params = ["name":name,"cloud":provider.rawValue]
        if provider == .yun {
            params["item"] = id
            if folder { params["folder"] = id }
        }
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
        while Self.fetching >= 2 {
            do { try await Task.sleep(for:.milliseconds(200)) } catch { return }
        }
        guard !loadingSize, size == nil, !Task.isCancelled else { return }
        loadingSize = true
        Self.fetching += 1
        defer { loadingSize = false; Self.fetching -= 1 }
        if let data = try? await Engine.call(provider.base+"folder-size",["cid":id]),
           data.str("session") == session, let total = Int64(data.str("size")), total >= 0 {
            size = total
        } else { sizeFailed = true }
    }
}

struct CloudProviderPicker: View {
    @Binding var provider: Provider
    let controls: CloudControls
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
            if !controls.compact {
                Text(provider.name).font(.subheadline.weight(.semibold))
                    .lineLimit(1).minimumScaleFactor(0.72)
                    .transition(.opacity)
            }
            Image(systemName:"chevron.up.chevron.down").font(.caption2.bold())
        }
        .padding(.horizontal,10)
        .frame(maxWidth:.infinity,minHeight:48)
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
                .background(Color(uiColor:.secondarySystemGroupedBackground),in:.rect(cornerRadius:22))
            }
        }
        .modifier(Skeleton())
        .padding(.horizontal,16).padding(.vertical,8)
        .accessibilityElement(children:.ignore)
        .accessibilityLabel("Loading Cloud")
    }
}

struct Cloud: View {
    @Binding var provider: Provider
    @Bindable var controls: CloudControls
    let editing: Bool
    @Environment(\.accessibilityReduceMotion) private var reduced
    @State private var items = [CloudFile]()
    @State private var busy = true
    @State private var message = ""
    @State private var info: CloudFile?
    @State private var deletedKey: String?
    @State private var requestID = UUID()

    private var groups: [CloudGroup] {
        let term = controls.filter.trimmingCharacters(in:.whitespacesAndNewlines)
        return CloudGroup.collect(items,filter:term)
    }

    var body: some View {
        let waiting = busy && items.isEmpty
        return ScrollView {
            if waiting {
                CloudSkeleton()
            } else {
                LazyVStack(spacing:12) {
                    ForEach(groups) { group in
                        CloudCard(group:group,info:$info).id(group.first.key)
                            .transition(reduced ? .opacity : .opacity.combined(with:.scale(scale:0.95)))
                    }
                }.padding(.horizontal,16).padding(.vertical,8)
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
                ContentUnavailableView("No Saved Files",systemImage:"icloud",description:Text("Items saved to \(provider.name) will appear here."))
            } else if groups.isEmpty { ContentUnavailableView.search(text:controls.filter) }
        }
        .safeAreaInset(edge:.top,spacing:0) {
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
        }
        .navigationTitle("Cloud").navigationBarTitleDisplayMode(.inline)
        .toolbar(controls.compact ? .hidden : .visible,for:.navigationBar)
        .scrollDismissesKeyboard(.immediately)
        .contentMargins(.bottom, 74, for:.scrollContent)
        .toolbar {
            ToolbarItem(placement:.topBarTrailing) {
                Button { Task { await load(provider) } } label: {
                    if busy { ProgressView() } else { Image(systemName:"arrow.clockwise") }
                }.accessibilityLabel("Refresh Cloud").disabled(busy)
            }
        }
        .sensoryFeedback(.selection,trigger:provider)
        .task(id:provider) {
            controls.compact = false
            controls.filter = ""
            withAnimation(reduced ? nil : Motion.fade) { items = [] }
            controls.signedIn = false
            await load(provider)
        }
        .refreshable { await load(provider) }
        .task(id: controls.signedIn ? requestID : nil) {
            guard controls.signedIn else { return }
            let p = provider, current = requestID
            let response = try? await Engine.call(p.base+"storage")
            guard !Task.isCancelled, current == requestID, provider == p else { return }
            controls.capacity = CloudCapacity(response)
        }
        .tbotSheet(item:$controls.login,onDismiss:{
            items = []
            Task { await load(provider) }
        }) { CloudLogin(provider:$0) }
        .tbotSheet(item:$info,onDismiss:{
            guard let key = deletedKey else { return }
            deletedKey = nil
            withAnimation(reduced ? nil : Motion.disclosure) { items.removeAll { $0.key == key } }
        }) { file in
            FileInfo(file:file,stale:!message.isEmpty || busy) {
                deletedKey = file.key
                Task { await CloudArtCache.shared.store(nil,for:file.key) }
            }
        }
    }

    func load(_ p:Provider) async {
        let id = UUID()
        requestID = id
        controls.capacity = .checking
        message = ""
        busy = true
        defer { if id == requestID { busy = false } }
        var authenticated = false
        do {
            let auth = try await Engine.call(p.base+"auth-status")
            guard id == requestID, provider == p else { return }
            if let first = items.first, first.provider != p || first.session != auth.str("session") {
                items = []
            }
            authenticated = true
            controls.signedIn = true
            let result = try await Engine.call(p.base+"yun-list",["readOnly":"1"])
            let cached = await CloudArtCache.shared.snapshot()
            if id == requestID && provider == p {
                items = result.rows("items").map { CloudFile($0,provider:p,listing:result,art:cached) }
            }
        } catch {
            if id == requestID && provider == p {
                controls.signedIn = authenticated
                message = error.localizedDescription
            }
        }
    }
}

private struct CloudThumbnail: View {
    let file: CloudFile
    @Environment(\.accessibilityReduceMotion) private var reduced
    @State private var loaded: UIImage?
    @State private var loadedID = ""
    private var identity:String { [file.key,file.imageKey ?? "",file.posterPath].joined(separator:"|") }
    var body: some View {
        ZStack {
            if let loaded, loadedID == identity {
                Image(uiImage:loaded).resizable().scaledToFill()
            } else {
                Image(systemName:file.folder ? "folder.fill" : "film").font(.title2).foregroundStyle(.secondary)
            }
        }
        .animation(reduced ? nil : Motion.artwork,value:loadedID == identity)
        .task(id:identity) {
            let current = identity
            if loadedID == current, loaded != nil { return }
            let path = file.posterPath
            if let key = file.imageKey, let result = try? await Engine.call("/api/115/poster-image",["key":key]),
               let data = Data(base64Encoded:result.str("image")), let image = UIImage(data:data) {
                guard !Task.isCancelled, current == identity else { return }
                loaded = image
                loadedID = current
                return
            }
            let relative = path.replacingOccurrences(of:#"^https://image\.tmdb\.org/t/p/(?:w\d+|original)/"#,with:"/",options:.regularExpression)
            guard relative.hasPrefix("/") else { return }
            for size in ["w342","w185"] {
                guard !Task.isCancelled, let url = URL(string:artURL(relative,size:size)) else { return }
                if let (data,response) = try? await URLSession.shared.data(for:URLRequest(url:url,cachePolicy:.returnCacheDataElseLoad,timeoutInterval:8)),
                   (response as? HTTPURLResponse)?.statusCode == 200, let image = UIImage(data:data) {
                    guard !Task.isCancelled, current == identity else { return }
                    loaded = image
                    loadedID = current
                    return
                }
            }
        }
    }
}

private struct PosterPicker: View {
    let files: [CloudFile]
    @Environment(\.dismiss) private var dismiss
    @State private var query: String
    @State private var titles = [Title]()
    @State private var searching = true
    init(files:[CloudFile]) {
        self.files = files
        _query = State(initialValue:files.first?.release.title ?? "")
    }
    var body: some View {
        NavigationStack {
            List(titles) { title in
                Button {
                    Task {
                        let art = CloudArt(title:title.name,poster:title.poster,mediaType:title.media,
                                           mediaID:title.tmdbID.map { String($0) },selected:true)
                        for item in files {
                            item.needsArtwork = false
                            item.imageKey = nil
                            item.posterPath = title.poster
                            await CloudArtCache.shared.store(art,for:item.key)
                        }
                        dismiss()
                    }
                } label: {
                    HStack(spacing:12) {
                        AsyncImage(url:URL(string:title.poster)) { image in image.resizable().scaledToFill() }
                            placeholder: { Color.secondary.opacity(0.1) }
                            .frame(width:58,height:87).clippedSurface(.rect(cornerRadius:8))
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
                        Text(group.bytes).font(.subheadline.monospacedDigit()).foregroundStyle(.secondary)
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
                        if section.rows.count > 1 && section.id != Int.max && sections.count > 1 {
                            DisclosureGroup("Season \(section.id)") {
                                episodes(section.rows)
                            }.font(.subheadline.bold())
                        } else {
                            episodes(section.rows)
                        }
                    }
                }
            }
        }
        .padding(12).background(Color(uiColor:.secondarySystemGroupedBackground),in:.rect(cornerRadius:22))
        .sensoryFeedback(.selection,trigger:expanded)
        .tbotSheet(isPresented:$choosingPoster) { PosterPicker(files:group.files) }
        .task(id:group.files.map { ObjectIdentifier($0) }) {
            do { try await Task.sleep(for:.milliseconds(120)) } catch { return }
            for row in group.files {
                guard !Task.isCancelled else { return }
                await row.fetchSize()
            }
        }
        .task(id:group.files.map { ObjectIdentifier($0) }) {
            do { try await Task.sleep(for:.milliseconds(220)) } catch { return }
            for item in group.files where item.needsArtwork {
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
                Text(file.name).textSelection(.enabled).listRowBackground(SheetSurface.row)
                LabeledContent("Size",value:file.bytes).listRowBackground(SheetSurface.row)
                if !error.isEmpty { Text(error).foregroundStyle(.red).listRowBackground(SheetSurface.row) }
                if stale || file.deleteBody == nil { Text("Refresh Cloud before deleting this item.").foregroundStyle(.secondary).listRowBackground(SheetSurface.row) }
            }
            .navigationTitle(file.folder ? "Folder Info" : "File Info").navigationBarTitleDisplayMode(.inline)
            .toolbar { Close().disabled(deleting) }
            .safeAreaInset(edge:.bottom) {
                Button(role:.destructive) { confirm = true } label: {
                    if deleting { ProgressView().frame(maxWidth:.infinity) }
                    else { Label(action,systemImage:"trash").frame(maxWidth:.infinity) }
                }
                .buttonStyle(.glassProminent).tint(.red).controlSize(.large).padding(.horizontal)
                .disabled(deleting || stale || file.deleteBody == nil)
                .confirmationDialog("\(action)?",isPresented:$confirm,titleVisibility:.visible) {
                    Button(action,role:.destructive) { Task { await remove() } }
                    Button("Cancel",role:.cancel) {}
                } message: {
                    Text(file.folder
                        ? "Move “\(file.name)” and everything inside it to the \(file.provider.name) Recycle Bin?"
                        : "Move “\(file.name)” to the \(file.provider.name) Recycle Bin?")
                }
            }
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
            guard result["success"] as? Bool == true else {
                throw Failure("Deletion wasn’t confirmed. Refresh Cloud to check.")
            }
            onDeleted()
            dismiss()
        } catch { self.error = error.localizedDescription }
    }
}

struct CloudLogin: View {
    let provider: Provider
    @Environment(\.dismiss) var dismiss
    @State private var qr: UIImage?
    @State private var message = ""
    @State private var attempt = 0
    var body: some View {
        NavigationStack {
            VStack(spacing:24) {
                if let qr {
                    Image(uiImage:qr).interpolation(.none).resizable().scaledToFit().frame(width:238,height:238)
                        .padding(20).background(.white,in:.rect(cornerRadius:18))
                    Text("Scan with \(provider.name) on another device and confirm the sign-in.").multilineTextAlignment(.center)
                } else if message.isEmpty { ProgressView() }
                if !message.isEmpty {
                    Text(message).foregroundStyle(.secondary)
                    Button("New Code") { attempt += 1 }.buttonStyle(.glass)
                }
            }.padding().navigationTitle("Sign In").toolbar { Close() }
            .task(id:attempt) { await signIn() }
        }
    }
    func signIn() async {
        qr = nil
        message = ""
        do {
            let token = try await Engine.call(provider.base+"qr/token")
            let filter = CIFilter.qrCodeGenerator()
            guard !token.str("qrcodeUrl").isEmpty else { throw Failure("No sign-in code returned.") }
            filter.message = Data(token.str("qrcodeUrl").utf8)
            guard let image = filter.outputImage,let render = CIContext().createCGImage(image,from:image.extent) else { throw Failure("Unable to draw code.") }
            qr = UIImage(cgImage:render)
            let query = ["uid":token.str("uid"),"time":token.str("time"),"sign":token.str("sign")]
            for _ in 0..<55 {
                try await Task.sleep(for:.seconds(2))
                let state = try await Engine.call(provider.base+"qr/status",query)
                if state["authenticated"] as? Bool == true { dismiss(); return }
                if state.str("status").hasPrefix("-") { break }
            }
            throw Failure("Sign-in code expired.")
        } catch { qr = nil; message = error.localizedDescription }
    }
}
