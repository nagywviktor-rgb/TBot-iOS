"""Run locally with Playwright WebKit and the source_lab Rust example. No downloads or saves."""
import argparse, asyncio, json, os, re, tempfile, time
from pathlib import Path
from playwright.async_api import async_playwright, TimeoutError as WebTimeout

CASES = [
    ("The Shining",1980,694), ("Inception",2010,27205), ("The Matrix",1999,603),
    ("Interstellar",2014,157336), ("Dune",2021,438631), ("Arrival",2016,329865),
    ("Parasite",2019,496243), ("Spirited Away",2001,129), ("Alien",1979,348),
    ("The Dark Knight",2008,155), ("Blade Runner 2049",2017,335984), ("Titanic",1997,597),
]
HOSTS = {"page":"sidhub.cc","tabs":"sidhub.cc","link":"sidhub.cc",
         "lime":"www.limetorrents.fun","torrentela":"torrentela.com"}

def reason(state):
    msgs = [e.get("message") for e in state.get("errors",[]) if not e.get("retrying")]
    text = str([state.get("error"),state.get("skippedReason"),state.get("coverage"),*msgs]).lower()
    if "answered in time" in text or "did not answer" in text: return "timeout"
    for pattern in (r"http[ :]*(?:[45]\d\d)",r"code [45]\d\d","https server","certificate","tls","eproto",
                    "not configured","captcha","verification","challenge","cloudflare","login","authentication",
                    "access denied","rate limit","timed out","timeout","deadline","unrecognized","invalid","network","dns","connect"):
        match = re.search(pattern,text)
        if match: return match[0]
    return "unknown" if state.get("status") not in ("completed","done") else ""

async def run(args, root, pw):
    env = dict(os.environ, LAB_ROOT=root)
    if args.config:
        for line in args.config.read_text(encoding="utf-8-sig").splitlines():
            key,_,value = line.partition("=")
            if key in {"ALIST_HOST","ALIST_USERNAME","ALIST_PASSWORD","BITSEARCH_API_KEY","SOLIDTORRENTS_API_KEY",
                       "TMDB_READ_TOKEN","TORRENTCLAW_API_KEY","MINI4K_USERNAME","MINI4K_PASSWORD"}:
                env[key] = value.strip().strip("'\"")
    binary = Path("Engine/target/debug/examples/source_lab").with_suffix(".exe" if os.name=="nt" else "")
    browser = await pw.webkit.launch()
    contexts = {host:await browser.new_context(viewport={"width":390,"height":820}) for host in set(HOSTS.values())}
    proc = await asyncio.create_subprocess_exec(str(binary.resolve()),env=env,stdin=-1,stdout=-1,stderr=-3,limit=16000000)
    def send(obj):
        proc.stdin.write((json.dumps(obj,ensure_ascii=False)+"\n").encode())
    active = set()
    slots = asyncio.Semaphore(3)
    async def render(job, events):
        kind = job["kind"]
        host = HOSTS[kind]
        url = job["url"]
        assert url.startswith("https://"+host+"/")
        start = time.monotonic()
        answer = {"id":job["id"],"code":-1}
        page = None
        event = {"kind":kind}
        events.append(event)
        try:
            async with slots, asyncio.timeout(21 if kind in ("torrentela","page") else 11):
                page = await contexts[host].new_page()
                documents = []
                def document(response):
                    if response.request.is_navigation_request() and response.frame == page.main_frame:
                        documents.append(response.status)
                page.on("response",document)
                await page.goto(url,wait_until="domcontentloaded",timeout=18000 if kind in ("torrentela","page") else 10000)
                event["status"] = documents[-1]
                if documents[-1] in (403,503):
                    event["challenge"] = await page.locator("#challenge-running, #challenge-stage, script[src*='/cdn-cgi/challenge-platform/']").count()>0
                    if event["challenge"] or (documents[-1] == 403 and kind=="page"):
                        # Let the page finish its own navigation. Never interact with a challenge.
                        for _ in range(14):
                            await asyncio.sleep(0.5)
                            if documents[-1] < 400: break
                if documents[-1] >= 400:
                    answer["code"] = -20001 if event.get("challenge") else documents[-1]
                    return
                await page.wait_for_load_state("domcontentloaded")
                await asyncio.sleep(1)
                if not page.url.startswith("https://"+host+"/"): return
                event["final"] = documents[-1]
                if kind == "tabs":
                    await page.evaluate("document.querySelectorAll('.nav-tabs a,[role=tab],.resource-tab,.tab-item,.el-tabs__item').forEach(t=>t.click())")
                    await asyncio.sleep(1)
                if kind == "link": return
                answer["html"] = await page.content()
                event["bytes"] = len(answer["html"])
        except (TimeoutError,WebTimeout):
            answer["code"] = -1001
        except Exception as exc:
            event["error"] = type(exc).__name__
        finally:
            event["seconds"] = round(time.monotonic()-start,1)
            if "html" not in answer: event["code"] = answer["code"]
            send(answer)
            if page: await page.close()
    try:
        clean = True
        with args.output.open("x",encoding="utf8") as out:
            for i,(title,year,tmdb) in enumerate(CASES[:args.limit],1):
                start = time.monotonic()
                events = []
                send({"index":i,"pick":{"title":title,"year":str(year),"mediaType":"movie","id":tmdb},"sources":args.sources})
                async with asyncio.timeout(180):
                    while True:
                        line = await proc.stdout.readline()
                        if not line: raise RuntimeError("Engine stopped")
                        if not line.startswith(b"LAB "): continue
                        data = json.loads(line[4:])
                        if "id" not in data: break
                        task = asyncio.create_task(render(data,events))
                        active.add(task)
                        task.add_done_callback(active.discard)
                assert data["index"]==str(i) and data["ok"] and data["completed"]
                assert len(data["states"]) == (len(args.sources.split(",")) if args.sources else 10)
                states = {}
                for name,s in data["states"].items():
                    status = s["status"]
                    if status == "completed" and (s.get("partial") or (s.get("coverage") or {}).get("partial") or
                            any(not err.get("retrying") for err in s.get("errors",[]))):
                        status = "partial"
                    states[name] = dict(status=status, found=s.get("found"),observed=s.get("observedResults"),
                                        detail=reason(s),rows=data["rows"].get(name,0),pages=(s.get("coverage") or {}).get("pagesFetched"))
                clean &= not data["invalid"] and all(
                    source["status"]=="completed" and source["rows"] and source["found"] for source in states.values()
                )
                record = dict(title=title,invalid=data["invalid"],elapsed=round(time.monotonic()-start,1),sources=states,web=events)
                print(json.dumps(record),file=out,flush=True)
                print(i,title,record["elapsed"],flush=True)
                await asyncio.sleep(2)
        if not clean:
            raise SystemExit("Review incomplete or empty searches in the report.")
    finally:
        for task in list(active): task.cancel()
        await asyncio.gather(*active,return_exceptions=True)
        if proc.returncode is None: proc.kill()
        await proc.wait()
        await browser.close()

async def main():
    parser=argparse.ArgumentParser()
    parser.add_argument("output",type=Path)
    parser.add_argument("--config",type=Path)
    parser.add_argument("--sources")
    parser.add_argument("--limit",type=int,choices=range(1,len(CASES)+1),default=len(CASES))
    with tempfile.TemporaryDirectory() as root:
        async with async_playwright() as pw:
            await run(parser.parse_args(),root,pw)
if __name__=="__main__":
    asyncio.run(main())
