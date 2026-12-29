import Foundation

@main
struct PresentationTests {
    static func main() {
        precondition(TitleSearchPhase(active:false,term:"",displayedTerm:"") == .home)
        precondition(TitleSearchPhase(active:true,term:"",displayedTerm:"") == .blank)
        precondition(TitleSearchPhase(active:true,term:"S",displayedTerm:"") == .loading)
        precondition(TitleSearchPhase(active:true,term:"Sh",displayedTerm:"S") == .loading)
        precondition(TitleSearchPhase(active:false,term:"Sh",displayedTerm:"Sh") == .results)
        precondition(TitleSearchPhase(active:true,term:"",displayedTerm:"Sh") == .blank)
        precondition(TitleSearchPhase(active:false,term:"",displayedTerm:"Sh") == .home)

        let filename = "示例.Movie_Title.2160p.Blu-Ray.mkv"
        let release = Release(["id":"sample","title":filename,"size_bytes":156_590_000_000 as Int64])
        precondition(!release.inlineSize.contains(" ") && release.inlineSize != "Size\u{00a0}unknown")
        precondition(release.wrappingName.contains(".\u{200b}Movie_\u{200b}Title"))
        precondition(release.wrappingName.replacingOccurrences(of:"\u{200b}",with:"") == filename)
        precondition(release.name == filename)
        precondition(Release([:]).inlineSize == "Size\u{00a0}unknown")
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
        precondition(SourceState(["status":"completed","found":0]) == .empty)
        precondition(SourceState(["status":"completed","found":0,"errors":[["retrying":true]]]) == .empty)
        let blocked = SourceReport(["status":"failed","found":0,"error":"HTTP 403 https://example.invalid/?token=private"])
        precondition(blocked.state == .failed && blocked.detail.contains("403") && !blocked.detail.contains("private"))
        precondition(SourceReport(["status":"failed","error":"Site verification challenge"]).detail.contains("verification"))
        precondition(SourceReport(["status":"failed","error":"Page timed out"]).state == .timedOut)
        precondition(SourceReport(["status":"failed","found":2,"error":"HTTP 403"]).state == .partial)
        precondition(SourceReport(["status":"failed","error":"Connection failed"]).detail.contains("connect"))
        precondition(SourceReport(["status":"failed","error":"AList authentication failed on the direct route"]).detail.contains("HTTPS"))
        var snapshot = SourceSnapshot(groups:groups)
        snapshot.updateReports(["A":["status":"completed","found":2],"B":["status":"failed"]],retry:nil)
        snapshot.updateReports(["A":["status":"queued"],"B":["status":"completed","found":0]],retry:"B")
        precondition(snapshot.status["A"]?.state == .complete && snapshot.status["B"]?.state == .empty)
        var updated = ReleaseGroups([["id":"1","title":"Updated"],["id":"26","title":"Added","size_bytes":100]])
        updated.includePrevious(groups)
        precondition(updated.recommended.count == 14 && updated.uncertain.count == 12)
        precondition(updated.recommended.first?.id == "26")
        precondition(updated.recommended.first(where:{ $0.id == "1" })?.name == "Updated")

        let key = SourceKey(id:"movie:1",name:"Example",sources:["A","B"])
        var cache = [key:SourceSnapshot(groups:groups)]
        cache[key]?.recommendedPage.extend()
        cache[key]?.savedIDs.insert("1")
        let reopened = cache[SourceKey(id:"movie:1",name:"Example",sources:["B","A"])]
        precondition(reopened?.savedIDs == Set(["1"]))
        precondition(reopened?.recommendedPage.limit == 20 && reopened?.groups.recommended.count == 13)
        precondition(cache[SourceKey(id:"tv:1",name:"Example",sources:["A","B"])] == nil)
        precondition(cache[SourceKey(id:"movie:1",name:"Example",sources:["A"])] == nil)
        precondition(SourceKey(id:"query",name:"One",sources:["A"]) != SourceKey(id:"query",name:"Two",sources:["A"]))

        let listing:Object = ["session":"example","cid":"42"]
        let row:Object = ["id":"123","isFolder":true,"size":0,"name":"Example.2026"]
        let first = CloudFile(row,provider:.yun,listing:listing,art:[:])
        precondition(first.size == nil)
        precondition(first.deleteBody?.str("parentCid") == "42")
        precondition(first.deleteBody?["confirmed"] as? Bool == true)
        precondition(CloudFile(row,provider:.yun,listing:[:],art:[:]).deleteBody == nil)
        let art = [first.key:CloudArt(title:"Example Official",poster:"/art.jpg")]
        first.posterPath = "/art.jpg"
        precondition(first.displayName == "Example")
        let second = CloudFile(row,provider:.yun,listing:listing,art:art)
        precondition(second.displayName == "Example Official" && second.name == first.name)
        let other = CloudFile(row,provider:.yun,listing:["session":"other"],art:art)
        precondition(other.displayName == "Example" && other.posterPath.isEmpty)
        let mixed = CloudRelease("示例.The.Example.2026.USA.UHD.Blu-ray.2160p")
        precondition(mixed.title == "The Example" && mixed.years == ["2026"])
        let dual = CloudRelease("Sample.2025.2026.2160p.UHD.BluRay.Remux")
        precondition(dual.title == "Sample" && dual.years == ["2025","2026"])
        let candidate:Object = ["title":"Sample","year":"2025","mediaType":"movie","posterPath":"/art.jpg"]
        var remake = candidate
        remake["year"] = "2026"
        precondition(dual.fallback([candidate])?.poster == "/art.jpg")
        precondition(dual.fallback([candidate,remake]) == nil)
        remake["year"] = "1998"
        precondition(dual.fallback([remake]) == nil)
        precondition(CloudRelease("Sample.S01.2160p.WEB-DL").fallback([candidate]) == nil)
        precondition(CloudRelease("My.Series.S01.2160p.NF.WEB-DL").title == "My Series")
        precondition(CloudRelease("1917.2019.1080p.mkv").title == "1917")
        precondition(CloudRelease("My.Archive").title == "My.Archive")
        let files = [1,2].map { n in
            CloudFile(["id":"\(n)","name":"Show.S01E0\(n).mkv","size":1000],provider:.yun,listing:listing,art:[:])
        }
        let series = CloudGroup.collect(files)
        precondition(series.count == 1 && series[0].files.count == 2)
        precondition(series[0].bytes == ByteCountFormatter.string(fromByteCount:2000,countStyle:.file))
        print("Release grouping, pages, source states, cloud sizes, cached names and delete guards passed.")
    }
}
