import SwiftUI
import CoreImage.CIFilterBuiltins

enum Provider: String, CaseIterable, Identifiable {
    case yun = "115", guangya
    var id: String { rawValue }
    var name: String { self == .yun ? "115" : "Guangyapan" }
    var base: String { "/api/\(rawValue)/" }
}

struct CloudFile: Identifiable {
    let id: String
    let name: String
    let folder: Bool
    let size: Int64
    let series: String?
    let episode: String?
    let hash: String

    init(_ o:Object) {
        id = o.str("id")
        name = o.str("name")
        hash = o.str("hash")
        folder = o["isFolder"] as? Bool == true
        size = Int64(o.str("totalSize")) ?? Int64(o.str("size")) ?? 0
        let raw = o.str("name")
        if let range = raw.range(of:#"(?i)(?<![a-z0-9])S\d{1,3}E\d{1,4}(?!\d)"#,options:.regularExpression) {
            let base = String(raw[..<range.lowerBound]).replacingOccurrences(of:#"[._\s]+"#,with:" ",options:.regularExpression)
                .trimmingCharacters(in:.whitespaces.union(CharacterSet(charactersIn:"-")))
            series = base.isEmpty ? nil : base
            episode = String(raw[range]).uppercased()
        } else { series = nil; episode = nil }
    }
    var bytes: String {
        size > 0 ? ByteCountFormatter.string(fromByteCount:size,countStyle:.file) : (folder ? "Folder" : "File")
    }
}

struct CloudGroup: Identifiable {
    let id: String
    let first: CloudFile
    var files: [CloudFile]
    static func collect(_ rows:[CloudFile]) -> [CloudGroup] {
        var groups = [CloudGroup]()
        var index = [String:Int]()
        for row in rows {
            let key = row.series.map { "tv:" + $0.lowercased() } ?? "file:" + row.id
            if let i = index[key] { groups[i].files.append(row) }
            else {
                index[key] = groups.count
                groups.append(CloudGroup(id:key,first:row,files:[row]))
            }
        }
        return groups
    }
}

struct Cloud: View {
    @AppStorage("cloudProvider") private var provider = Provider.yun
    @State private var login: Provider?
    @State private var history: Provider?
    @State private var items = [CloudFile]()
    @State private var busy = true
    @State private var message = ""
    @State private var signedIn = false
    @State private var filter = ""
    @State private var info: CloudFile?
    @State private var requestID = UUID()

    private var groups: [CloudGroup] {
        let term = filter.trimmingCharacters(in:.whitespacesAndNewlines)
        return CloudGroup.collect(items.filter { term.isEmpty || $0.name.localizedCaseInsensitiveContains(term) || $0.series?.localizedCaseInsensitiveContains(term) == true })
    }

