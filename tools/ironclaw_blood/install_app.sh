#!/bin/sh
# Install a built ZLO.app over another one, the way bundle.sh does at its
# end (and `zlo update`'s install step does with a downloaded build):
#
#   sh tools/ironclaw_blood/install_app.sh /path/to/built/ZLO.app /path/to/installed/ZLO.app
#
# Replace, never overwrite in place: macOS kills a running binary whose
# signed file changed underneath it. Only the ZLO that runs from the
# destination is quit and waited for, found by executable path (running.sh):
# never the updater running this script, whose arguments name the
# destination, and never another copy of ZLO sharing the bundle id.
# Quitting ZLO also stops its backend. ZLO reopens when it was running.
set -eu

[ $# -eq 2 ] || { echo "usage: install_app.sh <built .app> <installed .app>" >&2; exit 2; }
src=${1%/}
dest=${2%/}
case "$dest" in
  /*.app) ;;
  *) echo "the destination must be an absolute path to a .app (got $dest)" >&2; exit 2 ;;
esac
[ -d "$src/Contents/MacOS" ] || { echo "$src is not a built app" >&2; exit 2; }

here=$(cd "$(dirname "$0")" && pwd)
. "$here/running.sh"
name=$(basename "$dest" .app)
parent=$(dirname "$dest")
mkdir -p "$parent"

# Copy next to the destination first (same volume, so the swap below is a
# rename), while the old ZLO still runs: a full disk or a crash here leaves
# the installed app untouched.
new="$parent/.$name.app.new.$$"
# A fixed name: a run killed between the two renames below left the
# installed app here, and the next run puts it back before anything else.
old="$parent/.$name.app.old"
if [ ! -e "$dest" ] && [ -d "$old/Contents/MacOS" ]; then
  mv "$old" "$dest"
fi
rm -rf "$old"
trap 'rm -rf "$new"' EXIT
rm -rf "$new"
cp -cR "$src" "$new" 2>/dev/null || { rm -rf "$new"; cp -R "$src" "$new"; }
[ -x "$new/Contents/MacOS/zlo" ] || { echo "the copy of $src is incomplete" >&2; exit 1; }

# Light is a separate product. A full updater must never install a window alone.
if [ -n "${ZLO_UPDATER_PID:-}" ] || [ "$(basename "$src")" != "ZLO Light.app" ]; then
  for program in zlo zlo-backend; do
    binary="$new/Contents/MacOS/$program"
    if [ ! -f "$binary" ] || [ -L "$binary" ] || [ ! -x "$binary" ]; then
      echo "the new $name is incomplete (missing $program)" >&2
      exit 1
    fi
  done
fi

# The detached updater knows it is replacing an installed bundle. Preserve
# both designated requirements before asking the running app to quit.
if [ -n "${ZLO_UPDATER_PID:-}" ]; then
  /usr/bin/codesign --verify --deep --strict -R='identifier "com.numoh.desktop"' "$new"
  /usr/bin/codesign --verify -R='identifier "com.numoh.backend"' "$new/Contents/MacOS/zlo-backend"
  old_signature=$(/usr/bin/codesign -dv --verbose=2 "$dest" 2>&1)
  if ! printf '%s\n' "$old_signature" | grep -q '^Signature=adhoc'; then
    requirement() {
      /usr/bin/codesign -d -r- "$1" 2>&1 | sed -n 's/^designated => //p'
    }
    app_req=$(requirement "$dest")
    backend_req=$(requirement "$dest/Contents/MacOS/zlo-backend")
    [ -n "$app_req" ] && [ -n "$backend_req" ] || { echo "Cannot verify installed signing identity" >&2; exit 1; }
    compatible() {
      /usr/bin/codesign --verify -R="$app_req" "$new" &&
        /usr/bin/codesign --verify -R="$backend_req" "$new/Contents/MacOS/zlo-backend"
    }
    if ! compatible 2>/dev/null; then
      # Personal development installs can re-seal the verified CI bundle
      # locally. Never choose a different certificate or fall back to ad hoc.
      identity=$(printf '%s\n' "$old_signature" | sed -n 's/^Authority=\(Apple Development: .*\)$/\1/p' | head -1)
      [ -n "$identity" ] || { echo "Signing identity changed. Use source." >&2; exit 1; }
      /usr/bin/codesign --force --sign "$identity" --timestamp=none --identifier com.numoh.backend "$new/Contents/MacOS/zlo-backend"
      /usr/bin/codesign --force --sign "$identity" --timestamp=none "$new"
      compatible
      /usr/bin/codesign --verify --deep --strict "$new"
    fi
  fi
fi

if ! was_running=$(zlo_quit_bundle "$dest" 30); then
  echo "$name did not quit; quit it and run again." >&2
  exit 1
fi
# Swap: the old app moves aside, the new one takes its place, and only
# then is the old one removed. A failed rename puts the old one back.
if [ -e "$dest" ]; then
  mv "$dest" "$old"
fi
if ! mv "$new" "$dest"; then
  [ -e "$old" ] && mv "$old" "$dest"
  echo "could not move the new $name into place" >&2
  exit 1
fi
# LaunchServices may report success even if the new process dies immediately.
# Check both executables from this exact bundle, allowing a cold backend start.
reopened() {
  open "$dest" || return 1
  [ -n "${ZLO_UPDATER_PID:-}" ] || return 0
  tries=0
  stable=0
  while [ "$tries" -lt 45 ]; do
    sleep 1
    tries=$((tries + 1))
    window= backend=
    for pid in $(zlo_bundle_pids "$dest"); do
      case "$(zlo_exe_of "$pid")" in
        */MacOS/zlo) window=$pid ;;
        */MacOS/zlo-backend) backend=$pid ;;
      esac
    done
    if [ -n "$window" ] && [ -n "$backend" ]; then
      if [ "${last:-}" = "$window/$backend" ]; then stable=$((stable + 1)); else stable=0; fi
      last="$window/$backend"
      [ "$stable" -lt 2 ] || return 0
    else
      stable=0
    fi
  done
  return 1
}
if [ -n "$was_running" ] && ! reopened; then
  zlo_quit_bundle "$dest" 30 >/dev/null || { echo "Relaunch failed. Previous app saved at $old." >&2; exit 1; }
  if [ -d "$old" ]; then
    mv "$dest" "$new"
    mv "$old" "$dest"
    echo "New app did not start. Previous version restored." >&2
    open "$dest"
  fi
  exit 1
fi
rm -rf "$old"
echo "Installed $dest"
exit 0
