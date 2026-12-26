#!/usr/bin/env bash
# Everything that must hold before a change to this folder is handed on: it
# checks, lints without warnings, every test passes, `zlo.tls` and
# `zlo.host.Pictures` refuse what they must, and a screen reader on Linux hears
# what it should. The parts run beside each other, each on a store of its own (two
# `blood` commands on one store cancel each other); on macOS one after the other
# and yielding, for that is a computer somebody works on.
#
#   ./check.sh              everything
#   ./check.sh app kit      only these parts: lint client app (garden, pages) kit speech tls shim pictures reader
#   ./check.sh --changed    only the parts that what differs from origin/main can break (`dev/parts-for` decides)
#
# The lint goes first and alone: what it refuses costs no test run.
set -uo pipefail
cd "$(dirname "$0")"
# `~/.local/blood` may be a wrapper that lets only so many runs at once; the pinned folder is for a
# computer that has nothing there.
export PATH="$HOME/.local/blood:$HOME/.local/blood-0.0.23:$PATH"

out=$(mktemp -d)
trap 'rm -rf "$out"' EXIT

if [ "${1:-}" = --changed ]; then
  # What was committed since origin/main, what was not yet, and files git does not know.
  base=$(git merge-base HEAD origin/main) || exit 1
  parts=$({ git diff --name-only --relative "$base" -- . && git ls-files --others --exclude-standard; } | dev/parts-for) || exit 1
  [ -n "$parts" ] || { echo "nothing here that a check covers has changed"; exit 0; }
  echo "changed: $parts"
  # shellcheck disable=SC2086  # a list of words
  set -- $parts
fi

# Blood trims its cache by itself once that is over 10 GB, the fetched packages with it, and a test run then refuses
# for want of them. So it is trimmed here alone, before `bootstrap.sh` fetches what is missing.
blood cache prune --max-gb 10 >/dev/null 2>&1 || true
export BLOOD_CACHE_MAX_GB=off
./bootstrap.sh || exit 1
blood check || exit 1

wanted=" ${*:-lint client app kit speech tls shim pictures reader} "
# The app's tests: Mission Control's (garden) and all the others (pages).
wanted=${wanted/ app / garden pages }
part() { # name, command...
  local name=$1; shift
  case "$wanted" in *" $name "*) ;; *) return ;; esac
  ( t=$SECONDS; "$@" >"$out/$name" 2>&1; echo $? >"$out/$name.code"; echo $((SECONDS - t)) >"$out/$name.took" ) &
  [ "$(uname)" != Darwin ] || wait
  [ "$name" != lint ] || { wait; [ "$(cat "$out/lint.code")" = 0 ] || { echo "FAILED lint (nothing else was run)"; tail -40 "$out/lint"; exit 1; }; }
}
[ "$(uname)" != Darwin ] || renice -n 10 $$ >/dev/null
stores=.blood/check
mkdir -p "$stores"
# Advice is not held against a change; warnings are.
lint() {
  dev/metal-shader --check || return 1
  blood lint app kit client tls host speech probe gallery --db "$stores/lint" >"$out/lint.all" 2>&1 || { grep -v 'advice lint' "$out/lint.all" | tail -20; return 1; }
  ! grep -E 'warning lint|^error|rejected' "$out/lint.all" | cut -c1-260
}
tls() {
  blood build zlo.probe.main -o build/zlo-probe --db "$stores/probe" && dev/tls-check || return 1
  [ "$(uname)" != Darwin ] || { dev/keychain-check && dev/host-check | grep -v '^\['; }
}
speech() {
  blood test speech --db "$stores/speech" || return 1
  [ "$(uname)" != Darwin ] || dev/speech-check
}
# The tests in the files named on stdin, in pieces of about a hundred and with four jobs: the compiler takes
# up to 10 GB for one, and more than 12 for all of them at once.
pieces() { # store
  local f n sum=0 bad=0 files=()
  piece() {
    [ ${#files[@]} -gt 0 ] || return 0
    BLOOD_JOBS=${BLOOD_JOBS:-4} blood test "${files[@]}" --db "$stores/$1" </dev/null || bad=1
    files=() sum=0
  }
  while read -r f; do
    n=$(grep -c '^test ' "$f")
    [ $((sum + n)) -le 110 ] || piece "$1"
    files+=("$f") sum=$((sum + n))
  done
  piece "$1"
  return $bad
}
garden() { grep -rl '^test ' app/mission --include='*.blood' | sort | pieces app; }
pages() { grep -rl '^test ' app --include='*.blood' | grep -v '^app/mission/' | sort | pieces pages; }
part lint lint
part client blood test client --db "$stores/client"
part garden garden
part pages pages
part kit blood test kit --db "$stores/kit"
part speech speech
part tls tls
part shim dev/tls-check --stress
part pictures dev/picture-check
part reader dev/reader-check
wait

bad=0
for f in $wanted; do
  if [ "$(cat "$out/$f.code")" = 0 ]; then echo "ok     $f, $(cat "$out/$f.took") s: $(tail -1 "$out/$f")"; else
    bad=1; echo "FAILED $f"; tail -40 "$out/$f"; fi
done
exit $bad
