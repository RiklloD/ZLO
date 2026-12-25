#!/usr/bin/env bash
# Reclaims disk from the other worktrees: Cargo's target/ folders and the desktop app's Blood stores.
#
#   scripts/dev/gc.sh            # say what would go; changes nothing
#   scripts/dev/gc.sh --apply    # remove it, except where a build is running
#
# Both are only caches: the next build there makes them again. `just gc` runs this.
set -euo pipefail

APPLY=0
for arg in "$@"; do
    case "$arg" in
        --apply) APPLY=1 ;;
        --dry-run) APPLY=0 ;;
        *) echo "Usage: scripts/dev/gc.sh [--dry-run | --apply]" >&2; exit 2 ;;
    esac
done
CUR="$(git rev-parse --show-toplevel)"
if [ "$APPLY" -eq 1 ]; then
    if ! command -v lsof >/dev/null 2>&1; then
        echo "ERROR: lsof is required for --apply, to see that no build is running in what is removed." >&2
        exit 1
    fi
    git worktree prune -v
    echo "==> Cleaning idle build folders in other worktrees (keeping $CUR)"
else
    git worktree prune --dry-run -v
    echo "==> Dry run (pass --apply to delete idle build folders; keeping $CUR)"
fi

# Whether a Cargo build holds one of this target's locks.
cargo_active() {
    command -v lsof >/dev/null 2>&1 || return 1
    local lock
    for lock in "$1"/.cargo-lock "$1"/*/.cargo-lock "$1"/*/.cargo-build-lock; do
        [ -e "$lock" ] && lsof "$lock" >/dev/null 2>&1 && return 0
    done
    return 1
}
# Whether a Blood compiler, or a shell that may be about to start one, works in this worktree.
blood_active() {
    command -v lsof >/dev/null 2>&1 || return 1
    local cwd
    while read -r cwd; do
        case "$cwd/" in "$1"/*) return 0 ;; esac
    done < <({ lsof -a -d cwd -c '/^(blood|bash|zsh|check[.]sh)$/' -Fn 2>/dev/null || true; } | sed -n 's/^n//p')
    return 1
}
remove() { # folder, whether something is running there
    if [ "$2" -eq 1 ]; then echo "  skip (a build is running): $1"; return; fi
    local size
    size="$(du -sh "$1" 2>/dev/null | cut -f1)"
    if [ "$APPLY" -eq 1 ]; then
        echo "  removing $1 ($size)"
        rm -rf "$1"
    else
        echo "  would remove $1 ($size)"
    fi
}

git worktree list --porcelain | sed -n 's/^worktree //p' | while read -r wt; do
    [ "$wt" = "$CUR" ] && continue
    for t in "$wt/target" "$wt/tools/ironclaw_silk_decoder/target"; do
        [ -d "$t" ] || continue
        active=0; cargo_active "$t" && active=1
        remove "$t" "$active"
    done
    # `.blood/pkgs` stays: those are downloads, not builds.
    for t in "$wt"/tools/ironclaw_blood/.blood/{check,store-*}; do
        [ -d "$t" ] || continue
        active=0; blood_active "$wt" && active=1
        remove "$t" "$active"
    done
done
if command -v sccache >/dev/null 2>&1; then
    echo "==> sccache stats:"
    sccache --show-stats | sed -n '1,12p'
fi
df -h "$CUR"
