# TBot for iPhone

TBot runs a SwiftUI interface and a Rust search engine in one iPhone process. The engine stores results in SQLite on the device and dispatches requests in memory. It does not require a desktop PC or a TBot server. The catalog, source sites, and cloud accounts need network access.

## Try it

Use an iPhone running iOS 26 or later. The build produces an IPA for local signing. Download and extract the TBot-iOS artifact, transfer TBot.ipa to Files, and select it in SideStore. SideStore signs the app with your Apple account. No Apple credentials are needed to build this repository.

1. On Home, choose a movie or TV show. Use the heart to add it to Likes.
2. Tap Find Sources, or use Search to look up a title or search the source sites directly. Expand Source status to see which searches completed.
3. In Settings, switch individual sources on or off. Sign in to Mini4K in its web page, then tap Use Session. The optional TMDB read token enables title translation.
4. On Cloud, choose 115 or Guangyapan and scan the sign-in code with the provider app on another device. Guangyapan requires a client ID in Settings. Filmparser requires its account fields and a signing key.
5. Select Save on a result to resolve the link. You can copy or share it. For supported magnet links, choose a connected provider to submit a cloud task. Use only content you are authorized to access.

## Scope and privacy

This is an initial iPhone port. It includes the live-source engine, local likes, result filtering and cloud file listings. It excludes the QQSheet and 115 sheet importers. It does not mirror a desktop library. Keep the app open while searching. Individual sources can require sign-in, reject traffic or change their websites. SeedHub uses WebKit on iOS when its initial request cannot load the result page.

Home and Search use Cinemeta for catalog metadata and external providers for artwork. Search terms go to the catalog and enabled sources. Likes stay in local app preferences. The engine stores accounts, sessions and search data under Application Support with iOS file protection and backup exclusion. Mini4K uses the system WebKit cookie store. Never put account files, session cookies, tokens, signing material or QR codes in this repository or issue reports.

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
