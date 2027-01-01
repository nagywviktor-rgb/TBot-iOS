import SwiftUI

// Track the user's travel, excluding rubber-banding and changes to the navigation inset.
struct BrowseControls: ViewModifier {
    @Binding var compact: Bool
    let enabled: Bool
    @Environment(\.accessibilityVoiceOverEnabled) private var voiceOver
    @State private var tracking = BrowseTravel()

    private struct Position: Equatable {
        let top: CGFloat
        let viewport: CGSize
        let bottom: CGFloat
        let y: CGFloat

        init(_ geometry: ScrollGeometry) {
            top = geometry.contentInsets.top
            viewport = geometry.containerSize
            bottom = geometry.contentInsets.bottom
            let end = geometry.contentSize.height + top + geometry.contentInsets.bottom - geometry.containerSize.height
            y = max(0,min(end,geometry.contentOffset.y + top))
        }
    }

    func body(content:Content) -> some View {
        content
            .onScrollPhaseChange { _,phase in
                tracking.scrolling = phase == .interacting || phase == .decelerating
            }
            .onScrollGeometryChange(for:Position.self) { Position($0) } action: { old,new in
                guard enabled, !voiceOver else { return }
                let layoutChanged = old.top != new.top || old.bottom != new.bottom || old.viewport != new.viewport
                if let next = tracking.visibility(from:old.y,to:new.y,compact:compact,layoutChanged:layoutChanged) {
                    compact = next
                }
            }
            .onChange(of:enabled && !voiceOver,initial:true) { _,canCollapse in
                if !canCollapse { tracking.reset(); compact = false }
            }
            .onDisappear { tracking.scrolling = false }
    }
}

// A clear hit surface behind controls intercepts misses without adding a
// VoiceOver element or extending the button actions into the safe areas.
struct ControlGuard: View {
    var body: some View {
        Color.clear.contentShape(Rectangle()).onTapGesture {}.accessibilityHidden(true)
    }
}

// The mask and tint reverse together. Keep the material behind the controls
// so that it only diffuses scrolling content.
struct BrowseEdgeGlass: View {
    let edge:VerticalEdge
    let edges:BrowseEdges
    let compact:Bool
    @Environment(\.accessibilityReduceMotion) private var reduced
    @Environment(\.accessibilityReduceTransparency) private var opaque

    var body: some View {
        let start:UnitPoint = edge == .top ? .top : .bottom
        let end:UnitPoint = edge == .top ? .bottom : .top
        let canvas = Color(uiColor:.systemBackground)
        ZStack {
            if opaque {
                canvas
            } else {
                Rectangle().fill(.ultraThinMaterial)
                LinearGradient(stops:[
                    .init(color:canvas.opacity(0.87),location:0),
                    .init(color:canvas.opacity(0.64),location:0.56),
                    .init(color:canvas.opacity(0.14),location:1)
                ],startPoint:start,endPoint:end)
            }
        }
        .mask(LinearGradient(stops:[
            .init(color:.black,location:0.38),
            .init(color:.black.opacity(0.87),location:0.54),
            .init(color:.black.opacity(0.60),location:0.70),
            .init(color:.black.opacity(0.13),location:0.87),
            .init(color:.clear,location:1)
        ],startPoint:start,endPoint:end))
        .frame(height:edges.depth)
        .offset(y:edge == .top ? -edges.top : edges.bottomExtension)
        .ignoresSafeArea(.container,edges:.horizontal)
        .opacity(compact ? 0 : 1)
        .animation(reduced ? nil : Motion.browse(compact:compact),value:compact)
        .allowsHitTesting(false)
        .accessibilityHidden(true)
    }
}

// This inset is present at the same height in both states. Only its visual
// contents move, so neither navigation nor a reversal changes the scroll origin.
struct BrowseHeader<Leading:View,Heading:View,Trailing:View>: View {
    let compact: Bool
    let edges: BrowseEdges
    @ViewBuilder let leading: () -> Leading
    @ViewBuilder let heading: () -> Heading
    @ViewBuilder let trailing: () -> Trailing
    var onGlassFrame: ((CGRect) -> Void)? = nil
    @Environment(\.accessibilityReduceMotion) private var reduced

