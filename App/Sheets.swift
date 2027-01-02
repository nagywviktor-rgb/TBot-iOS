import SwiftUI
import UIKit

// Resolve on each appearance change, including overrides in Settings.
enum AppSurface {
    static let canvas = Color(uiColor:UIColor { traits in
        traits.userInterfaceStyle == .dark
            ? UIColor(white:25.0 / 255,alpha:1)
            : UIColor(red:239.0 / 255,green:239.0 / 255,blue:242.0 / 255,alpha:1)
    })
}

struct PorcelainButtonStyle: ButtonStyle {
    @Environment(\.colorScheme) private var scheme
    @Environment(\.isEnabled) private var enabled
    var compact = false
    var confirmed = false

    func makeBody(configuration:Configuration) -> some View {
        let dark = scheme == .dark
        let fill = dark ? Color(red:243.0/255,green:239.0/255,blue:232.0/255)
                        : Color(red:40.0/255,green:37.0/255,blue:34.0/255)
        let ink = dark ? Color(red:36.0/255,green:33.0/255,blue:29.0/255)
                       : Color(red:248.0/255,green:245.0/255,blue:239.0/255)
        return configuration.label
            .font(.body.weight(.semibold))
            .foregroundStyle(confirmed ? Color.white : ink)
            .padding(.horizontal,compact ? 8 : 16)
            .padding(.vertical,compact ? 5 : 8)
            .frame(minHeight:compact ? 36 : 44)
            .background(confirmed ? Color(red:0.12,green:0.52,blue:0.27) : fill,in:Capsule())
            .frame(minHeight:44)
            .contentShape(Rectangle())
            .opacity(configuration.isPressed ? 0.75 : (enabled || confirmed ? 1 : 0.65))
    }
}

// A resizable sheet should keep the same contrast throughout the drag.
enum SheetSurface {
    static let background = AppSurface.canvas
    static let row = Color(uiColor:.secondarySystemGroupedBackground)
}

extension View {
    private func opaqueSheetSurface() -> some View {
        scrollContentBackground(.hidden)
            .background(SheetSurface.background,ignoresSafeAreaEdges:.all)
            .presentationBackground(SheetSurface.background)
    }

    func tbotSheet<Content:View>(isPresented:Binding<Bool>,onDismiss:(() -> Void)? = nil,
                                 @ViewBuilder content:@escaping () -> Content) -> some View {
        sheet(isPresented:isPresented,onDismiss:onDismiss) { content().opaqueSheetSurface() }
    }

    func tbotSheet<Item:Identifiable,Content:View>(item:Binding<Item?>,onDismiss:(() -> Void)? = nil,
                                                  @ViewBuilder content:@escaping (Item) -> Content) -> some View {
        sheet(item:item,onDismiss:onDismiss) { item in content(item).opaqueSheetSurface() }
    }
}
