import SwiftUI
import CoreImage.CIFilterBuiltins

enum Provider: String, CaseIterable, Identifiable {
    case yun = "115", guangya
    var id: String { rawValue }
    var name: String { self == .yun ? "115" : "Guangyapan" }
    var base: String { "/api/\(rawValue)/" }
}
struct Cloud: View {
    @State private var provider = Provider.yun
    @State private var login: Provider?
    @State private var items = [Object]()
    @State private var busy = false
    @State private var message = ""
    @State private var signedIn = false
    @State private var filter = ""
    var body: some View {
        NavigationStack {
            List {
                Picker("Storage",selection:$provider) {
                    ForEach(Provider.allCases) { p in Text(p.name).tag(p) }
                }.pickerStyle(.segmented).listRowBackground(Color.clear)
                if busy { ProgressView("Checking Cloud…") }
                else if !signedIn {
                    Section {
                        Button("Sign In to \(provider.name)") { login = provider }
                    } footer: { Text(message) }
                } else {
                    Section("Saved Files") {
                        if items.isEmpty { Text(message.isEmpty ? "No saved files yet." : message).foregroundStyle(.secondary) }
                        ForEach(items.indices,id:\.self) { i in
                            let row = items[i]
                            if filter.isEmpty || row.str("name").localizedCaseInsensitiveContains(filter) {
                                HStack {
                                    Image(systemName:(row["isFolder"] as? Bool == true) ? "folder.fill" : "film").foregroundStyle(.blue)
                                    VStack(alignment:.leading) {
                                        Text(row.str("name")).lineLimit(3)
                                        if let n = Int64(row.str("size")),n > 0 {
                                            Text(ByteCountFormatter.string(fromByteCount:n,countStyle:.file)).font(.caption).foregroundStyle(.secondary)
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }.navigationTitle("Cloud")
            .searchable(text:$filter,prompt:"Saved files")
            .task(id:provider) { await load(provider) }
            .refreshable { await load(provider) }
            .sheet(item:$login,onDismiss:{ Task { await load(provider) } }) { CloudLogin(provider:$0) }
        }
    }
    func load(_ p:Provider) async {
        items = []
        message = ""
        signedIn = false
        busy = true
        defer { if provider == p { busy = false } }
        do {
            try await Engine.call(p.base+"auth-status")
            guard provider == p else { return }
            signedIn = true
            let result = try await Engine.call(p.base+"yun-list",["readOnly":"1"])
            if provider == p { items = result.rows("items") }
        } catch { if provider == p { message = error.localizedDescription } }
    }
}
struct CloudLogin: View {
    let provider: Provider
    @Environment(\.dismiss) var dismiss
    @State private var qr: UIImage?
    @State private var message = ""
    @State private var attempt = 0
    var body: some View {
        NavigationStack {
            VStack(spacing:24) {
                if let qr {
                    Image(uiImage:qr).interpolation(.none).resizable().scaledToFit().frame(width:238,height:238)
                        .padding(20).background(.white,in:.rect(cornerRadius:18))
                    Text("Scan with \(provider.name) on another device and confirm the sign-in.").multilineTextAlignment(.center)
                } else if message.isEmpty { ProgressView() }
                if !message.isEmpty {
                    Text(message).foregroundStyle(.secondary)
                    Button("New Code") { attempt += 1 }.buttonStyle(.glass)
                }
            }.padding().navigationTitle("Sign In").toolbar { Close() }
            .task(id:attempt) { await signIn() }
        }
    }
    func signIn() async {
        qr = nil
        message = ""
        do {
            let token = try await Engine.call(provider.base+"qr/token")
            let filter = CIFilter.qrCodeGenerator()
            guard !token.str("qrcodeUrl").isEmpty else { throw Failure("No sign-in code returned.") }
            filter.message = Data(token.str("qrcodeUrl").utf8)
            guard let image = filter.outputImage,let render = CIContext().createCGImage(image,from:image.extent) else { throw Failure("Unable to draw code.") }
            qr = UIImage(cgImage:render)
            let query = ["uid":token.str("uid"),"time":token.str("time"),"sign":token.str("sign")]
            for _ in 0..<55 {
                try await Task.sleep(for:.seconds(2))
                let state = try await Engine.call(provider.base+"qr/status",query)
                if state["authenticated"] as? Bool == true { dismiss(); return }
                if state.str("status").hasPrefix("-") { break }
            }
            throw Failure("Sign-in code expired.")
        } catch { qr = nil; message = error.localizedDescription }
    }
}
