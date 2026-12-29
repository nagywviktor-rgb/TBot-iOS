import SwiftUI

// A resizable sheet should keep the same contrast throughout the drag.
enum SheetSurface {
    static let background = Color(uiColor:.systemGroupedBackground)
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
