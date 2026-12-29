import SwiftUI

struct Detail: View {
    @State var title: Title
    let origin: PosterOrigin
    let safeArea: EdgeInsets
    let dismiss: () -> Void
    let showSources: (Title) -> Void
    let showCloud: () -> Void
    @Environment(Library.self) private var library
    @Environment(\.accessibilityReduceMotion) private var reduceMotion
    @State private var progress: CGFloat = 0
    @State private var startFrame: CGRect?
    @State private var drag = CGSize.zero
    @GestureState private var dragging = false
    @State private var closing = false
    @State private var backdrop: Image?
    @State private var showStatus = false
    @State private var cast = [Object]()
    @State private var loading = true
    @State private var failed = false
    @State private var attempt = 0

    var body: some View {
        GeometryReader { screen in
            let bounds = screen.frame(in:.global)
            let side = max(12,bounds.width * 0.03)
            let left = max(side,safeArea.leading)
            let right = max(side,safeArea.trailing)
            let top = max(16,safeArea.top + 6)
            let bottom = max(12,side)
            let card = CGRect(x:bounds.minX + left,y:bounds.minY + top,
                              width:max(1,bounds.width - left - right),
                              height:max(1,bounds.height - top - bottom))
            let fraction = min(1,drag.width / card.width)
            ZStack(alignment:.topLeading) {
                DetailBackground(image:backdrop ?? origin.image)
                    .opacity(progress * (1 - fraction * 0.85))
                    .contentShape(Rectangle())
                    .onTapGesture { close() }
                page
                    .frame(width:card.width,height:card.height)
                    .modifier(PosterZoom(origin:origin,source:startFrame ?? origin.rect,destination:card,
                                         reduceMotion:reduceMotion,progress:progress))
                    .scaleEffect(1 - fraction * 0.32)
                    .offset(x:left + drag.width,y:top + drag.height)
                    .simultaneousGesture(dismissGesture(card))
            }
            .frame(width:bounds.width,height:bounds.height,alignment:.topLeading)
        }
        .accessibilityAction(.escape) { close() }
        .onChange(of:dragging) { _,active in
            if !active && !closing && drag != .zero { cancelDrag() }
        }
        .onAppear {
            guard progress == 0, !closing else { return }
            // Keyboard dismissal can move a search row while the card is opening.
            startFrame = origin.rect
            withAnimation(PosterZoom.animation(opening:true)) { progress = 1 }
        }
        .tbotSheet(isPresented:$showStatus) { ReleaseInfo(title:title) }
        .task(id:attempt) { await load() }
    }

    private func dismissGesture(_ card:CGRect) -> some Gesture {
        DragGesture(minimumDistance:8,coordinateSpace:.global)
            .updating($dragging) { _,active,_ in active = true }
            .onChanged { value in
                let delta = value.translation
                guard !closing, !reduceMotion, value.startLocation.x < card.minX + 26,
                      drag != .zero || delta.width > abs(delta.height) * 2 else { return }
                drag = CGSize(width:max(0,delta.width),height:delta.height * 0.25)
            }
            .onEnded { value in
                let delta = value.translation
                guard value.startLocation.x < card.minX + 26, delta.width > abs(delta.height),
                      delta.width > card.width * 0.26 ||
                      (delta.width > 32 && value.predictedEndTranslation.width > card.width * 0.48)
                else { cancelDrag(); return }
                close()
            }
    }

    private func cancelDrag() {
        guard !closing, drag != .zero else { return }
        withAnimation(reduceMotion ? nil : .spring(duration:0.3,bounce:0.14)) { drag = .zero }
    }

    private func close() {
        guard !closing else { return }
        closing = true
        startFrame = origin.rect
        withAnimation(PosterZoom.animation(opening:false),completionCriteria:.logicallyComplete) {
            drag = .zero
            progress = 0
        } completion: {
            dismiss()
        }
    }

    private var page: some View {
        ScrollView {
            VStack(spacing:15) {
                header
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
                }.padding(.horizontal).padding(.top,-15)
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
        .scrollIndicators(.hidden)
        .safeAreaInset(edge:.bottom,spacing:0) { actions }
        .overlay(alignment:.top) {
            HStack {
                Button("Back",systemImage:"chevron.left") { close() }
                Spacer()
                Like(title:title)
            }
            .labelStyle(.iconOnly).buttonStyle(.glass).buttonBorderShape(.circle)
            .controlSize(.large).padding(12)
        }
        .background(Color(uiColor:.systemBackground))
    }

    private var header: some View {
        AsyncImage(url:title.artwork.isEmpty ? nil : URL(string:title.artwork),
                   transaction:Transaction(animation:reduceMotion ? nil : Motion.artwork)) { phase in
            if let image = phase.image {
                image.resizable().scaledToFit()
                    .transition(.opacity)
                    .onAppear { withAnimation(reduceMotion ? nil : Motion.artwork) { backdrop = image } }
            } else {
                Rectangle().fill(.quaternary).aspectRatio(16.0/9,contentMode:.fit)
                    .overlay {
                        if let poster = origin.image {
                            Color.clear
                                .overlay { poster.resizable().scaledToFill().blur(radius:24) }
                                .overlay { poster.resizable().scaledToFit() }
                        } else {
                            Image(systemName:title.series ? "tv" : "film").foregroundStyle(.secondary)
                        }
                    }
                    .clipped()
                    .transition(.opacity)
            }
        }
        .frame(maxWidth:.infinity)
        .overlay {
            LinearGradient(colors:[.clear,Color(uiColor:.systemBackground)],startPoint:UnitPoint(x:0.5,y:0.65),endPoint:.bottom)
        }
        .accessibilityHidden(true)
    }

    private var actions: some View {
        GlassEffectContainer(spacing:8) {
            HStack(spacing:12) {
                Button { showSources(title) } label: {
                    Label(library.sourceAction(for:title),systemImage:"magnifyingglass")
                        .font(.headline).foregroundStyle(.white)
                        .lineLimit(1).minimumScaleFactor(0.75)
                        .frame(maxWidth:.infinity,minHeight:48)
                        .background(.blue,in:Capsule())
                        .contentShape(Capsule())
                }
                .glassEffect(.regular.interactive(),in:.capsule)
                Button(action:showCloud) {
                    Image(systemName:"icloud").font(.title3).frame(width:48,height:48).contentShape(Circle())
                }
                .glassEffect(.regular.interactive(),in:.circle)
                .accessibilityLabel("Cloud")
            }
            .buttonStyle(.plain)
            .dynamicTypeSize(...DynamicTypeSize.xxxLarge)
        }
        .padding(.horizontal,14).padding(.top,8)
        .padding(.bottom,safeArea.bottom > 70 ? 22 : max(12,safeArea.bottom - 12))
        .background(Color(uiColor:.systemBackground))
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
