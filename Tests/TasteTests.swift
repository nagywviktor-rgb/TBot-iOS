import Foundation

func checkTaste() throws {
    let now = Date(timeIntervalSince1970:1_800_000_000)
    func movie(_ id:Int,_ genre:Int) -> Title {
        Title.tmdb(["mediaType":"movie","id":id,"title":"Private title","genres":[genre],
                    "language":"en","releaseDate":"2010-01-01","year":"2010"])!
    }
    let creator = Title.tmdb(["id":8,"title":"Director test","mediaType":"movie","directorIDs":[123]])!
    var personProfile = TasteProfile()
    personProfile.record(.like,creator,now:now)
    precondition(personProfile.person(page:1,now:now) == "123")
    let drama = movie(1,18), similar = movie(2,18), comedy = movie(3,35)
    var profile = TasteProfile()
    precondition(!profile.record(.saved,Title(id:"query",name:"a private query"),now:now))
    profile.record(.more,drama,now:now)
    let savedMore = try TasteProfile.decode(JSONEncoder().encode(profile))
    precondition(savedMore.moreKeys == [drama.key])
    precondition(profile.rank([comedy,similar],now:now).first == similar)
    profile.enrich(drama,related:[comedy],now:now)
    precondition(profile.rank([similar,comedy],now:now).first == comedy)
    profile.record(.hide,drama,now:now)
    precondition(profile.moreKeys.isEmpty)
    profile.record(.like,drama,now:now)
    profile.record(.searched,drama,now:now)
    precondition(profile.entries[drama.key]?.hidden == true)
    precondition(profile.rank([drama,similar,similar],now:now) == [similar])
    profile.record(.seen,similar,now:now)
    precondition(!profile.record(.seen,similar,now:now))
    let later = now.addingTimeInterval(TasteProfile.day)
    profile.record(.seen,similar,now:later)
    precondition(profile.entries[similar.key]!.strength(later) < 0)
    for _ in 0..<50 { profile.record(.sources,comedy,now:now) }
    let activity = profile.entries[comedy.key]!
    precondition(activity.strength(now) <= 5 && activity.strength(later) < activity.strength(now))
    profile.record(.saved,comedy,now:now)
    var show = Title(id:"tv:7",name:"Private show",kind:"series",tmdbID:7,airedSeason:2)
    profile.record(.saved,show,now:now)
    precondition(profile.rank([show,comedy],now:now).isEmpty)
    show.airedSeason = 3
    profile.enrich(show,related:[],now:now)
    precondition(profile.rank([show,comedy,drama],now:now) == [show])
    let data = try JSONEncoder().encode(profile)
    precondition(!String(decoding:data,as:UTF8.self).contains("Private"))
    let restored = try TasteProfile.decode(data)
    precondition(restored.entries[drama.key]?.hidden == true)
    precondition(restored.rank([drama],now:now.addingTimeInterval(1000 * TasteProfile.day)).isEmpty)
    precondition(restored.rank([drama,show,comedy],now:now) == [show])
    precondition(restored.seeds(at:later).first == show.key)
    var malformed = profile
    malformed.version = 2
    precondition((try? TasteProfile.decode(JSONEncoder().encode(malformed))) == nil)
    precondition((try? TasteProfile.decode(Data("{}".utf8))) == nil)
    precondition(!TasteProfile.validKey("movie:1/other"))
    var mixed = (10...50).map { movie($0,18) }
    mixed[15].trending = true
    mixed[18].releaseDate = now.ISO8601Format()
    mixed[25].traits = TasteTraits(["genres":[35]])
    let ranked = TasteProfile().rank(mixed,now:now)
    precondition(ranked[1] == mixed[18] && ranked[2] == mixed[25] && ranked[3] == mixed[15])
    precondition(Set(ranked.map(\.key)).count == mixed.count)
    precondition(TasteProfile().rank(mixed,excluding:Set(ranked.map(\.key))).isEmpty)
}
