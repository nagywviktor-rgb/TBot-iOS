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
                .contentTransition(.symbolEffect(.replace)).frame(width:26,height:29)
        }.buttonStyle(.glass).buttonBorderShape(.circle).accessibilityLabel(library.liked(title) ? "Unlike" : "Like")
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
    @State private var searching = false
    @State private var likedOnly = false
    @State private var selected: Title?
    @State private var sources: Title?
    @FocusState private var editing: Bool
    @Namespace private var posters
    @Environment(\.dynamicTypeSize) private var typeSize
    private var term: String { query.trimmingCharacters(in:.whitespacesAndNewlines) }
    private var titles: [Title] { likedOnly ? library.likes : library.feed }

    var body: some View {
        NavigationStack {
            Group {
                if term.isEmpty { grid } else { results }
            }
            .navigationTitle(screenTitle).navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement:.topBarLeading) {
                    Button(likedOnly ? "Home" : "Likes",systemImage:likedOnly ? "house" : "heart") {
                        editing = false
                        query = ""
                        likedOnly.toggle()
                    }
                }
                ToolbarItem(placement:.topBarTrailing) {
                    Button("Settings",systemImage:"gearshape") { editing = false; settings = true }
                }
            }
            .safeAreaInset(edge:.bottom) { dock }
            .navigationDestination(item:$selected) { title in
                Detail(title:title).navigationTransition(.zoom(sourceID:title.key,in:posters))
            }
            .sheet(isPresented:$settings,onDismiss:{ Task { await library.reload() } }) { SettingsScreen() }
            .sheet(item:$sources) { Results(title:$0,season:0) }
            .sensoryFeedback(.selection,trigger:likedOnly)
            .task(id:term) { await search(term) }
        }
    }
    private var screenTitle: String { term.isEmpty ? (likedOnly ? "Likes" : "TBot") : "Search" }
    private var grid: some View {
        ScrollView {
            LazyVGrid(columns:[GridItem(.adaptive(minimum:typeSize.isAccessibilitySize ? 245 : 140,maximum:245),spacing:15)],alignment:.leading,spacing:22) {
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
                            Text(t.name).font(.subheadline.bold()).lineLimit(2)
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
            if searching { ProgressView("Finding titles…") }
            if !searching && matches.isEmpty { Text("No matching titles").foregroundStyle(.secondary) }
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
                Label("Search sources for “\(term)”",systemImage:"magnifyingglass")
            }
        }.listStyle(.plain).scrollDismissesKeyboard(.interactively)
    }
    private func highlight(_ name:String) -> AttributedString {
        var label = AttributedString(name)
        if let range = label.range(of:term,options:[.caseInsensitive,.diacriticInsensitive]) {
            label[range].foregroundColor = .accentColor
        }
        return label
    }
    private func titleButton<Content:View>(_ t:Title,@ViewBuilder content:() -> Content) -> some View {
        Button { editing = false; selected = t } label: {
            content().contentShape(Rectangle()).accessibilityElement(children:.combine)
        }
        .buttonStyle(.plain)
        .matchedTransitionSource(id:t.key,in:posters)
        .contextMenu {
            Button("Show Details",systemImage:"info.circle") { editing = false; selected = t }
            Button("Find Sources",systemImage:"magnifyingglass") { editing = false; sources = t }
            Button(library.liked(t) ? "Unlike" : "Like",systemImage:library.liked(t) ? "heart.slash" : "heart") { library.toggle(t) }
            Button("Copy Title",systemImage:"doc.on.doc") { UIPasteboard.general.string = t.name }
            ShareLink(item:"\(t.name) · \(t.caption)")
        }
    }
    private var dock: some View {
        GlassEffectContainer(spacing:12) {
            HStack(spacing:12) {
                HStack(spacing:8) {
                    Image(systemName:"magnifyingglass").foregroundStyle(.secondary)
                    TextField("Search titles",text:$query).focused($editing)
                        .submitLabel(.search).autocorrectionDisabled().onSubmit { editing = false }
                    if !query.isEmpty {
                        Button("Clear",systemImage:"xmark.circle.fill") { query = "" }
                            .labelStyle(.iconOnly).foregroundStyle(.secondary)
                    }
                }.padding(.horizontal,16).frame(minHeight:52).glassEffect(.regular,in:.capsule)
                if editing {
                    Button("Done",systemImage:"checkmark") { editing = false }.labelStyle(.iconOnly)
                        .buttonStyle(.glass).buttonBorderShape(.circle).controlSize(.large)
                } else { CloudLink() }
            }
        }.padding(.horizontal,16).padding(.vertical,9)
    }
    private func direct() {
        guard !term.isEmpty else { return }
        editing = false
        sources = Title(id:"query",name:term)
    }
    private func search(_ text:String) async {
        matches = []
        searching = !text.isEmpty
        guard !text.isEmpty else { return }
        do { try await Task.sleep(for:.milliseconds(300)) } catch { return }
        let rows = await Catalog.matches(text)
        guard !Task.isCancelled, term == text else { return }
        matches = rows
        searching = false
    }
}

struct CloudLink: View {
    var body: some View {
        NavigationLink { Cloud() } label: {
            Label("Cloud",systemImage:"icloud").font(.headline).frame(minHeight:30)
        }.buttonStyle(.glass).controlSize(.large).buttonBorderShape(.capsule)
    }
}
