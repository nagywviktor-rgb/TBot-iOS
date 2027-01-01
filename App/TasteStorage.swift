import SwiftUI
import UniformTypeIdentifiers

private enum TasteFiles {
    static let destination = "tasteBackupFolder"
    struct Folder:Codable {
        var bookmark:Data
        let name:String
    }

    static func local() throws -> URL {
        // The engine's Library subfolder is excluded from device backups.
        try FileManager.default.url(for:.applicationSupportDirectory,in:.userDomainMask,
                                    appropriateFor:nil,create:true).appendingPathComponent("HomeTaste.json")
    }

    static func read(_ url:URL) throws -> TasteProfile {
        let access = url.startAccessingSecurityScopedResource()
        defer { if access { url.stopAccessingSecurityScopedResource() } }
        var failure:NSError?
        var result:Result<TasteProfile,Error>?
        NSFileCoordinator().coordinate(readingItemAt:url,options:[],error:&failure) { file in
            result = Result {
                let handle = try FileHandle(forReadingFrom:file)
                defer { try? handle.close() }
                return try TasteProfile.decode(handle.read(upToCount:TasteProfile.maximumBytes + 1) ?? Data())
            }
        }
        if let failure { throw failure }
        guard let result else { throw CocoaError(.fileReadUnknown) }
        return try result.get()
    }

    static func folder(_ url:URL) throws -> Folder {
        let access = url.startAccessingSecurityScopedResource()
        defer { if access { url.stopAccessingSecurityScopedResource() } }
        // Never overwrite an earlier installation's backup when choosing a folder.
        return Folder(bookmark:try url.bookmarkData(options:.minimalBookmark,includingResourceValuesForKeys:nil,relativeTo:nil),
                      name:"tbot-taste-\(UUID().uuidString.prefix(8)).json")
    }

    static func backup(_ profile:TasteProfile, to target:Folder) throws -> Folder {
        var stale = false
        let url = try URL(resolvingBookmarkData:target.bookmark,options:.withoutUI,relativeTo:nil,bookmarkDataIsStale:&stale)
        let access = url.startAccessingSecurityScopedResource()
        defer { if access { url.stopAccessingSecurityScopedResource() } }
        var renewed = target
        if stale { renewed.bookmark = try url.bookmarkData(options:.minimalBookmark,includingResourceValuesForKeys:nil,relativeTo:nil) }
        let data = try JSONEncoder().encode(profile)
        _ = try TasteProfile.decode(data)
        var failure:NSError?
        var result:Result<Void,Error>?
        NSFileCoordinator().coordinate(writingItemAt:url.appendingPathComponent(target.name),options:.forReplacing,error:&failure) { file in
            result = Result { try data.write(to:file,options:.atomic) }
        }
        if let failure { throw failure }
        guard let result else { throw CocoaError(.fileWriteUnknown) }
        try result.get()
        return renewed
    }
}

@MainActor @Observable final class TasteStore {
    @ObservationIgnored private(set) var profile = TasteProfile()
    @ObservationIgnored private var loaded = false
    @ObservationIgnored private var pending:Task<Void,Never>?
    @ObservationIgnored private var scheduled:Task<Void,Never>?
    @ObservationIgnored private let writes = DispatchQueue(label:"app.tbot.taste",qos:.utility)
    private var folder:TasteFiles.Folder?
    private(set) var localError = ""
    private(set) var savedMore = Set<String>()
    private(set) var backupError = ""
    private(set) var backingUp = false
    private(set) var lastBackup = UserDefaults.standard.object(forKey:"tasteBackupDate") as? Date
    var filename:String? { folder?.name }

    func load(likes:[Title]) async {
        guard !loaded else { return }
        if let data = UserDefaults.standard.data(forKey:TasteFiles.destination) {
            folder = try? JSONDecoder().decode(TasteFiles.Folder.self,from:data)
        }
        do {
            let stored = try await Task.detached { () throws -> TasteProfile? in
                let file = try TasteFiles.local()
                guard FileManager.default.fileExists(atPath:file.path) else { return nil }
                return try TasteFiles.read(file)
            }.value
            loaded = true
            if let stored {
                profile = stored
                savedMore = stored.moreKeys
            }
            else {
                stop()
                for title in likes { profile.record(.like,title) }
                persist()
            }
        } catch {
            localError = "Couldn’t read your profile. Restore a backup or reset to resume learning."
        }
    }

    func record(_ action:TasteAction,_ title:Title, onStored:((Bool) -> Void)? = nil) {
        guard loaded, profile.record(action,title) else { onStored?(false); return }
        changed(immediate:action != .seen && action != .cloud,onStored:onStored)
    }

    func enrich(_ title:Title, related:[Title]) {
        guard loaded, profile.entries[title.key] != nil else { return }
        profile.enrich(title,related:related)
        changed(immediate:false)
    }

    private func changed(immediate:Bool, onStored:((Bool) -> Void)? = nil) {
        if immediate { persist(onStored:onStored) }
        else if pending == nil {
            pending = Task {
                do { try await Task.sleep(for:.seconds(3)) } catch { return }
                persist()
            }
        }
        guard folder != nil, scheduled == nil else { return }
        scheduled = Task {
            do { try await Task.sleep(for:.seconds(45)) } catch { return }
            await backup()
        }
    }

