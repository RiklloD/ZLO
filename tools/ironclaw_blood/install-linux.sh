#!/bin/sh
# Builds ZLO (the window and the backend) on Linux and installs it for this
# user: the Linux counterpart of bundle.sh.
#
#   ~/.local/share/zlo/app/zlo           the window, with its assets/ beside it
#   ~/.local/share/zlo/app/zlo-backend   IronClaw, started by the window
#   ~/.local/bin/zlo-desktop             link to the window, for a terminal
#   ~/.local/share/applications/zlo.desktop and its icon, for the app menu
#
# ~/.zlo/bin/zlo (the `zlo` CLI: `zlo update`, `zlo pair`, `zlo remote ...`)
# becomes a link to the backend, as on macOS, unless something is there.
#
#   sh tools/ironclaw_blood/install-linux.sh              build and install
#   sh tools/ironclaw_blood/install-linux.sh --light      the window only, for a
#                                                         backend on another computer
#   sh tools/ironclaw_blood/install-linux.sh --stage DIR  build the window only and lay
#                                                         its files out in DIR: what
#                                                         `zlo update` then installs
#
# Light installs to ~/.local/share/zlo/light/ with a `zlo-light` mark beside
# the program and no zlo-backend: such an app only works on other computers
# (app/engine/finding.blood, `is_light`).
#
# Needs Rust (rustup), clang, lld, curl, python3, pkg-config and the headers
# checked below. The Blood compiler and wgpu-native are downloaded by
# bootstrap.sh into ~/.local/blood-<version>/ when they are missing.
# Optional at run time: xdg-utils (open files and links), a terminal emulator.
set -eu

