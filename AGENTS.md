# TBot iOS

This project has its own Git history, separate from desktop TBot.

When asked to "save" or "save it", review changes, run checks, and commit only intended project files. Run `save.ps1` from the repository to update and verify both GitHub and the external drive, even when the working tree was already clean. Report any missing destination. Keep personal settings, credentials, device data and build artifacts out of source control.

Run project tests and compilation on GitHub Actions cloud Macs. Keep tests and compilation off the local PC unless the user explicitly requests a local run. This also applies to checks before saving. Local Git operations, workflow dispatch and monitoring, artifact verification and phone transfers are fine.

For iPhone builds use `gh workflow run iphone.yml --ref main` with the default `auto` runner. It prefers Apple silicon (`macos-26`) and requests Intel (`macos-26-intel`) if the Mac job is still queued after 60 seconds. If the workflow switches, follow the new Intel run for the same commit and use its build number and IPA. Never switch runners to hide a test or compilation failure. Override the runner only when explicitly requested.

After each iPhone transfer, keep only the latest TBot IPA in SideStore's Documents folder. Use the build number to identify the newest version. Read the new IPA back from the phone and compare it byte for byte with the local build before deleting older TBot IPAs or duplicate copies. If verification fails or a newer build is already present, preserve the existing files and report it. Leave unrelated files untouched and confirm that exactly one TBot IPA remains.

Saved account credentials (usernames, passwords, API keys, and tokens) stay stored privately on the device (never in source control) and must always be displayed filled in and visible in plain text inside Settings; do not blank or mask them in future updates.
