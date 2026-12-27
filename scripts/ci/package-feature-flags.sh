#!/usr/bin/env bash
set -euo pipefail

if [ "$#" -ne 1 ]; then
  echo "usage: $0 <package>" >&2
  exit 2
fi

package="$1"

case "${package}" in
  ironclaw_assistant)
    printf '%s\n' "--features test-support"
    ;;
  ironclaw_composition)
    # memory-mem0 turns on the (off-by-default) mem0 third-party memory provider
    # so its factory + swap tests run here; the feature-off build stays covered
    # by every other CI lane (memory-mem0 is in no default set). Database
    # backends compile unconditionally now, so no libsql feature is selected.
    printf '%s\n' "--features test-support,memory-mem0"
    ;;
  ironclaw_hooks)
    # The durable libSQL/Postgres backends + parity matrix folded into this
    # crate are exercised by the dedicated hooks-parity job in
    # platform-and-compat.yml (integration,test-support).
    # Keep this reborn-closure job light — the framework's own unit tests only —
    # so it does not pull more integration-tier work into the crate bucket.
    printf '%s\n' "--features test-support"
    ;;
  ironclaw_webui)
    printf '%s\n' "--features test-support"
    ;;
  ironclaw_host_runtime)
    # Integration tests (tests/) link the lib as a normal dependency, so
    # cfg(test) is false there; the deterministic test-mode behavior they assert
    # is gated behind `feature = "test-support"`.
    printf '%s\n' "--features test-support"
    ;;
esac