    var body: some View {
        ZStack {
            heading().font(.headline).lineLimit(1).minimumScaleFactor(0.7)
                .accessibilityAddTraits(.isHeader).padding(.horizontal,56)
            HStack {
                leading()
                Spacer()
                trailing()
            }
            .labelStyle(.iconOnly)
            .buttonStyle(.glass)
            .buttonBorderShape(.circle)
            .controlSize(.large)
            .tint(.primary)
        }
        .padding(.horizontal,18)
        .frame(maxWidth:.infinity,minHeight:BrowseEdges.bar)
        .background { ControlGuard().padding(.bottom,-8).ignoresSafeArea(edges:[.top,.horizontal]) }
        .opacity(compact ? 0 : 1)
        .offset(y:compact && !reduced ? -14 : 0)
        .animation(reduced ? nil : Motion.browse(compact:compact),value:compact)
        .allowsHitTesting(!compact)
        .accessibilityHidden(compact)
        .background(alignment:.top) {
            BrowseEdgeGlass(edge:.top,edges:edges,compact:compact)
        }
        .onGeometryChange(for:CGRect.self) { proxy in
            let bar = proxy.frame(in:.global)
            return CGRect(x:bar.minX,y:bar.minY - edges.top,width:bar.width,height:edges.depth)
        } action: { onGlassFrame?($0) }
    }
}

struct ActionBarGlass: View {
    private static let fade = Gradient(stops:[
        .init(color:.black,location:0.46),
        .init(color:.black.opacity(0.80),location:0.60),
        .init(color:.black.opacity(0.33),location:0.76),
        .init(color:.black.opacity(0.067),location:0.91),
        .init(color:.clear,location:1)
    ])
    @Environment(\.accessibilityReduceTransparency) private var reduceTransparency

    var body: some View {
        let canvas = Color(uiColor:.systemBackground)
        ZStack {
            if reduceTransparency {
                canvas
            } else {
                Rectangle().fill(.regularMaterial)
                LinearGradient(stops:[
                    .init(color:canvas.opacity(0.93),location:0),
                    .init(color:canvas.opacity(0.77),location:0.40),
                    .init(color:canvas.opacity(0.54),location:0.58),
                    .init(color:canvas.opacity(0),location:0.92)
                ],startPoint:.top,endPoint:.bottom)
            }
        }
        .mask(LinearGradient(gradient:Self.fade,startPoint:.top,endPoint:.bottom))
        .scaleEffect(x:1,y:-1)
        .allowsHitTesting(false)
        .accessibilityHidden(true)
    }
}

// The four glyphs of the supplied lowercase wordmark, drawn in the header's tint.
struct TBotWordmark: Shape {
    func path(in rect:CGRect) -> Path {
        var path = Path()
        func block(_ x:CGFloat,_ y:CGFloat,_ width:CGFloat,_ height:CGFloat) {
            path.addRect(CGRect(x:x,y:y,width:width,height:height))
        }
        for x: CGFloat in [0,70.7] {
            block(x + 3.7,0,4.4,23.5)
            block(x,7.7,15.9,4.3)
            block(x + 7.8,23.3,8.2,4.3)
            block(x + 15.7,19.4,4.3,4.2)
        }
        block(23.4,0,4.4,27.6)
        block(27.8,11.7,4.1,4)
        block(31.2,7.7,8.4,4.3)
        block(39,11.7,4.3,11.8)
        block(27.8,23.3,11.8,4.3)
        block(46.9,11.7,4.4,11.8)
        block(50.9,7.7,12.1,4.3)
        block(62.5,11.7,4.4,11.8)
        block(50.9,23.3,12.1,4.3)
        return path.applying(CGAffineTransform(translationX:rect.minX,y:rect.minY)
            .scaledBy(x:rect.width / 91,y:rect.height / 27.6))
    }
}

