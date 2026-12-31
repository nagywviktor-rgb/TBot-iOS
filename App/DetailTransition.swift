import SwiftUI

extension View {
    // Apply antialiasing once to the finished image. Clipping the backing and
    // artwork independently lets the backing color leak through curved edges.
    func clippedSurface<S: InsettableShape>(_ shape: S) -> some View {
        // Fractional transforms also antialias the rectangular layer bounds.
        // Keep those pixels outside the mask on all four sides.
        compositingGroup().clipShape(shape.inset(by:1))
    }
}

// Kept by the selected cell and its card, including while the keyboard dismisses.
final class PosterOrigin {
    var rect = CGRect.zero
    var radius: CGFloat = 16
    var image: Image?
}

private struct CardOutline: InsettableShape {
    let size: CGSize
    let radius: CGFloat
    private(set) var insetAmount: CGFloat = 0

    func inset(by amount: CGFloat) -> CardOutline {
        var copy = self
        copy.insetAmount += amount
        return copy
    }

    func path(in rect:CGRect) -> Path {
        let bounds = CGRect(x:rect.midX - size.width / 2,y:rect.midY - size.height / 2,
                            width:size.width,height:size.height)
        return RoundedRectangle(cornerRadius:radius,style:.continuous).inset(by:insetAmount).path(in:bounds)
    }
}

struct PosterZoom: ViewModifier, Animatable {
    let origin: PosterOrigin
    let source: CGRect
    let destination: CGRect
    let reduceMotion: Bool
    // A dismissal during opening reverses progress as dismissal increases.
    var progress: CGFloat
    var dismissal: CGFloat = 0
    var glassBottom: CGFloat? = nil
    var glassTop: CGFloat? = nil
    var canvas: Color = .black
    var animatableData: AnimatablePair<CGFloat,CGFloat> {
        get { AnimatablePair(progress,dismissal) }
        set { progress = newValue.first; dismissal = newValue.second }
    }

    static let openingDuration = 0.54
    static let artworkFade = Animation.easeInOut(duration:0.33)
    private static let zoomCurve = UnitCurve.bezier(startControlPoint:UnitPoint(x:0.18,y:0.96),
                                                    endControlPoint:UnitPoint(x:0.28,y:1.0))

    static func animation(opening:Bool) -> Animation {
        opening ? .linear(duration:openingDuration)
                : .timingCurve(0.20,0.88,0.24,1.0,duration:0.30)
    }

    private func ramp(_ value:CGFloat,_ start:CGFloat,_ end:CGFloat) -> CGFloat {
        let x = min(1,max(0,(value - start) / (end - start)))
        return x * x * (3 - 2 * x)
    }

    // Opening launches immediately from the poster tile and settles into place
    // before the detail page fades in from the solid canvas.
    private var openPosition: CGFloat {
        let u = min(1,max(0,Double(progress / 0.58)))
        return CGFloat(Self.zoomCurve.value(at:u))
    }

    private var position: CGFloat {
        openPosition * (1 - dismissal)
    }

    func body(content:Content) -> some View {
        if reduceMotion || source.isEmpty || destination.isEmpty {
            content.clippedSurface(.rect(cornerRadius:34)).shadow(radius:16,y:8)
                .opacity(progress * (1 - dismissal))
        } else {
            // Scale the fixed, fully laid-out page. Only the crop changes aspect ratio.
            let p = position
            let initial = max(source.width / destination.width,source.height / destination.height)
            let scale = initial + (1 - initial) * p
            let crop = ramp(p,0.0,0.72)
            let width = source.width / initial
            let height = source.height / initial
            let visible = CGSize(width:width + (destination.width - width) * crop,
                                 height:height + (destination.height - height) * crop)
            let radius = (origin.radius + (34 - origin.radius) * p) / scale
            let outline = CardOutline(size:visible,radius:radius)
            let dy = (source.midY - destination.midY) * (1 - p)
            // On open, fade the poster out to the solid canvas first, then fade the
            // details page in. On close, crossfade directly back into the poster.
            let openPoster = 1 - ramp(progress,0.03,0.24)
            let closePoster = 1 - CGFloat(UnitCurve.easeInOut.value(at:Double(p)))
            let posterOpacity = dismissal > 0 ? max(openPoster,closePoster) : openPoster
            let openReveal = CGFloat(UnitCurve.easeOut.value(at:Double(min(1,max(0,(progress - 0.40) / 0.60)))))
            let veil = (1 - openReveal) * (1 - dismissal)
            content
                .opacity(origin.image == nil ? (dismissal > 0 ? p : 1) : 1)
                .overlay {
                    if veil > 0 {
                        canvas.opacity(veil)
                            .allowsHitTesting(false)
                            .accessibilityHidden(true)
                    }
                }
                .overlay {
                    if let image = origin.image, posterOpacity > 0 {
                        poster(image,size:CGSize(width:width,height:height),visible:visible)
                            .opacity(posterOpacity)
                    }
                }
                .overlay(alignment:.top) {
                    // The real cell stays behind the glass. Fade only the part of
                    // the moving copy above that edge, inside the card's group.
                    if let glassBottom, p < 0.9 {
                        let edge = (glassBottom - destination.midY - dy) / scale + destination.height / 2
                        Color.black
                            .frame(height:min(destination.height,max(0,edge)))
                            .opacity(1 - ramp(p,0.15,0.9))
                            .blendMode(.destinationOut)
                            .allowsHitTesting(false)
                            .accessibilityHidden(true)
                    }
                }
                .overlay(alignment:.bottom) {
                    // The real cell also stays behind the lower search bar. Fade only
                    // the part of the moving copy below that edge, inside the card's group.
                    if let glassTop, p < 0.9 {
                        let edge = destination.height / 2 - (glassTop - destination.midY - dy) / scale
                        Color.black
                            .frame(height:min(destination.height,max(0,edge)))
                            .opacity(1 - ramp(p,0.15,0.9))
                            .blendMode(.destinationOut)
                            .allowsHitTesting(false)
                            .accessibilityHidden(true)
                    }
                }
                .clippedSurface(outline)
                .shadow(color:.black.opacity(0.44 * ramp(p,0,0.7)),radius:18,y:9)
                .scaleEffect(scale)
                .offset(x:(source.midX - destination.midX) * (1 - p),y:dy)
        }
    }

