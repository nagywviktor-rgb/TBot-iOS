import Foundation

struct MiniAccount: Codable, Equatable, Sendable {
    var valid:Bool {
        !user.trimmingCharacters(in:.whitespacesAndNewlines).isEmpty &&
        [user,password].allSatisfy { !$0.isEmpty && $0.utf8.count <= 8192 && $0.rangeOfCharacter(from:.controlCharacters) == nil }
    }

    static func canReplace(submitted:Bool, authenticated:Bool, newSession:Bool, cancelled:Bool) -> Bool {
        submitted && authenticated && newSession && !cancelled
    }
    let user: String
    let password: String

    // Only produce a replacement file after the exact login can be read back.
    static func migrate(_ data:Data, storeAndVerify:(MiniAccount) -> Bool) -> Data? {
        guard var root = (try? JSONSerialization.jsonObject(with:data)) as? [String:Any],
              root["version"] as? Int == 1,
              var sources = root["sources"] as? [String:Any],
              let fields = sources["mini4k"] as? [String:String],
              fields.count == 2,
              let user = fields["username"]?.trimmingCharacters(in:.whitespacesAndNewlines),
              let password = fields["password"],
              [user,password].allSatisfy({ !$0.isEmpty && $0.utf8.count <= 8192 && $0.rangeOfCharacter(from:.controlCharacters) == nil }),
              storeAndVerify(MiniAccount(user:user,password:password)) else { return nil }
        sources.removeValue(forKey:"mini4k")
        root["sources"] = sources
        return try? JSONSerialization.data(withJSONObject:root)
    }
}
