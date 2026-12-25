#!/usr/bin/env bash
# Self-test for scripts/dev/heavy: exit codes, one at a time, and what it does when memory is short.
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/../.."
command -v flock >/dev/null || { echo "SKIP: no flock here, where heavy only passes its command on"; exit 0; }
box=$(mktemp -d); trap 'rm -rf "$box"' EXIT
export HEAVY_LOCK=$box/lock HEAVY_MEMINFO=$box/meminfo
unset ZLO_HEAVY JOBS CARGO_BUILD_JOBS
# No Blood run of the person's may change what is measured here.
mkdir "$box/bin"; printf '#!/bin/sh\nexit 1\n' >"$box/bin/pgrep"; chmod +x "$box/bin/pgrep"; export PATH="$box/bin:$PATH"
free() { echo "MemAvailable: $(($1 * 1024)) kB" >"$HEAVY_MEMINFO"; }
fail() { echo "FAIL: $*"; exit 1; }
heavy=scripts/dev/heavy

free 60000
code=0; $heavy bash -c 'exit 7' || code=$?
[ $code = 7 ] || fail "the command's exit code must come through, got $code"
echo "OK: exits as the command does"

for i in 1 2 3; do $heavy bash -c "echo in >>$box/log; sleep 0.3; echo out >>$box/log" 2>/dev/null & done; wait
[ "$(tr '\n' ' ' <"$box/log")" = "in out in out in out " ] || fail "two ran at once: $(tr '\n' ' ' <"$box/log")"
echo "OK: one at a time"

[ "$($heavy bash -c "$heavy bash -c 'echo inner'")" = inner ] || fail "heavy inside heavy must not wait for itself"
echo "OK: may be nested"

free 7200
[ "$($heavy bash -c 'echo $CARGO_BUILD_JOBS')" -le 6 ] || fail "jobs must follow free memory"
[ "$(JOBS=3 $heavy bash -c 'echo $CARGO_BUILD_JOBS')" = 3 ] || fail "JOBS must win"
echo "OK: jobs follow free memory unless told"

free 1000
( sleep 1; free 60000; touch "$box/freed" ) &
$heavy test -e "$box/freed" 2>/dev/null || fail "it must wait for memory"
wait
free 1000
[ "$(HEAVY_WAIT_S=0 $heavy bash -c 'echo $CARGO_BUILD_JOBS' 2>"$box/said")" = 2 ] || fail "short of memory it must start with two jobs"
grep -q "still short of memory" "$box/said" || fail "it must say that it went ahead"
echo "OK: waits for memory, but not for ever"

free 60000
$heavy bash -c 'sleep 30 >/dev/null 2>&1 & echo $! >'"$box/daemon"
HEAVY_WAIT_S=1 timeout 5 $heavy true || fail "a daemon left behind must not hold the lock"
kill "$(cat "$box/daemon")"
echo "OK: a daemon left behind holds nothing"
