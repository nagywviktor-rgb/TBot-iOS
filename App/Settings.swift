import SwiftUI

struct SettingsScreen: View {
    @Environment(Library.self) var library
    @AppStorage("appearance") var appearance = "System"
    let openCloud: () -> Void
    @AppStorage("cloudProvider") private var provider = Provider.yun
    @AppStorage("saveCloudProvider") private var saveProvider = Provider.yun
    @State private var accounts = [Object]()
    @State private var hasMiniLogin = false
    @State private var refreshID = UUID()
    @State private var message = ""
    private func accountLabel(_ name:String, configured:Bool) -> some View {
        HStack {
            Text(name)
            if configured { Image(systemName:"checkmark.circle.fill").foregroundStyle(.green) }
        }
    }

    private var configuredCount:Int {
        accounts.filter { $0.str("id") != "mini4k" && $0["configured"] as? Bool == true }.count
            + (hasMiniLogin ? 1 : 0)
    }

    var body: some View {
        NavigationStack {
            Form {
                Picker(selection:$appearance) {
                    ForEach(["System","Light","Dark"],id:\.self) { Text($0) }
                } label: { Label("Appearance",systemImage:"circle.lefthalf.filled") }

                Section {
                    NavigationLink {
                        RecommendationSettings()
                    } label: { Label("Recommendations",systemImage:"sparkles") }
                    NavigationLink {
                        sourceSettings
                    } label: {
                        LabeledContent {
                            Text("\(library.selected.count) of \(library.sources.count)")
                        } label: { Label("Search Sources",systemImage:"magnifyingglass") }
                    }
                    NavigationLink {
                        accountSettings
                    } label: {
                        LabeledContent {
                            Text("\(configuredCount) set up")
                        } label: { Label("Accounts",systemImage:"person.crop.circle") }
                    }
                    NavigationLink {
                        storageSettings
                    } label: {
                        LabeledContent {
                            Text(provider.name)
                        } label: { Label("Cloud Storage",systemImage:"icloud") }
                    }
                }
                Section {
                    NavigationLink {
                        Form { SearchDiagnostics() }.navigationTitle("Diagnostics")
                    } label: { Label("Diagnostics",systemImage:"waveform.path.ecg") }
                    NavigationLink {
                        Form {
                            LabeledContent("Version",value:Bundle.main.object(forInfoDictionaryKey:"CFBundleShortVersionString") as? String ?? "–")
                            LabeledContent("Build",value:Bundle.main.object(forInfoDictionaryKey:"CFBundleVersion") as? String ?? "–")
                            Text("Catalog data from TMDB and Cinemeta. Source searches run on this device.").foregroundStyle(.secondary)
                        }.navigationTitle("About tbot")
                    } label: { Label("About",systemImage:"info.circle") }
                }
            }
            .navigationTitle("Settings").toolbar { Close() }
            .task(id:refreshID) {
                message = ""
                hasMiniLogin = await MiniSession.hasLogin()
                do { accounts = try await Engine.call("/api/source-credentials").rows("sources") }
                catch { message = error.localizedDescription }
            }
        }
    }

    private var sourceSettings: some View {
        Form {
            Section {
                ForEach(library.sources,id:\.self) { source in
                    Toggle(source,isOn:Binding(get:{ !library.disabled.contains(source) },set:{ enabled in
                        if enabled { library.disabled.remove(source) } else { library.disabled.insert(source) }
                    }))
                }
            } footer: {
                if library.selected.isEmpty { Text("Enable a source to search for releases.") }
            }
        }.navigationTitle("Search Sources")
    }

    private var accountSettings: some View {
        Form {
            Section {
                NavigationLink {
                    MiniAccountEditor { refreshID = UUID() }
                } label: {
                    accountLabel("Mini4K",configured:hasMiniLogin)
                }
                ForEach(accounts.indices,id:\.self) { index in
                    let account = accounts[index]
                    if account.str("id") != "mini4k" {
                        NavigationLink {
                            EditAccount(account:account) { _ in refreshID = UUID() }
                        } label: {
                            accountLabel(account.str("name"),configured:account["configured"] as? Bool == true)
                        }
                    }
                }
                if !message.isEmpty {
                    Text(message).foregroundStyle(.red)
                    Button("Retry") { refreshID = UUID() }
                }
            } footer: {
                Text("Accounts are stored on this iPhone. A TMDB read token enables discovery, release checks and title translations.")
            }
        }.navigationTitle("Accounts")
    }

