import Foundation

@main
struct PresentationTests {
    static func main() {
        var rows = [Object]()
        for n in 1...25 {
            rows.append(["id":"\(n)", "title":"Example \(n)", "less_certain":n.isMultiple(of:2)])
        }
        let groups = ReleaseGroups(rows)
        precondition(groups.recommended.count == 13 && groups.uncertain.count == 12)
        precondition(groups.recommended.first?.id == "1" && groups.uncertain.first?.id == "2")
        var a = ReleasePage()
        var b = ReleasePage()
        precondition(a.limit == 10 && b.limit == 10)
        a.extend()
        precondition(a.limit == 20 && b.limit == 10)
        b.extend()
        a.collapse()
        precondition(a.limit == 10 && b.limit == 20)
        let shows = ReleaseGroups([["title":"Example.S03E02"],["title":"Example.S02E07"],["title":"Example.S2026"]],seasonLimit:2)
        precondition(shows.uncertain.map(\.name) == ["Example.S03E02"])
        precondition(SourceState(["status":"completed"]) == .complete)
        precondition(SourceState(["status":"completed","coverage":["partial":true]]) == .partial)
        precondition(SourceState(["status":"done","errors":[["message":"offline"]],"found":2]) == .partial)
        precondition(SourceState(["status":"failed"]) == .failed)
        precondition(SourceState(["status":"cooldown"]) == .limited)
        precondition(SourceState(["status":"completed","timedOut":true]) == .timedOut)

        let listing:Object = ["session":"example","cid":"42"]
        let row:Object = ["id":"123","isFolder":true,"size":0,"name":"Example.2026"]
        let first = CloudFile(row,provider:.yun,listing:listing,art:[:])
        precondition(first.size == nil)
        precondition(first.deleteBody?.str("parentCid") == "42")
        precondition(first.deleteBody?["confirmed"] as? Bool == true)
        precondition(CloudFile(row,provider:.yun,listing:[:],art:[:]).deleteBody == nil)
        let art = [first.key:CloudArt(title:"Example",poster:"/art.jpg")]
        first.posterPath = "/art.jpg"
        precondition(first.displayName == "Example.2026")
        let second = CloudFile(row,provider:.yun,listing:listing,art:art)
        precondition(second.displayName == "Example" && second.name == first.name)
        let other = CloudFile(row,provider:.yun,listing:["session":"other"],art:art)
        precondition(other.displayName == first.name)
        let files = [1,2].map { n in
            CloudFile(["id":"\(n)","name":"Show.S01E0\(n).mkv","size":1000],provider:.yun,listing:listing,art:[:])
        }
        let series = CloudGroup.collect(files)
        precondition(series.count == 1 && series[0].files.count == 2)
        precondition(series[0].bytes == ByteCountFormatter.string(fromByteCount:2000,countStyle:.file))
        print("Release grouping, pages, source states, cloud sizes, cached names and delete guards passed.")
    }
}
