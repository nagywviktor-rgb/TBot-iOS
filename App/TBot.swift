import SwiftUI

@main struct TBotApp: App {
    @State private var library = Library()
    @State private var pacing = FramePacing()
    @AppStorage("appearance") private var appearance = "System"
    var body: some Scene {
        WindowGroup {
            Group {
                if library.ready || library.error.isEmpty {
                    Home().disabled(!library.ready)
                        .sensoryFeedback(.selection,trigger:library.likeChange)
                } else {
                    ContentUnavailableView {
                        Label("Library Unavailable",systemImage:"exclamationmark.triangle")
                    } description: { Text(library.error) } actions: {
                        Button("Retry") { Task { await library.boot() } }
                    }
                }
            }
            .background { SceneRefresh() }
            // Only the canvas extends beneath the keyboard. Keep the controls
            // anchored to the keyboard's safe area.
            .background { AppSurface.canvas.ignoresSafeArea(.all) }
            .environment(pacing)
            .environment(library)
            .preferredColorScheme(appearance == "System" ? nil : (appearance == "Light" ? .light : .dark))
            .task { if !library.ready { await library.boot() } }
        }
    }
}

// Each visible cell tracks its own poster without invalidating Home as it scrolls.
private struct PosterCell<Content:View>: View {
    @State private var origin = PosterOrigin()
    let content: (PosterOrigin) -> Content
    var body: some View { content(origin) }
}

private struct Art: View {
    let title: Title
    let origin: PosterOrigin
    let radius: CGFloat
    var tracksRect = true
    @Environment(\.displayScale) private var displayScale

