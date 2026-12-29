import SwiftUI

// Track the user's travel, excluding rubber-banding and changes to the navigation inset.
struct BrowseControls: ViewModifier {
    @Binding var compact: Bool
    let enabled: Bool
    @Environment(\.accessibilityReduceMotion) private var reduceMotion
    @Environment(\.accessibilityVoiceOverEnabled) private var voiceOver
    @State private var scrolling = false
    @State private var travel: CGFloat = 0

    private struct Position: Equatable {
        let top: CGFloat
        let y: CGFloat

        init(_ geometry: ScrollGeometry) {
            top = geometry.contentInsets.top
            let end = geometry.contentSize.height + top + geometry.contentInsets.bottom - geometry.containerSize.height
            y = max(0,min(end,geometry.contentOffset.y + top))
        }
    }

    static func motion(compact:Bool) -> Animation {
        compact ? .timingCurve(0.31,0.06,0.22,1,duration:0.24)
                : .timingCurve(0.20,0.77,0.24,1,duration:0.27)
    }

    func body(content:Content) -> some View {
        content
            .scrollEdgeEffectHidden(compact,for:.top)
            .onScrollPhaseChange { _,phase in
                scrolling = phase == .interacting || phase == .decelerating
                if !scrolling { travel = 0 }
            }
            .onScrollGeometryChange(for:Position.self) { Position($0) } action: { old,new in
                guard enabled, !voiceOver, old.top == new.top else { return }
                if new.y <= 5 {
                    setCompact(false)
                    return
                }
                guard scrolling else { return }
                let delta = new.y - old.y
                if delta * travel < 0 { travel = 0 }
                travel += delta
                if compact && travel <= -14 { setCompact(false) }
                else if !compact && new.y >= 38 && travel >= 34 { setCompact(true) }
            }
            .onChange(of:enabled && !voiceOver) { _,canCollapse in
                if !canCollapse { setCompact(false) }
            }
    }

    private func setCompact(_ value:Bool) {
        travel = 0
        guard value != compact else { return }
        withAnimation(reduceMotion ? nil : Self.motion(compact:value)) { compact = value }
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
