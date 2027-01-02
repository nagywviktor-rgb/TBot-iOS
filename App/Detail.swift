import SwiftUI

// Only these two transforms observe live drag samples. Keep the header, cast,
// controls and scroll layout out of the gesture's frame-by-frame updates.
// Never branch structurally on `axis`, or switching from horizontal to vertical
// remounts the Details view and flashes the artwork placeholder.
private struct DetailDragLayer: ViewModifier {
    @Binding var drag: CGSize
    let axis: DetailSwipeAxis
    let width: CGFloat
    let height: CGFloat
    let background: Bool

    @ViewBuilder func body(content:Content) -> some View {
        let isVertical = axis == .vertical
        let pull = max(0,drag.height)
        let damped = pull / (1 + pull / max(1,height * 1.4))
        let hFraction = min(1,max(0,drag.width) / max(1,width))
        let bgOpacity = isVertical
            ? (1 - min(1,damped / 44))
            : (1 - hFraction * 0.85)
        let scale = isVertical
            ? max(0.76,1 - damped / max(1,height * 1.15))
            : (1 - hFraction * 0.32)
        let offset = isVertical
            ? CGSize(width:drag.width * 0.18,height:damped * 0.62)
            : drag

        if background {
            content.opacity(bgOpacity)
        } else {
            content.scaleEffect(scale).offset(offset)
        }
    }
}

// Measure both layouts at the actual text width, including Dynamic Type.
private struct Synopsis: View {
    let text: String
    @Environment(\.accessibilityReduceMotion) private var reduced
    @State private var expanded = false
    @State private var fullHeight:CGFloat = 0
    @State private var previewHeight:CGFloat = 0

    private func paragraph(_ limit:Int?) -> some View {
        Text(text).lineSpacing(4).lineLimit(limit)
            .fixedSize(horizontal:false,vertical:true)
            .frame(maxWidth:.infinity,alignment:.leading)
    }

    var body: some View {
        VStack(alignment:.leading,spacing:0) {
            paragraph(expanded ? nil : 4)
                .clipped()
                .background {
                    paragraph(nil).hidden()
                        .onGeometryChange(for:CGFloat.self) { $0.size.height } action: { fullHeight = $0 }
                }
                .onGeometryChange(for:CGFloat.self) { $0.size.height } action: { height in
                    if !expanded { previewHeight = height }
                }
            if expanded || fullHeight > previewHeight + 0.5 {
                Button {
                    withAnimation(reduced ? nil : Motion.disclosure) { expanded.toggle() }
                } label: {
                    HStack(spacing:5) {
                        Text(expanded ? "Less" : "More")
                        Image(systemName:expanded ? "chevron.up" : "chevron.down").font(.caption2.bold())
                    }
                    .font(.subheadline.weight(.semibold))
                    .foregroundStyle(Color.primary.opacity(0.86))
                    .frame(minWidth:44,minHeight:44,alignment:.leading)
                    .contentShape(Rectangle())
                }
                .buttonStyle(.plain)
            }
        }
    }
}

