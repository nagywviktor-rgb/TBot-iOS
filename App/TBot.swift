import SwiftUI

@main struct TBotApp: App {
    @State private var library = Library()
    @AppStorage("appearance") private var appearance = "System"
    var body: some Scene {
        WindowGroup {
            Group {
                if library.ready {
                    Home().sensoryFeedback(.selection,trigger:library.likeChange)
                } else if library.error.isEmpty {
                    ProgressView("Opening TBot…")
                } else {
                    ContentUnavailableView {
                        Label("Library Unavailable",systemImage:"exclamationmark.triangle")
                    } description: { Text(library.error) } actions: {
                        Button("Retry") { Task { await library.boot() } }
                    }
                }
            }
            .environment(library)
            .preferredColorScheme(appearance == "System" ? nil : (appearance == "Light" ? .light : .dark))
            .task { if !library.ready { await library.boot() } }
        }
    }
}

struct Art: View {
    let title: Title
    var wide = false
    var body: some View {
        let url = wide && !title.artwork.isEmpty ? title.artwork : title.image
        Rectangle().fill(.quaternary).overlay {
            AsyncImage(url: URL(string:url),transaction:Transaction(animation:.default)) { phase in
                if let image = phase.image { image.resizable().scaledToFill() }
                else { Image(systemName:title.series ? "tv" : "film").foregroundStyle(.secondary) }
            }
        }.clipped().accessibilityLabel(title.name)
    }
}
struct Like: View {
    @Environment(Library.self) var library
    let title: Title
    var body: some View {
        Button { withAnimation { library.toggle(title) } } label: {
            Image(systemName:library.liked(title) ? "heart.fill" : "heart")
                .contentTransition(.symbolEffect(.replace))
        }.accessibilityLabel(library.liked(title) ? "Unlike" : "Like")
    }
}

struct Close: View {
    @Environment(\.dismiss) private var dismiss
    var body: some View { Button("Close", systemImage:"xmark") { dismiss() }.labelStyle(.iconOnly) }
}

struct Home: View {
    @Environment(Library.self) private var library
    @State private var settings = false
    @State private var query = ""
    @State private var matches = [Title]()
    @State private var searchPresented = false
    @State private var likedOnly = false
    private enum Destination: Hashable { case detail(Title), cloud }
    @State private var path: [Destination] = []
    @AppStorage("cloudProvider") private var provider = Provider.yun
    @State private var cloud = CloudControls()
    @State private var loadedDetail: Title?
    @Environment(\.accessibilityReduceMotion) private var reduceMotion
    @Environment(\.scenePhase) private var scenePhase
    private var detail:Title? {
        guard case let .detail(original) = path.last else { return nil }
        return loadedDetail ?? original
    }
    @State private var sources: Title?
    @FocusState private var editing: Bool
    @State private var displayedTerm = ""
    @Environment(\.dynamicTypeSize) private var typeSize
    private var term: String { query.trimmingCharacters(in:.whitespacesAndNewlines) }
    private var phase: TitleSearchPhase {
        TitleSearchPhase(active:searchPresented || (editing && path.isEmpty),term:term,displayedTerm:displayedTerm)
    }
    private var titles: [Title] { likedOnly ? library.likes : library.feed }

    var body: some View {
        GeometryReader { proxy in
            navigation
                .safeAreaInset(edge:.bottom,spacing:0) {
                    let margin = min(28,proxy.size.width * 0.064)
                    actionBar(width:proxy.size.width - 2 * margin)
                        .padding(.horizontal,margin)
                        .padding(.top,8)
                        .padding(.bottom,proxy.safeAreaInsets.bottom > 70 ? 8 : 26 - proxy.safeAreaInsets.bottom)
                }
        }
        .onChange(of:path) { _,_ in editing = false }
        .tbotSheet(item:$sources) { Results(title:$0, library:library) }
        .sensoryFeedback(.impact(weight:.light),trigger:sources != nil) { _,open in open }
        .task(id:scenePhase) {
            if scenePhase == .active && library.selected.contains(MiniSession.source) {
                await MiniSession.prepare()
            }
        }
    }