light= stage_to=
while [ $# -gt 0 ]; do
  case "$1" in
    --light) light=1 ;;
    --stage)
      stage_to=${2:-}
      case "$stage_to" in /*) ;; *) echo "--stage needs an absolute folder" >&2; exit 2 ;; esac
      shift ;;
    *) echo "unknown option: $1 (use --light or --stage DIR)" >&2; exit 2 ;;
  esac
  shift
done
[ "$(uname -s)" = Linux ] || { echo "install-linux.sh is for Linux; on macOS use bundle.sh" >&2; exit 2; }

# Checked before any build: the `ui` package leaves out what it finds no
# headers for, so without this the window would build and then not open.
# One line each: pkg-config module, Debian/Ubuntu, Fedora, Arch package.
native_libs='wayland-client libwayland-dev wayland-devel wayland
xkbcommon libxkbcommon-dev libxkbcommon-devel libxkbcommon
xcb libxcb1-dev libxcb-devel libxcb
xcb-randr libxcb-randr0-dev libxcb-devel libxcb
harfbuzz libharfbuzz-dev harfbuzz-devel harfbuzz
fontconfig libfontconfig-dev fontconfig-devel fontconfig
freetype2 libfreetype-dev freetype-devel freetype2
dbus-1 libdbus-1-dev dbus-devel dbus'
missing='' apt_pkgs='' dnf_pkgs='' pacman_pkgs=''
need() { # name, Debian/Ubuntu, Fedora, Arch package
  missing="$missing $1" apt_pkgs="$apt_pkgs $2" dnf_pkgs="$dnf_pkgs $3" pacman_pkgs="$pacman_pkgs $4"
}
command -v clang >/dev/null 2>&1 || need clang clang clang clang
command -v ld.lld >/dev/null 2>&1 || need lld lld lld lld
have_pkg_config=1
command -v pkg-config >/dev/null 2>&1 || { have_pkg_config=; need pkg-config pkg-config pkgconf-pkg-config pkgconf; }
while read -r mod deb rpm arch; do
  if [ -z "$have_pkg_config" ] || ! pkg-config --exists "$mod"; then need "$mod" "$deb" "$rpm" "$arch"; fi
done <<LIBS
$native_libs
LIBS
if [ -n "$missing" ]; then
  {
    echo "Missing for the build:$missing"
    echo "Install them, then run this script again:"
    echo "  Debian/Ubuntu: sudo apt install$apt_pkgs"
    echo "  Fedora:        sudo dnf install$dnf_pkgs"
    echo "  Arch:          sudo pacman -S$pacman_pkgs"
  } >&2
  exit 1
fi

here=$(cd "$(dirname "$0")" && pwd)
repo=$(cd "$here/../.." && pwd)
stage=$(mktemp -d)
backend_pid=
cleanup() {
  if [ -n "$backend_pid" ]; then
    pkill -TERM -P "$backend_pid" 2>/dev/null || true
    kill "$backend_pid" 2>/dev/null || true
    wait "$backend_pid" 2>/dev/null || true
  fi
  rm -rf "$stage"
}
trap cleanup EXIT
trap 'exit 1' HUP INT TERM

if [ -z "$light" ] && [ -z "$stage_to" ]; then
  # Cargo reads a relative CARGO_TARGET_DIR from the build's own folder, so it
  # is made absolute here, from where the script was started.
  backend_target="$repo/target"
  if [ -n "${CARGO_TARGET_DIR:-}" ]; then
    mkdir -p "$CARGO_TARGET_DIR"
    backend_target=$(cd "$CARGO_TARGET_DIR" && pwd)
  fi
  echo "Building the backend and the window side by side…"
  (
    cd "$repo" && SKIP_FRONTEND_BUILD=1 CARGO_TARGET_DIR="$backend_target" \
      exec cargo build --release --locked -p ironclaw --bin zlo
  ) >"$stage/backend.log" 2>&1 &
  backend_pid=$!
else
  echo "Building the window…"
fi

cd "$here"
./bootstrap.sh --install
PATH="$HOME/.local/blood:$HOME/.local/blood-$(sed -n 's/^BLOOD_VERSION=//p' bootstrap.sh):$PATH"
# Four compiler jobs by default: uncapped parallelism on a many-core host can
# exceed 12 GB, whereas four keeps `zlo.main` near 11 GB.
BLOOD_JOBS=${BLOOD_JOBS:-4} blood build zlo.main -o build/zlo
# What earlier versions left in the compiler's store: one build is 2 GB.
blood cache prune --max-gb 5 >/dev/null || true

app="$stage/app"
mkdir -p "$app/assets"
install -m 0755 build/zlo "$app/zlo"
cp -R assets/fonts assets/icons assets/logos assets/shaders assets/icon.svg assets/icon.png "$app/assets/"
cp vendor/blood/LICENSE "$app/LICENSE-blood"
cp vendor/blood/THIRD-PARTY-NOTICES.md "$app/THIRD-PARTY-NOTICES-blood.md"
# One picture from the finished app: a program that lacks a library or an
# asset is found here, not when the person opens it.
"$app/zlo" --scene mission-now --snap "$stage/first.png" >"$stage/first.log" 2>&1 && [ -s "$stage/first.png" ] ||
  { cat "$stage/first.log" >&2; echo "the finished window draws nothing" >&2; exit 1; }

if [ -n "$stage_to" ]; then
  mkdir -p "$stage_to"
  cp -R "$app/." "$stage_to/"
  echo "Built the window in $stage_to"
  exit 0
fi

if [ -n "$backend_pid" ]; then
  backend_rc=0
  wait "$backend_pid" || backend_rc=$?
  backend_pid=
  cat "$stage/backend.log"
  [ "$backend_rc" -eq 0 ] || exit "$backend_rc"
  install -m 0755 "$backend_target/release/zlo" "$app/zlo-backend"
else
  : > "$app/zlo-light"
fi

share="${XDG_DATA_HOME:-$HOME/.local/share}"
if [ -n "$light" ]; then
  dest="$share/zlo/light" name="ZLO Light" entry=zlo-light
else
  dest="$share/zlo/app" name="ZLO" entry=zlo
fi

# Every file takes its place by a rename, the window last: a running copy
# keeps its open files, sees that its program was replaced and reopens itself
# (app/updates/relaunch.blood). `zlo update` does the same (install_linux_app
# in crates/app/ironclaw_cli/src/commands/update/job.rs).
mkdir -p "$dest"
put() { mkdir -p "$dest/$(dirname "$1")"; cp -p "$app/$1" "$dest/$1.new"; mv -f "$dest/$1.new" "$dest/$1"; }
(cd "$app" && find . -type f ! -name zlo ! -name zlo-backend) | while IFS= read -r file; do put "$file"; done
(cd "$dest/assets" && find . -type f) | while IFS= read -r file; do
  [ -e "$app/assets/$file" ] || rm -f "$dest/assets/$file"
done
if [ -n "$light" ]; then rm -f "$dest/zlo-backend"; else rm -f "$dest/zlo-light"; put zlo-backend; fi
put zlo

if [ -z "$light" ] && [ ! -e "$HOME/.zlo/bin/zlo" ]; then
  mkdir -p "$HOME/.zlo/bin"
  ln -sf "$dest/zlo-backend" "$HOME/.zlo/bin/zlo"
  echo "Linked the zlo CLI as ~/.zlo/bin/zlo (add ~/.zlo/bin to PATH)."
fi

icons="$share/icons/hicolor/scalable/apps"
mkdir -p "$HOME/.local/bin" "$icons" "$share/applications"
ln -sf "$dest/zlo" "$HOME/.local/bin/$entry-desktop"
cp assets/icon.svg "$icons/$entry.svg"
# The Exec value in the Desktop Entry spec's two layers (as startup.blood
# writes it): a double-quoted argument with " ` $ \ escaped and % doubled,
# then every backslash doubled for the string value.
exec_value=$(printf '%s' "$dest/zlo" | sed -e 's/[\\"`$]/\\&/g' -e 's/%/%%/g' -e 's/\\/\\\\/g')
cat > "$share/applications/$entry.desktop" <<DESKTOP
[Desktop Entry]
Type=Application
Name=$name
Comment=IronClaw agents
Exec="$exec_value"
Icon=$entry
Terminal=false
Categories=Development;
StartupWMClass=$entry
DESKTOP
command -v update-desktop-database >/dev/null 2>&1 && update-desktop-database "$share/applications" >/dev/null 2>&1 || true

echo "Installed $name to $dest"
echo "Start it from the app menu, or run: $entry-desktop"
