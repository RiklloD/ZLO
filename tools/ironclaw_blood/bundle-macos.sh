#!/bin/bash
# Builds ZLO's Blood desktop app as "ZLO Blood.app" for Apple silicon, beside the Rune app and never in
# its place: another name, another bundle id, its own tokens in the Keychain. Both talk to the same
# engine and share prefs.json.
#
#   ./bundle-macos.sh              build/ZLO Blood.app, nothing else is touched
#   ./bundle-macos.sh --install    and copy it to ~/Applications
#   ./bundle-macos.sh --to DIR     and copy it to that folder instead
#   ./bundle-macos.sh --remove     take the copy in ~/Applications away again
#
#   ./bundle-macos.sh --light ..   without an engine: such an app only works on other computers
#
# The engine inside, Contents/MacOS/zlo-backend as in the Rune app, is a copy of ZLO_BACKEND=/path/to/zlo, or
# else of the installed ZLO.app's, which is only read.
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

engine=${ZLO_BACKEND:-$HOME/Applications/ZLO.app/Contents/MacOS/zlo-backend}
[ "${1:-}" != --light ] || { engine=; shift; }
# One of these and nothing after it: an ignored `--to` would install where nobody asked for it.
[ $# -le 1 ] || [ "$1 $#" = "--to 2" ] || { echo "too many options: $*" >&2; exit 2; }
case "${1:-}" in
  "") ;;
  --install) install=1 ;;
  --to)
    case "${2:-}" in /*) ;; *) echo "--to needs an absolute folder" >&2; exit 2 ;; esac
    install=1; dest="${2%/}/$name.app" ;;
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
if [ -n "$engine" ]; then
  [ -f "$engine" ] || { echo "no engine at $engine: set ZLO_BACKEND, or build with --light" >&2; exit 1; }
  cp -c "$engine" "$new/Contents/MacOS/zlo-backend" 2>/dev/null || cp "$engine" "$new/Contents/MacOS/zlo-backend"
fi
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
    <key>NSMicrophoneUsageDescription</key>
    <string>ZLO listens while you dictate, talk to it, or (if you turn it on) for its wake word.</string>
    <key>NSSpeechRecognitionUsageDescription</key>
    <string>ZLO turns your speech into text on this Mac so you can dictate messages.</string>
    <key>NSDesktopFolderUsageDescription</key>
    <string>ZLO’s agents want to work with files in your Desktop. To share only one folder instead, choose Don’t Allow and add it in ZLO Settings → Permissions → Folders on this Mac.</string>
    <key>NSDocumentsFolderUsageDescription</key>
    <string>ZLO’s agents want to work with files in your Documents folder. To share only one folder instead, choose Don’t Allow and add it in ZLO Settings → Permissions → Folders on this Mac.</string>
    <key>NSDownloadsFolderUsageDescription</key>
    <string>ZLO’s agents want to work with files in your Downloads folder. To share only one folder instead, choose Don’t Allow and add it in ZLO Settings → Permissions → Folders on this Mac.</string>
    <key>NSRemovableVolumesUsageDescription</key>
    <string>ZLO’s agents want to work with files in this drive. To share only one folder instead, choose Don’t Allow and add it in ZLO Settings → Permissions → Folders on this Mac.</string>
    <key>NSAppleEventsUsageDescription</key>
    <string>ZLO’s computer use asks an app to do something through its scripting interface (for example, to save a document) when you let an agent use your apps.</string>
    <key>NSScreenCaptureUsageDescription</key>
    <string>ZLO’s computer use takes pictures of the windows an agent works in, so it can see them and so you can watch it.</string>
    <key>NSNetworkVolumesUsageDescription</key>
    <string>ZLO’s agents want to work with files in this network drive. To share only one folder instead, choose Don’t Allow and add it in ZLO Settings → Permissions → Folders on this Mac.</string>
</dict>
</plist>
PLIST
plutil -lint "$new/Contents/Info.plist" >/dev/null
# Inside out: the engine first, under the name the Rune app gives it, the outer seal last.
[ ! -f "$new/Contents/MacOS/zlo-backend" ] ||
  codesign --force --sign "${IRONCLAW_SIGN_IDENTITY:--}" --timestamp=none --identifier com.numoh.backend "$new/Contents/MacOS/zlo-backend" 2>/dev/null
codesign --force --sign "${IRONCLAW_SIGN_IDENTITY:--}" --timestamp=none "$new" 2>/dev/null
codesign --verify --deep --strict "$new"

rm -rf "$app"
mv "$new" "$app"
# One picture from the finished app: everything it needs is inside, and Metal has compiled the garden's
# shader before the first launch pays for that.
env -u ZLO_ASSETS "$app/Contents/MacOS/zlo-blood" --scene mission-now --snap "$stage/first.png" >"$stage/first.log" 2>&1 && [ -s "$stage/first.png" ] ||
  { cat "$stage/first.log" >&2; echo "the finished app draws nothing" >&2; exit 1; }
echo "Built $PWD/$app ($version, macOS ${oldest:-14.0} or newer, $(du -sh "$app" | cut -f1 | tr -d ' '))"
[ -n "$install" ] || exit 0

pgrep -qf "$dest/Contents/MacOS/zlo-blood" && { echo "$name is running; quit it first" >&2; exit 1; }
mkdir -p "$(dirname "$dest")"
rm -rf "$dest"
cp -Rc "$app" "$dest" 2>/dev/null || cp -R "$app" "$dest"
echo "Installed $dest"
