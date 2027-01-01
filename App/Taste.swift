import Foundation

// Persist only catalog keys, numeric signals and compact matching features.
// Never retain the search text, cloud filename, provider, or release link here.
struct TasteTraits: Codable, Hashable {
    let genres:[Int]
    let language:String
    let countries:[String]
    let cast:[Int]
    let directors:[Int]
    let person:Int?

    init(_ row:Object) {
        genres = Array(((row["genres"] as? [Int]) ?? []).prefix(6))
        language = row.str("language")
        countries = Array(((row["countries"] as? [String]) ?? []).prefix(4))
        cast = row.rows("cast").prefix(6).compactMap { Int($0.str("id")) }
        directors = row["directorIDs"] as? [Int] ?? []
        person = Int(row.str("personID"))
    }
}

extension Title {
    var tasteFeatures:[String:Double] {
        var features = [media:0.14]
        if let year = Int(year), (1800...2200).contains(year) { features["era:\(year / 10)"] = 0.12 }
        if let rating, rating > 0, rating <= 10 { features["rating:\(Int(rating))"] = 0.09 }
        if let traits {
            for id in traits.genres { features["genre:\(id)"] = 0.8 }
            for id in traits.cast { features["actor:\(id)"] = 0.85 }
            for id in traits.directors { features["director:\(id)"] = 1.3 }
            if let person = traits.person { features["person:\(person)"] = 0.75 }
            for country in traits.countries { features["country:\(country)"] = 0.25 }
            if !traits.language.isEmpty { features["language:\(traits.language)"] = 0.22 }
        }
        if traits?.genres.isEmpty != false && !genre.isEmpty { features["category:" + genre.lowercased()] = 0.8 }
        // Stable hashes keep plot text out of the backup. Only use catalog descriptions.
        for word in overview.lowercased().split(whereSeparator:{ !$0.isLetter }).filter({ $0.count >= 6 }).prefix(18) {
            let token = String(word).utf8.reduce(UInt64(14695981039346656037)) { ($0 ^ UInt64($1)) &* 1099511628211 }
            features["topic:\(token)"] = 0.32
        }
        return features
    }
}

enum TasteAction { case opened, searched, sources, saved, like, unlike, more, hide, seen, cloud }

struct TasteProfile: Codable {
    static let day:TimeInterval = 86_400
    struct Interest: Codable {
        var features = [String:Double]()
        var related = [String]()
        var liked = false
        var feedback = 0
        var savedSeason:Int?
        var aired:Int?
        var checked:Date?
        var activity = 0.0
        var active = Date.distantPast
        var impressions = 0
        var seen = Date.distantPast

        func strength(_ now:Date) -> Double {
            let age = max(0,now.timeIntervalSince(active)) / TasteProfile.day
            let explicit = feedback < 0 ? -10.0 : (feedback > 0 ? 10.0 : 0) + (liked ? 7 : 0) + (savedSeason != nil ? 6 : 0)
            let passive = feedback < 0 ? 0 : activity * exp(-age / 35)
            let ignored = explicit == 0 && activity == 0 && impressions > 1
            return explicit * (0.42 + 0.58 * exp(-age / 120)) + passive
                - (ignored ? min(0.45,Double(impressions) * 0.09) * exp(-max(0,now.timeIntervalSince(seen)) / (14 * TasteProfile.day)) : 0)
        }
        var hidden:Bool { feedback < 0 }
        var returning:Bool { savedSeason.map { (aired ?? 0) > $0 && $0 > 0 } ?? false }
        var suppressed:Bool { hidden || (savedSeason != nil && !returning) }
    }

    var version = 1
    var entries = [String:Interest]()

