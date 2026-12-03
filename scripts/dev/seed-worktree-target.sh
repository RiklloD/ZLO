#!/usr/bin/env bash
# Optionally seed a fresh worktree's target/ directory from an idle source worktree
# using copy-on-write cloning ONLY when the filesystem supports it.
#
# Usage:
#   scripts/dev/seed-worktree-target.sh <source-worktree-or-target-dir> [dest-worktree-dir]
#
# Note: If your ~/.cargo/config.toml sets `build.build-dir` outside the worktree,
# Cargo intermediates already live outside `target/`, so seeding `target/` only
# speeds up worktrees using a local in-worktree `target/`.
#
# Safety:
#   - On macOS APFS: uses `cp -cR`.
#   - On Linux btrfs/xfs: uses `cp -a --reflink=always` (NEVER `--reflink=auto`,
#     which would silently copy tens of GB on ext4 or across filesystems).
#   - Refuses to overwrite an existing destination target/ or clone from a
#     source target/ that has an active Cargo build lock.

set -euo pipefail

if [ "$#" -lt 1 ] || [ "$#" -gt 2 ]; then
    echo "Usage: $0 <source-worktree-or-target-dir> [dest-worktree-dir]" >&2
    exit 2
fi

SRC_ARG="$1"
DEST_ROOT="${2:-$(git rev-parse --show-toplevel)}"

if [ -d "$SRC_ARG/target" ]; then
    SRC_TARGET="$SRC_ARG/target"
else
    SRC_TARGET="$SRC_ARG"
fi
DEST_TARGET="$DEST_ROOT/target"

if [ ! -d "$SRC_TARGET" ]; then
    echo "skip: source target directory does not exist: $SRC_TARGET"
    exit 0
fi

if [ -e "$DEST_TARGET" ]; then
    echo "skip: destination target already exists: $DEST_TARGET"
    exit 0
fi

# Refuse to clone while another Cargo process holds any profile lock in the source target.
if command -v lsof >/dev/null 2>&1; then
    shopt -s nullglob
    for lock in "$SRC_TARGET"/.cargo-lock "$SRC_TARGET"/*/.cargo-lock "$SRC_TARGET"/*/.cargo-build-lock; do
        if lsof "$lock" >/dev/null 2>&1; then
            echo "skip: source target is currently locked by an active Cargo build ($lock)"
            exit 0
        fi
    done
    shopt -u nullglob
else
    echo "skip: lsof not found; refusing to clone potentially active $SRC_TARGET"
    exit 0
fi

OS="$(uname -s)"
case "$OS" in
    Darwin)
        echo "Seeding $DEST_TARGET from $SRC_TARGET via APFS copy-on-write (cp -cR)..."
        if ! cp -cR "$SRC_TARGET" "$DEST_TARGET" 2>/dev/null; then
            rm -rf "$DEST_TARGET"
            echo "skip: APFS CoW clone unavailable (cross-volume or non-APFS); falling back to cold build + sccache."
            exit 0
        fi
        ;;
    Linux)
        src_fs="$(df -T "$SRC_TARGET" 2>/dev/null | awk 'NR==2 {print $2}' || true)"
        dest_fs="$(df -T "$DEST_ROOT" 2>/dev/null | awk 'NR==2 {print $2}' || true)"
        if [ "$src_fs" != "$dest_fs" ] || { [ "$src_fs" != "btrfs" ] && [ "$src_fs" != "xfs" ]; }; then
            echo "skip: filesystem ($src_fs -> $dest_fs) does not support instant reflinks; relying on sccache instead of copying GBs."
            exit 0
        fi
        echo "Seeding $DEST_TARGET from $SRC_TARGET via $src_fs reflink (cp -a --reflink=always)..."
        if ! cp -a --reflink=always "$SRC_TARGET" "$DEST_TARGET"; then
            rm -rf "$DEST_TARGET"
            echo "skip: reflink failed; falling back to cold build + sccache."
            exit 0
        fi
        ;;
    *)
        echo "skip: CoW target seeding is not implemented for $OS; relying on sccache."
        exit 0
        ;;
esac

echo "ok: seeded $DEST_TARGET"
