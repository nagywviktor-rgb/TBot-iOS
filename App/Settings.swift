import SwiftUI

struct SettingsScreen: View {
    @Environment(Library.self) var library
    @AppStorage("appearance") var appearance = "System"
    @State private var accounts = [Object]()
    @State private var refreshID = UUID()
    @State private var login = false
    @State private var message = ""
    var body: some View {
        NavigationStack {
            Form {
                Picker("Appearance",selection:$appearance) {
                    ForEach(["System","Light","Dark"],id:\.self) { Text($0) }
                }
                Section("Search Sources") {
                    ForEach(library.sources,id:\.self) { source in
                        Toggle(source, isOn:Binding(get:{ !library.disabled.contains(source) },set:{ enabled in
                            if enabled { library.disabled.remove(source) } else { library.disabled.insert(source) }
                        }))
                    }
                }
                Section {
                    Button { login = true } label: {
                        LabeledContent("Mini4K",value:MiniSession.needsAttention ? "Check Sign-In" :
                            (MiniSession.hasLogin ? "Automatic" : "Sign In"))
                    }
                    ForEach(accounts.indices,id:\.self) { index in
                        let account = accounts[index]
                        if account.str("id") != "mini4k" {
                            NavigationLink {
                                EditAccount(account:account) { _ in refreshID = UUID() }
                            } label: {
                                HStack {
                                    Text(account.str("name"))
                                    if account["configured"] as? Bool == true { Image(systemName:"checkmark.circle.fill").foregroundStyle(.green) }
                                }
                            }
                        }
                    }
                    if !message.isEmpty { Text(message) }
                } header: { Text("Accounts") } footer: {
                    Text("Account settings are stored in this app on your iPhone. A TMDB read token enables discovery, release checks and title translations. Sign in to storage in Cloud.")
                }
                Section {
                    LabeledContent("TBot",value:Bundle.main.object(forInfoDictionaryKey:"CFBundleShortVersionString") as? String ?? "–")
                    Text("Catalog data from TMDB and Cinemeta. Source searches run on this device.").font(.footnote).foregroundStyle(.secondary)
                }
            }.navigationTitle("Settings").toolbar { Close() }
            .tbotSheet(isPresented:$login,onDismiss:{ refreshID = UUID() }) { MiniLogin() }
            .task(id:refreshID) {
                do { accounts = try await Engine.call("/api/source-credentials").rows("sources") }
                catch { message = error.localizedDescription }
            }
        }
    }
}
struct EditAccount: View {
    let account: Object
    var didSave: ((Bool) -> Void)? = nil
    @State private var values = [String:String]()
    @State private var message = ""
    @State private var saving = false
    @State private var confirmHTTP = false
    private var usesHTTP: Bool {
        account.str("id") == "alist" &&
        values["host"]?.trimmingCharacters(in:.whitespacesAndNewlines).lowercased().hasPrefix("http://") == true
    }
    @Environment(\.dismiss) var dismiss
    var body: some View {
        Form {
            Section {
                ForEach(account.rows("fields").indices,id:\.self) { i in
                    let field = account.rows("fields")[i]
                    let key = field.str("key")
                    let input = Binding<String>(get: { values[key] ?? "" }, set: { values[key] = $0 })
                    if field.str("type") == "password" {
                        SecureField(field.str("label") + (field["stored"] as? Bool == true ? " (saved)" : ""),text:input)
                    } else {
                        TextField(field.str("label"),text:input)
                    }
                }
            } footer: {
                if account.str("id") == "alist" {
                    Text("Use https:// when available. Enter the password again if you change the address or username.")
                    if usesHTTP {
                        Text("HTTP sends your AList password, session token and searches without encryption.").foregroundStyle(.orange)
                    }
                } else {
                    Text(account.str("description"))
                }
            }
            if !message.isEmpty { Text(message) }
            Button("Save") {
                if usesHTTP { confirmHTTP = true }
                else { Task { await save() } }
            }.disabled(saving)
            .alert("Use HTTP for AList?", isPresented:$confirmHTTP) {
                Button("Cancel",role:.cancel) {}
                Button("Use HTTP",role:.destructive) { Task { await save() } }
            } message: {
                Text("Anyone who can observe this connection could read your AList password, session token and searches. This setting applies only to AList.")
            }
            if account["configured"] as? Bool == true || account.rows("fields").contains(where:{ $0["stored"] as? Bool == true }) {
                Button("Clear Account",role:.destructive) { Task { await save(clear:true) } }.disabled(saving)
            }
        }.textInputAutocapitalization(.never).autocorrectionDisabled()
        .navigationTitle(account.str("name")).navigationBarTitleDisplayMode(.inline)
        .onAppear { if values.isEmpty { for f in account.rows("fields") { values[f.str("key")] = f.str("value") } } }
    }
    func save(clear:Bool = false) async {
        guard !saving else { return }
        saving = true
        defer { saving = false }
        do {
            var submitted:Object = clear ? [:] : values
            if !clear {
                for field in account.rows("fields") where field["stored"] as? Bool == true {
                    let key = field.str("key")
                    if values[key] == "" { submitted[key] = NSNull() }
                }
            }
            try await Engine.call("/api/source-credentials",post:["source":account.str("id"),"values":submitted])
            didSave?(!clear)
            dismiss()
        } catch { message = error.localizedDescription }
    }
}

struct SourceAccountSheet: View {
    let accountID: String
    let didSave: (Bool) -> Void
    @State private var account: Object?
    @State private var failed = false
    var body: some View {
        NavigationStack {
            Group {
                if let account {
                    EditAccount(account:account,didSave:didSave)
                } else if failed {
                    Text("Couldn’t load account settings.")
                } else {
                    ProgressView()
                }
            }
            .toolbar { ToolbarItem(placement:.cancellationAction) { Close() } }
            .task {
                account = try? await Engine.call("/api/source-credentials").rows("sources").first { $0.str("id") == accountID }
                failed = account == nil
            }
        }
    }
}
