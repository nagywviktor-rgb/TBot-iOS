import SwiftUI

struct Detail: View {
    @Environment(Library.self) private var library
    @State var title: Title
    @State private var showSources = false
    @State private var showStatus = false
    @State private var cast = [Object]()
    @State private var loading = true
    @State private var failed = false
    @State private var attempt = 0
    @Environment(\.dynamicTypeSize) private var typeSize

    var body: some View {
        ScrollView {
            VStack(spacing:15) {
                Art(title:title,wide:true)
                    .frame(height:290)
                    .overlay { LinearGradient(colors:[.clear,Color(uiColor:.systemBackground)],startPoint:.center,endPoint:.bottom) }
                    .accessibilityHidden(true)
                VStack(spacing:10) {
                    Text(title.name).font(.largeTitle.bold()).multilineTextAlignment(.center).textSelection(.enabled)
                    Text([title.caption,title.genre,title.duration].filter { !$0.isEmpty }.joined(separator:" · "))
                        .multilineTextAlignment(.center).font(.subheadline).foregroundStyle(.secondary)
                    HStack {
                        if let score = title.rating, score > 0 {
                            Label(score.formatted(.number.precision(.fractionLength(1))),systemImage:"star.fill")
                                .font(.subheadline.bold()).foregroundStyle(.orange)
                        }
                        Button { showStatus = true } label: {
                            HStack(spacing:6) { ReleaseBadge(title:title); Image(systemName:"chevron.down").font(.caption2.bold()) }
                        }.buttonStyle(.glass).accessibilityHint("Show release details")
                    }
                }.padding(.horizontal).padding(.top,-45)
                if !title.overview.isEmpty {
                    Text(title.overview).lineSpacing(4).frame(maxWidth:.infinity,alignment:.leading).padding(.horizontal,20)
                }
                if loading { ProgressView() }
                if failed {
                    Button("Retry Details",systemImage:"arrow.clockwise") { attempt += 1 }
                }
                if !cast.isEmpty { credits }
            }.padding(.bottom,20)
        }
        .ignoresSafeArea(edges:.top)
        .navigationTitle("").navigationBarTitleDisplayMode(.inline)
        .toolbar(.hidden,for:.bottomBar)
        .toolbar { ToolbarItem(placement:.topBarTrailing) { Like(title:title) } }
        // Reserve the full row for the primary action, independent of Home's search toolbar.
        .safeAreaInset(edge:.bottom,spacing:0) {
            GlassEffectContainer {
                HStack(spacing:10) {
                    Button { showSources = true } label: {
                        Label(library.sourceAction(for:title),systemImage:"magnifyingglass")
                            .labelStyle(.titleAndIcon).font(.headline)
                            .multilineTextAlignment(.center)
                            .fixedSize(horizontal:false,vertical:true)
                            .frame(maxWidth:.infinity,minHeight:30)
                    }.buttonStyle(.glassProminent).controlSize(.large).buttonBorderShape(.capsule)
                    if !typeSize.isAccessibilitySize {
                        NavigationLink { Cloud() } label: {
                            Label("Cloud",systemImage:"icloud").labelStyle(.iconOnly)
                                .font(.title3).frame(width:30,height:30)
                        }.buttonStyle(.glass).controlSize(.large).buttonBorderShape(.circle)
                    }
                }
            }.padding(.horizontal,16).padding(.vertical,9)
        }
        .sensoryFeedback(.impact(weight:.light),trigger:showSources) { _,open in open }
        .tbotSheet(isPresented:$showStatus) { ReleaseInfo(title:title) }
        .tbotSheet(isPresented:$showSources) { Results(title:title, library:library) }
        .task(id:attempt) { await load() }
    }

    private var credits: some View {
        VStack(alignment:.leading,spacing:12) {
            Text("Cast").font(.title2.bold()).padding(.horizontal,20)
            ScrollView(.horizontal) {
                LazyHStack(alignment:.top,spacing:14) {
                    ForEach(cast.indices,id:\.self) { i in
                        let person = cast[i]
                        VStack(spacing:5) {
                            AsyncImage(url:URL(string:artURL(person.str("profilePath"),size:"w185"))) { phase in
                                if let image = phase.image { image.resizable().scaledToFill() }
                                else { Image(systemName:"person.fill").font(.title).foregroundStyle(.secondary) }
                            }.frame(width:74,height:74).background(.quaternary,in:Circle()).clipShape(Circle())
                            Text(person.str("name")).font(.caption.bold())
                            Text(person.str("character")).font(.caption2).foregroundStyle(.secondary)
                        }.multilineTextAlignment(.center).lineLimit(2).frame(width:92)
                    }
                }.padding(.horizontal,16)
            }.scrollIndicators(.hidden)
        }
    }
    private func load() async {
        loading = true
        failed = false
        defer { loading = false }
        if let id = title.tmdbID,
           let data = try? await Engine.call("/api/discovery/title/\(title.media)/\(id)"),
           let full = Title.tmdb(data) {
            title = full
            cast = data.rows("cast")
            return
        }
        if title.id.hasPrefix("tt"), let data = try? await Catalog.read("meta/\(title.kind)/\(title.id)"),
           let obj = data["meta"] as? Object,let full = Title.parse(obj) {
            title = full
            cast = (obj["cast"] as? [String] ?? []).map { ["name":$0] }
        } else { failed = true }
    }
}
