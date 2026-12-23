#!/bin/sh
# The way over for a ZLO installed before December 2026. Its `zlo update`
# builds the app by running this path and then takes
# tools/ironclaw_rune/target/ZLO.app; the desktop app lives in
# tools/ironclaw_blood now. Remove this once no such ZLO is left
# (its replacement, BUNDLE_SCRIPT in the updater's job.rs, does not use it).
set -eu
here=$(cd "$(dirname "$0")" && pwd)
sh "$here/../ironclaw_blood/bundle.sh" "$@"
for arg in "$@"; do
  [ "$arg" = --no-install ] || continue
  rm -rf "$here/target/ZLO.app"
  mkdir -p "$here/target"
  cp -Rc "$here/../ironclaw_blood/build/ZLO.app" "$here/target/" 2>/dev/null ||
    cp -R "$here/../ironclaw_blood/build/ZLO.app" "$here/target/"
done