    private func poster(_ image:Image,size:CGSize,visible:CGSize) -> some View {
        let p = position
        let lift = ramp(p,0.25,0.69)
        let reveal = ramp(p,0.39,0.69)
        let headerHeight = min(destination.height,destination.width * 9 / 16)
        let headerEnd = headerHeight / destination.height
        let liftLimit = 1.11 + (headerEnd - 1.11) * reveal
        // Preserve the original poster lift and scale without a moving fade mask.
        let bottom = min((destination.height + visible.height) / 2,destination.height * liftLimit)
        let shift = min(size.height * 0.338 * lift,(destination.height + visible.height) / 2 - bottom)
        let fill = max(visible.width / size.width,(visible.height - 2 * shift) / size.height)
        return image.resizable().scaledToFill()
            .frame(width:size.width,height:size.height)
            .clipped()
            .scaleEffect(max(fill,1 + 0.025 * lift) * 1.005)
            .offset(y:-shift)
            .frame(width:destination.width,height:destination.height)
            // Cover the exposed area below the lifted image so the header,
            // metadata and controls appear together through one opacity.
            .background(canvas)
            .compositingGroup()
            .allowsHitTesting(false)
            .accessibilityHidden(true)
    }
}

// Blur the same artwork used by the header so the color wash follows each title.
struct DetailBackground: View {
    let poster: Image?
    let backdrop: Image?
    let active: Bool
    @Environment(\.scenePhase) private var scene
    @Environment(\.accessibilityReduceMotion) private var reduceMotion
    @State private var shifted = false
    private var animated:Bool {
        active && scene == .active && !reduceMotion && (poster != nil || backdrop != nil)
    }

    var body: some View {
        Rectangle().fill(.background)
            .overlay {
                if poster != nil || backdrop != nil {
                    GeometryReader { proxy in
                        // The wash has no sharp detail. Rasterize just the artwork
                        // at 1/6 scale before applying the full-screen drift.
                        ZStack {
                            Rectangle().fill(.background)
                            poster?.resizable()
                            if let backdrop { backdrop.resizable().transition(.opacity) }
                        }
                        .frame(width:proxy.size.width / 6,height:proxy.size.height / 6)
                        .blur(radius:64.0 / 6,opaque:true)
                        .drawingGroup(opaque:true)
                        .scaleEffect(6 * 1.25)
                        .frame(width:proxy.size.width,height:proxy.size.height)
                        .offset(x:shifted ? 18 : 0,y:shifted ? -12 : 0)
                    }
                    .overlay(.black.opacity(0.32))
                }
            }
            .clipped()
            .accessibilityHidden(true)
            .onChange(of:animated,initial:true) { _,playing in
            // A single gentle drift settles to a still image. Interrupt the
            // transaction immediately when a sheet, Cloud or the OS covers it.
            var reset = Transaction(animation:nil)
            reset.disablesAnimations = true
            if playing {
                withAnimation(.easeOut(duration:5)) { shifted = true }
            } else {
                withTransaction(reset) { shifted = false }
            }
        }
    }
}
