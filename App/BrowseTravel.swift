import Foundation

// Home is inside the safe area. Details fills the display, so its bottom
// padding is measured directly from the physical edge.
struct ActionBarLayout {
    static let height: CGFloat = 54
    static let control: CGFloat = 48
    static let gap: CGFloat = 12
    static let bottom: CGFloat = 26

    let margin: CGFloat
    let width: CGFloat

    init(screenWidth: CGFloat) {
        margin = min(28,screenWidth * 0.064)
        width = max(0,screenWidth - 2 * margin)
    }

    func fieldWidth(trailing: CGFloat = Self.control) -> CGFloat {
        max(Self.control,width - trailing - Self.gap)
    }
}

// Both fades use the same depth. Keep the feather outside the controls and
// anchor the lower fade to the keyboard when it replaces the home indicator.
struct BrowseEdges {
    static let bar:CGFloat = 56
    let top:CGFloat
    let bottom:CGFloat
    var depth:CGFloat { max(100,(Self.bar + top) * 0.8 + 32) }
    var keyboard:Bool { bottom > 70 }
    var bottomExtension:CGFloat { keyboard ? 0 : bottom }
}

// Gesture bookkeeping is deliberately not observable. Scrolling updates the view
// only when a visibility threshold is crossed.
final class BrowseTravel {
    private var travel: CGFloat = 0
    var scrolling = false {
        didSet { if !scrolling { reset() } }
    }
    func reset() { travel = 0 }
    func visibility(from old:CGFloat, to new:CGFloat, compact:Bool, layoutChanged:Bool) -> Bool? {
        if layoutChanged { reset(); return nil }
        if new <= 5 { reset(); return compact ? false : nil }
        guard scrolling else { return nil }
        let delta = new - old
        if delta * travel < 0 { reset() }
        travel += delta
        if compact && travel <= -14 { reset(); return false }
        if !compact && new >= 38 && travel >= 34 { reset(); return true }
        return nil
    }
}