    var body: some View {
        ScrollView {
            LazyVStack(spacing:12) {
                ForEach(groups) { group in
                    CloudCard(group:group,provider:provider,info:$info)
                }
            }.padding(.horizontal,16).padding(.vertical,8)
        }
        .background(Color(uiColor:.systemGroupedBackground))
        .overlay {
            if busy && items.isEmpty { ProgressView("Checking Cloud…") }
            else if !message.isEmpty {
                ContentUnavailableView {
                    Label("Cloud Unavailable",systemImage:"icloud.slash")
                } description: { Text(message) } actions: {
                    Button("Try Again") { Task { await load(provider) } }
                    if !signedIn { Button("Sign In to \(provider.name)") { login = provider }.buttonStyle(.glassProminent) }
                }
            } else if items.isEmpty {
                ContentUnavailableView("No Saved Files",systemImage:"icloud",description:Text("Items saved to \(provider.name) will appear here."))
            } else if groups.isEmpty { ContentUnavailableView.search(text:filter) }
        }
        .navigationTitle("Cloud").navigationBarTitleDisplayMode(.inline)
        .searchable(text:$filter,prompt:"Search saved files")
        .toolbar {
            ToolbarItem(placement:.topBarTrailing) {
                Button("Download History",systemImage:"clock.arrow.circlepath") { history = provider }.disabled(!signedIn)
            }
        }
        .safeAreaInset(edge:.bottom) {
            GlassEffectContainer {
                HStack {
                    Menu {
                        Picker("Storage",selection:$provider) {
                            ForEach(Provider.allCases) { p in Text(p.name).tag(p) }
                        }
                        if !signedIn { Button("Sign In",systemImage:"person.crop.circle") { login = provider } }
                    } label: {
                        HStack {
                            Image(systemName:signedIn ? "checkmark.icloud.fill" : "icloud")
                                .foregroundStyle(signedIn ? Color.green : Color.secondary)
                            Text("\(provider.name) Cloud").font(.headline)
                            Image(systemName:"chevron.up.chevron.down").font(.caption.bold())
                        }.frame(minHeight:30)
                    }.buttonStyle(.glass).buttonBorderShape(.capsule)
                    Spacer()
                    Button { Task { await load(provider) } } label: {
                        if busy { ProgressView() } else { Image(systemName:"arrow.clockwise") }
                    }.accessibilityLabel("Refresh Cloud").buttonStyle(.glass).buttonBorderShape(.circle).disabled(busy)
                }.controlSize(.large)
            }.padding(.horizontal,16).padding(.vertical,9)
        }
        .sensoryFeedback(.selection,trigger:provider)
        .task(id:provider) {
            filter = ""
            items = []
            signedIn = false
            await load(provider)
        }
        .refreshable { await load(provider) }
        .sheet(item:$login,onDismiss:{ Task { await load(provider) } }) { CloudLogin(provider:$0) }
        .sheet(item:$history) { DownloadHistory(provider:$0) }
        .sheet(item:$info) { file in FileInfo(file:file,provider:provider) }
    }

