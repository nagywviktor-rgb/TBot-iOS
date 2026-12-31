import Foundation

struct MiniAccount: Codable, Equatable, Sendable {
    let user: String
    let password: String

    // Normalize the username only. Leading and trailing password spaces are significant.
    static func validated(user:String, password:String) -> Self? {
        let user = user.trimmingCharacters(in:.whitespacesAndNewlines)
        guard [user,password].allSatisfy({
            !$0.isEmpty && $0.utf8.count <= 8192 && $0.rangeOfCharacter(from:.controlCharacters) == nil
        }) else { return nil }
        return Self(user:user,password:password)
    }

    static func canReplace(submitted:Bool, authenticated:Bool, newSession:Bool, cancelled:Bool) -> Bool {
        submitted && authenticated && newSession && !cancelled
    }

    // Only produce a replacement file after the exact login can be read back.
    static func migrate(_ data:Data, storeAndVerify:(MiniAccount) -> Bool) -> Data? {
        guard var root = (try? JSONSerialization.jsonObject(with:data)) as? [String:Any],
              root["version"] as? Int == 1,
              var sources = root["sources"] as? [String:Any],
              let fields = sources["mini4k"] as? [String:String],
              fields.count == 2,
              let user = fields["username"], let password = fields["password"],
              let account = validated(user:user,password:password),
              storeAndVerify(account) else { return nil }
        sources.removeValue(forKey:"mini4k")
        root["sources"] = sources
        return try? JSONSerialization.data(withJSONObject:root)
    }
}
