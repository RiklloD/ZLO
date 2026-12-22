#!/usr/bin/env bash
# Everything that must hold before a change to this folder is handed on: it
# checks, lints without warnings, every test passes, and `zlo.tls` refuses what
# it must. The parts run beside each other, each on a store of its own (two
# `blood` commands on one store cancel each other).
set -uo pipefail
cd "$(dirname "$0")"
export PATH="$HOME/.local/blood-0.0.19:$HOME/.local/blood:$PATH"
out=$(mktemp -d)
trap 'rm -rf "$out"' EXIT

./bootstrap.sh || exit 1
blood check || exit 1

part() { # name, command...
  local name=$1; shift
  ( "$@" >"$out/$name" 2>&1; echo $? >"$out/$name.code" ) &
}
stores=.blood/check
mkdir -p "$stores"
# (`blood lint` itself fails on advice too, which `pipefail` would mistake for a clean run.)
lint() { local said; said=$(blood lint app kit client tls host probe gallery --db "$stores/lint" 2>&1); ! grep -E 'warning lint|error' <<<"$said"; }
tls() {
  blood build zlo.probe.main -o build/zlo-probe --db "$stores/probe" && dev/tls-check || return 1
  [ "$(uname)" != Darwin ] || { dev/keychain-check && dev/host-check | grep -v '^\['; }
}
part lint lint
part client blood test client --db "$stores/client"
part app blood test app --db "$stores/app"
part kit blood test kit --db "$stores/kit"
part tls tls
part shim dev/tls-check --stress
wait

bad=0
for f in lint client app kit tls shim; do
  if [ "$(cat "$out/$f.code")" = 0 ]; then echo "ok     $f: $(tail -1 "$out/$f")"; else
    bad=1; echo "FAILED $f"; tail -40 "$out/$f"; fi
done
exit $bad
