import Foundation

struct Title: Identifiable, Hashable, Codable {
    let id: String
    var name: String
    var kind = "movie"
    var year = ""
    var genre = ""
    var duration = ""
    var overview = ""
    var artwork = ""
    var logo = ""
    var poster = ""
    var seasons = [Int]()
    // Video lists can be incomplete. Only the provider's dated series summary
    // can supply a maximum, and saved Likes can outlive that evidence.
    var seasonSummaryDate: Date?
    var trustedSeasonCount:Int? {
        guard series, tmdbID != nil, let date = seasonSummaryDate,
              (0...86_400).contains(Date().timeIntervalSince(date)) else { return nil }
        return seasons.max()
    }
    var series: Bool { kind == "series" }
    var image: String { poster.isEmpty && id.hasPrefix("tt") ? "https://images.metahub.space/poster/small/\(id)/img" : poster }
    var tmdbID: Int?
    var rating: Double?
    var traits: TasteTraits?
    var releaseDate: String?
    var trending: Bool?
    var votes: Int?
    var airedSeason: Int?
    var media: String { series ? "tv" : "movie" }
    var category: String { series ? "TV Show" : "Movie" }
    var caption: String { [year,category].filter { !$0.isEmpty }.joined(separator:" · ") }
    var key: String { tmdbID.map { "\(media):\($0)" } ?? id }

    static func tmdb(_ o: Object) -> Title? {
        let type = o.str("mediaType").isEmpty ? o.str("type") : o.str("mediaType")
        guard let n = Int(o.str("id")), n > 0, !o.str("title").isEmpty,
              ["Movies","TV Shows","movie","tv"].contains(type) else { return nil }
        let tv = type == "tv" || type == "TV Shows"
        let reported = Int(o.str("seasonCount")) ?? 0
        let count = tv && (1...999).contains(reported) && o["stale"] as? Bool != true ? reported : 0
        let genres = (o["genreNames"] as? [String] ?? []).prefix(3).joined(separator:" · ")
        let minutes = Int(o.str("runtime")) ?? 0
        let poster = artURL(o.str("posterPath"))
        return Title(id:"\(tv ? "tv" : "movie"):\(n)", name:o.str("title"),kind:tv ? "series" : "movie",
                     year:o.str("year"),genre:genres,duration:minutes > 0 ? "\(minutes) min" : "",
                     overview:o.str("overview"),artwork:artURL(o.str("backdropPath"),size:"w780"),
                     poster:poster.isEmpty ? artURL(o.str("poster")) : poster,
                     seasons:count > 0 ? Array(1...count) : [],seasonSummaryDate:count > 0 ? Date() : nil,tmdbID:n,rating:Double(o.str("rating")),
                     traits:TasteTraits(o),releaseDate:o.str("releaseDate"),trending:o["trending"] as? Bool,
                     votes:Int(o.str("voteCount")),airedSeason:Int(o.str("airedSeason")))
    }
    static func parse(_ o: Object) -> Title? {
        let id = o.str("id")
        guard id.range(of:"^tt[0-9]+$",options:.regularExpression) != nil, !o.str("name").isEmpty else { return nil }
        let seasonList = Set(o.rows("videos").compactMap { Int($0.str("season")) }.filter { $0 > 0 })
        let genres = (o["genres"] ?? o["genre"]) as? [String]
        return Title(id:id,name:o.str("name"),kind:o.str("type"),year:String((o.str("releaseInfo").isEmpty ? o.str("year") : o.str("releaseInfo")).prefix(4)),genre:genres?.first ?? "",duration:o.str("runtime"),overview:o.str("description"),artwork:o.str("background"),logo:o.str("logo"),poster:o.str("poster"),seasons:seasonList.sorted(),tmdbID:Int(o.str("moviedb_id")),rating:Double(o.str("imdbRating")))
    }
}
func artURL(_ path:String,size:String = "w500") -> String {
    if path.hasPrefix("https://image.tmdb.org/") { return path }
    return path.hasPrefix("/") ? "https://image.tmdb.org/t/p/\(size)\(path)" : ""
}
