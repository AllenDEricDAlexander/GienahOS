#!/bin/bash
set -euo pipefail
app_source="$(cd "$(dirname "$0")" && pwd)"
repo="$(cd "$app_source/../../.." && pwd)"
build_dir="$repo/target/balance-mac-swift"
output="$repo/target/Gienah Balance.app"
mkdir -p "$build_dir"
swift build --configuration release --package-path "$app_source" --scratch-path "$build_dir"
binary_dir=$(swift build --show-bin-path --configuration release --package-path "$app_source" --scratch-path "$build_dir")
stage="$(mktemp -d "$repo/target/balance-app.XXXXXX")"
trap 'rm -rf "$stage"' EXIT
bundle="$stage/Gienah Balance.app"
mkdir -p "$bundle/Contents/MacOS" "$bundle/Contents/Resources" "$stage/AppIcon.iconset"
cp "$binary_dir/GienahBalance" "$bundle/Contents/MacOS/GienahBalance"
cp "$app_source/Info.plist" "$bundle/Contents/Info.plist"
swift "$app_source/icon.swift" "$stage/AppIcon.png"
for side in 16 32 128 256 512; do
    sips -z "$side" "$side" "$stage/AppIcon.png" --out "$stage/AppIcon.iconset/icon_${side}x${side}.png" >/dev/null
    sips -z "$((side*2))" "$((side*2))" "$stage/AppIcon.png" --out "$stage/AppIcon.iconset/icon_${side}x${side}@2x.png" >/dev/null
done
iconutil -c icns "$stage/AppIcon.iconset" -o "$bundle/Contents/Resources/AppIcon.icns"
codesign --force --sign - "$bundle"
codesign --verify --strict "$bundle"
rm -rf "$output"
mv "$bundle" "$output"
printf '%s\n' "$output"
