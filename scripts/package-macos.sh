#!/bin/sh
# Wraps a release binary in fitsview.app, so it can be started from the
# Finder, the Dock, Launchpad and Spotlight rather than only a terminal.
#
# The bundle is signed ad hoc, as the bare binary already is by the linker:
# enough for it to run, not enough for Gatekeeper to trust it without being
# told to. It does not claim FITS files. macOS hands a double-clicked file to
# an application as an Apple Event rather than on its command line, and
# receiving those would take unsafe code this project does not have; an
# application that offered to open FITS files and then ignored the one asked
# for would be worse than one that does not offer.
#
# Usage: scripts/package-macos.sh BINARY OUT_DIR
# Writes OUT_DIR/fitsview.app. Needs iconutil and codesign, which every Mac
# with the command line tools has.

set -eu

if [ $# -ne 2 ]; then
    echo "usage: $0 BINARY OUT_DIR" >&2
    exit 2
fi
binary=$1
out=$2

root=$(CDPATH= cd -- "$(dirname -- "$0")/.." && pwd)
version=$(sed -n 's/^version = "\(.*\)"/\1/p' "$root/crates/fitsview/Cargo.toml" | head -n 1)
if [ -z "$version" ]; then
    echo "could not read the version from crates/fitsview/Cargo.toml" >&2
    exit 1
fi

app="$out/fitsview.app"
rm -rf "$app"
mkdir -p "$app/Contents/MacOS" "$app/Contents/Resources"
cp "$binary" "$app/Contents/MacOS/fitsview"

work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
(cd "$root" && cargo run --quiet --release -p fitsview --example make-icon -- \
    iconset "$work/fitsview.iconset")
iconutil -c icns "$work/fitsview.iconset" -o "$app/Contents/Resources/fitsview.icns"

cat > "$app/Contents/Info.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>CFBundleDevelopmentRegion</key>
    <string>en</string>
    <key>CFBundleDisplayName</key>
    <string>fitsview</string>
    <key>CFBundleExecutable</key>
    <string>fitsview</string>
    <key>CFBundleIconFile</key>
    <string>fitsview</string>
    <key>CFBundleIdentifier</key>
    <string>io.github.dburman.fitsview</string>
    <key>CFBundleInfoDictionaryVersion</key>
    <string>6.0</string>
    <key>CFBundleName</key>
    <string>fitsview</string>
    <key>CFBundlePackageType</key>
    <string>APPL</string>
    <key>CFBundleShortVersionString</key>
    <string>$version</string>
    <key>CFBundleVersion</key>
    <string>$version</string>
    <key>LSApplicationCategoryType</key>
    <string>public.app-category.photography</string>
    <key>LSMinimumSystemVersion</key>
    <string>11.0</string>
    <key>NSHighResolutionCapable</key>
    <true/>
</dict>
</plist>
PLIST
plutil -lint -s "$app/Contents/Info.plist"

codesign --force --sign - "$app"
codesign --verify --strict "$app"
echo "$app"
