# TBot for iPhone

TBot runs a SwiftUI interface and a Rust search engine in one iPhone process. The engine stores results in SQLite on the device and dispatches requests in memory. It does not require a desktop PC or a TBot server. The catalog, source sites, and cloud accounts need network access.

## Try it

Use an iPhone running iOS 26 or later. The build produces an IPA for local signing. Download and extract the TBot-iOS artifact, transfer TBot.ipa to Files, and select it in SideStore. SideStore signs the app with your Apple account. No Apple credentials are needed to build this repository.

1. On Home, tap a poster to open a title. Press and hold to like, copy, share, or go straight to Find Sources. Use the heart at the top of Home to see Likes.
2. Type in the bottom search field to find movie and TV matches. To search enabled sources using your exact text, choose the last row.
3. Tap a release label in Details to view dates and provider information. Released means the metadata service found evidence of availability. It does not guarantee a result from a particular search source. Unmatched titles and incomplete checks are labeled separately.
4. In Settings, choose sources, add your TMDB read token for discovery and release checks, or sign in to Mini4K in its web page and tap Use Session. Guangyapan requires a client ID. Use the direct HTTPS address for AList when available. For an HTTP-only server, enter its full http:// address and port, re-enter the AList password and confirm Use HTTP. This exposes AList credentials, tokens and searches to anyone monitoring the connection. AList never falls back to HTTP automatically.
5. Open Cloud and select 115 or Guangyapan in the bottom menu. Scan the sign-in code with the provider app on another device if needed. Tap a show to expand its seasons and episodes. Tap a season to see the original item and its size. Multi-season bundles stay together as a single item. File and folder sizes appear under the title. Tap an item to see its original name and size or to confirm deletion. Deleting a folder includes its contents. The menu beside Search files shows free space. Tap Refresh at the top right or pull down to refresh.
6. Use Find Sources to open the results sheet. Expand Source Status to inspect progress. Recommended and Less Certain each start with up to ten rows. Show More reveals another ten in that section. Choose Save on a result to resolve the link, copy or share it, or send a supported magnet link to a connected provider. Use only content you are authorized to access.

When updating in SideStore, install over the existing app with the same account and app identifier. Removing the existing app can erase local accounts, preferences, and likes.

## Scope and privacy

This is an initial iPhone port. It includes the live-source engine, local likes, result filtering and cloud file listings. It excludes the QQSheet and 115 sheet importers. It does not mirror a desktop library. Keep the app open while searching. Individual sources can require sign-in, reject traffic or change their websites. SeedHub uses WebKit on iOS.

Expand Source Status to retry an individual source. When SeedHub returns a verification page, TBot presents the same browser above the results before letting the check start. It stays visible even while scrolling. Search continues automatically if the site accepts the check. If asked, complete the check in that browser. If it stalls, choose Open Website under SeedHub. That browser reports whether the site sent another check or never responded after 40 seconds. For LimeTorrents or Torrentela, tap Open Website, complete the check and tap Retry. Searches use separate persistent WebKit profiles for these sites. A site may expire its cookies or require verification again. Source Status shows a cookie expiry when available. Mini4K also offers Sign In here. Use Session keeps the browser session and retries Mini4K. On upgrade, TBot moves an existing Mini4K username and password from its private source settings into this iPhone’s Keychain. With Mini4K enabled it checks the session when the app becomes active and before searches, reusing a recent check. New users can choose Set Up Automatic Sign-In. Human verification still requires opening the site. Forget Automatic Login deletes those credentials without ending an existing session. Some sites may still refuse embedded browsers. Edit Account lets you correct credentials without discarding results from other sources.

Home and Search use TMDB, with Cinemeta as a fallback, and external providers for artwork. Title queries can reach the catalog services. Release checks use TMDB title IDs. Artwork lookups can use saved release names to search for metadata. Cloud keeps a local cache of matching titles and artwork for later visits. Long-press a Cloud card and tap Choose Poster to correct an ambiguous match. Find Sources sends the search to enabled sources. Likes stay in local app preferences. The engine stores accounts, sessions and search data under Application Support with iOS file protection and backup exclusion. Mini4K uses the system WebKit cookie store. Never put account files, session cookies, tokens, signing material or QR codes in this repository or issue reports.

## Build and test

Run `cargo test --manifest-path Engine/Cargo.toml --locked` to check the offline engine. The ignored integration test contacts two live sites. A desktop test has no iPhone WebKit host, so a request requiring that fallback can fail there.

The iPhone workflow runs only when started manually on a public repository's main branch. It uses a standard macOS runner, checks Swift before compiling Rust, and caches the compiled static library for UI-only changes. The IPA artifact expires after one day. Pushes and pull requests do not start Mac jobs.

For a local build with Xcode 26 or newer and Rust installed, run the following from a clean checkout on a Mac.

```sh
rustup target add aarch64-apple-ios
export IPHONEOS_DEPLOYMENT_TARGET=26.0
cargo build --manifest-path Engine/Cargo.toml --locked --release --lib --target aarch64-apple-ios
bash build.sh
```

## Local source checks

Use Python 3.11 or newer in an isolated environment. Run from the repository root.

    python -m pip install playwright
    python -m playwright install webkit
    cargo build --locked --manifest-path Engine/Cargo.toml --example source_lab
    python Tests/source_lab.py /path/outside/repo/report.jsonl --config /path/to/local/.env

Keep the optional account configuration and reports outside this checkout. Real searches can count against API quotas. Use --limit 1 for a quick check or --sources "BitSearch API,Knaben" for a subset.

The runner uses the mobile engine in a temporary library with fresh Playwright WebKit profiles. It cannot use phone sessions or handle interactive verification. Each line records one title with source status, counts, and browser timing. Filtered rows can occur under multiple sources after merging. An incomplete run, empty source, error, or invalid row produces a nonzero exit. Check the status before treating an empty search as an error. Device networking and UI behavior need separate verification.