    // One inset and one text field keep the controls anchored during pushes and pops.
    private let actionBarHeight: CGFloat = 54
    private var showingCloud: Bool { path.last == .cloud }
    private var barMotion: Animation? { reduceMotion ? nil : .easeInOut(duration:0.26) }

    private func actionBar(width:CGFloat) -> some View {
        let action = detail.map { library.sourceAction(for:$0) }
        let showingDetail = action != nil
        return GlassEffectContainer(spacing:8) {
            HStack(spacing:12) {
                ZStack {
                    Capsule().fill(Color.blue).opacity(showingDetail ? 1 : 0)
                    HStack(spacing:8) {
                        Image(systemName:"magnifyingglass")
                            .font(.body.weight(.medium))
                            .accessibilityHidden(true)
                            .onTapGesture { editing = true }
                        TextField(showingCloud ? "Search files" : "Search titles",text:showingCloud ? $cloud.filter : $query)
                            .focused($editing).submitLabel(.search)
                            .frame(minHeight:44).contentShape(Rectangle())
                            .onTapGesture { editing = true }
                            .autocorrectionDisabled().onSubmit { editing = false }
                            .onChange(of:editing) { _,active in
                                if active && path.isEmpty { searchPresented = true }
                            }
                        if showingCloud ? !cloud.filter.isEmpty : (searchPresented || editing || !query.isEmpty) {
                            Button {
                                if showingCloud { cloud.filter = ""; return }
                                editing = false
                                searchPresented = false
                                query = ""
                            } label: {
                                Image(systemName:"xmark.circle.fill").foregroundStyle(.secondary)
                                    .frame(width:44,height:44).contentShape(Rectangle())
                            }.buttonStyle(.plain).accessibilityLabel(showingCloud ? "Clear filter" : "Close search").padding(.trailing,-12)
                        }
                    }
                    .padding(.horizontal,16)
                    .opacity(showingDetail ? 0 : 1)
                    .allowsHitTesting(!showingDetail)
                    .accessibilityHidden(showingDetail)

                    Button {
                        if let target = detail { sources = target }
                    } label: {
                        Label(action ?? "Find Sources",systemImage:"magnifyingglass")
                            .font(.headline).foregroundStyle(.white)
                            .lineLimit(1).minimumScaleFactor(0.75)
                            .frame(maxWidth:.infinity,maxHeight:.infinity)
                            .contentShape(Capsule())
                    }
                    .buttonStyle(.plain)
                    .opacity(showingDetail ? 1 : 0)
                    .allowsHitTesting(showingDetail)
                    .accessibilityHidden(!showingDetail)
                }
                .frame(maxWidth:.infinity).frame(height:48)
                .animation(barMotion,value:showingDetail)
                .glassEffect(.regular.interactive(),in:.capsule)
                cloudButton(width:width)
            }
            .animation(barMotion,value:showingCloud)
            .frame(height:actionBarHeight)
            .dynamicTypeSize(...DynamicTypeSize.xxxLarge)
        }
    }

    private func cloudButton(width:CGFloat) -> some View {
        let expandedWidth = max(48, min(184, width * 0.45))
        return ZStack {
            Button {
                editing = false
                cloud = CloudControls()
                path.append(.cloud)
            } label: {
                Image(systemName:"icloud").font(.title3).frame(width:48,height:48)
                    .contentShape(Circle())
            }
            .accessibilityLabel("Cloud")
            .opacity(showingCloud ? 0 : 1)
            .allowsHitTesting(!showingCloud)
            .accessibilityHidden(showingCloud)

            Menu {
                if cloud.signedIn {
                    Button(cloud.space ?? "Checking storage…") {}.disabled(true)
                }
                Picker("Storage",selection:$provider) {
                    ForEach(Provider.allCases) { p in Text(p.name).tag(p) }
                }
                if !cloud.signedIn {
                    Button("Sign In",systemImage:"person.crop.circle") { cloud.login = provider }
                }
            } label: {
                HStack(spacing:5) {
                    Image(systemName:cloud.signedIn ? "checkmark.icloud.fill" : "icloud")
                        .foregroundStyle(cloud.signedIn ? Color.green : Color.secondary)
                    Text(provider.name).font(.subheadline.weight(.semibold))
                        .lineLimit(1).minimumScaleFactor(0.72)
                    Image(systemName:"chevron.up.chevron.down").font(.caption2.bold())
                }
                .padding(.horizontal,10)
                .frame(width:expandedWidth,height:48)
                .contentShape(Capsule())
            }
            .accessibilityLabel("\(provider.name) Cloud storage")
            .opacity(showingCloud ? 1 : 0)
            .allowsHitTesting(showingCloud)
            .accessibilityHidden(!showingCloud)
        }
        .buttonStyle(.plain)
        .frame(width:showingCloud ? expandedWidth : 48,height:48)
        .clipShape(Capsule())
        .glassEffect(.regular.interactive(),in:.capsule)
    }

