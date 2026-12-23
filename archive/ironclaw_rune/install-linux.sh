#!/bin/sh
# Build ZLO (the Rune app and the backend) on Linux and install it for this
# user: the Linux counterpart of bundle.sh.
#
#   ~/.local/share/zlo/app/zlo           the window (Rune)
#   ~/.local/share/zlo/app/zlo-backend   IronClaw, started by the window
#   ~/.local/bin/zlo-desktop             link to the window, for a terminal
#   ~/.local/share/applications/zlo.desktop and its icon, for the app menu
#
# The backend is also copied to ~/.zlo/bin/zlo (the `zlo` CLI: `zlo service`,
# `zlo pair`, `zlo remote ...`) unless one is already there.
#
#   sh tools/ironclaw_rune/install-linux.sh           build and install
#   sh tools/ironclaw_rune/install-linux.sh --light   the window only, for a
#                                                     backend on another computer
#
# Light installs to ~/.local/share/zlo/light/ with a `zlo-light` mark beside
# the binary and no zlo-backend, so the app runs app-only (service.rs
# `is_light_bundle`). Native macOS window capture is not installed on Linux
# (Linux computer use falls back to engine screenshots).
#
# Needs: Rust (rustup), a C toolchain and pkg-config, and the window-system
# headers Rune links against (checked up front with pkg-config: wayland-client,
# xkbcommon, x11, dbus-1, fontconfig).
#   Debian/Ubuntu: sudo apt install build-essential pkg-config \
#     libwayland-dev libxkbcommon-dev libx11-dev libdbus-1-dev libfontconfig1-dev
#   Fedora:        sudo dnf install gcc pkgconf-pkg-config \
#     wayland-devel libxkbcommon-devel libX11-devel dbus-devel fontconfig-devel
#   Arch:          sudo pacman -S base-devel pkgconf wayland \
#     libxkbcommon libx11 dbus fontconfig
# Optional at run time: xdg-utils (open files and links), libnotify-bin
# (notifications), a terminal emulator.
set -eu

light=
for arg in "$@"; do
  case "$arg" in
    --light) light=1 ;;
    *) echo "unknown option: $arg (use --light)" >&2; exit 2 ;;
  esac
done

case "$(uname -s)" in
  Linux) ;;
  *) echo "install-linux.sh is for Linux; on macOS use bundle.sh" >&2; exit 2 ;;
esac

# The native libraries, checked before any build so a missing one fails in
# seconds with the package to install, not deep inside cargo. One line each:
# pkg-config module, Debian/Ubuntu package, Fedora package, Arch package.
native_libs='wayland-client libwayland-dev wayland-devel wayland
xkbcommon libxkbcommon-dev libxkbcommon-devel libxkbcommon
x11 libx11-dev libX11-devel libx11
dbus-1 libdbus-1-dev dbus-devel dbus
fontconfig libfontconfig1-dev fontconfig-devel fontconfig'
missing_mods='' apt_pkgs='' dnf_pkgs='' pacman_pkgs=''
have_pkg_config=
command -v pkg-config >/dev/null 2>&1 && have_pkg_config=1
while read -r mod deb rpm arch; do
  if [ -z "$have_pkg_config" ] || ! pkg-config --exists "$mod"; then
    missing_mods="$missing_mods $mod"
    apt_pkgs="$apt_pkgs $deb"
    dnf_pkgs="$dnf_pkgs $rpm"
    pacman_pkgs="$pacman_pkgs $arch"
  fi
done <<LIBS
$native_libs
LIBS
if [ -z "$have_pkg_config" ] || [ -n "$missing_mods" ]; then
  {
    if [ -z "$have_pkg_config" ]; then
      echo "pkg-config is not installed, so the native libraries cannot be found."
      apt_pkgs=" pkg-config$apt_pkgs"
      dnf_pkgs=" pkgconf-pkg-config$dnf_pkgs"
      pacman_pkgs=" pkgconf$pacman_pkgs"
    else
      echo "Missing native libraries (pkg-config modules):$missing_mods"
    fi
    echo "Install them, then run this script again:"
    echo "  Debian/Ubuntu: sudo apt install$apt_pkgs"
    echo "  Fedora:        sudo dnf install$dnf_pkgs"
    echo "  Arch:          sudo pacman -S$pacman_pkgs"
  } >&2
  exit 1
fi

here=$(cd "$(dirname "$0")" && pwd)
repo=$(cd "$here/../.." && pwd)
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
share="${XDG_DATA_HOME:-$HOME/.local/share}"
if [ -n "$light" ]; then
  dest="$share/zlo/light"
  name="ZLO Light"
  entry=zlo-light
else
  dest="$share/zlo/app"
  name="ZLO"
  entry=zlo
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

mkdir -p "$dest"
if [ -z "$light" ]; then
  echo "Building the backend and app in parallel…"
  (
    cd "$repo" && SKIP_FRONTEND_BUILD=1 CARGO_TARGET_DIR="$backend_target" \
      exec cargo build --release --locked -p ironclaw --bin zlo
  ) >"$stage/backend.log" 2>&1 &
  backend_pid=$!
else
  echo "Building the app…"
fi
(cd "$here" && CARGO_TARGET_DIR="$app_target" cargo build --release --locked -p ironclaw_rune)
if [ -n "$backend_pid" ]; then
  backend_rc=0
  wait "$backend_pid" || backend_rc=$?
  backend_pid=
  cat "$stage/backend.log"
  [ "$backend_rc" -eq 0 ] || exit "$backend_rc"
  install -m 0755 "$backend_target/release/zlo" "$dest/zlo-backend.new"
fi

# Replace, never write into a running binary.
install -m 0755 "$app_target/release/zlo" "$dest/zlo.new" && mv -f "$dest/zlo.new" "$dest/zlo"
if [ -n "$light" ]; then
  rm -f "$dest/zlo-backend"
  : > "$dest/zlo-light"
else
  rm -f "$dest/zlo-light"
  mv -f "$dest/zlo-backend.new" "$dest/zlo-backend"
  if [ ! -e "$HOME/.zlo/bin/zlo" ]; then
    mkdir -p "$HOME/.zlo/bin"
    install -m 0755 "$dest/zlo-backend" "$HOME/.zlo/bin/zlo"
    echo "Installed the zlo CLI to ~/.zlo/bin/zlo (add ~/.zlo/bin to PATH)."
  fi
fi

mkdir -p "$HOME/.local/bin"
ln -sf "$dest/zlo" "$HOME/.local/bin/$entry-desktop"

icons="$share/icons/hicolor/scalable/apps"
mkdir -p "$icons" "$share/applications"
cp "$here/app/assets/icon.svg" "$icons/$entry.svg"
# The Exec value in the Desktop Entry spec's two layers (as login_item.rs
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
