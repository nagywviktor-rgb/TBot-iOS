import Foundation

enum DetailSwipeAxis: Equatable {
    case horizontal
    case vertical
}

enum DetailSwipePolicy {
    static func starts(_ motion: CGPoint) -> Bool {
        motion.x > abs(motion.y) * 1.15
    }

    static func completes(_ delta: CGPoint, velocity: CGFloat, width: CGFloat) -> Bool {
        guard delta.x > abs(delta.y), velocity > -200 else { return false }
        let distance = min(90, max(55, width * 0.2))
        return delta.x >= distance || (delta.x >= 22 && velocity >= 480)
    }

    static func startsPullDown(_ motion: CGPoint) -> Bool {
        motion.y > abs(motion.x) * 1.15 && motion.y > 0
    }

    static func completesPullDown(_ delta: CGPoint, velocity: CGFloat, height: CGFloat) -> Bool {
        guard delta.y > 0, velocity > -180 else { return false }
        let distance = min(165, max(120, height * 0.2))
        return delta.y >= distance || (delta.y >= 48 && velocity >= 520)
    }
}

enum CloudSwipePolicy {
    static func starts(_ motion:CGPoint,rightToLeft:Bool) -> Bool {
        DetailSwipePolicy.starts(CGPoint(x:rightToLeft ? -motion.x : motion.x,y:motion.y))
    }

    static func progress(translation:CGFloat,width:CGFloat) -> CGFloat {
        guard width > 0 else { return 0 }
        return min(1,max(0,translation / width))
    }

    static func completes(translation:CGFloat,velocity:CGFloat,width:CGFloat) -> Bool {
        guard width > 0, translation > 0, velocity > -200 else { return false }
        return progress(translation:translation,width:width) >= 0.42 ||
            (translation >= 22 && velocity >= 480)
    }
}

#if canImport(UIKit)
import SwiftUI
import UIKit

// Track the stationary container, including the gutter outside the moving card.
// Supports both horizontal right-swipe and pull-down-from-top dismissal.
struct DetailSwipe: UIGestureRecognizerRepresentable {
    let width: CGFloat
    let height: CGFloat
    let changed: (DetailSwipeAxis, CGPoint) -> Void
    let finished: (Bool) -> Void

    func makeCoordinator(converter: CoordinateSpaceConverter) -> Coordinator { Coordinator() }

    func makeUIGestureRecognizer(context: Context) -> UIPanGestureRecognizer {
        let pan = UIPanGestureRecognizer()
        pan.maximumNumberOfTouches = 1
        pan.delegate = context.coordinator
        return pan
    }

    func handleUIGestureRecognizerAction(_ pan: UIPanGestureRecognizer, context: Context) {
        let coord = context.coordinator
        let delta = pan.translation(in:nil)
        switch pan.state {
        case .began, .changed:
            guard let axis = coord.axis else { return }
            switch axis {
            case .horizontal:
                changed(.horizontal, delta)
            case .vertical:
                if !coord.engaged {
                    guard coord.isVerticalScrollAtTop() else { return }
                    coord.engaged = true
                    coord.engageY = max(0, delta.y)
                    coord.lockVerticalScrollForPullDown()
                }
                let pullY = max(0, delta.y - coord.engageY)
                changed(.vertical, CGPoint(x:delta.x, y:pullY))
            }
        case .ended:
            let axis = coord.axis
            let engaged = coord.engaged
            let engageY = coord.engageY
            coord.reset()
            guard let axis else { finished(false); return }
            switch axis {
            case .horizontal:
                finished(DetailSwipePolicy.completes(delta,velocity:pan.velocity(in:nil).x,width:width))
            case .vertical:
                guard engaged else { finished(false); return }
                let pullY = max(0, delta.y - engageY)
                finished(DetailSwipePolicy.completesPullDown(CGPoint(x:delta.x, y:pullY),
                                                             velocity:pan.velocity(in:nil).y,
                                                             height:height))
            }
        case .cancelled, .failed:
            coord.reset()
            finished(false)
        default: break
        }
    }

    final class Coordinator: NSObject, UIGestureRecognizerDelegate {
        var axis: DetailSwipeAxis?
        var engaged = false
        var engageY: CGFloat = 0
        private var inHorizontalScroll = false
        private weak var verticalScroll: UIScrollView?

        func reset() {
            axis = nil
            engaged = false
            engageY = 0
        }

        func isVerticalScrollAtTop() -> Bool {
            guard let scroll = verticalScroll else { return true }
            let top = -scroll.adjustedContentInset.top
            return scroll.contentOffset.y <= top + 2
        }

        func lockVerticalScrollForPullDown() {
            guard let scroll = verticalScroll else { return }
            let top = -scroll.adjustedContentInset.top
            if scroll.contentOffset.y != top {
                scroll.setContentOffset(CGPoint(x:scroll.contentOffset.x, y:top), animated:false)
            }
            // Cancel only the active scroll pan touch so the card peels cleanly
            // without simultaneously rubber-banding the inner scroll view.
            if scroll.panGestureRecognizer.isEnabled {
                scroll.panGestureRecognizer.isEnabled = false
                scroll.panGestureRecognizer.isEnabled = true
            }
        }

        func gestureRecognizerShouldBegin(_ recognizer: UIGestureRecognizer) -> Bool {
            guard let pan = recognizer as? UIPanGestureRecognizer else { return false }
            let delta = pan.translation(in:nil)
            let motion = delta == .zero ? pan.velocity(in:nil) : delta
            if !inHorizontalScroll && DetailSwipePolicy.starts(motion) {
                axis = .horizontal
                engaged = true
                engageY = 0
                return true
            }
            if DetailSwipePolicy.startsPullDown(motion) && isVerticalScrollAtTop() {
                axis = .vertical
                engaged = false
                engageY = 0
                return true
            }
            return false
        }

        func gestureRecognizer(_ recognizer: UIGestureRecognizer, shouldReceive touch: UITouch) -> Bool {
            inHorizontalScroll = false
            verticalScroll = nil
            let atLeftEdge = touch.location(in:recognizer.view).x < 36
            var ancestor = touch.view
            while let view = ancestor {
                if let scroll = view as? UIScrollView, scroll.isScrollEnabled {
                    if scroll.contentSize.width > scroll.bounds.width + 1 {
                        if !atLeftEdge { inHorizontalScroll = true }
                    } else if verticalScroll == nil {
                        verticalScroll = scroll
                    }
                }
                if view === recognizer.view { break }
                ancestor = view.superview
            }
            return true
        }

        func gestureRecognizer(_ recognizer: UIGestureRecognizer,
                               shouldRecognizeSimultaneouslyWith other: UIGestureRecognizer) -> Bool {
            other.view is UIScrollView
        }
    }
}
#endif
