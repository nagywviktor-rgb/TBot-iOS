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
    // Once open, only dismissal drives the shorter return handoff.
    var progress: CGFloat
    var dismissal: CGFloat = 0
    var animatableData: AnimatablePair<CGFloat,CGFloat> {
        get { AnimatablePair(progress,dismissal) }
        set { progress = newValue.first; dismissal = newValue.second }
    }

    static let openingDuration = 0.42
    static let artworkFade = Animation.easeInOut(duration:0.33)

    static func animation(opening:Bool) -> Animation {
        opening ? .linear(duration:openingDuration)
                : .timingCurve(0.26,0.28,0.155,1,duration:0.36)
    }

    private func ramp(_ value:CGFloat,_ start:CGFloat,_ end:CGFloat) -> CGFloat {
        let x = min(1,max(0,(value - start) / (end - start)))
        return x * x * (3 - 2 * x)
    }

    // A critically damped zoom reaches the card before the linear fade clock ends.
    private var position: CGFloat {
        let k: CGFloat = 7.35
        let t = k * progress
        return (1 - (1 + t) * exp(-t)) / (1 - (1 + k) * exp(-k)) * (1 - dismissal)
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
            let crop = ramp(p,0.02,0.67)
            let width = source.width / initial
            let height = source.height / initial
            let visible = CGSize(width:width + (destination.width - width) * crop,
                                 height:height + (destination.height - height) * crop)
            let radius = (origin.radius + (34 - origin.radius) * p) / scale
            let outline = CardOutline(size:visible,radius:radius)
            content
                .opacity(origin.image == nil ? ramp(p,0.28,0.82) : 1)
                .overlay {
                    if let image = origin.image {
                        poster(image,size:CGSize(width:width,height:height),visible:visible)
                    }
                }
                .clippedSurface(outline)
                .shadow(color:.black.opacity(0.44 * ramp(p,0,0.7)),radius:18,y:9)
                .scaleEffect(scale)
                .offset(x:(source.midX - destination.midX) * (1 - p),
                        y:(source.midY - destination.midY) * (1 - p))
        }
    }

    @ViewBuilder private func poster(_ image:Image,size:CGSize,visible:CGSize) -> some View {
        let p = position
        // Fade over the last 330 ms of opening. On return, use the much shorter
        // handoff tied to the moving card, with no blur on the returning poster.
        let blend = ramp(progress,0.215,1) * ramp(p,0.635,0.8)
        if blend < 1 {
            let lift = ramp(p,0.25,0.69)
            let reveal = ramp(p,0.39,0.69)
            let headerHeight = min(destination.height,destination.width * 9 / 16)
            let headerEnd = headerHeight / destination.height
            let fadeEnd = 1.11 + (headerEnd - 1.11) * reveal
            // Keep the poster covering the crop until its lower edge is masked.
            let bottom = min((destination.height + visible.height) / 2,destination.height * fadeEnd)
            let shift = min(size.height * 0.338 * lift,(destination.height + visible.height) / 2 - bottom)
            let fill = max(visible.width / size.width,(visible.height - 2 * shift) / size.height)
            let softness = ramp(progress,0.285,0.585) * (1 - ramp(dismissal,0,0.2))
            image.resizable().scaledToFill()
                .frame(width:size.width,height:size.height)
                .clipped()
                .overlay {
                    // Fade in a fixed, quarter-size blur instead of recalculating
                    // a different full-resolution filter on every zoom frame.
                    if softness > 0 {
                        image.resizable().scaledToFill()
                            .frame(width:size.width / 4,height:size.height / 4)
                            .clipped()
                            .blur(radius:2.75,opaque:true)
                            .drawingGroup()
                            .scaleEffect(4)
                            .opacity(softness)
                    }
                }
                .scaleEffect(max(fill,1 + 0.025 * lift) * 1.005)
                .offset(y:-shift)
                .frame(width:destination.width,height:destination.height)
                .mask {
                    LinearGradient(colors:[.black,.clear],
                                   startPoint:UnitPoint(x:0.5,y:max(0,fadeEnd - 0.11)),
                                   endPoint:UnitPoint(x:0.5,y:fadeEnd))
                }
                .opacity(1 - blend)
                .allowsHitTesting(false)
                .accessibilityHidden(true)
        }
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
