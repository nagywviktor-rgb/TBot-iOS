import SwiftUI
import UIKit

// Share one refresh preference across the window, including presented sheets.
// Only high-impact transitions need to generate frames between input events.
@MainActor @Observable final class FramePacing {
    var transitions = Set<UUID>()
}

struct SceneRefresh: UIViewRepresentable {
    @Environment(FramePacing.self) private var pacing
    @Environment(\.scenePhase) private var phase

    final class RefreshView: UIView {
        // UIKit requires a phase action before *any* write to
        // requiresContinuousUpdates, even false on the first layout.
        // SwiftUI drives the animation, so the callback has no drawing to do.
        lazy var updates = UIUpdateLink(view:self,actionHandler:{ _,_ in })
    }

    func makeUIView(context:Context) -> RefreshView {
        let view = RefreshView()
        view.isUserInteractionEnabled = false
        view.accessibilityElementsHidden = true
        view.updates.preferredFrameRateRange = CAFrameRateRange(minimum:80,maximum:120,preferred:120)
        return view
    }

    func updateUIView(_ view:RefreshView,context:Context) {
        // Stay passive at rest. UIKit chooses the actual cadence for this display.
        let active = phase == .active
        let continuous = active && !pacing.transitions.isEmpty
        if view.updates.requiresContinuousUpdates != continuous {
            view.updates.requiresContinuousUpdates = continuous
        }
        view.updates.isEnabled = active
    }

    static func dismantleUIView(_ view:RefreshView,coordinator:Void) {
        view.updates.isEnabled = false
    }
}

struct TransitionRefresh: View {
    @Environment(FramePacing.self) private var pacing
    @State private var id = UUID()

    var body: some View {
        Color.clear
            .allowsHitTesting(false)
            .onAppear { pacing.transitions.insert(id) }
            .onDisappear { pacing.transitions.remove(id) }
    }
}

enum AppLayout {
    static let margin: CGFloat = 16
    static let actionHeight = ActionBarLayout.control
    static let posterRadius: CGFloat = 16
    static let cardRadius: CGFloat = 22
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

// The chevron and reveal provide feedback. Dimming the entire label on
// touch-down makes the row flash as the disclosure starts moving.
struct DisclosureRowStyle: ButtonStyle {
    func makeBody(configuration:Configuration) -> some View {
        configuration.label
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

struct SearchSkeleton: View {
    var body: some View {
        VStack(spacing:20) {
            ForEach(0..<4,id:\.self) { _ in
                HStack(spacing:12) {
                    RoundedRectangle(cornerRadius:9).frame(width:48,height:72)
                    VStack(alignment:.leading,spacing:8) {
                        Capsule().frame(maxWidth:190).frame(height:14)
                        Capsule().frame(width:100,height:10)
                    }.frame(maxWidth:.infinity,alignment:.leading)
                }
            }
        }
        .modifier(Skeleton())
        .padding(.horizontal,AppLayout.margin).padding(.top,32)
        .frame(maxWidth:.infinity,maxHeight:.infinity,alignment:.top)
        .clipped()
        .accessibilityElement(children:.ignore)
        .accessibilityLabel("Searching")
    }
}

struct CatalogSkeleton: View {
    let columns: [GridItem]
    var body: some View {
        LazyVGrid(columns:columns,alignment:.leading,spacing:18) {
            ForEach(0..<8,id:\.self) { _ in
                VStack(alignment:.leading,spacing:6) {
                    RoundedRectangle(cornerRadius:AppLayout.posterRadius).aspectRatio(2.0/3,contentMode:.fit)
                    Capsule().frame(height:14).padding(.trailing,16)
                    Capsule().frame(width:82,height:10)
                    Capsule().frame(width:64,height:10)
                }
            }
        }
        .modifier(Skeleton())
        .accessibilityElement(children:.ignore)
        .accessibilityLabel("Loading titles")
        .padding(.horizontal,AppLayout.margin).padding(.top,8)
    }
}