    func load(_ p:Provider) async {
        let id = UUID()
        requestID = id
        message = ""
        busy = true
        defer { if id == requestID { busy = false } }
        var authenticated = false
        do {
            try await Engine.call(p.base+"auth-status")
            guard id == requestID, provider == p else { return }
            authenticated = true
            signedIn = true
            let result = try await Engine.call(p.base+"yun-list",["readOnly":"1"])
            if id == requestID && provider == p { items = result.rows("items").map(CloudFile.init) }
        } catch {
            if id == requestID && provider == p {
                signedIn = authenticated
                items = []
                message = error.localizedDescription
            }
        }
    }
}

private struct CloudCard: View {
    let group: CloudGroup
    let provider: Provider
    @Binding var info: CloudFile?
    @State private var expanded = false
    @State private var poster = ""
    @State private var matched = ""
    private var file: CloudFile { group.first }
    private var multiple: Bool { group.files.count > 1 }
    private var heading: String {
        if !matched.isEmpty { return matched }
        return file.series ?? file.name
    }
    private var sorted: [CloudFile] {
        group.files.sorted { ($0.episode ?? "").localizedStandardCompare($1.episode ?? "") == .orderedAscending }
    }
    var body: some View {
        VStack(spacing:12) {
            Button {
                if multiple { withAnimation { expanded.toggle() } } else { info = file }
            } label: {
                HStack(spacing:14) {
                    AsyncImage(url:poster.isEmpty ? nil : URL(string:poster)) { phase in
                        if let image = phase.image { image.resizable().scaledToFill() }
                        else { Image(systemName:file.folder ? "folder.fill" : "film").font(.title2).foregroundStyle(.secondary) }
                    }.frame(width:76,height:112).background(.quaternary).clipShape(.rect(cornerRadius:12))
                    VStack(alignment:.leading,spacing:7) {
                        Text(heading).font(.headline).lineLimit(3)
                        if let ep = file.episode {
                            Text(multiple ? "\(sorted.first?.episode ?? ep) – \(sorted.last?.episode ?? ep)" : ep)
                                .font(.caption.monospacedDigit()).foregroundStyle(.secondary)
                        }
                        if multiple {
                            Label("\(group.files.count) items",systemImage:"rectangle.stack").font(.subheadline).foregroundStyle(.tint)
                        } else {
                            Label(file.bytes,systemImage:file.folder ? "folder" : "externaldrive").font(.subheadline).foregroundStyle(.secondary)
                        }
                    }.frame(maxWidth:.infinity,alignment:.leading)
                    Image(systemName:multiple && expanded ? "chevron.down" : "chevron.right").font(.caption.bold()).foregroundStyle(.tertiary)
                }.contentShape(Rectangle())
            }.buttonStyle(.plain)
            .contextMenu {
                if multiple {
                    Button(expanded ? "Collapse" : "Show Episodes",systemImage:"rectangle.stack") { withAnimation { expanded.toggle() } }
                    Button("Copy File Names",systemImage:"doc.on.doc") { UIPasteboard.general.string = sorted.map(\.name).joined(separator:"\n") }
                } else { fileMenu(file) }
            }
            if expanded && multiple {
                ForEach(sorted) { row in
                    Divider()
                    Button { info = row } label: {
                        HStack {
                            Text(row.episode ?? "").font(.caption.bold().monospacedDigit())
                            Text(row.name).lineLimit(2).font(.caption)
                            Spacer()
                            Text(row.bytes).font(.caption).foregroundStyle(.secondary)
                        }.frame(minHeight:44).contentShape(Rectangle())
                    }.buttonStyle(.plain).contextMenu { fileMenu(row) }
                }
            }
        }
        .padding(12).background(Color(uiColor:.secondarySystemGroupedBackground),in:.rect(cornerRadius:22))
        .sensoryFeedback(.selection,trigger:expanded)
        .task(id:provider.rawValue + file.id + file.name) {
            poster = ""
            matched = ""
            var params = ["name":file.name,"item":file.id,"cloud":provider.rawValue]
            if file.folder { params["folder"] = file.id }
            if !file.hash.isEmpty { params["hash"] = file.hash }
            do { try await Task.sleep(for:.milliseconds(220)) } catch { return }
            if let result = try? await Engine.call("/api/115/poster",params), !Task.isCancelled {
                poster = artURL(result.str("posterPath"),size:"w185")
                matched = result.str("title")
            }
        }
    }
    @ViewBuilder private func fileMenu(_ row:CloudFile) -> some View {
        Button("File Info",systemImage:"info.circle") { info = row }
        Button("Copy File Name",systemImage:"doc.on.doc") { UIPasteboard.general.string = row.name }
        ShareLink(item:row.name) { Label("Share File Name",systemImage:"square.and.arrow.up") }
    }
}

private struct FileInfo: View {
    let file: CloudFile
    let provider: Provider
    @State private var copied = false
    var body: some View {
        NavigationStack {
            List {
                Text(file.name).textSelection(.enabled)
                LabeledContent("Storage",value:provider.name)
                LabeledContent("Type",value:file.folder ? "Folder" : "File")
                if file.size > 0 { LabeledContent("Size",value:file.bytes) }
                if let ep = file.episode { LabeledContent("Episode",value:ep) }
                Button(copied ? "Copied" : "Copy File Name",systemImage:copied ? "checkmark" : "doc.on.doc") {
                    UIPasteboard.general.string = file.name
                    copied = true
                }.sensoryFeedback(.success,trigger:copied)
            }.navigationTitle("File Info").navigationBarTitleDisplayMode(.inline).toolbar { Close() }
        }.presentationDetents([.medium,.large])
    }
}

private struct DownloadHistory: View {
    let provider: Provider
    @State private var rows = [Object]()
    @State private var message = ""
    @State private var loading = true
    var body: some View {
        NavigationStack {
            List {
                ForEach(rows.indices,id:\.self) { i in
                    let row = rows[i]
                    VStack(alignment:.leading,spacing:6) {
                        Text(row.str("name")).font(.headline).lineLimit(3)
                        Text(row.str("state").capitalized).font(.caption).foregroundStyle(.secondary)
                        if let percent = Double(row.str("percent")) {
                            ProgressView(value:min(100,max(0,percent)),total:100)
                        }
                    }
                }
            }
            .overlay {
                if loading { ProgressView() }
                else if rows.isEmpty {
                    ContentUnavailableView(message.isEmpty ? "No Downloads" : message,systemImage:"arrow.down.circle")
                }
            }
            .navigationTitle("Downloads").navigationBarTitleDisplayMode(.inline).toolbar { Close() }
            .task { await fetch() }.refreshable { await fetch() }
        }.presentationDetents([.medium,.large])
    }
    func fetch() async {
        defer { loading = false }
        do {
            rows = try await Engine.call(provider.base+"offline-downloads").rows("tasks")
            message = ""
        } catch { message = error.localizedDescription; rows = [] }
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
