#!/bin/bash
set -euo pipefail
app=Payload/TBot.app
mkdir -p "$app"
sdk="$(xcrun --sdk iphoneos --show-sdk-path)"
jobs="$(sysctl -n hw.ncpu 2>/dev/null || echo 4)"
xcrun --sdk iphoneos swiftc -parse-as-library -swift-version 5 -O -whole-module-optimization \
  -num-threads "$jobs" \
  -target arm64-apple-ios26.0 -sdk "$sdk" -import-objc-header App/Engine.h App/*.swift \
  "${LIBRARY:-Engine/target/aarch64-apple-ios/release/libtbot_mobile.a}" \
  -framework Security -framework SystemConfiguration -framework Network -framework CoreFoundation \
  -framework Foundation -lc++ -lz -lresolv -liconv -o "$app/TBot"
cp App/Info.plist "$app/"
if [[ -n "${GITHUB_RUN_NUMBER:-}" ]]; then
  plutil -replace CFBundleVersion -string "$GITHUB_RUN_NUMBER" "$app/Info.plist"
fi
plutil -lint "$app/Info.plist"
cp App/AppIcon60x60@2x.png App/AppIcon60x60@3x.png "$app/"
codesign --force --sign - --timestamp=none "$app"
codesign --verify --strict "$app"
xcrun vtool -show-build "$app/TBot"
zip -1 -qry TBot.ipa Payload
unzip -tq TBot.ipa
shasum -a 256 TBot.ipa
