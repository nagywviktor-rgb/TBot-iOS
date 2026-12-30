import Foundation

@main
struct PresentationTests {
    @MainActor static func main() {
        precondition(DetailSwipePolicy.starts(CGPoint(x:12,y:-5)))
        precondition(!DetailSwipePolicy.starts(CGPoint(x:-20,y:0)))
        precondition(!DetailSwipePolicy.starts(CGPoint(x:6,y:19)))
        precondition(DetailSwipePolicy.completes(CGPoint(x:80,y:15),velocity:0,width:390))
        precondition(DetailSwipePolicy.completes(CGPoint(x:25,y:2),velocity:600,width:390))
        precondition(!DetailSwipePolicy.completes(CGPoint(x:15,y:1),velocity:700,width:390))
        precondition(!DetailSwipePolicy.completes(CGPoint(x:120,y:8),velocity:-250,width:390))
        precondition(!DetailSwipePolicy.completes(CGPoint(x:100,y:170),velocity:500,width:390))
        checkDetailRendering()
        precondition(CloudControls().capacity == .checking)
        precondition(CloudCapacity(nil) == .unavailable)
        for (remaining,total) in [(20,10),(-1,10),(0,0)] {
            precondition(CloudCapacity(["storage":["remainingBytes":remaining,"totalBytes":total]]) == .unavailable)
        }
        for remaining in [0, 1024, 2048] {
            let capacity = CloudCapacity(["storage":["remainingBytes":remaining,"totalBytes":2048]])
            guard case let .available(fraction,free,total) = capacity else { fatalError("Missing cloud capacity") }
            precondition(fraction == Double(remaining) / 2048)
            precondition(free == ByteCountFormatter.string(fromByteCount:Int64(remaining),countStyle:.file))
            precondition(total == ByteCountFormatter.string(fromByteCount:2048,countStyle:.file))
        }
        let quota = CloudCapacity(["storage":["remainingBytes":"543240000000000","totalBytes":"549760000000000"]])
        guard case let .available(freeFraction,_,_) = quota else { fatalError("Missing large cloud capacity") }
        precondition((freeFraction * 1000).rounded() == 988)
        for frame in ["about:blank", "about:srcdoc", "https://challenges.cloudflare.com/"] {
            let url = URL(string:frame)!
            precondition(SourceNavigation.allows(url,host:"sidhub.cc",mainFrame:false))
            precondition(!SourceNavigation.allows(url,host:"sidhub.cc",mainFrame:true))
        }
        precondition(SourceNavigation.allows(URL(string:"https://sidhub.cc/s/test/")!,host:"sidhub.cc",mainFrame:true))
        for blocked in ["http://sidhub.cc/", "file:///tmp/test", "javascript:void(0)"] {
            for main in [true,false] {
                precondition(!SourceNavigation.allows(URL(string:blocked)!,host:"sidhub.cc",mainFrame:main))
            }
        }
        precondition(TitleSearchPhase(active:false,term:"",displayedTerm:"") == .home)
        precondition(TitleSearchPhase(active:true,term:"",displayedTerm:"") == .blank)
        precondition(TitleSearchPhase(active:true,term:"S",displayedTerm:"") == .loading)
        precondition(TitleSearchPhase(active:true,term:"Sh",displayedTerm:"S") == .loading)
        precondition(TitleSearchPhase(active:false,term:"Sh",displayedTerm:"Sh") == .results)
        precondition(TitleSearchPhase(active:true,term:"",displayedTerm:"Sh") == .blank)
        precondition(TitleSearchPhase(active:false,term:"",displayedTerm:"Sh") == .home)

        let legacy = Data(#"{"version":1,"sources":{"mini4k":{"username":" test ","password":" sample "},"other":{"value":"keep"}}}"#.utf8)
        precondition(MiniAccount.migrate(legacy) { _ in false } == nil)
        let cleaned = MiniAccount.migrate(legacy) { $0 == MiniAccount(user:"test",password:" sample ") }
        let accountFile = try! JSONSerialization.jsonObject(with:cleaned!) as! Object
        let sources = accountFile["sources"] as! Object
        precondition(sources["mini4k"] == nil && (sources["other"] as? Object)?.str("value") == "keep")
        precondition(MiniAccount.migrate(cleaned!) { _ in fatalError() } == nil)
        for bad in ["{}", "broken", #"{"version":1,"sources":{"mini4k":{"username":"test","password":""}}}"#] {
            precondition(MiniAccount.migrate(Data(bad.utf8)) { _ in fatalError() } == nil)
        }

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
        precondition(SourceReport(["status":"failed","error":"AList authentication failed on the direct route"]).detail.contains("port"))
        precondition(SourceReport(["status":"failed","error":"Invalid AList address"]).detail.contains("http://"))
        let outage = SourceReport(["status":"failed","error":"BitSearch unavailable: neither its API nor its website answered in time."])
        precondition(outage.state == .timedOut && outage.detail.contains("BitSearch"))
        precondition(SourceReport(["status":"completed","found":5,"coverage":["partial":true,"reason":"timeout"]]).state == .partial)
        precondition(SourceReport(["status":"failed","error":"getaddrinfo ENOTFOUND secret"]).detail.contains("DNS"))
        precondition(SourceReport(["status":"failed","error":"AList authentication failed on the direct route TLS connection failed"]).detail.contains("port"))
        precondition(SourceReport(["status":"failed","error":"Site verification required"]).detail.contains("verification"))
        var snapshot = SourceSnapshot(groups:groups)
        let progressSources = ["A","B","C"]
        precondition(snapshot.finishedSources(in:progressSources).isEmpty)
        precondition(!snapshot.canShowCompletion(for:[]))
        snapshot.updateReports([
            "A":["status":"retrying"],
            "B":["status":"completed","found":0],
            "C":["status":"failed","activeTasks":1],
            "Other":["status":"completed"]
        ],retry:nil)
        precondition(snapshot.finishedSources(in:progressSources) == Set(["B"]))
        precondition(snapshot.checkedCount(in:progressSources) == 1)
        precondition(!snapshot.canShowCompletion(for:progressSources))
        precondition(snapshot.canShowCompletion(for:["B"]))
        precondition(!snapshot.canShowCompletion(for:["C"]))
        snapshot.updateReports(["A":["status":"completed","found":2],"B":["status":"failed"]],retry:nil)
        precondition(snapshot.finishedSources(in:["A","B"]) == Set(["A","B"]))
        precondition(snapshot.canShowCompletion(for:["A","B"]))
        precondition(snapshot.checkedCount(in:["A","B"]) == 1)
        precondition(snapshot.canShowCompletion(for:["B"]) && snapshot.checkedCount(in:["B"]) == 0)
        precondition(!SourceReport(["status":"completed","activeTasks":1]).checked)
        precondition(!SourceReport(["status":"partial"]).checked)
        precondition(!SourceReport(["status":"skipped"]).checked)
        precondition(!SourceReport(["status":"timed_out"]).checked)
        snapshot.error = "Refresh failed"
        precondition(!snapshot.canShowCompletion(for:["A","B"]))
        snapshot.error = ""
        snapshot.updateReports(["A":["status":"queued"],"B":["status":"completed","found":0]],retry:"B")
        precondition(snapshot.status["A"]?.state == .complete && snapshot.status["B"]?.state == .empty)
        var updated = ReleaseGroups([["id":"1","title":"Updated"],["id":"26","title":"Added","size_bytes":100]])
        precondition(updated.ids.subtracting(groups.ids) == Set(["26"]))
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
        let bilingual = CloudRelease("【发布组 www.example.org】示例2：回来[杜比视界版本][简繁英字幕].Example.2.Return.2026.2160p")
        precondition(bilingual.title == "Example 2 Return" && bilingual.years == ["2026"])
        let season = CloudRelease("示例 第二季[全8集][中文字幕].Example.Series.S02E04.WEB-DL")
        precondition(season.title == "Example Series" && season.part?.label == "S02E04")
        precondition(CloudRelease("纯中文第三季[中文字幕].1080p").title == "纯中文")
        precondition(CloudRelease("最后示例[中文字幕].Demo.2026.2160p").title == "Demo")
        let undated = CloudRelease("[example.net]样本.The.Sample.UHD.Blu-ray")
        precondition(undated.title == "The Sample" && undated.matchesTitle("The Sample!"))
        var popular:Object = ["title":"Sample","id":1,"year":"2026","type":"Movies","poster":"https://image.tmdb.org/t/p/w185/a.jpg","popularity":70]
        let rare:Object = ["title":"Sample","id":2,"year":"2026","type":"Movies","poster":"/two.jpg","popularity":3]
        precondition(dual.fallback([rare,popular,popular])?.mediaID == "1")
        popular["popularity"] = 4
        precondition(dual.fallback([popular,rare]) == nil)
        precondition(dual.fallback([rare,rare])?.mediaID == "2")
        precondition(SourceReport(["status":"failed","error":"Sign in to Mini4K in Settings."]).detail == "Sign in to Mini4K below.")
        let files = [1,2].map { n in
            CloudFile(["id":"\(n)","name":"Show.S01E0\(n).mkv","size":1000],provider:.yun,listing:listing,art:[:])
        }
        let series = CloudGroup.collect(files)
        precondition(series.count == 1 && series[0].files.count == 2)
        precondition(series[0].bytes == ByteCountFormatter.string(fromByteCount:2000,countStyle:.file))
        func cloud(_ file:String, id:String, media:String? = nil, tmdb:String? = nil) -> CloudFile {
            let data:Object = ["name":file,"id":id,"isFolder":true,"totalSize":1000]
            let item = CloudFile(data,provider:.guangya,listing:listing,art:[:])
            guard let media else { return item }
            let match = CloudArt(title:"Example",poster:"/image.jpg",mediaType:media,mediaID:tmdb,imageKey:"\(media)/\(tmdb ?? "")")
            return CloudFile(data,provider:.guangya,listing:listing,art:[item.key:match])
        }
        let s2 = cloud("Example.Season.2.1080p",id:"2")
        let s1 = cloud("[Group] Example.S01.2160p",id:"1",media:"tv",tmdb:"42")
        let s10 = cloud("Example.第十季",id:"10")
        let stack = CloudGroup.collect([s10,s2,s1])
        precondition(stack.count == 1 && stack[0].summary == "3 seasons")
        precondition(stack[0].sorted.map(\.id) == ["1","2","10"])
        precondition(stack[0].sorted[1].deleteBody?.str("id") == "2")
        precondition(stack[0].sorted[0].imageKey == "tv/42")
        precondition(CloudGroup.collect([s2,s1],filter:"Season 2").first?.files.count == 2)
        let episode = cloud("Example.2x03.mkv",id:"203")
        precondition(episode.episode == "S02E03")
        precondition(CloudGroup.collect([episode,s2,s1])[0].sections.map { $0.rows.count } == [1,2])
        precondition(CloudPart("Example.S01-S03.1080p")?.label == "Seasons 1–3")
        precondition(CloudPart("Example.S01E02-E04")?.label == "S01E02–E04")
        precondition(CloudPart("Example.S02.2160p")?.label == "Season 2")
        let film = cloud("Example.S01",id:"film",media:"movie",tmdb:"42")
        let remakeShow = cloud("Example.S01",id:"other",media:"tv",tmdb:"43")
        precondition(CloudGroup.collect([film,s1,remakeShow,s2]).count == 4)
        let old = try! JSONDecoder().decode(CloudArt.self,from:Data(#"{"title":"Old","poster":"/image.jpg","saved":0}"#.utf8))
        precondition(old.imageKey == nil && old.mediaID == nil)
        print("Cloud seasons, episode groups, cache migration and identity isolation passed.")
        print("Release grouping, pages, source states, cloud sizes, cached names and delete guards passed.")
    }
}
