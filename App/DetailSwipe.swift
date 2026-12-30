import Foundation

enum DetailSwipePolicy {
    static func starts(_ motion: CGPoint) -> Bool {
        motion.x > abs(motion.y) * 1.15
    }

    static func completes(_ delta: CGPoint, velocity: CGFloat, width: CGFloat) -> Bool {
        guard delta.x > abs(delta.y), velocity > -200 else { return false }
        let distance = min(90, max(55, width * 0.2))
        return delta.x >= distance || (delta.x >= 22 && velocity >= 480)
    }
}

#if canImport(UIKit)
import SwiftUI
import UIKit

// Track the stationary container, including the gutter outside the moving card.
struct DetailSwipe: UIGestureRecognizerRepresentable {
    let width: CGFloat
    let changed: (CGPoint) -> Void
    let finished: (Bool) -> Void

    func makeCoordinator(converter: CoordinateSpaceConverter) -> Coordinator { Coordinator() }

    func makeUIGestureRecognizer(context: Context) -> UIPanGestureRecognizer {
        let pan = UIPanGestureRecognizer()
        pan.maximumNumberOfTouches = 1
        pan.delegate = context.coordinator
        return pan
    }

    func handleUIGestureRecognizerAction(_ pan: UIPanGestureRecognizer, context: Context) {
        let delta = pan.translation(in:nil)
        switch pan.state {
        case .began, .changed: changed(delta)
        case .ended:
            finished(DetailSwipePolicy.completes(delta,velocity:pan.velocity(in:nil).x,width:width))
        case .cancelled, .failed: finished(false)
        default: break
        }
    }

    final class Coordinator: NSObject, UIGestureRecognizerDelegate {
        func gestureRecognizerShouldBegin(_ recognizer: UIGestureRecognizer) -> Bool {
            guard let pan = recognizer as? UIPanGestureRecognizer else { return false }
            let delta = pan.translation(in:nil)
            return DetailSwipePolicy.starts(delta == .zero ? pan.velocity(in:nil) : delta)
        }

        func gestureRecognizer(_ recognizer: UIGestureRecognizer, shouldReceive touch: UITouch) -> Bool {
            // The cast carousel owns horizontal drags, except at the screen edge.
            if touch.location(in:recognizer.view).x < 36 { return true }
            var ancestor = touch.view
            while let view = ancestor {
                if let scroll = view as? UIScrollView, scroll.isScrollEnabled,
                   scroll.contentSize.width > scroll.bounds.width + 1 { return false }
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