    private func persist(onStored:((Bool) -> Void)? = nil) {
        pending?.cancel()
        pending = nil
        writes.async { [profile] in
            do {
                let data = try JSONEncoder().encode(profile)
                try data.write(to:TasteFiles.local(),options:[.atomic,.completeFileProtectionUntilFirstUserAuthentication])
                let more = profile.moreKeys
                DispatchQueue.main.async {
                    self.localError = ""
                    if self.savedMore != more { self.savedMore = more }
                    onStored?(true)
                }
            } catch {
                DispatchQueue.main.async {
                    self.localError = "Couldn’t save your taste profile on this device."
                    onStored?(false)
                }
            }
        }
    }

    func flush() async {
        if pending != nil { persist() }
        if scheduled != nil { await backup() }
    }

    func replace(with restored:TasteProfile) {
        stop()
        loaded = true
        profile = restored
        persist()
    }

    func stop() {
        scheduled?.cancel()
        scheduled = nil
        folder = nil
        lastBackup = nil
        backupError = ""
        UserDefaults.standard.removeObject(forKey:TasteFiles.destination)
        UserDefaults.standard.removeObject(forKey:"tasteBackupDate")
    }

    func backup(choosing url:URL? = nil) async {
        guard loaded, !backingUp, url != nil || folder != nil else { return }
        scheduled?.cancel()
        scheduled = nil
        backingUp = true
        defer { backingUp = false }
        do {
            let destination = try await Task.detached(priority:.utility) { [profile,folder] in
                let target = try url.map(TasteFiles.folder) ?? folder
                guard let target else { throw CocoaError(.fileNoSuchFile) }
                return try TasteFiles.backup(profile,to:target)
            }.value
            UserDefaults.standard.set(try JSONEncoder().encode(destination),forKey:TasteFiles.destination)
            folder = destination
            lastBackup = Date()
            UserDefaults.standard.set(lastBackup,forKey:"tasteBackupDate")
            backupError = ""
        } catch {
            backupError = "Backup failed. Check available space and folder access, or choose another folder."
        }
    }
}

struct RecommendationSettings:View {
    @Environment(Library.self) private var library
    @State private var choosing = false
    @State private var importing = false
    @State private var restoring:TasteProfile?
    @State private var resetting = false
    @State private var message = ""

    var body:some View {
        let store = library.taste
        Form {
            Section {
                Button(store.filename == nil ? "Choose Backup Folder" : "Change Backup Folder") { choosing = true }
                if let name = store.filename {
                    Text(name).font(.caption).foregroundStyle(.secondary)
                    if let date = store.lastBackup {
                        LabeledContent("Last written") { Text(date,format:.dateTime.month().day().hour().minute()) }
                    }
                    Button("Back Up Now") { Task { await store.backup() } }
                    Button("Stop Automatic Backup") { store.stop() }
                }
                if store.backingUp { ProgressView("Writing backup…") }
                if !store.backupError.isEmpty { Text(store.backupError).foregroundStyle(.red) }
            } header: { Text("Automatic Backup") } footer: {
                Text("Choose a private folder in iCloud Drive to keep a copy outside tbot. The readable JSON contains title IDs and preferences. It excludes searches, links and logins. Changes are backed up while tbot is running.")
            }
            Section {
                Button("Restore from File") { importing = true }
                Button("Reset Recommendations",role:.destructive) { resetting = true }
                if !message.isEmpty { Text(message) }
                if !store.localError.isEmpty { Text(store.localError).foregroundStyle(.red) }
            } footer: {
                Text("After reinstalling or switching phones, select your saved JSON file here. Restoring or resetting stops automatic backup and leaves the old file intact. Your Likes stay separate.")
            }
        }
        .navigationTitle("Recommendations")
        .disabled(store.backingUp)
        .fileImporter(isPresented:$choosing,allowedContentTypes:[.folder]) { result in
            switch result {
            case .success(let url): Task { await store.backup(choosing:url) }
            case .failure: message = "Couldn’t open that folder."
            }
        }
        .fileImporter(isPresented:$importing,allowedContentTypes:[.json]) { result in
            Task {
                do {
                    let url = try result.get()
                    restoring = try await Task.detached { try TasteFiles.read(url) }.value
                } catch { message = "Couldn’t read this backup. Your profile is unchanged." }
            }
        }
        .alert("Restore recommendations?",isPresented:Binding(get:{ restoring != nil },set:{ if !$0 { restoring = nil } }),presenting:restoring) { profile in
            Button("Cancel",role:.cancel) {}
            Button("Restore",role:.destructive) {
                library.replaceTaste(profile)
                message = "Restored. Choose a folder to resume automatic backup."
            }
        } message: { _ in Text("This replaces your current taste profile on this device.") }
        .alert("Reset recommendations?",isPresented:$resetting) {
            Button("Cancel",role:.cancel) {}
            Button("Reset",role:.destructive) { library.replaceTaste(TasteProfile()); message = "Recommendations reset." }
        } message: { Text("Clear learned preferences and hidden titles on this device?") }
    }
}
