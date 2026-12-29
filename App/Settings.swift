import SwiftUI

struct SettingsScreen: View {
    @Environment(Library.self) var library
    @AppStorage("appearance") var appearance = "System"
    @State private var accounts = [Object]()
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
                    Button("Sign In to Mini4K") { login = true }
                    ForEach(accounts.indices,id:\.self) { index in
                        let account = accounts[index]
                        if account.str("id") != "mini4k" {
                            NavigationLink {
                                EditAccount(account:account)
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
            .tbotSheet(isPresented:$login) { MiniLogin() }
            .task {
                do { accounts = try await Engine.call("/api/source-credentials").rows("sources") }
                catch { message = error.localizedDescription }
            }
        }
    }
}
struct EditAccount: View {
    let account: Object
    @State private var values = [String:String]()
    @State private var message = ""
    @State private var saving = false
    @Environment(\.dismiss) var dismiss
    var body: some View {
        Form {
            Section {
                ForEach(account.rows("fields").indices,id:\.self) { i in
                    let field = account.rows("fields")[i]
                    let key = field.str("key")
                    let input = Binding<String>(get: { values[key] ?? "" }, set: { values[key] = $0 })
                    if field.str("type") == "password" {
                        SecureField(field.str("label") + (field["stored"] as? Bool == true ? " (re-enter to save)" : ""),text:input)
                    } else {
                        TextField(field.str("label"),text:input)
                    }
                }
            } footer: { Text(account.str("description")) }
            if !message.isEmpty { Text(message) }
            Button("Save") { Task { await save() } }.disabled(saving)
            if account["configured"] as? Bool == true {
                Button("Clear Account",role:.destructive) { values = [:]; Task { await save() } }.disabled(saving)
            }
        }.textInputAutocapitalization(.never).autocorrectionDisabled()
        .navigationTitle(account.str("name")).navigationBarTitleDisplayMode(.inline)
        .onAppear { for f in account.rows("fields") { values[f.str("key")] = f.str("value") } }
    }
    func save() async {
        saving = true
        defer { saving = false }
        do {
            try await Engine.call("/api/source-credentials",post:["source":account.str("id"),"values":values])
            dismiss()
        } catch { message = error.localizedDescription }
    }
}
