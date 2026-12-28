import SwiftUI

@main struct TBotApp: App {
    @State private var library = Library()
    @AppStorage("appearance") private var appearance = "System"
    var body: some Scene {
        WindowGroup {
            Group {
                if library.ready {
                    TabView {
                        Tab("Home",systemImage:"house.fill") { Home() }
                        Tab("Likes",systemImage:"heart") {
                            NavigationStack {
                                Posters(titles:library.likes)
                                    .overlay { if library.likes.isEmpty { ContentUnavailableView("No Likes Yet",systemImage:"heart",description:Text("Tap the heart on a movie or show to keep it here.")) } }
                                    .navigationTitle("Likes")
                            }
                        }
                        Tab("Cloud",systemImage:"cloud") { Cloud() }
                        Tab(role:.search) { Search() }
                    }
                    .tabBarMinimizeBehavior(.onScrollDown)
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
            AsyncImage(url: URL(string:url),transaction:Transaction(animation:.easeIn(duration:0.25))) { phase in
                if let image = phase.image { image.resizable().scaledToFill() }
                else { Text(title.name).font(.headline).multilineTextAlignment(.center).padding(5) }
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
struct Actions: View {
    let title: Title
    var season = 0
    @State private var show = false
    var body: some View {
        HStack(spacing:12) {
            Button { show = true } label: {
                Label("Find Sources",systemImage:"magnifyingglass")
                    .font(.headline).padding(.horizontal,25).frame(minHeight:46)
                    .foregroundStyle(.black).background(.white,in:Capsule())
            }.buttonStyle(.plain)
            Like(title:title)
        }
        .sheet(isPresented:$show) { Results(title:title,season:season) }
    }
}
struct Spotlight: View {
    let title: Title
    @State private var detail = false
    var body: some View {
        ZStack(alignment:.bottom) {
            Art(title:title,wide:true).onTapGesture { detail = true }
            LinearGradient(colors:[.black.opacity(0.32),.clear,.black.opacity(0.12),.black],startPoint:.top,endPoint:.bottom).allowsHitTesting(false)
            VStack(spacing:10) {
                Button { detail = true } label: {
                    AsyncImage(url:URL(string:title.logo)) { phase in
                        if let image = phase.image { image.resizable().scaledToFit() }
                        else { Text(title.name).font(.largeTitle.bold()).multilineTextAlignment(.center) }
                    }.frame(maxWidth:270,maxHeight:98)
                }.accessibilityLabel(title.name)
                Text(title.subtitle).font(.subheadline.weight(.medium))
                Actions(title:title).padding(.top,6)
            }.padding(.bottom,44)
        }.foregroundStyle(.white).sheet(isPresented:$detail) { Detail(title:title) }
    }
}
struct Home: View {
    @Environment(Library.self) var library
    @State private var settings = false
    var body: some View {
        NavigationStack {
            ScrollView {
                VStack(alignment:.leading,spacing:20) {
                    TabView {
                        ForEach(Title.featured) { title in Spotlight(title:title) }
                    }.tabViewStyle(.page).frame(height:475)
                        .overlay(alignment:.top) {
                            HStack {
                                Text("TBot").font(.largeTitle.weight(.heavy)).shadow(radius:6)
                                Spacer()
                                Button { settings = true } label: { Image(systemName:"gearshape").frame(width:26,height:30) }
                                    .buttonStyle(.glass).buttonBorderShape(.circle).accessibilityLabel("Settings")
                            }.foregroundStyle(.white).padding(.horizontal,20).padding(.top,60)
                        }
                    if library.loading && library.movies.isEmpty { ProgressView().frame(maxWidth:.infinity) }
                    Shelf(name:"Trending Movies",titles:library.movies)
                    Shelf(name:"Popular TV Shows",titles:library.shows)
                    Shelf(name:"Science Fiction",titles:(library.movies + library.shows).filter { $0.genre.lowercased().hasPrefix("sci") })
                    if !library.loading && (library.movies.isEmpty || library.shows.isEmpty) {
                        Button("Retry Catalog") { Task { await library.reload() } }.frame(maxWidth:.infinity)
                    }
                }.padding(.bottom,30)
            }.ignoresSafeArea(edges:.top).toolbar(.hidden,for:.navigationBar)
                .refreshable { await library.reload() }
                .sheet(isPresented:$settings) { SettingsScreen() }
        }
    }
}
struct Shelf: View {
    let name: String
    let titles: [Title]
    var body: some View {
        if !titles.isEmpty {
            VStack(alignment:.leading,spacing:10) {
                NavigationLink { Posters(titles:titles).navigationTitle(name) } label: {
                    HStack { Text(name).font(.title2.bold()); Image(systemName:"chevron.right").font(.headline).foregroundStyle(.secondary) }
                }.buttonStyle(.plain).padding(.horizontal,20)
                ScrollView(.horizontal) {
                    LazyHStack(spacing:10) {
                        ForEach(titles.prefix(18)) { t in Tile(title:t).frame(width:108) }
                    }.padding(.horizontal,20)
                }.scrollIndicators(.hidden)
            }
        }
    }
}
struct Tile: View {
    let title: Title
    @State private var detail = false
    var body: some View {
        Button { detail = true } label: {
            Art(title:title).aspectRatio(2.0/3.0,contentMode:.fit).clipShape(.rect(cornerRadius:13))
        }.buttonStyle(.plain).sheet(isPresented:$detail) { Detail(title:title) }
    }
}
struct Posters: View {
    let titles: [Title]
    var body: some View {
        ScrollView {
            LazyVGrid(columns:[GridItem(.adaptive(minimum:96),spacing:10)],spacing:12) {
                ForEach(titles) { t in Tile(title:t) }
            }.padding()
        }
    }
}
struct Close: View {
    @Environment(\.dismiss) private var dismiss
    var body: some View { Button("Close", systemImage:"xmark") { dismiss() }.labelStyle(.iconOnly) }
}
struct Detail: View {
    @State var title: Title
    @State private var season = 0
    var body: some View {
        ScrollView {
            VStack(spacing:17) {
                Art(title:title,wide:true).frame(height:340)
                    .overlay { LinearGradient(colors:[.clear,Color(uiColor:.systemBackground)],startPoint:.center,endPoint:.bottom) }
                    .overlay(alignment:.bottom) { Text(title.name).font(.largeTitle.bold()).multilineTextAlignment(.center).padding(.horizontal) }
                Text(title.subtitle).foregroundStyle(.secondary).font(.subheadline)
                if title.series {
                    Picker("Season", selection:$season) {
                        Text("All Seasons").tag(0)
                        ForEach(title.seasons,id:\.self) { n in Text("Season \(n)").tag(n) }
                    }.pickerStyle(.menu).buttonStyle(.glass)
                }
                Actions(title:title,season:season)
                Text(title.overview).frame(maxWidth:.infinity,alignment:.leading).padding(.horizontal,22).lineSpacing(4)
            }
        }.overlay(alignment:.topTrailing) { Close().buttonStyle(.glass).buttonBorderShape(.circle).padding() }
        .task {
            if let data = try? await Catalog.read("meta/\(title.kind)/\(title.id)"), let obj = data["meta"] as? Object, var full = Title.parse(obj) {
                if title.overview.isEmpty && !title.artwork.isEmpty { full.artwork = title.artwork }
                title = full
            }
        }
    }
}
struct Search: View {
    @State private var query = ""
    @State private var titles = [Title]()
    @State private var busy = false
    @State private var direct: Title?
    var body: some View {
        NavigationStack {
            VStack(spacing:0) {
                if !query.trimmingCharacters(in:.whitespaces).isEmpty {
                    Button { direct = Title(id:"query",name:query.trimmingCharacters(in:.whitespaces)) } label: {
                        Label("Search sources for “\(query)”",systemImage:"magnifyingglass").lineLimit(2)
                    }.padding()
                    if busy { ProgressView() }
                } else { ContentUnavailableView("Search TBot",systemImage:"magnifyingglass",description:Text("Find a movie, show, or release by name.")) }
                Posters(titles:titles)
            }.navigationTitle("Search").searchable(text:$query,prompt:"Movies, TV shows, and releases")
            .sheet(item:$direct) { Results(title:$0,season:0) }
            .task(id:query) {
                titles = []
                busy = false
                guard !query.isEmpty else { return }
                try? await Task.sleep(for:.milliseconds(400))
                guard !Task.isCancelled else { return }
                busy = true
                async let m = Catalog.list("movie",query:query)
                async let s = Catalog.list("series",query:query)
                let movies = (try? await m) ?? []
                let shows = (try? await s) ?? []
                guard !Task.isCancelled else { return }
                titles = movies + shows
                busy = false
            }
        }
    }
}
