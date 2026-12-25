#!/usr/bin/env bash
# Self-test for scripts/dev/gc.sh, in a repository of its own: what goes, what stays, and that a dry run changes nothing.
set -euo pipefail
gc="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)/gc.sh"
command -v lsof >/dev/null || { echo "SKIP: gc.sh --apply needs lsof"; exit 0; }
box="$(cd "$(mktemp -d)" && pwd -P)"; busy=
trap 'kill $busy 2>/dev/null || true; rm -rf "$box"' EXIT
fail() { echo "FAIL: $*"; exit 1; }
git init -q "$box/main"; cd "$box/main"
git -c user.name=t -c user.email=t@example.invalid commit -q --allow-empty -m x
for w in main idle busy; do
    [ "$w" = main ] || git worktree add -q "$box/$w" -b "$w" 2>/dev/null
    mkdir -p "$box/$w"/target "$box/$w"/tools/ironclaw_blood/.blood/{check/app,store-main,pkgs}
done
(cd "$box/busy/tools/ironclaw_blood" && exec bash -c 'sleep 60; :') & busy=$!
sleep 0.5

"$gc" >/dev/null
[ -d "$box/idle/target" ] && [ -d "$box/idle/tools/ironclaw_blood/.blood/check" ] || fail "a dry run removed something"
"$gc" --apply >/dev/null
[ ! -e "$box/idle/target" ] || fail "an idle target stayed"
[ "$(ls "$box/idle/tools/ironclaw_blood/.blood")" = pkgs ] || fail "of an idle Blood store only the downloads stay"
[ "$(ls "$box/busy/tools/ironclaw_blood/.blood" | wc -l)" -eq 3 ] || fail "a store in use was removed"
[ -d "$box/main/target" ] && [ -d "$box/main/tools/ironclaw_blood/.blood/check" ] || fail "the worktree it runs in was touched"
pkill -P "$busy" 2>/dev/null || true
echo "OK: gc.sh removes idle caches of other worktrees and nothing else"