    var body: some View {
        Rectangle().fill(.quaternary).overlay {
            GeometryReader { bounds in
                let longest = max(bounds.size.width,bounds.size.height)
                let budget = ArtworkSize.pixels(edge:longest,scale:displayScale)
                Artwork(url:URL(string:title.image),pixels:budget) { phase in
                    if let image = phase.image {
                        image.resizable().scaledToFill()
                            .modifier(ArtworkReveal())
                            .onAppear { origin.image = image }
                    } else {
                        Image(systemName:title.series ? "tv" : "film").foregroundStyle(.secondary)
                    }
                }.frame(width:bounds.size.width,height:bounds.size.height)
            }
        }.clippedSurface(.rect(cornerRadius:radius)).accessibilityLabel(title.name)
        .onGeometryChange(for:CGRect.self) { $0.frame(in:.global) } action: { rect in
            guard tracksRect else { return }
            origin.rect = rect
            origin.radius = radius
        }
    }
}
struct Like: View {
    @Environment(Library.self) var library
    @Environment(\.accessibilityReduceMotion) private var reduced
    let title: Title
    var body: some View {
        Button { withAnimation(reduced ? nil : Motion.symbol) { library.toggle(title) } } label: {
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
    @State private var feedbackID = UUID()
    @State private var feedbackNotice:FeedbackNotice?
    @State private var fading = Set<String>()
    @State private var settings = false
    @State private var cloudAfterSettings = false
    @State private var query = ""
    @State private var titleFilter = TitleFilter.all
    @State private var matches = [Title]()
    @State private var searchPresented = false
    @State private var likedOnly = false
    @State private var likesLoaded = false
    @State private var showingCloud = false
    @State private var homeCompact = false
    @State private var headerGlass: CGRect?
    @State private var glassTop: CGFloat?
    @State private var detail: (title:Title,origin:PosterOrigin)?
    @AppStorage("cloudProvider") private var provider = Provider.yun
    @State private var cloud = CloudControls()
    @Environment(\.accessibilityReduceMotion) private var reduceMotion
    @Environment(\.scenePhase) private var scenePhase
    @State private var sources: Title?
    @FocusState private var editing: Bool
    @FocusState private var cloudEditing: Bool
    private struct SuggestionRequest: Equatable {
        let term:String
        let version:UInt
    }
    @State private var displayed:SuggestionRequest?
    @State private var suggestionsNotice = ""
    @State private var nearEnd = false
    @State private var spinner:SuggestionRequest?
    @Environment(\.dynamicTypeSize) private var typeSize
    private var term: String { query.trimmingCharacters(in:.whitespacesAndNewlines) }
    private var suggestionRequest:SuggestionRequest { SuggestionRequest(term:term,version:library.checks.version) }
    private var phase: TitleSearchPhase {
        let current = displayed?.version == library.checks.version ? displayed?.term : nil
        return TitleSearchPhase(active:searchPresented || (editing && !showingCloud),term:term,displayedTerm:current ?? "")
    }
    private var automaticPage: Int? {
        guard nearEnd, !likedOnly, phase == .home, !showingCloud, detail == nil,
              !library.pageNeedsRetry else { return nil }
        return library.nextPage
    }

    var body: some View {
        GeometryReader { proxy in
            let edges = BrowseEdges(top:proxy.safeAreaInsets.top,bottom:proxy.safeAreaInsets.bottom)
            navigation(edges:edges)
                .safeAreaInset(edge:.bottom,spacing:0) { bottomBar(proxy,edges:edges,forCloud:false) }
                .allowsHitTesting(detail == nil)
                .accessibilityHidden(detail != nil)
                .overlay {
                    if let detail {
                        Detail(title:detail.title,origin:detail.origin,safeArea:proxy.safeAreaInsets,
                               headerGlass:homeCompact || phase != .home ? nil : headerGlass,
                               glassTop:homeCompact ? nil : glassTop,
                               visible:!showingCloud && sources == nil,
                               dismiss:{ self.detail = nil },showSources:{ library.learn(.sources,from:$0); sources = $0 },showCloud:openCloud)
                            .id(detail.title.id)
                            .ignoresSafeArea()
                    }
                }
                .allowsHitTesting(!showingCloud)
                .accessibilityHidden(showingCloud)
                .overlay {
                    if showingCloud {
                        CloudPage(width:proxy.size.width,dismiss:{ showingCloud = false }) {
                            Cloud(provider:$provider,controls:cloud,editing:cloudEditing,goBack:closeCloud,edges:edges)
                                .safeAreaInset(edge:.bottom,spacing:0) { bottomBar(proxy,edges:edges,forCloud:true) }
                        }
                        .transition(reduceMotion ? .opacity : .move(edge:.trailing))
                    }
                }
        }
        .onChange(of:scenePhase) { _,phase in
            if phase != .active { Task { await library.taste.flush() } }
        }
        .onChange(of:term) { _,new in if new.isEmpty { titleFilter = .all } }
        .tbotSheet(item:$sources) { Results(title:$0, library:library) }
        .sensoryFeedback(.impact(weight:.light),trigger:sources != nil) { _,open in open }
        .task(id:scenePhase == .active && library.ready) {
            if library.ready && scenePhase == .active && library.selected.contains(MiniSession.source) {
                await MiniSession.prepare()
            }
        }
    }

    // Both bars stay with their own screen during an interactive return.
    private var barMotion: Animation? { reduceMotion ? nil : Motion.artwork }

    private func bottomBar(_ proxy:GeometryProxy,edges:BrowseEdges,forCloud:Bool) -> some View {
        let layout = ActionBarLayout(screenWidth:proxy.size.width)
        return actionBar(layout:layout,forCloud:forCloud)
            .padding(.horizontal,layout.margin)
            .overlay(alignment:.bottom) {
                if !forCloud, let notice = feedbackNotice {
                    Label {
                        Text(notice.message).font(.subheadline.weight(.semibold))
                    } icon: {
                        Image(systemName:notice.saved ? "hand.thumbsup.fill" : "exclamationmark.triangle.fill")
                            .foregroundStyle(notice.saved ? Color.blue : Color.orange)
                    }
                    .fixedSize(horizontal:false,vertical:true)
                    .padding(.vertical,12).padding(.horizontal,18)
                    .glassEffect(.regular,in:.capsule)
                    .padding(.horizontal,16)
                    // Anchor to the bar before safe-area padding. The 8 pt slide
                    // leaves at least 16 pt clear, even when the message wraps.
                    .padding(.bottom,ActionBarLayout.height + 24)
                    .allowsHitTesting(false)
                    .transition(reduceMotion ? .opacity : .opacity.combined(with:.offset(y:8)))
                    .task(id:notice.id) {
                        UIAccessibility.post(notification:.announcement,argument:notice.message)
                        do { try await Task.sleep(for:.milliseconds(notice.saved ? 1600 : 3000)) }
                        catch { return }
                        guard feedbackNotice?.id == notice.id else { return }
                        withAnimation(Motion.fade) { feedbackNotice = nil }
                    }
                }
            }
            .padding(.top,8)
            .padding(.bottom,edges.keyboard ? 8 : ActionBarLayout.bottom - edges.bottom)
            .background {
                ControlGuard().padding(.top,-2)
                    .padding(.bottom,-max(0,edges.bottomExtension - ActionBarLayout.bottom))
                    .ignoresSafeArea(.container,edges:[.bottom,.horizontal])
            }
            .background(alignment:.bottom) {
                BrowseEdgeGlass(edge:.bottom,edges:edges,compact:forCloud ? cloud.compact : homeCompact)
            }
    }

    private struct FeedbackNotice {
        let id:UUID
        let saved:Bool
        var message:String { saved ? "We’ll show more like this" : "Couldn’t save preference" }
    }

    private func feedback(_ action:TasteAction,for title:Title) {
        let id = UUID()
        feedbackID = id
        feedbackNotice = nil
        library.learn(action,from:title) { saved in
            Task { @MainActor in
                // Allow the system menu preview to return to its poster.
                try? await Task.sleep(for:.milliseconds(230))
                if saved && action == .hide {
                    fadeHiddenTitle(title.key)
                } else if feedbackID == id && !showingCloud && detail == nil {
                    withAnimation(Motion.fade) { feedbackNotice = FeedbackNotice(id:id,saved:saved) }
                }
            }
        }
    }

    private func fadeHiddenTitle(_ key:String) {
        guard phase == .home, !likedOnly, !showingCloud else {
            library.dismissHidden(key)
            return
        }
        withAnimation(Motion.fade,completionCriteria:.removed) {
            _ = fading.insert(key)
        } completion: {
            withAnimation(reduceMotion ? nil : Motion.disclosure) {
                library.dismissHidden(key)
            }
            fading.remove(key)
        }
    }

    private func beginSearch(forCloud:Bool) {
        if forCloud {
            cloud.compact = false
            cloudEditing = true
        } else {
            homeCompact = false
            searchPresented = true
            editing = true
        }
    }

    private func closeSearch() {
        editing = false
        searchPresented = false
        query = ""
        likedOnly = false
        homeCompact = false
    }

    private func actionBar(layout:ActionBarLayout,forCloud:Bool) -> some View {
        let compact = forCloud ? cloud.compact : homeCompact
        let smallPicker = forCloud && (cloud.compact || cloudEditing || !cloud.filter.isEmpty)
        let providerWidth = smallPicker ? 72 : max(72,min(184,layout.width * 0.45))
        let fieldWidth = layout.fieldWidth(trailing:forCloud ? providerWidth : AppLayout.actionHeight)
        return GlassEffectContainer(spacing:8) {
            HStack(spacing:0) {
                searchControl(width:fieldWidth,forCloud:forCloud,compact:compact)
                Spacer(minLength:ActionBarLayout.gap)
                cloudButton(width:providerWidth,forCloud:forCloud)
            }
            .animation(reduceMotion ? nil : Motion.browse(compact:compact),value:compact)
            .animation(barMotion,value:smallPicker)
            .frame(width:layout.width,height:ActionBarLayout.height)
            .dynamicTypeSize(...DynamicTypeSize.xxxLarge)
        }
    }

    private func searchControl(width:CGFloat,forCloud:Bool,compact:Bool) -> some View {
        let prompt = forCloud ? "Search files" : "Search titles"
        return ZStack(alignment:.leading) {
            // Keep the field mounted and at its full width so the first tap can focus it.
            HStack(spacing:8) {
                TextField(prompt,text:forCloud ? $cloud.filter : $query)
                    .focused(forCloud ? $cloudEditing : $editing).submitLabel(.search)
                    .frame(minHeight:44).contentShape(Rectangle())
                    .autocorrectionDisabled().onSubmit {
                        if forCloud { cloudEditing = false }
                        else { library.remember(term); editing = false }
                    }
                    .onChange(of:editing) { _,active in
                        if active && !forCloud { searchPresented = true }
                    }
                if forCloud ? !cloud.filter.isEmpty : !query.isEmpty {
                    Button {
                        if forCloud { cloud.filter = ""; return }
                        query = ""
                        editing = true
                    } label: {
                        Image(systemName:"xmark.circle.fill").foregroundStyle(.secondary)
                            .frame(width:44,height:44).contentShape(Rectangle())
                    }.buttonStyle(.plain)
                        .accessibilityLabel(forCloud ? "Clear filter" : "Clear search")
                        .padding(.trailing,-12)
                }
            }
            .padding(.leading,46).padding(.trailing,16)
            .frame(width:width)
            .opacity(compact ? 0 : 1)
            .allowsHitTesting(!compact)
            .accessibilityHidden(compact)
            Button(action:{ beginSearch(forCloud:forCloud) }) {
                Image(systemName:"magnifyingglass").font(.body.weight(.medium))
                    .frame(width:AppLayout.actionHeight,height:AppLayout.actionHeight).contentShape(Circle())
            }
            .buttonStyle(.plain)
            .accessibilityLabel(Text(prompt))
            .accessibilityHidden(!compact)
        }
        .frame(width:compact ? AppLayout.actionHeight : width,height:AppLayout.actionHeight,alignment:.leading)
        .clipShape(Capsule())
        .glassEffect(.regular.interactive(),in:.capsule)
    }

    private func cloudButton(width:CGFloat,forCloud:Bool) -> some View {
        let closingSearch = phase != .home
        return Group {
            if forCloud {
                CloudProviderPicker(provider:$provider,controls:cloud,iconOnly:width == 72)
            } else {
                Button(action:closingSearch ? closeSearch : openCloud) {
                    Image(systemName:closingSearch ? "xmark" : "icloud")
                        .font(.title3)
                        .contentTransition(reduceMotion ? .identity : .symbolEffect(.replace))
                        .animation(reduceMotion ? nil : Motion.fade,value:closingSearch)
                        .frame(width:AppLayout.actionHeight,height:AppLayout.actionHeight)
                        .contentShape(Circle())
                }
                .accessibilityLabel(closingSearch ? "Close search" : "Cloud")
            }
        }
        .buttonStyle(.plain)
        .frame(width:forCloud ? width : AppLayout.actionHeight,height:AppLayout.actionHeight)
        .clipShape(Capsule())
        .glassEffect(.regular.interactive(),in:.capsule)
        .onGeometryChange(for:CGFloat.self) { $0.frame(in:.global).minY } action: { edge in
            if !forCloud { glassTop = edge }
        }
    }

    private func navigation(edges:BrowseEdges) -> some View {
        NavigationStack {
            ZStack {
                // Leave Home mounted at its scroll position, out of sight and out of reach.
                grid.opacity(phase == .home ? 1 : 0)
                    .scaleEffect(phase == .home || reduceMotion ? 1 : 0.98)
                    .allowsHitTesting(phase == .home)
                    .accessibilityHidden(phase != .home)
                switch phase {
                case .home:
                    EmptyView()
                case .blank:
                    recentSearches.contentMargins(.top,22,for:.scrollContent).transition(.opacity)
                case .loading:
                    if spinner == suggestionRequest {
                        SearchSkeleton()
                            .transition(.opacity)
                    }
                case .results:
                    results.contentMargins(.top,24,for:.scrollContent).transition(.opacity.combined(with:.offset(y:reduceMotion ? 0 : 8)))
                }
            }
            .animation(reduceMotion ? nil : Motion.fade,value:phase)
            .frame(maxWidth:.infinity,maxHeight:.infinity)
            .background { AppSurface.canvas.ignoresSafeArea(.all) }
            .navigationTitle(screenTitle).navigationBarTitleDisplayMode(.inline)
            .toolbar(.hidden,for:.navigationBar)
            .scrollEdgeEffectHidden(true,for:.vertical)
            .safeAreaInset(edge:.top,spacing:0) {
                BrowseHeader(compact:homeCompact,edges:edges) {
                    Button {
                        editing = false
                        searchPresented = false
                        query = ""
                        likedOnly.toggle()
                        if likedOnly { likesLoaded = true }
                    } label: {
                        Image(systemName:likedOnly ? "house" : "heart")
                            .contentTransition(.symbolEffect(.replace))
                            .scaleEffect(likedOnly ? 0.86 : 1)
                            .frame(width:20,height:20)
                            .animation(reduceMotion ? nil : Motion.symbol,value:likedOnly)
                    }
                    .accessibilityLabel(likedOnly ? "Home" : "Likes")
                } heading: {
                    if phase == .home && !likedOnly {
                        TBotWordmark().fill(.primary).frame(width:65,height:20).accessibilityLabel("tbot")
                    } else { Text(screenTitle) }
                } trailing: {
                    Button { editing = false; settings = true } label: {
                        Image(systemName:"gearshape").frame(width:20,height:20)
                    }
                    .accessibilityLabel("Settings")
                } onGlassFrame: { headerGlass = $0 }
            }
            .tbotSheet(isPresented:$settings,onDismiss:{
                if cloudAfterSettings {
                    cloudAfterSettings = false
                    openCloud()
                }
            }) {
                SettingsScreen {
                    cloudAfterSettings = true
                    settings = false
                }
            }
            .sensoryFeedback(.selection,trigger:likedOnly)
            .task(id:suggestionRequest) { [request = suggestionRequest] in await search(request) }
            .task(id:suggestionRequest) { [request = suggestionRequest] in
                spinner = nil
                guard !request.term.isEmpty else { return }
                do { try await Task.sleep(for:.milliseconds(480)) } catch { return }
                if request == suggestionRequest && phase == .loading { spinner = request }
            }
        }
    }
    private var screenTitle: String {
        switch phase {
        case .home: return likedOnly ? "Likes" : "tbot"
        case .blank, .loading, .results: return "Search"
        }
    }
    private var gridColumns: [GridItem] {
        [GridItem(.adaptive(minimum:typeSize.isAccessibilitySize ? 245 : 140,maximum:245),spacing:15,alignment:.topLeading)]
    }
    private var grid: some View {
        ZStack {
            // Keep Home and Likes in separate scroll views so switching preserves
            // each scroll position without recreating the layout or shifting horizontally.
            feedGrid
                .opacity(likedOnly ? 0 : 1)
                .allowsHitTesting(!likedOnly)
                .accessibilityHidden(likedOnly)
                .scrollDisabled(phase != .home || likedOnly)
            if likedOnly || likesLoaded {
                likesGrid
                    .opacity(likedOnly ? 1 : 0)
                    .allowsHitTesting(likedOnly)
                    .accessibilityHidden(!likedOnly)
                    .scrollDisabled(phase != .home || !likedOnly)
            }
        }
        .frame(maxWidth:.infinity,maxHeight:.infinity)
    }
    private var feedGrid: some View {
        let columns = gridColumns
        let waiting = library.feed.isEmpty && (!library.ready || library.loading)
        return ScrollView {
            if waiting {
                CatalogSkeleton(columns:columns)
            } else {
                if !library.feedWarning.isEmpty && !library.feed.isEmpty {
                    HStack {
                        Text(library.feedWarning).foregroundStyle(.secondary)
                        Spacer()
                        Button("Retry") { Task { await library.reload() } }.disabled(library.loading)
                    }.font(.subheadline).padding(.horizontal,AppLayout.margin)
                }
                posterGrid(library.feed,columns:columns,placement:.home)
            }
            if !library.feed.isEmpty {
                if library.loading { ProgressView().padding() }
                else if library.pageNeedsRetry, let n = library.nextPage {
                    Button("Load More") { Task { await library.reload(page:n) } }.buttonStyle(.glass).padding()
                }
            }
        }
        .animation(reduceMotion ? nil : Motion.fade,value:waiting)
        .onScrollGeometryChange(for:Bool.self) { geometry in
            geometry.visibleRect.maxY + 300 >= geometry.contentSize.height
        } action: { _,near in nearEnd = near }
        .task(id:automaticPage) { [page = automaticPage] in
            guard let page else { return }
            // Let the previous page lay out before deciding whether the end is still near.
            do { try await Task.sleep(for:.milliseconds(100)) } catch { return }
            if page == automaticPage { await library.reload(page:page) }
        }
        .modifier(BrowseControls(compact:$homeCompact,enabled:phase == .home && !likedOnly))
        .scrollDismissesKeyboard(.immediately)
        .overlay {
            if !waiting && library.feed.isEmpty {
                ContentUnavailableView {
                    Label("Catalog Unavailable",systemImage:"film")
                } actions: { Button("Try Again") { Task { await library.reload() } } }
            }
        }
        .refreshable { await library.reload() }
    }
    private var likesGrid: some View {
        ScrollView {
            posterGrid(library.likes,columns:gridColumns,placement:.likes)
        }
        .scrollDismissesKeyboard(.immediately)
        .overlay {
            if library.likes.isEmpty {
                ContentUnavailableView {
                    Label("No Likes Yet",systemImage:"heart")
                } description: { Text("Open a title and tap the heart to like it.") } actions: {
                    Button("Browse Titles") { likedOnly = false }.buttonStyle(.glass)
                }
            }
        }
    }
    private func posterGrid(_ items:[Title],columns:[GridItem],placement:ReleaseBadge.Placement) -> some View {
        LazyVGrid(columns:columns,alignment:.leading,spacing:18) {
            ForEach(items) { t in
                titleButton(t) { origin in
                    VStack(alignment:.leading,spacing:2) {
                        Art(title:t,origin:origin,radius:AppLayout.posterRadius)
                            .aspectRatio(2.0/3,contentMode:.fit)
                            .overlay(alignment:.topTrailing) {
                                if library.liked(t) {
                                    Image(systemName:"heart.fill").foregroundStyle(.pink).padding(7).background(.thinMaterial,in:Circle()).padding(8)
                                }
                            }
                            .padding(.bottom,5)
                        Text(t.name).font(.subheadline.bold()).lineLimit(2)
                        ReleaseBadge(title:t,placement:placement)
                    }.frame(maxWidth:.infinity,alignment:.leading)
                }
                .opacity(placement == .home && fading.contains(t.key) ? 0 : 1)
                .allowsHitTesting(placement != .home || !fading.contains(t.key))
                .transition(.opacity)
                .onScrollVisibilityChange(threshold:0.5) { visible in
                    if visible && placement == .home && !likedOnly && phase == .home && !showingCloud && detail == nil {
                        library.saw(t)
                    }
                }
            }
        }.padding(.horizontal,AppLayout.margin).padding(.top,8)
    }
    @ViewBuilder private var recentSearches: some View {
        if library.recentSearches.isEmpty {
            ContentUnavailableView("Search titles",systemImage:"magnifyingglass",
                description:Text("Search for a movie or TV show."))
        } else {
            List {
                Section {
                    ForEach(library.recentSearches,id:\.self) { recent in
                        Button {
                            query = recent
                            editing = false
                            library.remember(recent)
                        } label: {
                            Label(recent,systemImage:"clock.arrow.circlepath")
                                .frame(maxWidth:.infinity,alignment:.leading).contentShape(Rectangle())
                        }.buttonStyle(.plain)
                        .swipeActions {
                            Button("Delete",systemImage:"trash",role:.destructive) {
                                library.removeRecentSearch(recent)
                            }
                        }
                    }
                } header: {
                    HStack {
                        Text("Recent searches")
                        Spacer()
                        Button("Clear All") { library.clearRecentSearches() }
                    }.textCase(nil)
                }
                .listRowBackground(Color.clear)
            }
            .listStyle(.plain).scrollDismissesKeyboard(.immediately)
            .scrollContentBackground(.hidden)
        }
    }
    private var results: some View {
        let filtered = matches.filter { titleFilter.accepts(series:$0.series) }
        return List {
            searchRows(filtered).listRowBackground(Color.clear)
        }
        .listStyle(.plain)
        .scrollContentBackground(.hidden)
        // Keep the final direct-search action clear of the floating controls.
        .contentMargins(.bottom, ActionBarLayout.height + 20, for:.scrollContent)
        .scrollDismissesKeyboard(.immediately)
    }

    @ViewBuilder private func searchRows(_ filtered:[Title]) -> some View {
        Group {
            if !matches.isEmpty {
                let picker = Picker("Title type",selection:$titleFilter) {
                    ForEach(TitleFilter.allCases,id:\.self) { type in
                        Text(type.rawValue).tag(type)
                    }
                }
                Group {
                    if typeSize.isAccessibilitySize { picker.pickerStyle(.menu) }
                    else { picker.pickerStyle(.segmented) }
                }
                .listRowSeparator(.hidden)
            }
            if !suggestionsNotice.isEmpty {
                Text(suggestionsNotice).foregroundStyle(.secondary)
            } else if matches.isEmpty { Text("No matching titles").foregroundStyle(.secondary) }
            if filtered.isEmpty && !matches.isEmpty {
                ContentUnavailableView {
                    Label(titleFilter == .movies ? "No movies" : "No TV shows",systemImage:"magnifyingglass")
                } description: { Text("Try a different title type.") } actions: { Button("Show All") { titleFilter = .all } }
            }
            ForEach(filtered) { t in
                titleButton(t) { origin in
                    HStack(spacing:12) {
                        Art(title:t,origin:origin,radius:9,tracksRect:false).frame(width:48,height:72)
                        VStack(alignment:.leading,spacing:4) {
                            Text(highlight(t.name)).font(.headline)
                            ReleaseBadge(title:t,placement:.search)
                        }
                        Spacer()
                        Image(systemName:"chevron.right").foregroundStyle(.tertiary).font(.caption.bold())
                    }
                    .onGeometryChange(for:CGRect.self) { $0.frame(in:.global) } action: { rect in
                        origin.rect = rect
                        origin.radius = 16
                        origin.fromList = true
                    }
                }
                .swipeActions { Button(library.liked(t) ? "Unlike" : "Like",systemImage:"heart") { library.toggle(t) }.tint(.pink) }
            }
            if term.count < 2 {
                Text("Select a title above or enter at least two characters to search sources.")
                    .foregroundStyle(.secondary)
            } else {
                Button { direct() } label: {
                    let action = library.sourceAction(for:Title(id:"query",name:term))
                    Label("\(action) for “\(term)”",systemImage:"magnifyingglass")
                }
            }
        }
    }
    private func highlight(_ name:String) -> AttributedString {
        var label = AttributedString(name)
        if let range = label.range(of:term,options:[.caseInsensitive,.diacriticInsensitive]) {
            label[range].foregroundColor = .accentColor
        }
        return label
    }
    private func titleButton<Content:View>(_ t:Title,@ViewBuilder content:@escaping (PosterOrigin) -> Content) -> some View {
        let selected = library.taste.savedMore.contains(t.key)
        return PosterCell { origin in
            Button { open(t,from:origin) } label: {
                content(origin).contentShape(Rectangle()).accessibilityElement(children:.combine)
            }
            .buttonStyle(PosterPress())
            .contextMenu {
                Button("Show More Like This",systemImage:selected ? "hand.thumbsup.fill" : "hand.thumbsup") {
                    feedback(.more,for:t)
                }
                .accessibilityAddTraits(selected ? .isSelected : [])
                Button("Show Less Like This",systemImage:"hand.thumbsdown") { feedback(.hide,for:t) }
            }
        }
    }
    private func open(_ title:Title,from origin:PosterOrigin) {
        library.remember(term)
        library.learn(phase == .results ? .searched : .opened,from:title)
        editing = false
        detail = (title,origin)
    }
    private func openCloud() {
        editing = false
        cloud = CloudControls()
        withAnimation(reduceMotion ? Motion.fade : Motion.disclosure) { showingCloud = true }
    }
    private func closeCloud() {
        cloudEditing = false
        withAnimation(reduceMotion ? Motion.fade : Motion.disclosure) { showingCloud = false }
    }
    private func direct() {
        guard term.count >= 2 else { return }
        library.remember(term)
        editing = false
        sources = Title(id:"query",name:term)
    }
    private func search(_ request:SuggestionRequest) async {
        guard !Task.isCancelled, suggestionRequest == request, displayed != request else { return }
        guard !request.term.isEmpty else {
            displayed = nil
            matches = []
            return
        }
        do { try await Task.sleep(for:.milliseconds(300)) } catch { return }
        let response = await Catalog.matches(request.term)
        guard !Task.isCancelled, suggestionRequest == request else { return }
        suggestionsNotice = response.notice
        matches = response.rows
        displayed = request
    }
}
