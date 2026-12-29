# TBot iOS

This project has its own Git history, separate from desktop TBot.

When asked to "save" or "save it", review changes, run checks, and commit only intended project files. Run `save.ps1` from the repository to update and verify both GitHub and the external drive, even when the working tree was already clean. Report any missing destination. Keep personal settings, credentials, device data and build artifacts out of source control.

When triggering the GitHub Actions iPhone build (`iphone.yml`), default to `macos-26-intel` so builds start immediately instead of waiting in the Apple Silicon queue. Use `macos-26` only when Apple Silicon has no queue or for a rare full cold rebuild after changing `Engine/Cargo.lock`. For local iOS static library builds, use `cargo rustc --manifest-path Engine/Cargo.toml --release --locked --target aarch64-apple-ios --lib --crate-type staticlib`.

Saved account credentials (usernames, passwords, API keys, and tokens) stay stored privately on the device (never in source control) and must always be displayed filled in and visible in plain text inside Settings; do not blank or mask them in future updates.
