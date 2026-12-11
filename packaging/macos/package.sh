#!/usr/bin/env bash
# Builds Platzwart for Apple Silicon and Intel, merges both into a universal
# binary and packs it as Platzwart.app into
# dist/Platzwart-<version>-macos-universal.dmg, plus its SHA-256 checksum.
# Runs on macOS with the Xcode Command Line Tools (lipo, sips, iconutil,
# codesign, hdiutil) – locally and in the release workflow.
#
#   packaging/macos/package.sh
#
# The app is only ad-hoc signed, not notarized: Gatekeeper asks on first
# start (right-click › Open).
set -euo pipefail

root="$(cd "$(dirname "$0")/../.." && pwd)"
cd "$root"

# The version is set once for all crates in [workspace.package].
version="$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -n 1)"
[ -n "$version" ] || { echo "No version found in Cargo.toml" >&2; exit 1; }

targets=(aarch64-apple-darwin x86_64-apple-darwin)
rustup target add "${targets[@]}"
for target in "${targets[@]}"; do
    cargo build --release --locked -p platzwart --target "$target"
done

name="Platzwart-$version-macos-universal"
dist="$root/dist"
work="$dist/work"
app="$work/Platzwart.app"
rm -rf "$work" "$dist/$name.dmg" "$dist/$name.dmg.sha256"
mkdir -p "$app/Contents/MacOS" "$app/Contents/Resources"

lipo -create -output "$app/Contents/MacOS/platzwart" \
    "target/aarch64-apple-darwin/release/platzwart" \
    "target/x86_64-apple-darwin/release/platzwart"
sed "s/@VERSION@/$version/g" packaging/macos/Info.plist > "$app/Contents/Info.plist"

# The icon from the 1024 px PNG (tools/make-icon renders it from the SVG).
iconset="$work/Platzwart.iconset"
mkdir -p "$iconset"
for size in 16 32 128 256 512; do
    sips -z "$size" "$size" assets/platzwart-1024.png --out "$iconset/icon_${size}x${size}.png" > /dev/null
    double=$((size * 2))
    sips -z "$double" "$double" assets/platzwart-1024.png --out "$iconset/icon_${size}x${size}@2x.png" > /dev/null
done
iconutil -c icns "$iconset" -o "$app/Contents/Resources/Platzwart.icns"
rm -rf "$iconset"

# Ad-hoc signature: Apple Silicon does not run unsigned code.
codesign --force --deep --sign - "$app"

# The disk image: the app and a link to Applications to drag it onto.
stage="$work/dmg"
mkdir -p "$stage"
cp -R "$app" "$stage/"
ln -s /Applications "$stage/Applications"
# The crates built in and their licenses, fresh from Cargo.lock.
cargo run --quiet --locked --manifest-path tools/notices/Cargo.toml
cp README.md CHANGELOG.md LICENSE-MIT LICENSE-APACHE THIRD-PARTY-NOTICES.txt "$stage/"
# Left to itself hdiutil guesses the image's size from the folder and is
# sometimes short ("create failed - No space left on device"): the
# folder's size, a fifth more and 20 MB on top. What the disk has left,
# should it be the disk after all.
stage_mb=$(( $(du -sk "$stage" | cut -f1) / 1024 ))
df -h "$dist" | tail -n 1
hdiutil create -volname "Platzwart $version" -srcfolder "$stage" -size "$(( stage_mb + stage_mb / 5 + 20 ))m" \
    -ov -format UDZO "$dist/$name.dmg" > /dev/null
rm -rf "$work"

(cd "$dist" && shasum -a 256 "$name.dmg" > "$name.dmg.sha256")
echo "$dist/$name.dmg"
cat "$dist/$name.dmg.sha256"
