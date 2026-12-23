#!/bin/bash
# Builds ZLO's Blood desktop app as "ZLO Blood.app" for Apple silicon, beside the Rune app and never in
# its place: another name, another bundle id, its own tokens in the Keychain. Both talk to the same
# engine and share prefs.json.
#
#   ./bundle-macos.sh              build/ZLO Blood.app, nothing else is touched
#   ./bundle-macos.sh --install    and copy it to ~/Applications
#   ./bundle-macos.sh --remove     take that copy away again
#
# Signed ad hoc, or with IRONCLAW_SIGN_IDENTITY when it is set. An ad-hoc signature is new with every
# build, so macOS then asks again before the app reads a computer's token from the Keychain, and keeps
# no permission given to an earlier build.
#
# Needs ./bootstrap.sh --install once, and the Xcode command line tools.
set -euo pipefail
cd "$(dirname "$0")"

name="ZLO Blood"
id=com.numoh.desktop.blood
app="build/$name.app"
dest="$HOME/Applications/$name.app"
install=

case "${1:-}" in
  "") ;;
  --install) install=1 ;;
  --remove)
    rm -rf "$dest"
    echo "Removed $dest. The Rune app, the engine and all data are untouched."
    exit 0 ;;
  *) echo "unknown option: $1" >&2; exit 2 ;;
esac
[ "$(uname -sm)" = "Darwin arm64" ] || { echo "bundle-macos.sh is for macOS on Apple silicon" >&2; exit 2; }

./bootstrap.sh
export PATH="$HOME/.local/blood-0.0.19:$HOME/.local/blood:$PATH"
blood build zlo.main -o build/zlo
version=$(sed -n 's/^ *version: "\(.*\)"$/\1/p' app/package.blood | head -1)
[ -n "$version" ] || { echo "app/package.blood names no version" >&2; exit 1; }
# The oldest system the program runs on is the one its linker wrote into it.
oldest=$(otool -l build/zlo | awk '$1 == "minos" { print $2; exit }')

stage=$(mktemp -d)
trap 'rm -rf "$stage"' EXIT
new="$stage/$name.app"
mkdir -p "$new/Contents/MacOS" "$new/Contents/Resources/assets"
install -m 0755 build/zlo "$new/Contents/MacOS/zlo-blood"
cp -R assets/fonts assets/icons assets/logos assets/shaders assets/icon.svg assets/icon.png "$new/Contents/Resources/assets/"
cp vendor/blood/LICENSE "$new/Contents/Resources/LICENSE-blood"
cp vendor/blood/THIRD-PARTY-NOTICES.md "$new/Contents/Resources/THIRD-PARTY-NOTICES-blood.md"

# Every size macOS asks for, from the 1024 px icon.
mkdir "$stage/AppIcon.iconset"
for size in 16 32 128 256 512; do
  sips -z $size $size assets/icon.png --out "$stage/AppIcon.iconset/icon_${size}x${size}.png" >/dev/null
  sips -z $((size * 2)) $((size * 2)) assets/icon.png --out "$stage/AppIcon.iconset/icon_${size}x${size}@2x.png" >/dev/null
done
iconutil -c icns "$stage/AppIcon.iconset" -o "$new/Contents/Resources/AppIcon.icns"

cat > "$new/Contents/Info.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>CFBundleName</key>
    <string>$name</string>
    <key>CFBundleDisplayName</key>
    <string>$name</string>
    <key>CFBundleIdentifier</key>
    <string>$id</string>
    <key>CFBundleExecutable</key>
    <string>zlo-blood</string>
    <key>CFBundleIconFile</key>
    <string>AppIcon</string>
    <key>CFBundlePackageType</key>
    <string>APPL</string>
    <key>CFBundleShortVersionString</key>
    <string>$version</string>
    <key>CFBundleVersion</key>
    <string>$version</string>
    <key>LSMinimumSystemVersion</key>
    <string>${oldest:-14.0}</string>
    <key>LSApplicationCategoryType</key>
    <string>public.app-category.productivity</string>
    <key>NSHighResolutionCapable</key>
    <true/>
    <key>NSLocalNetworkUsageDescription</key>
    <string>ZLO connects to your other computers that run it on this network.</string>
    <key>NSDesktopFolderUsageDescription</key>
    <string>ZLO’s agents want to work with files in your Desktop.</string>
    <key>NSDocumentsFolderUsageDescription</key>
    <string>ZLO’s agents want to work with files in your Documents folder.</string>
    <key>NSDownloadsFolderUsageDescription</key>
    <string>ZLO’s agents want to work with files in your Downloads folder.</string>
    <key>NSRemovableVolumesUsageDescription</key>
    <string>ZLO’s agents want to work with files in this drive.</string>
    <key>NSNetworkVolumesUsageDescription</key>
    <string>ZLO’s agents want to work with files in this network drive.</string>
</dict>
</plist>
PLIST
plutil -lint "$new/Contents/Info.plist" >/dev/null
codesign --force --sign "${IRONCLAW_SIGN_IDENTITY:--}" --timestamp=none "$new" 2>/dev/null
codesign --verify --deep --strict "$new"

rm -rf "$app"
mv "$new" "$app"
echo "Built $PWD/$app ($version, macOS ${oldest:-14.0} or newer, $(du -sh "$app" | cut -f1 | tr -d ' '))"
[ -n "$install" ] || exit 0

pgrep -qf "$dest/Contents/MacOS/zlo-blood" && { echo "$name is running; quit it first" >&2; exit 1; }
mkdir -p "$HOME/Applications"
rm -rf "$dest"
cp -Rc "$app" "$dest" 2>/dev/null || cp -R "$app" "$dest"
echo "Installed $dest"
