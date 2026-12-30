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
    var progress: CGFloat
    var animatableData: CGFloat {
        get { progress }
        set { progress = newValue }
    }

    static func animation(opening:Bool) -> Animation {
        opening ? .timingCurve(0.32,0,0.22,1,duration:0.25)
                : .timingCurve(0.32,0,0.28,1,duration:0.25)
    }

    private func ramp(_ start:CGFloat,_ end:CGFloat) -> CGFloat {
        let x = min(1,max(0,(progress - start) / (end - start)))
        return x * x * (3 - 2 * x)
    }

    func body(content:Content) -> some View {
        if reduceMotion || source.isEmpty || destination.isEmpty {
            content.clippedSurface(.rect(cornerRadius:34)).shadow(radius:16,y:8).opacity(progress)
        } else {
            // Scale the fixed, fully laid-out page. Only the crop changes aspect ratio.
            let initial = max(source.width / destination.width,source.height / destination.height)
            let scale = initial + (1 - initial) * progress
            let crop = ramp(0,0.95)
            let width = source.width / initial
            let height = source.height / initial
            let visible = CGSize(width:width + (destination.width - width) * crop,
                                 height:height + (destination.height - height) * crop)
            let radius = (origin.radius + (34 - origin.radius) * progress) / scale
            let outline = CardOutline(size:visible,radius:radius)
            let blend = ramp(0.22,0.77)
            content
                .opacity(origin.image == nil ? ramp(0.28,0.82) : 1)
                .overlay {
                    if let image = origin.image, blend < 1 {
                        // Keep the poster's layout fixed and slightly overscan the
                        // moving mask. Only the poster needs the soft zoom blur.
                        let fill = max(visible.width / width,visible.height / height)
                        image.resizable().scaledToFill()
                            .frame(width:width,height:height)
                            .clipped()
                            .blur(radius:5 * 4 * blend * (1 - blend),opaque:true)
                            .scaleEffect(fill * 1.01)
                            .opacity(1 - blend)
                            .accessibilityHidden(true)
                    }
                }
                .clippedSurface(outline)
                .shadow(color:.black.opacity(0.44 * ramp(0,0.7)),radius:18,y:9)
                .scaleEffect(scale)
                .offset(x:(source.midX - destination.midX) * (1 - progress),
                        y:(source.midY - destination.midY) * (1 - progress))
        }
    }
}

// Blur the same artwork used by the header so the color wash follows each title.
struct DetailBackground: View {
    let image: Image?
    @Environment(\.accessibilityReduceMotion) private var reduceMotion
    @State private var drifting = false

    var body: some View {
        Rectangle().fill(.background)
            .overlay {
                if let image {
                    image.resizable()
                        .blur(radius:64,opaque:true)
                        .scaleEffect(1.25)
                        .offset(x:drifting ? 28 : -28,y:drifting ? -18 : 18)
                        .overlay(.black.opacity(0.32))
                }
            }
            .clipped()
            .accessibilityHidden(true)
            .onChange(of:reduceMotion,initial:true) { _,reduced in
                if reduced {
                    drifting = false
                } else {
                    withAnimation(.easeInOut(duration:9).repeatForever(autoreverses:true)) { drifting = true }
                }
            }
    }
}