    private var navigation: some View {
        NavigationStack(path:$path) {
            ZStack {
                // Leave Home mounted at its scroll position, out of sight and out of reach.
                grid.opacity(phase == .home ? 1 : 0)
                    .allowsHitTesting(phase == .home)
                    .accessibilityHidden(phase != .home)
                    .animation(nil,value:phase)
                switch phase {
                case .home, .blank:
                    EmptyView()
                case .loading:
                    ProgressView {
                        Text("Searching…").font(.subheadline).foregroundStyle(.secondary)
                    }
                    .progressViewStyle(.circular)
                    .frame(maxWidth:.infinity,maxHeight:.infinity,alignment:.center)
                    .transition(.identity)
                case .results:
                    results.transition(.identity)
                }
            }
            .frame(maxWidth:.infinity,maxHeight:.infinity)
            .background(Color(uiColor:.systemBackground))
            .navigationTitle(screenTitle).navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement:.topBarLeading) {
                    Button(likedOnly ? "Home" : "Likes",systemImage:likedOnly ? "house" : "heart") {
                        editing = false
                        searchPresented = false
                        query = ""
                        likedOnly.toggle()
                    }
                }
                ToolbarItem(placement:.topBarTrailing) {
                    Button("Settings",systemImage:"gearshape") { editing = false; settings = true }
                }
            }
            .navigationDestination(for:Destination.self) { destination in
                switch destination {
                case .detail(let title):
                    Detail(title:title) { full in
                        if path.last == .detail(title) { loadedDetail = full }
                    }
                case .cloud: Cloud(provider:$provider,controls:cloud)
                }
            }
            .tbotSheet(isPresented:$settings,onDismiss:{ Task { await library.reload() } }) { SettingsScreen() }
            .sensoryFeedback(.selection,trigger:likedOnly)
            .task(id:term) { [text = term] in await search(text) }
        }
    }
    private var screenTitle: String {
        switch phase {
        case .home: return likedOnly ? "Likes" : "TBot"
        case .blank: return ""
        case .loading, .results: return "Search"
        }
    }
    private var grid: some View {
        ScrollView {
            LazyVGrid(columns:[GridItem(.adaptive(minimum:typeSize.isAccessibilitySize ? 245 : 140,maximum:245),spacing:15,alignment:.topLeading)],alignment:.leading,spacing:22) {
                ForEach(titles) { t in
                    titleButton(t) {
                        VStack(alignment:.leading,spacing:5) {
                            Art(title:t).aspectRatio(2.0/3,contentMode:.fit)
                                .clipShape(.rect(cornerRadius:16))
                                .overlay { RoundedRectangle(cornerRadius:16).stroke(.primary.opacity(0.08),lineWidth:1) }
                                .overlay(alignment:.topTrailing) {
                                    if library.liked(t) {
                                        Image(systemName:"heart.fill").foregroundStyle(.pink).padding(7).background(.thinMaterial,in:Circle()).padding(8)
                                    }
                                }
                                .padding(.bottom,3)
                            Text(t.name).font(.subheadline.bold()).lineLimit(2,reservesSpace:true)
                            Text(t.caption).font(.caption).foregroundStyle(.secondary)
                            ReleaseBadge(title:t)
                        }.frame(maxWidth:.infinity,alignment:.leading)
                    }
                }
            }.padding(.horizontal,16).padding(.top,8)
            if !likedOnly {
                if library.loading { ProgressView().padding() }
                else if let n = library.nextPage {
                    Button("Load More") { Task { await library.reload(page:n) } }.buttonStyle(.glass).padding()
                }
            }
        }
        .id(likedOnly)
        .scrollDismissesKeyboard(.immediately)
        .overlay {
            if titles.isEmpty {
                if likedOnly {
                    ContentUnavailableView("No Likes Yet",systemImage:"heart",description:Text("Press and hold a title to like it."))
                } else if !library.loading {
                    ContentUnavailableView {
                        Label("Catalog Unavailable",systemImage:"film")
                    } actions: { Button("Try Again") { Task { await library.reload() } } }
                }
            }
        }
        .refreshable { if !likedOnly { await library.reload() } }
    }
    private var results: some View {
        List {
            if matches.isEmpty { Text("No matching titles").foregroundStyle(.secondary) }
            ForEach(matches) { t in
                titleButton(t) {
                    HStack(spacing:12) {
                        Art(title:t).frame(width:48,height:72).clipShape(.rect(cornerRadius:9))
                        VStack(alignment:.leading,spacing:4) {
                            Text(highlight(t.name)).font(.headline)
                            Text(t.caption).font(.subheadline).foregroundStyle(.secondary)
                            ReleaseBadge(title:t)
                        }
                        Spacer()
                        Image(systemName:"chevron.right").foregroundStyle(.tertiary).font(.caption.bold())
                    }
                }
                .swipeActions { Button(library.liked(t) ? "Unlike" : "Like",systemImage:"heart") { library.toggle(t) }.tint(.pink) }
            }
            Button { direct() } label: {
                let action = library.sourceAction(for:Title(id:"query",name:term))
                Label("\(action) for “\(term)”",systemImage:"magnifyingglass")
            }
        }
        .listStyle(.plain)
        // Keep the final direct-search action clear of the floating controls.
        .contentMargins(.bottom, actionBarHeight + 20, for:.scrollContent)
        .scrollDismissesKeyboard(.immediately)
    }
    private func highlight(_ name:String) -> AttributedString {
        var label = AttributedString(name)
        if let range = label.range(of:term,options:[.caseInsensitive,.diacriticInsensitive]) {
            label[range].foregroundColor = .accentColor
        }
        return label
    }
    private func titleButton<Content:View>(_ t:Title,@ViewBuilder content:() -> Content) -> some View {
        Button { open(t) } label: {
            content().contentShape(Rectangle()).accessibilityElement(children:.combine)
        }
        .buttonStyle(.plain)
        .contextMenu {
            Button("Show Details",systemImage:"info.circle") { open(t) }
            Button(library.sourceAction(for:t),systemImage:"magnifyingglass") { editing = false; sources = t }
            Button(library.liked(t) ? "Unlike" : "Like",systemImage:library.liked(t) ? "heart.slash" : "heart") { library.toggle(t) }
            Button("Copy Title",systemImage:"doc.on.doc") { UIPasteboard.general.string = t.name }
            ShareLink(item:"\(t.name) · \(t.caption)")
        }
    }
    private func open(_ title:Title) {
        editing = false
        loadedDetail = nil
        path.append(.detail(title))
    }
    private func direct() {
        guard !term.isEmpty else { return }
        editing = false
        sources = Title(id:"query",name:term)
    }
    private func search(_ text:String) async {
        guard !Task.isCancelled, term == text else { return }
        guard text != displayedTerm else { return }
        guard !text.isEmpty else {
            displayedTerm = ""
            matches = []
            return
        }
        do { try await Task.sleep(for:.milliseconds(300)) } catch { return }
        let rows = await Catalog.matches(text)
        guard !Task.isCancelled, term == text else { return }
        matches = rows
        displayedTerm = text
    }
}