    private var storageSettings: some View {
        Form {
            Section {
                Picker("Browse",selection:$provider) {
                    ForEach(Provider.allCases) { Text($0.name).tag($0) }
                }
                Picker("Save to",selection:$saveProvider) {
                    ForEach(Provider.allCases) { Text($0.name).tag($0) }
                }
            } footer: {
                Text("Cloud and Sources remember your last selection separately.")
            }
            Button("Open Cloud",systemImage:"icloud",action:openCloud)
        }.navigationTitle("Cloud Storage")
    }
}

private struct SearchDiagnostics: View {
    @State private var enabled = false
    @State private var busy = false
    @State private var notice = ""
    @State private var confirm = false

    var body:some View {
        Section {
            Toggle("Save Search Diagnostics",isOn:Binding(
                get:{ enabled },
                set:{ value in Task { await update(["enabled":value]) } }))
            Button("Clear Search Diagnostics",role:.destructive) { confirm = true }
                .confirmationDialog("Clear saved search diagnostics on this iPhone?",isPresented:$confirm) {
                    Button("Clear Diagnostics",role:.destructive) {
                        Task { await update(["clear":true]) }
                    }
                }
            if !notice.isEmpty { Text(notice).foregroundStyle(.secondary) }
        } header: {
            Text("Diagnostics")
        } footer: {
            Text("When enabled, this iPhone keeps up to 5 MB of search terms, source hosts, timings and counts. Clearing diagnostics keeps recent titles and saved files.")
        }
        .disabled(busy)
        .task { await update(nil) }
    }

    private func update(_ change:Object?) async {
        guard !busy else { return }
        busy = true
        defer { busy = false }
        do {
            let result = try await Engine.call("/mobile/diagnostics",post:change)
            enabled = result["enabled"] as? Bool == true
            notice = change?["clear"] as? Bool == true ? "Diagnostics cleared." : ""
        } catch { notice = error.localizedDescription }
    }
}

private struct MiniAccountEditor: View {
    let didSave: () -> Void
    @State private var user = ""
    @State private var password = ""
    @State private var hasSavedLogin = false
    @State private var showBrowser = false

    var body: some View {
        MiniAccountForm(user:$user,password:$password,didSave:didSave,openBrowser:{ showBrowser = true })
            .task { await load(afterBrowser:false) }
            .tbotSheet(isPresented:$showBrowser,onDismiss:{ Task { await load(afterBrowser:true) } }) {
                MiniLogin(onSaved:didSave)
            }
    }

    private func load(afterBrowser:Bool) async {
        let saved = await MiniSession.savedAccount()
        guard !Task.isCancelled else { return }
        if let saved, afterBrowser || (user.isEmpty && password.isEmpty) {
            user = saved.user
            password = saved.password
        } else if afterBrowser && hasSavedLogin && saved == nil {
            user = ""
            password = ""
        }
        hasSavedLogin = saved != nil
    }
}

struct MiniAccountForm: View {
    @Binding var user: String
    @Binding var password: String
    let didSave: () -> Void
    var openBrowser: (() -> Void)? = nil
    @Environment(\.dismiss) private var dismiss
    @State private var message = ""
    @State private var saving = false
    @State private var confirmClear = false
    @State private var task: Task<Void,Never>?

    private var setup: Bool { openBrowser == nil }

    var body: some View {
        Form {
            Section {
                TextField(setup ? "Username or email" : "Username",text:$user)
                    .textContentType(setup ? .username : nil)
                TextField("Password",text:$password).textContentType(setup ? .password : nil)
            } footer: {
                if setup {
                    Text("Use your current Mini4K account. tbot saves these details in Keychain on this iPhone and uses them when a search needs a new session. You may still need to verify in the browser.")
                } else {
                    Text("Account used to access Mini4K releases. Saved privately on this iPhone for automatic sign-in.")
                }
            }
            if !message.isEmpty { Text(message).foregroundStyle(.secondary) }
            Button(setup ? "Enable Automatic Sign-In" : "Save") { submit(clear:false) }
                .disabled(saving || user.trimmingCharacters(in:.whitespacesAndNewlines).isEmpty || password.isEmpty)
            if let openBrowser {
                Button("Clear Account",role:.destructive) { confirmClear = true }.disabled(saving)
                    .confirmationDialog("Remove the saved Mini4K login and session from this iPhone?",isPresented:$confirmClear,titleVisibility:.visible) {
                        Button("Clear Account",role:.destructive) { submit(clear:true) }
                    }
                Section { Button("Open Mini4K Website",action:openBrowser) }
            } else if saving {
                ProgressView("Checking Mini4K…")
            }
        }
        .textInputAutocapitalization(.never).autocorrectionDisabled()
        .navigationTitle(setup ? "Automatic Sign-In" : "Mini4K").navigationBarTitleDisplayMode(.inline)
        .onDisappear { task?.cancel() }
    }