struct Detail: View {
    @State var title: Title
    let origin: PosterOrigin
    let safeArea: EdgeInsets
    let headerGlass: CGRect?
    let glassTop: CGFloat?
    let visible: Bool
    let dismiss: () -> Void
    let showSources: (Title) -> Void
    let showCloud: () -> Void
    @Environment(Library.self) private var library
    @Environment(\.accessibilityReduceMotion) private var reduceMotion
    @ScaledMetric(relativeTo:.caption) private var castWidth:CGFloat = 112
    @ScaledMetric(relativeTo:.largeTitle) private var titleOverlap:CGFloat = 28
    @Environment(\.dynamicTypeSize) private var typeSize
    @State private var progress: CGFloat = 0
    @State private var dismissal: CGFloat = 0
    @State private var startFrame: CGRect?
    @State private var drag = CGSize.zero
    @State private var dragAxis: DetailSwipeAxis = .horizontal
    @State private var closing = false
    @State private var fullyOpen = false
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
            ZStack(alignment:.topLeading) {
                AppSurface.canvas
                    .modifier(DetailBackdropFade(progress:progress,dismissal:dismissal,fastClear:origin.fromList))
                    .modifier(DetailDragLayer(drag:$drag,axis:dragAxis,width:card.width,height:card.height,background:true))
                    .contentShape(Rectangle())
                    .onTapGesture { close() }
                page
                    .frame(width:card.width,height:card.height)
                    .background(AppSurface.canvas)
                    .modifier(PosterZoom(origin:origin,source:startFrame ?? origin.rect,destination:card,
                                         reduceMotion:reduceMotion,progress:progress,dismissal:dismissal,
                                         headerGlass:headerGlass,glassTop:glassTop,
                                         canvas:AppSurface.canvas))
                    .modifier(DetailDragLayer(drag:$drag,axis:dragAxis,width:card.width,height:card.height,background:false))
                    .offset(x:left,y:top)
            }
            .frame(width:bounds.width,height:bounds.height,alignment:.topLeading)
            .contentShape(Rectangle())
            .gesture(DetailSwipe(width:card.width,height:card.height) { axis, delta in
                guard !closing, !reduceMotion else { return }
                dragAxis = axis
                switch axis {
                case .horizontal:
                    drag = CGSize(width:max(0,delta.x),height:delta.y * 0.2)
                case .vertical:
                    drag = CGSize(width:delta.x,height:max(0,delta.y))
                }
            } finished: { dismiss in
                if dismiss { close() } else { cancelDrag() }
            })
        }
        .background {
            if !reduceMotion && visible && (!fullyOpen || closing) {
                TransitionRefresh()
            }
        }
        .accessibilityAction(.escape) { close() }
        .onAppear {
            guard progress == 0, !closing else { return }
            // Keyboard dismissal can move a search row while the card is opening.
            startFrame = origin.rect
            withAnimation(PosterZoom.animation(opening:true),completionCriteria:.logicallyComplete) {
                progress = 1
            } completion: {
                if !closing { fullyOpen = true }
            }
        }
        .tbotSheet(isPresented:$showStatus) { ReleaseInfo(title:title) }
        .task(id:attempt) { await load() }
    }

    private func cancelDrag() {
        guard !closing, drag != .zero else { return }
        let animation: Animation? = reduceMotion ? nil
            : (dragAxis == .vertical ? .spring(duration:0.38,bounce:0.16) : .spring(duration:0.3,bounce:0.14))
        withAnimation(animation) { drag = .zero }
    }

    private func close() {
        guard !closing else { return }
        closing = true
        // While opening, keep the same starting frame even if the keyboard
        // moved the row. Retarget the in-flight animation from where it is.
        if fullyOpen && !origin.rect.isEmpty { startFrame = origin.rect }
        withAnimation(PosterZoom.animation(opening:false),completionCriteria:.logicallyComplete) {
            drag = .zero
            if !fullyOpen { progress = 0 }
            dismissal = 1
        } completion: {
            dismiss()
        }
    }

    private var page: some View {
        ScrollView {
            VStack(spacing:0) {
                header
                    .padding(.bottom,-titleOverlap)
                    .zIndex(0)
                metadata
                    .background {
                        AppSurface.canvas.padding(.top,titleOverlap)
                    }
                    .zIndex(1)
            }.padding(.bottom,20)
        }
        .scrollClipDisabled() // The outer card owns the only crop, including during zoom.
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
            .background { ControlGuard() }
        }
    }

    private var metadata: some View {
        VStack(spacing:15) {
            VStack(spacing:7) {
                Text(title.name).font(.largeTitle.bold()).multilineTextAlignment(.center).textSelection(.enabled)
                Text([title.caption,title.genre,title.duration].filter { !$0.isEmpty }.joined(separator:" · "))
                    .multilineTextAlignment(.center).font(.footnote.weight(.medium)).foregroundStyle(.secondary)
                let layout = typeSize.isAccessibilitySize
                    ? AnyLayout(VStackLayout(spacing:8)) : AnyLayout(HStackLayout(spacing:14))
                layout {
                    if let score = title.rating, score > 0 {
                        let rating = score.formatted(.number.precision(.fractionLength(1)))
                        Text(rating)
                            .font(.subheadline.bold()).monospacedDigit().foregroundStyle(Color.primary.opacity(0.89))
                            .accessibilityLabel("Rating \(rating) out of 10")
                        if !typeSize.isAccessibilitySize {
                            Divider().frame(height:12)
                        }
                    }
                    Button { showStatus = true } label: {
                        HStack(spacing:6) { ReleaseBadge(title:title); Image(systemName:"chevron.down").font(.caption2.bold()) }
                            .frame(minHeight:36)
                            .contentShape(Rectangle())
                    }.buttonStyle(.plain).accessibilityHint("Show release details")
                }
            }.padding(.horizontal,20)
            if !title.overview.isEmpty {
                Synopsis(text:title.overview).id(title.overview).padding(.horizontal,20)
            }
            if loading { ProgressView() }
            if failed {
                Button("Retry Details",systemImage:"arrow.clockwise") { attempt += 1 }
            }
            if !cast.isEmpty { credits }
        }
    }

    private var headerArtwork: some View {
        Artwork(url:title.artwork.isEmpty ? nil : URL(string:title.artwork),pixels:1440,
                animation:reduceMotion ? nil : PosterZoom.artworkFade) { phase in
            if let image = phase.image {
                image.resizable().scaledToFill()
                    .scaleEffect(1.005) // Cover fractional pixels at the top and sides.
                    .transition(.opacity)
            } else {
                Rectangle().fill(.quaternary)
                    .overlay {
                        if let poster = origin.image {
                            Color.clear
                                .overlay { poster.resizable().scaledToFill().blur(radius:24) }
                                .overlay {
                                    if phase.error != nil || title.artwork.isEmpty {
                                        poster.resizable().scaledToFit()
                                    }
                                }
                        } else {
                            Image(systemName:title.series ? "tv" : "film").foregroundStyle(.secondary)
                        }
                    }
                    .clipped()
                    .transition(.opacity)
            }
        }
    }

    private var header: some View {
        // Reserve the same title position for loading, missing and loaded art.
        // Only the image and its fade extend into the first line of the title.
        Color.clear.aspectRatio(16.0/9,contentMode:.fit)
        .padding(.bottom,titleOverlap)
        .overlay { headerArtwork }
        .clipped()
        .visualEffect { [reduceMotion] content, geometry in
            // On overscroll at top, stretch upward from the bottom edge.
            // On downward scroll, trail the backdrop at half speed so text rises over it.
            let minY = geometry.frame(in:.scrollView(axis:.vertical)).minY
            let pull = max(0,minY)
            let scrolled = max(0,-minY)
            let zoom = 1 + pull / max(1,geometry.size.height)
            let parallax = reduceMotion ? 0 : scrolled * 0.5
            let dim = reduceMotion ? 0 : min(0.85,scrolled / max(1,geometry.size.height * 1.05))
            return content
                .scaleEffect(reduceMotion ? 1 : zoom,anchor:.bottom)
                .offset(y:reduceMotion ? -pull : parallax)
                .opacity(1 - dim)
        }
        // Keep the glass anchored to the title while the artwork moves behind it.
        .overlay { DetailGlass(canvas:AppSurface.canvas) }
        .accessibilityHidden(true)
    }

    private var actions: some View {
        GlassEffectContainer(spacing:8) {
            HStack(spacing:12) {
                Button { showSources(title) } label: {
                    Label(library.sourceAction(for:title),systemImage:"magnifyingglass")
                        .font(.headline)
                        .lineLimit(1).minimumScaleFactor(0.75)
                        .frame(maxWidth:.infinity,minHeight:AppLayout.actionHeight - 16)
                }
                .buttonStyle(PorcelainButtonStyle())
                Button(action:showCloud) {
                    Image(systemName:"icloud").font(.title3).frame(width:AppLayout.actionHeight,height:AppLayout.actionHeight).contentShape(Circle())
                }
                .glassEffect(.regular.interactive(),in:.circle)
                .accessibilityLabel("Cloud")
            }
            .buttonStyle(.plain)
            .dynamicTypeSize(...DynamicTypeSize.xxxLarge)
        }
        .padding(.horizontal,AppLayout.margin).padding(.top,8)
        .padding(.bottom,safeArea.bottom > 70 ? 22 : max(12,safeArea.bottom - 12))
        .background {
            ActionBarGlass().padding(.top,-40)
            ControlGuard()
        }
    }

    private var credits: some View {
        VStack(alignment:.leading,spacing:12) {
            Text("Cast").font(.title2.bold()).padding(.horizontal,20)
            ScrollView(.horizontal) {
                HStack(alignment:.top,spacing:10) {
                    ForEach(cast.indices,id:\.self) { i in
                        let person = cast[i]
                        VStack(spacing:5) {
                            Artwork(url:URL(string:artURL(person.str("profilePath"),size:"w185")),pixels:240) { phase in
                                if let image = phase.image { image.resizable().scaledToFill() }
                                else { Image(systemName:"person.fill").font(.title).foregroundStyle(.secondary) }
                            }.frame(width:74,height:74).background(.quaternary).clippedSurface(Circle())
                            VStack(spacing:2) {
                                Text(person.str("name")).font(.caption.bold())
                                if !person.str("character").isEmpty {
                                    Text(person.str("character")).font(.caption2).foregroundStyle(.secondary)
                                }
                            }
                            .lineLimit(nil)
                        }
                        .multilineTextAlignment(.center)
                        .frame(width:min(220,castWidth))
                        .fixedSize(horizontal:false,vertical:true)
                        .accessibilityElement(children:.combine)
                    }
                }.padding(.horizontal,AppLayout.margin)
            }.scrollIndicators(.hidden)
        }
    }
    private func load() async {
        loading = true
        failed = false
        defer { if !closing { loading = false } }
        if let id = title.tmdbID,
           let data = try? await Engine.call("/api/discovery/title/\(title.media)/\(id)"),
           let full = Title.tmdb(data) {
            guard !closing, !Task.isCancelled else { return }
            library.rememberSeasons(full)
            library.details(full,data:data)
            title = full
            cast = data.rows("cast")
            return
        }
        guard !closing, !Task.isCancelled else { return }
        if title.id.hasPrefix("tt"), let data = try? await Catalog.read("meta/\(title.kind)/\(title.id)"),
           let obj = data["meta"] as? Object,let full = Title.parse(obj) {
            guard !closing, !Task.isCancelled else { return }
            title = full
            cast = (obj["cast"] as? [String] ?? []).map { ["name":$0] }
        } else { failed = true }
    }
}
