#!/usr/bin/env bash
# Builds ZLO's Blood desktop app and installs it for this user, beside the Rune
# app and never in its place: that one keeps its files, its menu entry and its
# `zlo-desktop` command. Both talk to the same engine and share prefs.json.
#
#   ~/.local/share/zlo/blood/             the program, its fonts and wgpu-native
#   ~/.local/bin/zlo-blood                link to it, for a terminal
#   ~/.local/share/applications/zlo-blood.desktop and its icon
#
#   ./install-linux.sh                    build and install
#   ./install-linux.sh --tar OUT.tar.gz   build and pack, install nothing
#   ./install-linux.sh --remove           take away exactly what it installed, and its "Open at login"
#
# Needs: ./bootstrap.sh --install once (Blood, clang, lld and wgpu-native), and
# the headers of wayland-client, xkbcommon, xcb, fontconfig, freetype, harfbuzz
# and D-Bus (without D-Bus it builds too, but input methods do not work on X11).
set -euo pipefail
cd "$(dirname "$0")"

share="${XDG_DATA_HOME:-$HOME/.local/share}"
dest="$share/zlo/blood"
icon="$share/icons/hicolor/scalable/apps/zlo-blood.svg"
entry="$share/applications/zlo-blood.desktop"
link="$HOME/.local/bin/zlo-blood"
tar_out=

case "${1:-}" in
  "") ;;
  --tar) tar_out=${2:?--tar needs a file name} ;;
  --remove)
    rm -rf "$dest"
    rm -f "$icon" "$entry" "${XDG_CONFIG_HOME:-$HOME/.config}/autostart/zlo-blood.desktop"
    [ -L "$link" ] && rm -f "$link"
    echo "Removed ZLO (Blood). The Rune app, the engine and all data are untouched."
    exit 0 ;;
  *) echo "unknown option: $1" >&2; exit 2 ;;
esac
[ "$(uname -s)" = Linux ] || { echo "install-linux.sh is for Linux" >&2; exit 2; }

./bootstrap.sh
export PATH="$HOME/.local/blood:$PATH"
blood build zlo.main -o build/zlo

stage=$(mktemp -d)
trap 'rm -rf "$stage"' EXIT
app="$stage/zlo-blood"
mkdir -p "$app/lib" "$app/assets"
install -m 0755 build/zlo "$app/zlo"
install -m 0755 /usr/local/lib/libwgpu_native.so "$app/lib/"
cp -R assets/fonts assets/icons assets/logos assets/shaders assets/icon.svg assets/icon.png "$app/assets/"
# "Open at login" is offered to a copy with this mark (`app/general/startup.blood`): it stays where it is.
: > "$app/zlo-installed"
cp vendor/blood/LICENSE "$app/LICENSE-blood"
cp vendor/blood/THIRD-PARTY-NOTICES.md "$app/THIRD-PARTY-NOTICES-blood.md"

if [ -n "$tar_out" ]; then
  tar -C "$stage" -czf "$tar_out" zlo-blood
  echo "Packed $tar_out ($(du -h "$tar_out" | cut -f1))"
  exit 0
fi

# The new folder takes the old one's place in one step, so a running copy keeps
# its open files and a failed build changes nothing.
mkdir -p "$share/zlo" "$(dirname "$icon")" "$(dirname "$entry")" "$HOME/.local/bin"
rm -rf "$dest.new" "$dest.old"
cp -R "$app" "$dest.new"
[ -d "$dest" ] && mv "$dest" "$dest.old"
mv "$dest.new" "$dest"
rm -rf "$dest.old"
ln -sfn "$dest/zlo" "$link"
cp assets/icon.svg "$icon"
# The Exec value in the Desktop Entry spec's two layers: a double-quoted
# argument with " ` $ \ escaped and % doubled, then every backslash doubled.
exec_value=$(printf '%s' "$dest/zlo" | sed -e 's/[\\"`$]/\\&/g' -e 's/%/%%/g' -e 's/\\/\\\\/g')
cat > "$entry" <<DESKTOP
[Desktop Entry]
Type=Application
Name=ZLO (Blood)
Comment=IronClaw agents
Exec="$exec_value"
Icon=zlo-blood
Terminal=false
Categories=Development;
StartupWMClass=zlo-blood
DESKTOP
command -v update-desktop-database >/dev/null 2>&1 && update-desktop-database "$share/applications" >/dev/null 2>&1 || true
echo "Installed ZLO (Blood) to $dest; start it from the app menu or run: zlo-blood"
