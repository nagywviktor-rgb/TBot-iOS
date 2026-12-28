#!/bin/bash
set -euo pipefail
app=Payload/TBot.app
mkdir -p "$app"
sdk="$(xcrun --sdk iphoneos --show-sdk-path)"
xcrun --sdk iphoneos swiftc -parse-as-library -swift-version 5 -O -whole-module-optimization \
  -target arm64-apple-ios26.0 -sdk "$sdk" -import-objc-header App/Engine.h App/*.swift \
  "${LIBRARY:-Engine/target/aarch64-apple-ios/release/libtbot_mobile.a}" \
  -framework Security -framework SystemConfiguration -framework Network -framework CoreFoundation \
  -framework Foundation -lc++ -lz -lresolv -liconv -o "$app/TBot"
cp App/Info.plist "$app/"
plutil -replace CFBundleVersion -string "${GITHUB_RUN_NUMBER:-1}" "$app/Info.plist"
plutil -lint "$app/Info.plist"
xcrun swift Icon.swift "$app"
codesign --force --sign - --timestamp=none "$app"
codesign --verify --strict "$app"
xcrun vtool -show-build "$app/TBot"
zip -qry TBot.ipa Payload
unzip -tq TBot.ipa
shasum -a 256 TBot.ipa