    @discardableResult
    mutating func record(_ action:TasteAction, _ title:Title, now:Date = Date()) -> Bool {
        guard title.key != "query" else { return false }
        var item = entries[title.key] ?? Interest()
        if action == .seen {
            guard now.timeIntervalSince(item.seen) > 1800 else { return false }
            item.seen = now
            item.impressions = min(30,item.impressions + 1)
            if item.impressions == 2 && item.features.isEmpty { item.features = title.tasteFeatures }
        } else {
            if action == .cloud, let previous = item.savedSeason {
                guard let season = title.seasons.max(), season > previous else { return false }
                item.savedSeason = season
                entries[title.key] = item
                return true
            }
            item.features.merge(title.tasteFeatures) { _,new in new }
            item.activity *= exp(-max(0,now.timeIntervalSince(item.active)) / (35 * Self.day))
            item.active = now
            switch action {
            case .like: item.liked = true
            case .unlike: item.liked = false
            case .more: item.feedback = 1
            case .hide: item.feedback = -1
            case .saved, .cloud:
                item.savedSeason = title.airedSeason ?? item.aired ?? title.seasons.max() ?? 0
            case .opened, .searched, .sources:
                let weight = action == .sources ? 3.5 : (action == .searched ? 2.0 : 0.65)
                item.activity += weight * max(0,1 - item.activity / 5)
            case .seen: break
            }
        }
        entries[title.key] = item
        if entries.count > 2500 {
            let removable = entries.filter { !$0.value.liked && $0.value.feedback == 0 && $0.value.savedSeason == nil }
            for (key,_) in removable.sorted(by:{ max($0.value.active,$0.value.seen) < max($1.value.active,$1.value.seen) }).prefix(250) {
                entries[key] = nil
            }
        }
        return true
    }

    var moreKeys:Set<String> {
        Set(entries.compactMap { key,item in item.feedback > 0 ? key : nil })
    }

    mutating func enrich(_ title:Title, related:[Title], now:Date = Date()) {
        guard var item = entries[title.key] else { return }
        item.features = title.tasteFeatures
        item.related = related.prefix(24).map(\.key)
        item.checked = now
        if let season = title.airedSeason, season > 0 {
            item.aired = season
            if item.savedSeason == 0 { item.savedSeason = season }
        }
        entries[title.key] = item
    }

    // Only title identifiers may be used to construct a catalog request after import.
    static func validKey(_ key:String) -> Bool {
        let parts = key.split(separator:":",omittingEmptySubsequences:false)
        if parts.count == 2 && (parts[0] == "tv" || parts[0] == "movie") {
            return (UInt32(parts[1]) ?? 0) > 0
        }
        return key.hasPrefix("tt") && UInt64(key.dropFirst(2)) != nil
    }
    static let maximumBytes = 12 * 1024 * 1024
    static func decode(_ data:Data) throws -> Self {
        guard data.count <= maximumBytes else { throw CocoaError(.fileReadTooLarge) }
        let profile = try JSONDecoder().decode(Self.self,from:data)
        guard profile.version == 1, profile.entries.allSatisfy({ key,item in
            validKey(key) && item.features.count <= 128 && item.features.allSatisfy { $0.key.count <= 160 && (0...2).contains($0.value) }
            && item.related.count <= 24 && item.related.allSatisfy(validKey)
            && (-1...1).contains(item.feedback) && (0...30).contains(item.impressions)
            && (0...5).contains(item.activity) && (0...999).contains(item.savedSeason ?? 0)
        }) else { throw CocoaError(.fileReadCorruptFile) }
        return profile
    }

    func seeds(at now:Date) -> [String] {
        let candidates = entries.filter { key,item in
            key.contains(":") && !item.hidden && (item.strength(now) >= 1.5 || item.savedSeason != nil)
        }
        let oldest = candidates.filter { $0.key.hasPrefix("tv:") && $0.value.savedSeason != nil }
            .min { ($0.value.checked ?? .distantPast) < ($1.value.checked ?? .distantPast) }
        var keys = [String]()
        if let oldest, now.timeIntervalSince(oldest.value.checked ?? .distantPast) >= Self.day { keys.append(oldest.key) }
        let top = candidates.sorted { a,b in
            let lhs = a.value.strength(now), rhs = b.value.strength(now)
            return lhs == rhs ? a.key < b.key : lhs > rhs
        }
        for row in top where !keys.contains(row.key) && keys.count < 4 { keys.append(row.key) }
        return keys
    }

