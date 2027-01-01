# TBot for iPhone

TBot runs a SwiftUI interface and a Rust search engine in one iPhone process. The engine stores results in SQLite on the device and dispatches requests in memory. It does not require a desktop PC or a TBot server. The catalog, source sites, and cloud accounts need network access.

## Try it

Use an iPhone running iOS 26 or later. The build produces an IPA for local signing. Download and extract the TBot-iOS artifact, transfer TBot.ipa to Files, and select it in SideStore. SideStore signs the app with your Apple account. No Apple credentials are needed to build this repository.

1. On Home, tap a poster to open a title. Press and hold for **Show More Like This** or **Show Less Like This**. A filled thumb marks a saved preference for more. Show Less hides that title from Home. You can still find it in Search and choose Show More to reverse the preference. Use the heart in Details to like a title and the heart on Home to see Likes.
2. Type in the bottom search field to find movie and TV matches. To search enabled sources using your exact text, choose the last row. Filter matches by Movies or TV Shows, or choose All. Swipe a recent search to delete it. The small × in the field clears the text. The round × beside it closes Search and returns to Home.
3. Tap a release label in Details to view dates and provider information. Released means the metadata service found evidence of availability. It does not guarantee a result from a particular search source. Unmatched titles and incomplete checks are labeled separately.
4. In Settings, choose Search Sources to enable sites. Open Accounts to add a TMDB read token for discovery and release checks, or sign in to Mini4K in its web page and tap Use Session. Cloud Storage lets you choose separate providers for browsing and saving. Guangyapan requires a client ID. Use the direct HTTPS address for AList when available. For an HTTP-only server, enter its full http:// address and port, re-enter the AList password and confirm Use HTTP. This exposes AList credentials, tokens and searches to anyone monitoring the connection. AList never falls back to HTTP automatically. Changing the server or username requires the password again. Previous private results belong to the original connection.
5. Open Cloud and select 115 or Guangyapan in the bottom menu. Scan the sign-in code with the provider app on another device if needed. Tap a series with multiple seasons to see its saved files in season order. Each file shows its full provider name and size. Episode counts appear when filenames identify the episodes. Search expands matching series automatically. Movies and single bundles stay in individual rows. Swipe left on a row and confirm to move the file or folder to the Recycle Bin. Deleting a folder includes its contents. Free space is in the provider menu beside Search files. A pending deletion still needs confirmation from the provider. Refresh before trying again. Tap Refresh at the top right or pull down to refresh.
6. Use Find Sources to open the results sheet. Expand Source Status to inspect progress. Recommended and Less Certain each start with up to ten rows. Show More reveals another ten in that section. Tap a result to expand its actions inline. Copy the link or select a cloud provider and save a supported magnet link. Tap the same row to collapse it or another row to switch. Retry a failed link in the same row. Saved rows identify their cloud destination. Use only content you are authorized to access.

When updating in SideStore, install over the existing app with the same account and app identifier. Removing the existing app can erase local accounts, preferences, and likes.

## Scope and privacy

The iPhone app includes live search, local Likes, result filtering and Cloud listings. It reads older 115 folder associations without starting subtitle jobs or moving files in the background. It excludes the QQSheet and 115 sheet importers. It does not mirror a desktop library. Keep the app open while searching. Individual sources can require sign-in, reject traffic or change their websites. SeedHub uses WebKit on iOS.

Expand Source Status to retry an individual source. When SeedHub returns a verification page, TBot presents the same browser above the results before letting the check start. It stays visible even while scrolling. Search continues automatically if the site accepts the check. If asked, complete the check in that browser. If it stalls, choose Open Website under SeedHub. Verification temporarily pauses the search timeout. A check that runs out of time can be retried from Source Status. For LimeTorrents or Torrentela, tap Open Website, complete the check and tap Retry. Searches use separate persistent WebKit profiles for these sites. A site may expire its cookies or require verification again. Source Status shows a cookie expiry when available. Mini4K also offers Sign In here. Use Session keeps the browser session and retries Mini4K. On upgrade, TBot moves an existing Mini4K username and password from its private source settings into this iPhone’s Keychain. With Mini4K enabled, verification can overlap searches on other sources. New users can choose Set Up Automatic Sign-In. Human verification still requires opening the site. Clear Account in Mini4K settings removes the saved credentials and clears the local Mini4K session. Some sites may still refuse embedded browsers. Edit Account lets you correct credentials without discarding results from other sources.

Home and Search use TMDB, with Cinemeta as a fallback, and external providers for artwork. Title queries can reach the catalog services. Release checks use TMDB title IDs. Artwork lookups can use saved release names to search for metadata. Cloud keeps a local cache of matching titles and artwork for later visits. Long-press a standalone file or series heading in Cloud and tap Choose Poster to correct an ambiguous match. Find Sources sends the search to enabled sources. Likes stay in local app preferences. The engine stores accounts, sessions and search data under Application Support with iOS file protection and backup exclusion. Mini4K uses the system WebKit cookie store. Never put account files, session cookies, tokens, signing material or QR codes in this repository or issue reports.

Search diagnostics are off by default. Enabling **Settings → Save Search Diagnostics** stores a bounded local history that can include search terms and source details. **Clear Search Diagnostics** removes those records independently of the library and recent titles.

## Build and test

Run `gh workflow run iphone.yml --ref main` on the public repository. The default `auto` mode sends all tests and compilation to a cloud Mac. It requests Apple silicon first. If the Mac is still unassigned after 60 seconds, a GitHub-hosted queue check requests an Intel run and cancels the waiting run. Follow the replacement run for the IPA. A newer main commit or build request takes priority. To pin a runner, pass `-f runner=macos-26` or `-f runner=macos-26-intel`.

The workflow type-checks all Swift sources, runs the presentation fixtures and runs offline Rust tests even on a static library cache hit. The cache distinguishes toolchains, SDKs, host architecture, target, deployment version, build profile and engine inputs. The live catalogue check stays opt-in. The IPA expires after one day. Pushes and pull requests do not start Mac jobs.

### Optional local development

Run these commands from the repository root only for local testing. The first command downloads locked dependencies. The second runs the mobile and shared matching tests offline, including local HTTP fixtures. The SeedHub bridge replay uses synthetic pages by default. To replay a local capture, set `SEEDHUB_REPLAY` to a file containing a one-line listing followed by its detail HTML. On Windows, starting Cargo in the Engine directory also loads its optional linker settings.

```sh
cargo fetch --manifest-path Engine/Cargo.toml --locked
cargo test --manifest-path Engine/Cargo.toml --workspace --locked --offline
```

For a local build with Xcode 26 or newer and Rust installed, run the following from a clean checkout on a Mac.

```sh
rustup target add aarch64-apple-ios
export IPHONEOS_DEPLOYMENT_TARGET=26.0
cargo rustc --manifest-path Engine/Cargo.toml --release --locked --target aarch64-apple-ios --lib --crate-type staticlib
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