// Keep the recognizer stationary. Only the page moves, so reversing direction
// follows the same window coordinates and never changes the list's layout.
struct CloudPage<Content:View>: View {
    let width: CGFloat
    let dismiss: () -> Void
    let content: Content
    @Environment(\.layoutDirection) private var direction
    @Environment(\.accessibilityReduceMotion) private var reduced
    @State private var progress: CGFloat = 0
    @State private var closing = false

    init(width:CGFloat,dismiss:@escaping () -> Void,@ViewBuilder content:() -> Content) {
        self.width = width
        self.dismiss = dismiss
        self.content = content()
    }

    var body: some View {
        let rtl = direction == .rightToLeft
        ZStack {
            Color.black.opacity(0.14 * (1 - progress)).ignoresSafeArea()
            content
                .frame(maxWidth:.infinity,maxHeight:.infinity)
                .background(Color(uiColor:.systemBackground).ignoresSafeArea())
                .offset(x:progress * width * (rtl ? -1 : 1))
        }
        .contentShape(Rectangle())
        .gesture(CloudBackSwipe(rightToLeft:rtl,width:width) { next in
            guard !closing else { return }
            progress = next
        } finished: { complete in
            guard !closing else { return }
            closing = complete
            let distance = complete ? 1 - progress : progress
            let duration = reduced ? 0.10 : 0.14 + 0.16 * Double(distance)
            withAnimation(.smooth(duration:duration),completionCriteria:.removed) {
                progress = complete ? 1 : 0
            } completion: {
                guard complete else { return }
                // The slide has finished. Unmount without another exit transition.
                var transaction = Transaction(animation:nil)
                transaction.disablesAnimations = true
                withTransaction(transaction) { dismiss() }
            }
        })
        .allowsHitTesting(!closing)
    }
}

private struct CloudBackSwipe: UIGestureRecognizerRepresentable {
    let rightToLeft: Bool
    let width: CGFloat
    let changed: (CGFloat) -> Void
    let finished: (Bool) -> Void

    final class Coordinator: NSObject, UIGestureRecognizerDelegate {
        func gestureRecognizerShouldBegin(_ recognizer:UIGestureRecognizer) -> Bool {
            guard let pan = recognizer as? UIScreenEdgePanGestureRecognizer else { return false }
            let delta = pan.translation(in:nil)
            let motion = delta == .zero ? pan.velocity(in:nil) : delta
            return CloudSwipePolicy.starts(motion,rightToLeft:pan.edges.contains(.right))
        }

        // The list waits for the edge gesture to fail. Once a back swipe
        // begins, vertical movement cannot start a scroll on the same touch.
        func gestureRecognizer(_ gestureRecognizer:UIGestureRecognizer,
                               shouldBeRequiredToFailBy other:UIGestureRecognizer) -> Bool {
            guard let scroll = other.view as? UIScrollView else { return false }
            return other === scroll.panGestureRecognizer
        }
    }

    func makeCoordinator(converter:CoordinateSpaceConverter) -> Coordinator { Coordinator() }

    func makeUIGestureRecognizer(context:Context) -> UIScreenEdgePanGestureRecognizer {
        let edge = UIScreenEdgePanGestureRecognizer()
        edge.edges = rightToLeft ? .right : .left
        edge.maximumNumberOfTouches = 1
        edge.delegate = context.coordinator
        return edge
    }

    func handleUIGestureRecognizerAction(_ pan:UIScreenEdgePanGestureRecognizer,context:Context) {
        let sign: CGFloat = rightToLeft ? -1 : 1
        let distance = pan.translation(in:nil).x * sign
        switch pan.state {
        case .began, .changed:
            changed(CloudSwipePolicy.progress(translation:distance,width:width))
        case .ended:
            finished(CloudSwipePolicy.completes(translation:distance,velocity:pan.velocity(in:nil).x * sign,width:width))
        case .cancelled, .failed:
            finished(false)
        default: break
        }
    }
}
