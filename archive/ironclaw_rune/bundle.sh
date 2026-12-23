#!/bin/sh
# Build ZLO (the Rune app and backend) and install it to ~/Applications.
#
#   ZLO.app/Contents/MacOS/zlo                        the window (Rune)
#   ZLO.app/Contents/MacOS/zlo-backend                IronClaw, started by zlo
#
# Computer use is a plugin: Settings → Plugins → Computer Use lists the
# engines ZLO offers (crates/lanes/ironclaw_computer_use/engines/) and
# Install downloads the chosen engine's pinned package into
# <ZLO_HOME>/plugins/computer-use; it is on at once, no restart.
# ZLO_ENGINE_PACKAGE=/path/to/package (a folder with zlo-engine.json, see
# crates/lanes/ironclaw_computer_use/ENGINE_PACKAGE.md) still bundles a local
# engine as Contents/Helpers/computer-use-engine (it is then built in and
# wins over the plugin). ZLO_ENGINE_APP is no longer read.
#
# Bundle id com.numoh.desktop, unchanged since the first release, so macOS
# keeps the permissions (microphone, speech, Accessibility, Screen
# Recording), notification settings, defaults and the login item
# (LaunchAgent com.numoh.desktop, app/src/login_item.rs) already granted to
# ZLO. Installing replaces any earlier ZLO.app.
# zlo-backend keeps the identifier com.numoh.backend, which the keychain
# item trusts.
#
# Signing: IRONCLAW_SIGN_IDENTITY, else the first "Apple Development"
# identity; ZLO_ALLOW_ADHOC=1 allows ad-hoc signing when there is none
# (`zlo update` passes it on when the installed app is signed ad-hoc).
#
# ZLO_INSTALL_DEST=/path/ZLO.app installs there instead of
# ~/Applications/ZLO.app (`zlo update` passes the bundle it updates, so a
# moved app is rebuilt where it is).
#
# The backend is built from this repo (build --release --locked
# -p ironclaw --bin zlo: the package keeps its IronClaw name, the binary is
# `zlo`) unless ZLO_BACKEND=/path/to/zlo names a binary to copy (for example
# ~/Applications/ZLO.app/Contents/MacOS/zlo-backend). It is built without the
# web SPA (SKIP_FRONTEND_BUILD=1): the window is the Rune app, and skipping
# the SPA keeps Node and pnpm out of the build.
#
# ZLO_BUILD_TOOL=auto (default) uses Forge locally when its backend is ready,
# otherwise Cargo. Use forge to require it, or cargo to bypass it. CI keeps
# Cargo in auto mode. The build tool is never installed automatically.
#
# Both builds follow CARGO_TARGET_DIR when it is set (made absolute from where
# the script was started); ZLO.app itself is always written to
# tools/ironclaw_rune/target/, where `zlo update` looks for it.
#
#   sh tools/ironclaw_rune/bundle.sh              build, install, reopen if it was open
#   sh tools/ironclaw_rune/bundle.sh --no-install build only (tools/ironclaw_rune/target/ZLO.app)
#   sh tools/ironclaw_rune/bundle.sh --light      ZLO Light.app: the window only
#
# Light (--light, or ZLO_LIGHT=1; combines with --no-install): no
# zlo-backend and no computer-use engine inside, so ZLO runs app-only and
# works on other computers (paired over Tailscale or SSH). ZLO notices the
# missing zlo-backend at runtime (app/src/service.rs `light_bundle`); there
# is no cargo feature. It is its own app, "ZLO Light.app" with bundle id
# com.numoh.desktop.light, so it never replaces the full ZLO.app.
set -eu

light="${ZLO_LIGHT:-}"
install=1
for arg in "$@"; do
  case "$arg" in
    --light) light=1 ;;
    --no-install) install= ;;
    *) echo "unknown option: $arg (use --light, --no-install)" >&2; exit 2 ;;
  esac
done

BUNDLE_ID=com.numoh.desktop
NAME=ZLO
EXE=zlo
if [ -n "$light" ]; then
  BUNDLE_ID=com.numoh.desktop.light
  NAME="ZLO Light"
fi