    // Rotate through recurring performers and directors without sending the profile.
    func person(page:Int,now:Date = Date()) -> String? {
        var people = [UInt32:Double]()
        for item in entries.values where item.features.count > 1 {
            let weight = item.strength(now)
            for (key,value) in item.features where key.hasPrefix("actor:") || key.hasPrefix("director:") {
                guard let id = UInt32(key.dropFirst(key.hasPrefix("actor:") ? 6 : 9)), id > 0 else { continue }
                people[id,default:0] += value * weight
            }
        }
        let top = people.filter { $0.value >= 3 }.sorted { a,b in
            a.value == b.value ? a.key < b.key : a.value > b.value
        }.prefix(8)
        guard !top.isEmpty else { return nil }
        return String(top[(max(1,page) - 1) % top.count].key)
    }

    func rank(_ titles:[Title], excluding:Set<String> = [], now:Date = Date()) -> [Title] {
        var affinity = [String:Double](), related = [String:Double]()
        for item in entries.values {
            let score = item.strength(now)
            guard abs(score) > 0.01 else { continue }
            for (name,weight) in item.features {
                affinity[name,default:0] += weight * score
                if name.hasPrefix("actor:") || name.hasPrefix("director:"), let id = name.split(separator:":").last {
                    affinity["person:\(id)",default:0] += weight * score
                }
            }
            for key in item.related { related[key,default:0] += score }
        }
        struct Match {
            let title:Title
            let score:Double
            let quality:Double
            let recent:Bool
            let repeatCost:Double
        }
        let calendar = Calendar(identifier:.gregorian)
        let cutoff = (calendar.date(byAdding:.day,value:-120,to:now) ?? now).ISO8601Format().prefix(10)
        var seen = excluding
        let pool:[Match] = titles.compactMap { title in
            let item = entries[title.key]
            guard item?.suppressed != true, seen.insert(title.key).inserted else { return nil }
            var score = 12 * tanh((related[title.key] ?? 0) / 10)
            // A previously opened candidate may have richer credits than its list row.
            let features = title.tasteFeatures.merging(item?.features ?? [:]) { current,_ in current }
            for (name,weight) in features {
                score += weight * 8 * tanh((affinity[name] ?? 0) / 8)
            }
            let age = max(0,now.timeIntervalSince(item?.seen ?? .distantPast)) / Self.day
            let penalty = 12 * exp(-age / 3)
            let quality = ((title.rating ?? 6) - 6) * min(1,Double(title.votes ?? 0) / 100)
            if item?.returning == true { score += 16 }
            return Match(title:title,score:score + quality * 0.45 - penalty,quality:quality,
                         recent:(title.releaseDate ?? "").prefix(10) >= cutoff,repeatCost:penalty)
        }
        // Ten personal, four fresh, three trending, two highly rated, one wildcard.
        // Each group falls back to the personal queue when its supply runs out.
        enum Lane { case personal, fresh, trending, rated, explore }
        let slots:[Lane] = [.personal,.fresh,.personal,.trending,.personal,.rated,.personal,.fresh,.personal,.explore,
                            .personal,.trending,.personal,.fresh,.personal,.rated,.personal,.trending,.personal,.fresh]
        let best = pool.sorted { $0.score > $1.score }
        let queues:[Lane:[Match]] = [
            .personal:best,
            .fresh:best.filter(\.recent),
            .trending:best.filter { $0.title.trending == true },
            .rated:pool.filter { $0.quality > 1 && $0.title.trending != true }.sorted { $0.quality - $0.repeatCost > $1.quality - $1.repeatCost },
            .explore:pool.filter { $0.repeatCost < 1 && $0.score > -2 }.shuffled()
        ]
        var result = [Title](), used = Set<String>()
        for index in pool.indices {
            let lane = slots[index % slots.count]
            let recent = result.suffix(2)
            func allowed(_ row:Match) -> Bool {
                guard !used.contains(row.title.key) else { return false }
                guard let genre = row.title.traits?.genres.first, recent.count == 2 else { return true }
                return !recent.allSatisfy { $0.traits?.genres.first == genre }
            }
            let next = queues[lane]?.first(where:allowed) ?? best.first(where:allowed)
                ?? best.first { !used.contains($0.title.key) }
            if let next { used.insert(next.title.key); result.append(next.title) }
        }
        return result
    }
}