    private func submit(clear:Bool) {
        guard !saving else { return }
        saving = true
        message = ""
        task = Task {
            defer { saving = false }
            do {
                if clear {
                    try await MiniSession.forget(clearSession:true)
                    user = ""
                    password = ""
                } else {
                    try await MiniSession.enable(user:user,password:password)
                    guard !Task.isCancelled else { return }
                }
                didSave()
                dismiss()
            } catch { message = error.localizedDescription }
        }
    }
}

private struct EditAccount: View {
    @Environment(Library.self) private var library
    @State private var reconfirm = false
    @State private var confirmation = ""
    private var fields: [Object] { account.rows("fields") }
    private func stored(_ key:String) -> String {
        fields.first(where: { $0.str("key") == key })?.str("value") ?? ""
    }
    private var needsConfirmation:Bool {
        guard account.str("id") == "alist", !stored("password").isEmpty,
              values["password"] == stored("password") else { return false }
        return ["host","username"].contains { values[$0]?.trimmingCharacters(in:.whitespacesAndNewlines) != stored($0) }
    }
    let account: Object
    let didSave: (Bool) -> Void
    @State private var values = [String:String]()
    @State private var message = ""
    @State private var saving = false
    @State private var confirmClear = false
    @State private var confirmHTTP = false
    private var usesHTTP: Bool {
        account.str("id") == "alist" &&
        values["host"]?.trimmingCharacters(in:.whitespacesAndNewlines).lowercased().hasPrefix("http://") == true
    }
    @Environment(\.dismiss) var dismiss
    var body: some View {
        Form {
            Section {
                ForEach(fields.indices,id:\.self) { i in
                    let field = fields[i]
                    let key = field.str("key")
                    let input = Binding<String>(get: { values[key] ?? field.str("value") }, set: { values[key] = $0 })
                    TextField(field.str("label"),text:input)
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
                if needsConfirmation {
                    confirmation = ""
                    reconfirm = true
                } else { requestSave() }
            }.disabled(saving)
            .alert("Confirm AList password", isPresented:$reconfirm) {
                TextField("Enter password again",text:$confirmation)
                Button("Cancel",role:.cancel) { confirmation = "" }
                Button("Continue") { requestSave() }
            } message: {
                Text("You changed the server or username. Enter the password again before saving it for this destination.")
            }
            .alert("Use HTTP for AList?", isPresented:$confirmHTTP) {
                Button("Cancel",role:.cancel) {}
                Button("Use HTTP",role:.destructive) { Task { await save() } }
            } message: {
                Text("Anyone who can observe this connection could read your AList password, session token and searches. This setting applies only to AList.")
            }
            if account["configured"] as? Bool == true || fields.contains(where:{ $0["stored"] as? Bool == true }) {
                Button("Clear Account",role:.destructive) { confirmClear = true }.disabled(saving)
                    .confirmationDialog("Remove the saved \(account.str("name")) credentials from this iPhone?",isPresented:$confirmClear,titleVisibility:.visible) {
                        Button("Clear Account",role:.destructive) { Task { await save(clear:true) } }
                    }
            }
        }.textInputAutocapitalization(.never).autocorrectionDisabled()
        .navigationTitle(account.str("name")).navigationBarTitleDisplayMode(.inline)
        .onAppear { if values.isEmpty { for f in fields { values[f.str("key")] = f.str("value") } } }
    }
    private func requestSave() {
        if needsConfirmation && confirmation != stored("password") {
            message = "The passwords didn’t match. Nothing was changed."
            return
        }
        if usesHTTP { confirmHTTP = true } else { Task { await save() } }
    }

    func save(clear:Bool = false) async {
        guard !saving else { return }
        saving = true
        defer { saving = false }
        do {
            let submitted:Object = clear ? [:] : values
            let confirmed = !clear && needsConfirmation && confirmation == stored("password")
            guard clear || !needsConfirmation || confirmed else { return }
            try await Engine.call("/api/source-credentials",post:["source":account.str("id"),"values":submitted,"confirmPassword":confirmed])
            if account.str("id") == "alist" { library.invalidatePrivateResults() }
            if account.str("id") == "guangya", clear || values["clientID"] != stored("clientID") {
                library.receipts.activate(.guangya,session:"")
            }
            if account.str("id") == "tmdb" {
                library.catalogCredentialsChanged()
            }
            didSave(!clear)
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
