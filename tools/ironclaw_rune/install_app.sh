#!/bin/sh
# Install a built ZLO.app over another one, the way bundle.sh does at its
# end (and `zlo update`'s install step does with a downloaded build):
#
#   sh tools/ironclaw_rune/install_app.sh /path/to/built/ZLO.app /path/to/installed/ZLO.app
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

# Fast path, when one ZLO window runs from $dest and the new build has the
# Rune update supervisor: the new zlo waits for that window to quit (a
# kernel exit notice, no polling), swaps the bundles in one rename, starts
# the new zlo directly and waits for its first frame. If the new one dies or
# draws nothing within 5 s, the old app is swapped back and reopened.
# Timings: <ZLO_HOME>/update/apply/apply-timing.json, log: apply.log.
window=
if [ -z "${ZLO_QUIT_SIGNAL_ONLY:-}" ] && real=$(cd "$dest" 2>/dev/null && pwd -P); then
  for pid in $(zlo_bundle_pids "$dest"); do
    [ "$(zlo_exe_of "$pid")" = "$real/Contents/MacOS/zlo" ] && window="$window $pid"
  done
fi
set -- $window
if [ $# -eq 1 ] && grep -q -a -F -- '--apply-update' "$new/Contents/MacOS/zlo"; then
  applied="${ZLO_HOME:-$HOME/.zlo}/update/apply"
  mkdir -p "$applied"
  version=$(plutil -extract CFBundleVersion raw "$new/Contents/Info.plist" 2>/dev/null || echo new)
  # The supervisor moves $new into place (or, failing, back); keep it.
  trap - EXIT
  "$new/Contents/MacOS/zlo" --apply-update --wait "$1" --dest "$dest" --staged "$new" \
    --ready-dir "" --exe-rel Contents/MacOS/zlo --version "$version" --sha256 "" \
    --updates "$applied" --relaunch -- </dev/null >/dev/null 2>&1 &
  supervisor=$!
  # Bounded well under the supervisor's 30 s wait for the old ZLO to exit:
  # a SIGTERM after the supervisor gave up would leave ZLO closed.
  osascript -e 'on run argv' -e 'with timeout of 10 seconds' \
    -e 'tell application (POSIX file (item 1 of argv) as text) to quit' \
    -e 'end timeout' -e 'end run' "$real" >/dev/null 2>&1 \
    || { kill -0 "$supervisor" 2>/dev/null && kill -TERM "$1" 2>/dev/null; } || true
  if wait "$supervisor"; then
    echo "Installed $dest"
    exit 0
  fi
  rm -rf "$new"
  echo "$name was not updated: the old one did not quit or the new one did not start; the previous one is in place (see $applied/apply.log)." >&2
  exit 1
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
rm -rf "$old"
echo "Installed $dest"
[ -n "$was_running" ] && open "$dest"
exit 0
