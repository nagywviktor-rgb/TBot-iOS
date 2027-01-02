import Foundation

@main
struct PresentationTests {
    @MainActor static func main() async throws {
        try checkTaste()
        try await checkSharedWork()
        try await checkPosters()
        for status in ["digital","recorded","checking"] {
            precondition(BrowseReleaseStyle(status:status) == .hidden)
        }
        for status in ["unconfirmed","upcoming","listed"] {
            precondition(BrowseReleaseStyle(status:status) == .warning)
        }
        for status in ["unavailable","incomplete"] {
            precondition(BrowseReleaseStyle(status:status) == .secondary)
        }
        precondition(DetailSwipePolicy.starts(CGPoint(x:12,y:-5)))
        precondition(!DetailSwipePolicy.starts(CGPoint(x:-20,y:0)))
        precondition(!DetailSwipePolicy.starts(CGPoint(x:6,y:19)))
        precondition(DetailSwipePolicy.completes(CGPoint(x:80,y:15),velocity:0,width:390))
        precondition(DetailSwipePolicy.completes(CGPoint(x:25,y:2),velocity:600,width:390))
        precondition(!DetailSwipePolicy.completes(CGPoint(x:15,y:1),velocity:700,width:390))
        precondition(!DetailSwipePolicy.completes(CGPoint(x:120,y:8),velocity:-250,width:390))
        precondition(!DetailSwipePolicy.completes(CGPoint(x:100,y:170),velocity:500,width:390))
        precondition(DetailSwipePolicy.startsPullDown(CGPoint(x:5,y:16)))
        precondition(!DetailSwipePolicy.startsPullDown(CGPoint(x:0,y:-16)))
        precondition(!DetailSwipePolicy.startsPullDown(CGPoint(x:20,y:12)))
        precondition(DetailSwipePolicy.completesPullDown(CGPoint(x:10,y:175),velocity:0,height:800))
        precondition(!DetailSwipePolicy.completesPullDown(CGPoint(x:10,y:110),velocity:0,height:800))
        precondition(DetailSwipePolicy.completesPullDown(CGPoint(x:8,y:60),velocity:600,height:800))
        precondition(!DetailSwipePolicy.completesPullDown(CGPoint(x:8,y:30),velocity:600,height:800))
        precondition(!DetailSwipePolicy.completesPullDown(CGPoint(x:8,y:190),velocity:-220,height:800))
        precondition(CloudSwipePolicy.starts(CGPoint(x:20,y:5),rightToLeft:false))
        precondition(CloudSwipePolicy.starts(CGPoint(x:-20,y:5),rightToLeft:true))
        precondition(!CloudSwipePolicy.starts(CGPoint(x:4,y:24),rightToLeft:false))
        precondition(!CloudSwipePolicy.starts(CGPoint(x:-20,y:5),rightToLeft:false))
        let dragSamples: [CGFloat] = [0,100,300,120,-10,450]
        precondition(dragSamples.map { CloudSwipePolicy.progress(translation:$0,width:400) }
                     == [0,0.25,0.75,0.30,0,1])
        precondition(!CloudSwipePolicy.completes(translation:120,velocity:0,width:400))
        precondition(CloudSwipePolicy.completes(translation:260,velocity:0,width:400))
        precondition(!CloudSwipePolicy.completes(translation:260,velocity:-300,width:400))
        precondition(CloudSwipePolicy.completes(translation:40,velocity:650,width:400))
        precondition(!CloudSwipePolicy.completes(translation:0,velocity:650,width:400))
        let portrait = BrowseEdges(top:59,bottom:34)
        let typing = BrowseEdges(top:59,bottom:335)
        precondition(portrait.depth == 124 && portrait.bottomExtension == 34)
        precondition(typing.depth == portrait.depth && typing.bottomExtension == 0)
        precondition(BrowseEdges(top:0,bottom:21).depth >= BrowseEdges.bar + 26)
        let travel = BrowseTravel()
        precondition(travel.visibility(from:0,to:120,compact:false,layoutChanged:false) == nil)
        travel.scrolling = true
        precondition(travel.visibility(from:0,to:32,compact:false,layoutChanged:false) == nil)
        precondition(travel.visibility(from:32,to:40,compact:false,layoutChanged:false) == true)
        precondition(travel.visibility(from:40,to:0,compact:true,layoutChanged:true) == nil)
        precondition(travel.visibility(from:40,to:33,compact:true,layoutChanged:false) == nil)
        precondition(travel.visibility(from:33,to:26,compact:true,layoutChanged:false) == false)
        precondition(travel.visibility(from:26,to:0,compact:true,layoutChanged:false) == false)
        checkDetailRendering()
        let base:Object = ["session":"one","operationId":"save","success":true]
        func receipt(_ changes:Object) -> CloudReceipt {
            CloudReceipt(base.merging(changes) { _,new in new },session:"one",operation:"save")
        }
        precondition(receipt([:]) == .confirmed)
        precondition(receipt(["duplicate":true]) == .duplicate)
        precondition(receipt(["duplicate":1]) == .unknown)
        precondition(receipt(["pending":true]) == .pending)
        precondition(receipt(["uncertain":true]) == .unknown)
        precondition(receipt(["success":false]) == .rejected)
        precondition(receipt(["success":1]) == .unknown)
        precondition(receipt(["session":"two"]) == .unknown)
        precondition(receipt(["operationId":"other"]) == .unknown)
        precondition(CloudReceipt(["success":true],session:"one") == .unknown)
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

        precondition(MiniAccount.validated(user:"  example \n",password:" pass ") == MiniAccount(user:"example",password:" pass "))
        precondition(MiniAccount.validated(user:"  ",password:"x") == nil)
        precondition(MiniAccount.validated(user:"name",password:"bad\nvalue") == nil)
        precondition(MiniAccount.validated(user:"name",password:String(repeating:"é",count:4096)) != nil)
        precondition(MiniAccount.validated(user:"name",password:String(repeating:"é",count:4097)) == nil)
        precondition(MiniAccount.canReplace(submitted:true,authenticated:true,newSession:true,cancelled:false))
        precondition(!MiniAccount.canReplace(submitted:false,authenticated:true,newSession:true,cancelled:false))
        precondition(!MiniAccount.canReplace(submitted:true,authenticated:true,newSession:false,cancelled:false))
        precondition(!MiniAccount.canReplace(submitted:true,authenticated:true,newSession:true,cancelled:true))
        precondition(SourceKey(id:"tv:1",name:"Test",sources:["AList"],privateVersion:1) != SourceKey(id:"tv:1",name:"Test",sources:["AList"],privateVersion:2))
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

        for series in [false,true] {
            precondition(TitleFilter.all.accepts(series:series))
            precondition(TitleFilter.shows.accepts(series:series) == series)
            precondition(TitleFilter.movies.accepts(series:series) != series)
        }
        let startQR = Date(timeIntervalSince1970:100)
        precondition(SignInWindow.deadline(provider:.guangya,time:"145000",now:startQR).timeIntervalSince(startQR) == 45)
        precondition(SignInWindow.deadline(provider:.yun,time:"145000",now:startQR).timeIntervalSince(startQR) == 110)
        let filename = "示例.Movie_Title.2160p.Blu-Ray.mkv"
        let release = Release(["id":"sample","title":filename,"size_bytes":156_590_000_000 as Int64])
        precondition(!release.inlineSize.contains(" ") && release.inlineSize != "Size\u{00a0}unknown")
        precondition(release.wrappingName.contains(".\u{200b}Movie_\u{200b}Title"))
        precondition(release.wrappingName.replacingOccurrences(of:"\u{200b}",with:"") == filename)
        precondition(release.name == filename)
        precondition(release.readyLink == nil)
        for pending in ["/resolve/1","Pending:sample"] {
            precondition(Release(["magnet_link":pending]).readyLink == nil)
        }
        for ready in ["magnet:?xt=example","https://example.org/file"] {
            precondition(Release(["magnet_link":ready]).readyLink == ready)
        }
        // A recycled row or a late completion must not share a different expansion's state.
        let mini = Release(["id":"42","magnet_link":"pending:mini4k:/torrents/42"])
        let visible = [Release(["id":"41"]),mini,Release(["id":"43"])]
        let closed = ReleaseListItem.items(visible[...],expanded:nil).map(\.id)
        let opened = ReleaseListItem.items(visible[...],expanded:mini.id).map(\.id)
        precondition(closed == ["41","42","43"] && opened == ["41","42","actions:42","43"])
        precondition(ReleaseListItem.items(visible.prefix(1),expanded:mini.id).map(\.id) == ["41"])
        let locked = ReleaseActions(mini)
        locked.preparationFailed("Result expired",status:404)
        precondition(locked.needsFreshResults && !locked.needsMiniLogin)
        locked.preparationFailed("Verification required",status:403)
        precondition(!locked.needsMiniLogin && !locked.needsFreshResults)
        locked.preparationFailed("Account required",status:401)
        let loginAttempt = locked.id
        precondition(locked.needsMiniLogin && !locked.needsFreshResults)
        locked.retryPreparation()
        precondition(!locked.needsMiniLogin && locked.message.isEmpty && locked.id != loginAttempt)
        let seedActions = ReleaseActions(Release(["magnet_link":"pending:seedhub:3:example"]))
        seedActions.preparationFailed("Account required",status:401)
        precondition(!seedActions.needsMiniLogin)
        let firstOpen = ReleaseActions(release)
        let reopenedRow = ReleaseActions(release)
        precondition(firstOpen.id != reopenedRow.id && !firstOpen.beginSave(.yun))
        let initialAttempt = firstOpen.id
        firstOpen.message = "Could not prepare link"
        firstOpen.retryPreparation()
        precondition(firstOpen.id != initialAttempt && firstOpen.message.isEmpty)
        let retryAttempt = firstOpen.id
        firstOpen.retryPreparation()
        precondition(firstOpen.id == retryAttempt)
        firstOpen.link = "MAGNET:?xt=example"
        precondition(reopenedRow.link.isEmpty && !reopenedRow.isMagnet)
        precondition(firstOpen.beginSave(.yun) && firstOpen.saving)
        precondition(!firstOpen.beginSave(.guangya) && firstOpen.destination == .yun)
        firstOpen.fail("Retry")
        precondition(!firstOpen.saving && firstOpen.message == "Retry")
        precondition(firstOpen.beginSave(.guangya) && firstOpen.message.isEmpty)
        firstOpen.confirm(duplicate:true)
        precondition(firstOpen.saved && firstOpen.duplicate && !firstOpen.saving)
        precondition(!firstOpen.beginSave(.yun))
        let copyOnly = ReleaseActions(Release(["magnet_link":"https://example.org/file"]))
        precondition(!copyOnly.isMagnet && !copyOnly.beginSave(.yun))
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
        let shows = ReleaseGroups([["title":"Example.S03E02","less_certain":true,"uncertainty_reason":"season_outside_known_range"],
                                    ["title":"Example.S02E07"],["title":"Example.S2026"]])
        precondition(shows.recommended.map(\.name) == ["Example.S02E07","Example.S2026"])
        precondition(shows.uncertain.first?.uncertainty.contains("Season") == true)
        let known = SourceKey(id:"tv:1",name:"Example",sources:["A"],seasonCount:2)
        precondition(known != SourceKey(id:"tv:1",name:"Example",sources:["A"],seasonCount:3))
        precondition(known != SourceKey(id:"tv:1",name:"Example",sources:["A"]))
        precondition(shows.uncertain.map(\.name) == ["Example.S03E02"])
        precondition(SourceState(["status":"completed"]) == .complete)
        precondition(SourceState(["status":"completed","coverage":["partial":true]]) == .failed)
        precondition(SourceState(["status":"done","errors":[["message":"offline"]],"found":2]) == .failed)
        precondition(SourceState(["status":"failed"]) == .failed)
        precondition(SourceState(["status":"cooldown"]) == .limited)
        precondition(SourceState(["status":"completed","timedOut":true]) == .timedOut)
        precondition(SourceState(["status":"completed","found":0]) == .empty)
        precondition(SourceState(["status":"completed","found":0,"errors":[["retrying":true]]]) == .empty)
        let blocked = SourceReport(["status":"failed","found":0,"error":"HTTP 403 https://example.invalid/?token=private"])
        precondition(blocked.state == .failed && blocked.detail.contains("403") && !blocked.detail.contains("private"))
        precondition(SourceReport(["status":"failed","error":"Site verification challenge"]).detail.contains("verification"))
        precondition(SourceReport(["status":"failed","error":"Page timed out"]).state == .timedOut)
        precondition(SourceReport(["status":"failed","found":2,"error":"HTTP 403"]).state == .failed)
        precondition(SourceReport(["status":"failed","error":"Connection failed"]).detail.contains("connect"))
        precondition(SourceReport(["status":"failed","error":"AList authentication failed on the direct route"]).detail.contains("port"))
        precondition(SourceReport(["status":"failed","error":"Invalid AList address"]).detail.contains("http://"))
        let outage = SourceReport(["status":"failed","error":"BitSearch unavailable: neither its API nor its website answered in time."])
        precondition(outage.state == .timedOut && outage.detail.contains("BitSearch"))
        precondition(SourceReport(["status":"completed","found":5,"coverage":["partial":true,"reason":"timeout"]]).state == .timedOut)
        let partialListing = SourceReport(["status":"completed","found":5,
            "coverage":["partial":true,"pagesFetched":1,"pagesRequested":2,
                        "failedPages":[["page":2,"message":"Website returned HTTP 503"]]]])
        precondition(partialListing.state == .failed && partialListing.detail.contains("1 of 2 pages"))
        precondition(SourceReport(["status":"failed","error":"getaddrinfo ENOTFOUND secret"]).detail.contains("DNS"))
        precondition(SourceReport(["status":"failed","error":"AList authentication failed on the direct route TLS connection failed"]).detail.contains("port"))
        precondition(SourceReport(["status":"failed","error":"Site verification required"]).detail.contains("verification"))
        precondition(SourceReport(["status":"completed","found":15,"coverage":["partial":true,"reason":"BT4G shows up to 15 results per search, biggest first."]]).checked)
        let capped = SourceReport(["status":"completed","found":50,"coverage":["listingLimit":"Torrentela shows up to 50 results per search, most-seeded first."]])
        precondition(capped.state == .complete && capped.checked && capped.detail.isEmpty)
        let mixedReport = SourceReport(["status":"completed","found":50,"coverage":["partial":true,
            "reason":"Torrentela shows up to 50 results per search, most-seeded first.; search page unavailable (HTTP 503)"]])
        precondition(mixedReport.state == .failed && !mixedReport.checked && mixedReport.detail.contains("server"))
        precondition(SourceReport(["status":"completed","found":4,"storageFailed":1]).state == .failed)
        precondition(SourceReport(["status":"completed","found":4,"lastErrorKind":"rate_limited"]).state == .limited)
        precondition(SourceReport(["status":"completed","found":4,"lastErrorKind":"retryable","error":"timeout",
                                   "errors":[["retrying":true,"message":"timeout"]]]).checked)
        precondition(SourceReport(["status":"completed","found":4,"coverage":["failedRequests":1]]).state == .failed)
        var snapshot = SourceSnapshot(groups:groups)
        let progressSources = ["A","B","C"]
        do {
            var card = SourceSnapshot()
            precondition(card.statusRows(for:progressSources,expandedSources:[]).isEmpty)
            card.expanded = true
            let buttons = card.statusRows(for:progressSources,expandedSources:[])
            precondition(buttons == progressSources.map { SourceStatusRow(source:$0,isDetail:false) })
            let first = card.statusRows(for:progressSources,expandedSources:["A"])
            let both = card.statusRows(for:progressSources,expandedSources:["A","B"])
            var expected = first
            expected.insert(SourceStatusRow(source:"B",isDetail:true),at:3)
            precondition(both == expected && Set(both).count == 5)
            precondition(both.filter { !$0.isDetail } == buttons)
            card.refresh()
            precondition(card.statusRows(for:progressSources,expandedSources:["A","B"]).isEmpty)
        }
        let firstWindow:Object = ["version":"one","recommended":["items":[["id":"1","source":"A"]],"next":"one.0.1","total":2],
                                  "uncertain":["items":[["id":"3","source":"B"]],"total":1]]
        var window = ReleaseGroups(window:firstWindow,query:[:])
        precondition(window.next[.recommended] == "one.0.1" && window.next[.uncertain] == nil && window.total == 3)
        window.append(["version":"other","recommended":["items":[["id":"4"]]]],to:.recommended)
        precondition(!window.ids.contains("4"))
        window.append(["version":"one","recommended":["items":[["id":"2","source":"C"]],"total":2]],to:.recommended)
        precondition(window.ids == Set(["1","2","3"]) && window.next.isEmpty)
        var replacement = ReleaseGroups(window:["version":"new","recommended":["total":2,"items":[
            ["id":"a","title":"Current","size_bytes":90]]]],query:[:])
        replacement.includePrevious(ReleaseGroups([
            ["id":"b","title":"Prior","size_bytes":20,"less_certain":true],
            ["id":"c","title":"Other","size_bytes":10],
            ["id":"old","title":"Duplicate","magnet_link":"same","size_bytes":25]
        ]))
        replacement.append(["version":"new","recommended":["total":3,"items":[
            ["id":"b","title":"Corrected","size_bytes":50],
            ["id":"d","title":"Combined","magnet_link":"same","size_bytes":45]]]],to:.recommended)
        precondition(replacement.uncertain.isEmpty && replacement.recommended.map(\.id) == ["a","b","d","c"])
        precondition(replacement.recommended[1].name == "Corrected")

        var retry = SourceSnapshot(groups:window)
        var receipts = CloudReceipts()
        receipts.activate(.yun,session:"old")
        receipts.record(Release(["id":"2","source":"C"]),for:known,provider:.yun,session:"old")
        var twoAccounts = receipts
        twoAccounts.activate(.guangya,session:"other")
        twoAccounts.record(Release(["id":"2","source":"C"]),for:known,provider:.guangya,session:"other")
        precondition(twoAccounts.destinations(for:known)["2"] == [.yun,.guangya])
        twoAccounts.activate(.yun,session:"new")
        precondition(twoAccounts.destinations(for:known)["2"] == [.guangya])
        retry.refresh()
        retry.updateReports(["A":["status":"completed","found":0], "B":["status":"failed"],
                             "C":["status":"timed_out","storageFailed":1]],retry:nil)
        let retired = retry.emptySources
        retry.groups.removeSources(retired)
        precondition(retry.groups.ids == Set(["2","3"]) && receipts.ids(for:known) == ["2"])
        precondition(!retry.isFresh(at:retry.updated.addingTimeInterval(301)))
        precondition(receipts.ids(for:SourceKey(id:"tv:1",name:"Example",sources:["B"],seasonCount:3)) == ["2"])
        receipts.activate(.yun,session:"new")
        receipts.record(Release(["id":"2","source":"C"]),for:known,provider:.yun,session:"old")
        precondition(receipts.ids(for:known).isEmpty && receipts.session(for:.yun) == "new")
        receipts.activate(.guangya,session:"")
        receipts.record(Release(["id":"2","source":"C"]),for:known,provider:.guangya,session:"old")
        precondition(receipts.session(for:.guangya) == nil && receipts.ids(for:known).isEmpty)
        precondition(retry.status["C"]?.storageFailure == true && retry.status["C"]?.detail.contains("stored") == true)
        retry.removePrivateResults()
        precondition(retry.groups.version.isEmpty)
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
        receipts.record(Release(["id":"1","source":"A"]),for:key,provider:.yun,session:"new")
        receipts.activate(.guangya,session:"current")
        receipts.record(Release(["id":"3","source":"AList"]),for:key,provider:.guangya,session:"current")
        precondition(receipts.ids(for:key) == Set(["1","3"]))
        receipts.invalidatePrivateResults()
        let reopened = cache[SourceKey(id:"movie:1",name:"Example",sources:["B","A"])]
        precondition(receipts.ids(for:key) == Set(["1"]))
        precondition(receipts.ids(for:known).isEmpty)
        precondition(reopened?.isFresh(at:Date().addingTimeInterval(301)) == true)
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
        let flat = CloudListing(Array(files.reversed()))
        precondition(flat.items.map(\.name) == ["Show.S01E01.mkv","Show.S01E02.mkv"])
        precondition(flat.groups.count == 1 && flat.groups[0].stackSummary == nil)
        let matchingEpisodes = try await flat.matching("s01e02")
        precondition(matchingEpisodes.items.map(\.id) == ["2"])
        let remainingEpisodes = await flat.removing(matchingEpisodes.items[0].key)
        precondition(remainingEpisodes.items.map(\.id) == ["1"])
        precondition(remainingEpisodes.id != flat.id && flat.items.count == 2)
        precondition(second.matches("Official") && second.matches("Example.2026"))
        precondition(second.name.wrappingFilename == "Example.\u{200b}2026")
        precondition(second.name == "Example.2026")
        let series = CloudGroup.collect(files)
        precondition(series.count == 1 && series[0].files.count == 2)
        precondition(series[0].bytes == ByteCountFormatter.string(fromByteCount:2000,countStyle:.file))
        let firstSeason = series[0].sections[0]
        precondition(firstSeason.seasonLabel == "Season 1" && firstSeason.countLabel == "2 episodes")
        precondition(firstSeason.bytes == series[0].bytes)
        files[1].size = nil
        precondition(firstSeason.bytes == "Calculating size…")
        precondition(series[0].bytesForDisplay(expanded:false) == "Expand for total size")
        precondition(series[0].bytesForDisplay(expanded:true) == "Calculating size…")
        files[1].size = Int64.max
        precondition(series[0].bytes == "Size unavailable")
        func cloud(_ file:String, id:String, media:String? = nil, tmdb:String? = nil) -> CloudFile {
            let data:Object = ["name":file,"id":id,"isFolder":true,"totalSize":1000]
            let item = CloudFile(data,provider:.guangya,listing:listing,art:[:])
            guard let media else { return item }
            let match = CloudArt(title:"Example",poster:"/image.jpg",mediaType:media,mediaID:tmdb,imageKey:"\(media)/\(tmdb ?? "")")
            return CloudFile(data,provider:.guangya,listing:listing,art:[item.key:match])
        }
        let rangeSeason = CloudGroup.collect([cloud("Show.S01E01-E04",id:"x"), cloud("Show.S01E03",id:"y")])
        precondition(rangeSeason.count == 1 && rangeSeason[0].sections[0].episodeCount == 4)
        let s2 = cloud("Example.Season.2.1080p",id:"2")
        let s1 = cloud("[Group] Example.S01.2160p",id:"1",media:"tv",tmdb:"42")
        let s10 = cloud("Example.第十季",id:"10")
        let stack = CloudGroup.collect([s10,s2,s1])
        precondition(stack.count == 1 && stack[0].summary == "3 seasons")
        precondition(stack[0].sorted.map(\.id) == ["1","2","10"])
        precondition(stack[0].sorted[1].deleteBody?.str("id") == "2")
        precondition(stack[0].sorted[0].imageKey == "tv/42")
        precondition(CloudGroup.collect([s2,s1],filter:"Season 2").first?.files.count == 2)
        let seasons = CloudListing([s10,s2,s1])
        precondition(seasons.groups.count == 1 && seasons.groups[0].stackSummary == "3 seasons")
        let filteredSeasons = try await seasons.matching("Season 2")
        precondition(filteredSeasons.items.map(\.id) == ["2"] && filteredSeasons.groups[0].stackSummary == nil)
        let afterRemoval = await seasons.removing(s2.key)
        precondition(afterRemoval.groups[0].stackSummary == "2 seasons")
        precondition(afterRemoval.items.map(\.id) == ["1","10"])
        let lastSeason = await afterRemoval.removing(s10.key)
        precondition(lastSeason.groups[0].stackSummary == nil && lastSeason.items[0] === s1)
        let package = cloud("Example.S01-S03.1080p",id:"bundle")
        precondition(CloudListing([package]).groups[0].stackSummary == nil)
        let episodeStack = CloudListing([cloud("Show.S01E01-E04",id:"a"),
                                         cloud("Show.S01E03",id:"b"),cloud("Show.S02E01",id:"c")])
        precondition(episodeStack.groups[0].stackSummary == "2 seasons · 5 episodes")
        precondition(episodeStack.groups[0].sections.map(\.episodeCount) == [4,1])
        let episode = cloud("Example.2x03.mkv",id:"203")
        precondition(episode.episode == "S02E03")
        precondition(CloudGroup.collect([episode,s2,s1])[0].sections.map { $0.rows.count } == [1,2])
        precondition(CloudPart("Example.S01-S03.1080p")?.label == "Seasons 1–3")
        precondition(CloudPart("Example.S01E02-E04")?.label == "S01E02–E04")
        precondition(CloudPart("Example.S02.2160p")?.label == "Season 2")
        precondition(CloudPart("示例第十一季第十二集")?.label == "S11E12")
        precondition(CloudPart("示例第二十一至三十季")?.label == "Seasons 21–30")
        precondition(CloudPart("示例第一百零二季")?.label == "Season 102")
        precondition(CloudPart("示例第２２季")?.season == 22)
        precondition(CloudPart("示例第十十季") == nil && CloudPart("示例第2026季") == nil)
        precondition(CloudRelease("示例【第一百零二季】.1080p").part?.season == 102)
        precondition(CloudRelease("示例【第十一季第三集】.1080p").part?.label == "S11E03")
        let film = cloud("Example.S01",id:"film",media:"movie",tmdb:"42")
        let remakeShow = cloud("Example.S01",id:"other",media:"tv",tmdb:"43")
        let remakes = CloudListing([film,s1,remakeShow,s2])
        precondition(remakes.groups.count == 4 && remakes.groups.allSatisfy { $0.stackSummary == nil })
        let afterRemakeRemoval = await remakes.removing(remakeShow.key)
        precondition(afterRemakeRemoval.groups.count == 3)
        let old = try! JSONDecoder().decode(CloudArt.self,from:Data(#"{"title":"Old","poster":"/image.jpg","saved":0}"#.utf8))
        precondition(old.imageKey == nil && old.mediaID == nil)
        print("Cloud seasons, episode groups, cache migration and identity isolation passed.")
        print("Release grouping, pages, source states, cloud sizes, cached names and delete guards passed.")
    }
}

@MainActor private func checkSharedWork() async throws {
    precondition(ArtworkSize.pixels(edge:72,scale:3) == 240)
    precondition(ArtworkSize.pixels(edge:300,scale:3) >= 900)
    let permits = WorkQueue(limit:1)
    let held = await permits.acquire()
    precondition(held)
    var order = [Int]()
    var tasks = [Task<Void,Never>]()
    let deadline = ContinuousClock.now + .seconds(10)
    for n in 1...3 {
        tasks.append(Task { @MainActor in
            guard await permits.acquire() else { return }
            defer { permits.release() }
            if !Task.isCancelled { order.append(n) }
        })
        while permits.waitingCount < n {
            precondition(ContinuousClock.now < deadline)
            await Task.yield()
        }
    }
    tasks[1].cancel()
    await tasks[1].value
    permits.release()
    for task in tasks { await task.value }
    precondition(order == [1,3])

    let shared = SharedLoads<Int,Int>()
    let gate = AsyncStream<Int>.makeStream()
    let first = Task { try await shared.value(for:1) {
        for await value in gate.stream { return value }
        throw CancellationError()
    } }
    while await shared.count(for:1) != 1 {
        precondition(ContinuousClock.now < deadline)
        await Task.yield()
    }
    let second = Task { try await shared.value(for:1) { fatalError("Duplicate download") } }
    while await shared.count(for:1) != 2 {
        precondition(ContinuousClock.now < deadline)
        await Task.yield()
    }
    first.cancel()
    do { _ = try await first.value; fatalError("Cancelled subscriber completed") }
    catch is CancellationError {}
    gate.continuation.yield(42)
    gate.continuation.finish()
    let response = try await second.value
    precondition(response == 42)
    let fresh = try await shared.value(for:1) { 88 }
    precondition(fresh == 88)
}

private func checkPosters() async throws {
    let root = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
    try FileManager.default.createDirectory(at:root,withIntermediateDirectories:false)
    defer { try? FileManager.default.removeItem(at:root) }
    let old = root.appendingPathComponent("automatic.json")
    let chosen = root.appendingPathComponent("chosen.json")
    let art = CloudArt(title:"Chosen",poster:"/a.jpg",saved:.distantPast,selected:true)
    let automatic = CloudArt(title:"Other",poster:"/b.jpg")
    var prior = ["accountOne":art]
    for i in 1...1501 { prior[String(i)] = automatic }
    try JSONEncoder().encode(prior).write(to:old)
    let cache = CloudArtCache(cache:old,choices:chosen)
    let migrated = await cache.snapshot()
    precondition(migrated["accountOne"]?.poster == art.poster)
    try await cache.choose(art,for:["accountTwo"])
    try FileManager.default.removeItem(at:old)
    let restored = CloudArtCache(cache:old,choices:chosen)
    let after = await restored.snapshot()
    precondition(after.count == 2 && after["accountTwo"]?.poster == art.poster)
    try await restored.choose(nil,for:["accountOne"])
    let remaining = await CloudArtCache(cache:old,choices:chosen).snapshot()
    precondition(remaining.count == 1 && remaining["accountTwo"]?.title == "Chosen")
}
