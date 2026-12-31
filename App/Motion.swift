import SwiftUI
import UIKit

// One preference for the whole scene, including sheets and navigation. Let
// UIKit schedule updates only when there's work, with no per-frame Swift callback.
struct SceneFrameRate: UIViewRepresentable {
    final class Anchor: UIView {
        private var link: UIUpdateLink?

        override func didMoveToWindow() {
            super.didMoveToWindow()
            link?.isEnabled = false
            link = nil
            guard let scene = window?.windowScene else { return }
            let peak = Float(min(120,scene.screen.maximumFramesPerSecond))
            guard peak > 60 else { return }
            let preference = UIUpdateLink(windowScene:scene)
            preference.preferredFrameRateRange = CAFrameRateRange(minimum:60,maximum:peak,preferred:peak)
            preference.requiresContinuousUpdates = false
            preference.isEnabled = true
            link = preference
        }
    }

    func makeUIView(context:Context) -> Anchor { Anchor(frame:.zero) }
    func updateUIView(_ view:Anchor,context:Context) {}
}

enum Motion {
    static let press = Animation.easeOut(duration:0.10)
    static let symbol = Animation.easeInOut(duration:0.18)
    static let fade = Animation.easeInOut(duration:0.20)
    static let artwork = Animation.easeOut(duration:0.25)
    static let disclosure = Animation.smooth(duration:0.30)
    static let success = Animation.snappy(duration:0.35)
    static func browse(compact:Bool) -> Animation {
        compact ? .timingCurve(0.31,0.06,0.22,1,duration:0.24)
                : .timingCurve(0.20,0.77,0.24,1,duration:0.27)
    }
}

struct PosterPress: ButtonStyle {
    @Environment(\.accessibilityReduceMotion) private var reduced

    func makeBody(configuration:Configuration) -> some View {
        configuration.label
            .scaleEffect(configuration.isPressed && !reduced ? 0.97 : 1)
            .animation(reduced ? nil : Motion.press,value:configuration.isPressed)
    }
}

struct ArtworkReveal: ViewModifier {
    @Environment(\.accessibilityReduceMotion) private var reduced
    @State private var visible = false

    func body(content:Content) -> some View {
        content
            // Many posters can arrive in one frame. A fade needs no per-cell blur pass.
            .opacity(visible || reduced ? 1 : 0)
            .onAppear { withAnimation(reduced ? nil : Motion.artwork) { visible = true } }
    }
}

// One moving highlight for the entire placeholder layout.
struct Skeleton: ViewModifier {
    @Environment(\.accessibilityReduceMotion) private var reduced
    @State private var moving = false

    func body(content:Content) -> some View {
        content
            .foregroundStyle(Color(uiColor:.tertiarySystemFill))
            .overlay {
                if !reduced {
                    GeometryReader { proxy in
                        LinearGradient(colors:[.clear,.white.opacity(0.12),.clear],
                                       startPoint:.leading,endPoint:.trailing)
                            .frame(width:proxy.size.width * 0.7)
                            .offset(x:proxy.size.width * (moving ? 1 : -0.7))
                    }
                    .mask(content)
                    .onAppear {
                        withAnimation(.easeInOut(duration:1.8).repeatForever(autoreverses:false)) { moving = true }
                    }
                }
            }
            .allowsHitTesting(false)
    }
}

struct CatalogSkeleton: View {
    let columns: [GridItem]
    var body: some View {
        LazyVGrid(columns:columns,alignment:.leading,spacing:18) {
            ForEach(0..<8,id:\.self) { _ in
                VStack(alignment:.leading,spacing:6) {
                    RoundedRectangle(cornerRadius:16).aspectRatio(2.0/3,contentMode:.fit)
                    Capsule().frame(height:14).padding(.trailing,16)
                    Capsule().frame(width:82,height:10)
                    Capsule().frame(width:64,height:10)
                }
            }
        }
        .modifier(Skeleton())
        .accessibilityElement(children:.ignore)
        .accessibilityLabel("Loading titles")
        .padding(.horizontal,16).padding(.top,8)
    }
}
