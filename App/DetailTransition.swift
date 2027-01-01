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
    var fromList = false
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
    var headerGlass: CGRect? = nil
    var glassTop: CGFloat? = nil
    var canvas: Color = .black
    var animatableData: AnimatablePair<CGFloat,CGFloat> {
        get { AnimatablePair(progress,dismissal) }
        set { progress = newValue.first; dismissal = newValue.second }
    }

    static let openingDuration = 0.70
    static let artworkFade = Animation.easeInOut(duration:0.33)

    // The grid and its moving poster copy must share the same glass falloff.
    static let headerFade = Gradient(stops:[
        .init(color:.black,location:0.46),
        .init(color:.black.opacity(0.80),location:0.60),
        .init(color:.black.opacity(0.33),location:0.76),
        .init(color:.black.opacity(0.067),location:0.91),
        .init(color:.clear,location:1)
    ])

    static func animation(opening:Bool) -> Animation {
        opening ? .linear(duration:openingDuration)
                : .timingCurve(0.26,0.28,0.155,1,duration:0.36)
    }

    private func ramp(_ value:CGFloat,_ start:CGFloat,_ end:CGFloat) -> CGFloat {
        let x = min(1,max(0,(value - start) / (end - start)))
        return x * x * (3 - 2 * x)
    }

    // Critically damped spring launch (zero initial velocity, smooth acceleration,
    // soft settle) over the first 0.36s, followed by a silky detail fade-in.
    private var openPosition: CGFloat {
        let u = min(1,max(0,progress / 0.514))
        let k: CGFloat = 6.8
        let t = k * u
        return (1 - (1 + t) * exp(-t)) / (1 - (1 + k) * exp(-k))
    }

    private var position: CGFloat {
        openPosition * (1 - dismissal)
    }

    func body(content:Content) -> some View {
        if reduceMotion || source.isEmpty || destination.isEmpty {
            content.clippedSurface(.rect(cornerRadius:34)).shadow(radius:16,y:8)
                .opacity(progress * (1 - dismissal))
        } else if origin.fromList {
            listBody(content)
        } else {
            posterBody(content)
        }
    }

    // Search list rows expand full-width from the tapped row into a solid canvas
    // before fading the details page in, and shrink-dissolve cleanly back into the row on close.
    private func listBody(_ content:Content) -> some View {
        let p = position
        let closing = dismissal > 0
        let openScale = min(1,max(0.82,source.width / destination.width))
        let closeScale: CGFloat = 0.78
        let initialScale = closing ? closeScale : openScale
        let scale = initialScale + (1 - initialScale) * p
        let openHeight = min(destination.height,max(source.height / max(0.5,openScale),44))
        let closeHeight = min(destination.height,max(source.height / closeScale,destination.height * 0.22))
        let targetHeight = closing ? closeHeight : openHeight
        let visible = CGSize(width:destination.width,
                             height:targetHeight + (destination.height - targetHeight) * p)
        let startRadius: CGFloat = closing ? 20 : 16
        let radius = (startRadius + (34 - startRadius) * p) / scale
        let outline = CardOutline(size:visible,radius:radius)
        let dy = (source.midY - destination.midY) * (1 - p)
        let dx = closing ? 0 : (source.midX - destination.midX) * (1 - p)
        // Hide the page itself while the row lifts. Fading a covering layer
        // together with the card can briefly expose the synopsis and cast.
        // Start revealing as the spring settles, without remounting the page.
        let reveal = CGFloat(UnitCurve.easeInOut.value(at:Double(min(1,max(0,(progress - 0.30) / 0.70)))))
        let openAlpha = ramp(progress,0.0,0.14)
        let closeAlpha = CGFloat(UnitCurve.easeInOut.value(at:Double(ramp(p,0.08,0.92))))
        let cardAlpha = closing ? closeAlpha : openAlpha
        return content
            .compositingGroup()
            .opacity(reveal)
            .clipShape(outline.inset(by:1))
            .background {
                // Cast the shadow from a simple shape, independent of the
                // changing artwork, glass and cast underneath the moving mask.
                outline.inset(by:1.5).fill(canvas)
                    .shadow(color:.black.opacity(0.38 * ramp(p,0,0.7)),radius:18,y:9)
            }
            .opacity(cardAlpha)
            .scaleEffect(scale)
            .offset(x:dx,y:dy)
    }

    private func posterBody(_ content:Content) -> some View {
        // Scale the fixed, fully laid-out page. Only the crop changes aspect ratio.
        let p = position
        let initial = max(source.width / destination.width,source.height / destination.height)
        let scale = initial + (1 - initial) * p
        let crop = ramp(p,0.02,0.72)
        let width = source.width / initial
        let height = source.height / initial
        let visible = CGSize(width:width + (destination.width - width) * crop,
                             height:height + (destination.height - height) * crop)
        let radius = (origin.radius + (34 - origin.radius) * p) / scale
        let outline = CardOutline(size:visible,radius:radius)
        let dy = (source.midY - destination.midY) * (1 - p)
        // On open, smoothly melt the poster into the solid canvas while expanding,
        // then glide the details page in with a soft S-curve. On close, crossfade
        // directly back into the poster as it shrinks into its slot.
        let openPoster = 1 - ramp(progress,0.04,0.26)
        let closePoster = 1 - CGFloat(UnitCurve.easeInOut.value(at:Double(p)))
        let posterOpacity = dismissal > 0 ? max(openPoster,closePoster) : openPoster
        let openReveal = CGFloat(UnitCurve.easeInOut.value(at:Double(min(1,max(0,(progress - 0.37) / 0.63)))))
        let veil = (1 - openReveal) * (1 - dismissal)
        return content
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
                // Undo the card's transform so the fade stays fixed to the header.
                if let glass = headerGlass, glass.height > 0, p < 0.9 {
                    let height = scale * destination.height
                    let top = 0.5 + (glass.minY - destination.midY - dy) / height
                    LinearGradient(gradient:Self.headerFade,
                                   startPoint:UnitPoint(x:0.5,y:top),
                                   endPoint:UnitPoint(x:0.5,y:top + glass.height / height))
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

    private func poster(_ image:Image,size:CGSize,visible:CGSize) -> some View {
        let p = position
        // Keep the poster calm and steady during open so it melts cleanly into
        // the canvas; apply gentle header alignment only when returning on close.
        let lift = dismissal > 0 ? ramp(p,0.25,0.69) : 0
        let reveal = dismissal > 0 ? ramp(p,0.39,0.69) : 0
        let headerHeight = min(destination.height,destination.width * 9 / 16)
        let headerEnd = headerHeight / destination.height
        let liftLimit = 1.11 + (headerEnd - 1.11) * reveal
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

// Use one gradual, system-colored blend at the bottom of the artwork.
// The native material comes into focus before the canvas becomes opaque.
struct DetailGlass: View {
    let canvas: Color
    @Environment(\.accessibilityReduceTransparency) private var reduceTransparency

    static func ease(_ x:CGFloat) -> CGFloat {
        let t = min(1,max(0,x))
        return t * t * (3 - 2 * t)
    }

    private static let ramp = Gradient(stops:(0...24).map { index in
        let t = CGFloat(index) / 24
        return Gradient.Stop(color:.black.opacity(Double(ease(t))),location:t)
    })

    var body: some View {
        GeometryReader { proxy in
            ZStack {
                if !reduceTransparency {
                    Rectangle().fill(.ultraThinMaterial)
                        .mask(LinearGradient(gradient:Self.ramp,startPoint:.top,
                                             endPoint:UnitPoint(x:0.5,y:0.62)))
                }
                canvas.mask(LinearGradient(gradient:Self.ramp,startPoint:.top,
                                           endPoint:UnitPoint(x:0.5,y:0.99)))
            }
            .frame(height:proxy.size.height * 0.58)
            .frame(maxHeight:.infinity,alignment:.bottom)
        }
        .allowsHitTesting(false)
        .accessibilityHidden(true)
    }
}

// Keep Home or Search calm while the card lifts off it, then bring in the backdrop wash
// smoothly as the card covers the screen.
struct DetailBackdropFade: ViewModifier, Animatable {
    var progress: CGFloat
    var dismissal: CGFloat
    var fastClear = false
    var animatableData: AnimatablePair<CGFloat,CGFloat> {
        get { AnimatablePair(progress,dismissal) }
        set { progress = newValue.first; dismissal = newValue.second }
    }

    func body(content:Content) -> some View {
        let u = min(1,max(0,Double((progress - 0.14) / 0.42)))
        let dismissFade = fastClear ? max(0,1 - dismissal * 1.8) : (1 - dismissal)
        let alpha = CGFloat(UnitCurve.easeInOut.value(at:u)) * dismissFade
        let dim = min(1,max(0,progress / 0.28)) * 0.28 * dismissFade
        ZStack {
            Color.black.opacity(dim)
            content.opacity(alpha)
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