here=$(cd "$(dirname "$0")" && pwd)
repo=$(cd "$here/../.." && pwd)
icon_src="$here/app/assets/icon.png"
app="$here/target/$NAME.app"
dest="${ZLO_INSTALL_DEST:-$HOME/Applications/$NAME.app}"
case "$dest" in
  /*.app) dest=${dest%/} ;;
  *) echo "ZLO_INSTALL_DEST must be an absolute path to a .app (got $dest)" >&2; exit 2 ;;
esac
engine_name="computer-use-engine"

# Forge's backend is tied to an exact rustc. Keep the Cargo/CI toolchain pin
# unchanged and use the tested patch release only on the Forge path.
forge_toolchain=1.100.1
forge_ready() {
  command -v forge >/dev/null 2>&1 &&
    forge_cargo=$(rustup which --toolchain "$forge_toolchain" cargo) &&
    forge_rustc=$(rustup which --toolchain "$forge_toolchain" rustc) &&
    RUSTUP_TOOLCHAIN="$forge_toolchain" FORGE_CARGO="$forge_cargo" \
      FORGE_RUSTC="$forge_rustc" forge doctor
}

build_tool=cargo
case "${ZLO_BUILD_TOOL:-auto}" in
  auto)
    case "${CI:-}:${GITHUB_ACTIONS:-}" in
      true:*|1:*|*:true|*:1) ;;
      *) if forge_ready >/dev/null 2>&1; then build_tool=forge; fi ;;
    esac
    ;;
  cargo) ;;
  forge)
    if ! forge_ready; then
      echo "Forge needs a working backend for Rust $forge_toolchain. Run forge setup, or set ZLO_BUILD_TOOL=cargo." >&2
      exit 1
    fi
    build_tool=forge
    ;;
  *) echo "ZLO_BUILD_TOOL must be auto, forge, or cargo" >&2; exit 2 ;;
esac
echo "Building ZLO with $build_tool"

# Invoked inside each workspace's subshell so exec preserves status and
# background-process handling. A compile failure is never retried with Cargo.
run_build() {
  if [ "$build_tool" = forge ]; then
    export RUSTUP_TOOLCHAIN="$forge_toolchain" FORGE_CARGO="$forge_cargo" FORGE_RUSTC="$forge_rustc"
    exec forge build "$@"
  fi
  exec cargo build "$@"
}

# The app is its own workspace; both follow CARGO_TARGET_DIR when it is set.
# Cargo reads a relative one from each build's own folder, so it is made
# absolute here (from where the script was started) and split into separate
# subdirs so backend and app builds run in parallel without locking or
# overwriting each other's `release/zlo`.
if [ -n "${CARGO_TARGET_DIR:-}" ]; then
  mkdir -p "$CARGO_TARGET_DIR"
  shared_target=$(cd "$CARGO_TARGET_DIR" && pwd)
  app_target="$shared_target/app"
  backend_target="$shared_target/backend"
else
  app_target="$here/target"
  backend_target="$repo/target"
fi

stage=$(mktemp -d)
backend_pid=
cleanup() {
  if [ -n "$backend_pid" ]; then
    # Forge does not pass a stop on to the cargo it runs, which would build on
    # and hold the lock.
    pkill -TERM -P "$backend_pid" 2>/dev/null || true
    kill "$backend_pid" 2>/dev/null || true
    wait "$backend_pid" 2>/dev/null || true
  fi
  rm -rf "$stage"
}
trap cleanup EXIT
trap 'exit 1' HUP INT TERM

copy_fast() {
  cp -c "$1" "$2" 2>/dev/null || cp "$1" "$2"
}

backend="${ZLO_BACKEND:-}"
if [ -z "$light" ]; then
  if [ -z "$backend" ]; then
    (
      cd "$repo" && SKIP_FRONTEND_BUILD=1 CARGO_TARGET_DIR="$backend_target" \
        run_build --release --locked -p ironclaw --bin zlo
    ) >"$stage/backend.log" 2>&1 &
    backend_pid=$!
  else
    [ -f "$backend" ] || { echo "no backend binary at $backend" >&2; exit 1; }
    # Stage before `rm -rf "$app"` in case ZLO_BACKEND points inside the old $app.
    copy_fast "$backend" "$stage/zlo-backend"
    backend="$stage/zlo-backend"
  fi
fi

(cd "$here" && CARGO_TARGET_DIR="$app_target" run_build --release --locked -p ironclaw_rune)

if [ -n "$backend_pid" ]; then
  backend_rc=0
  wait "$backend_pid" || backend_rc=$?
  backend_pid=
  cat "$stage/backend.log"
  [ "$backend_rc" -eq 0 ] || exit "$backend_rc"
  backend="$backend_target/release/zlo"
  [ -f "$backend" ] || { echo "no backend binary at $backend" >&2; exit 1; }
fi

cd "$here"
version=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)

rm -rf "$app"
mkdir -p "$app/Contents/MacOS" "$app/Contents/Resources"
copy_fast "$app_target/release/$EXE" "$app/Contents/MacOS/$EXE"
if [ -z "$light" ]; then
  copy_fast "$backend" "$app/Contents/MacOS/zlo-backend"
fi

# Engine: only a local build is bundled; otherwise the Computer Use plugin
# installs the release at runtime. The backend starts it, so a Light bundle
# has none.
if [ -n "${ZLO_ENGINE_APP:-}" ]; then
  echo "ZLO_ENGINE_APP is no longer read: set ZLO_ENGINE_PACKAGE to an engine package folder" >&2
  exit 2
fi
if [ -z "$light" ] && [ -n "${ZLO_ENGINE_PACKAGE:-}" ]; then
  [ -f "$ZLO_ENGINE_PACKAGE/zlo-engine.json" ] || {
    echo "ZLO_ENGINE_PACKAGE has no zlo-engine.json" >&2; exit 2; }
  mkdir -p "$app/Contents/Helpers"
  cp -R "$ZLO_ENGINE_PACKAGE" "$app/Contents/Helpers/$engine_name"
fi

# Icon: every size macOS asks for, scaled from the 1024 px app icon.
# Cached beside the build artifacts so rebuilds skip sips + iconutil when
# icon.png has not changed.
cached_icns="$app_target/AppIcon.icns"
if [ ! -f "$cached_icns" ] || [ "$icon_src" -nt "$cached_icns" ]; then
  iconset="$stage/AppIcon.iconset"
  mkdir -p "$iconset"
  for size in 16 32 128 256 512; do
    sips -z $size $size "$icon_src" --out "$iconset/icon_${size}x${size}.png" >/dev/null
    double=$((size * 2))
    sips -z $double $double "$icon_src" --out "$iconset/icon_${size}x${size}@2x.png" >/dev/null
  done
  iconutil -c icns "$iconset" -o "$stage/AppIcon.icns"
  mkdir -p "$app_target"
  mv -f "$stage/AppIcon.icns" "$cached_icns"
fi
copy_fast "$cached_icns" "$app/Contents/Resources/AppIcon.icns"

cat > "$app/Contents/Info.plist" <<EOF
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>CFBundleName</key>
    <string>$NAME</string>
    <key>CFBundleDisplayName</key>
    <string>$NAME</string>
    <key>CFBundleIdentifier</key>
    <string>$BUNDLE_ID</string>
    <key>CFBundleExecutable</key>
    <string>$EXE</string>
    <key>CFBundleIconFile</key>
    <string>AppIcon</string>
    <key>CFBundlePackageType</key>
    <string>APPL</string>
    <key>CFBundleShortVersionString</key>
    <string>$version</string>
    <key>CFBundleVersion</key>
    <string>$version</string>
    <key>LSMinimumSystemVersion</key>
    <string>13.0</string>
    <key>LSApplicationCategoryType</key>
    <string>public.app-category.productivity</string>
    <key>NSHighResolutionCapable</key>
    <true/>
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
EOF
plutil -lint "$app/Contents/Info.plist" >/dev/null

identity="${IRONCLAW_SIGN_IDENTITY:-$(security find-identity -v -p codesigning 2>/dev/null | awk '/Apple Development/{print $2; exit}')}"
if [ -z "$identity" ]; then
  [ -n "${ZLO_ALLOW_ADHOC:-}" ] || {
    echo "no Apple Development identity: ad-hoc signing resets macOS permissions and the keychain trust on every rebuild. Set ZLO_ALLOW_ADHOC=1 to build anyway." >&2
    exit 1; }
  echo "warning: ZLO_ALLOW_ADHOC set, signing ad-hoc" >&2
fi
# Inside out: nested code first, the outer seal last.
if [ -z "$light" ]; then
  codesign --force --sign "${identity:--}" --timestamp=none --identifier com.numoh.backend \
    "$app/Contents/MacOS/zlo-backend"
fi
codesign --force --sign "${identity:--}" --timestamp=none "$app"
codesign --verify --deep --strict "$app"
# Clears macOS's first-launch code check and compiles the Metal pipelines now,
# so the restart into this build doesn't pay for them (exits within 3 s).
"$app/Contents/MacOS/$EXE" --stage-warm >/dev/null 2>&1 || true
echo "Built $app ($version)"

[ -z "$install" ] && exit 0

# Quit the ZLO that runs from $dest, replace it, reopen it if it was open.
sh "$here/install_app.sh" "$app" "$dest"
