#!/usr/bin/env bash
# Bootstrap a Linux machine for IronClaw / ZLO multi-agent Rust development.
#
# Usage:
#   scripts/dev/bootstrap-linux.sh [--install-cargo-config] [--force-cargo-config] [--skip-apt]
#
# Safe to re-run (idempotent). Never modifies the repo's .cargo/config.toml.

set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/../.." && pwd)"

if [ "$(uname -s)" != "Linux" ]; then
    echo "ERROR: scripts/dev/bootstrap-linux.sh is for Linux hosts." >&2
    exit 1
fi

INSTALL_CARGO_CONFIG=0
FORCE_CARGO_CONFIG=0
SKIP_PKG=0

for arg in "$@"; do
    case "$arg" in
        --install-cargo-config) INSTALL_CARGO_CONFIG=1 ;;
        --force-cargo-config) INSTALL_CARGO_CONFIG=1; FORCE_CARGO_CONFIG=1 ;;
        --skip-apt|--skip-pkg) SKIP_PKG=1 ;;
        -h|--help)
            sed -n '2,10p' "$0"
            exit 0
            ;;
        *)
            echo "Unknown option: $arg" >&2
            exit 2
            ;;
    esac
done

echo "=== IronClaw / ZLO Linux Dev Bootstrap ==="

# 1. Native system dependencies (backend + desktop app + mold linker; no libssl-dev needed)
if [ "$SKIP_PKG" -eq 0 ]; then
    if command -v apt-get >/dev/null 2>&1; then
        echo "[1/6] Installing Debian/Ubuntu build dependencies..."
        sudo apt-get update -qq
        sudo apt-get install -y -qq --no-install-recommends \
            build-essential clang lld mold cmake pkg-config \
            libfontconfig-dev libfreetype-dev libharfbuzz-dev \
            libwayland-dev libxkbcommon-dev libxcb1-dev libxcb-randr0-dev \
            libdbus-1-dev mesa-vulkan-drivers
    elif command -v dnf >/dev/null 2>&1; then
        echo "[1/6] Installing Fedora build dependencies..."
        sudo dnf install -y \
            gcc clang lld mold cmake pkgconf-pkg-config \
            fontconfig-devel freetype-devel harfbuzz-devel \
            wayland-devel libxkbcommon-devel libxcb-devel \
            dbus-devel mesa-vulkan-drivers
    elif command -v pacman >/dev/null 2>&1; then
        echo "[1/6] Installing Arch build dependencies..."
        sudo pacman -S --needed --noconfirm \
            base-devel clang lld mold cmake pkgconf \
            fontconfig freetype2 harfbuzz wayland libxkbcommon libxcb dbus vulkan-swrast
    else
        echo "[1/6] Unknown package manager; ensure clang, lld, mold, cmake, pkg-config, fontconfig, freetype, harfbuzz, wayland, xkbcommon, xcb, dbus, and vulkan dev headers are installed."
    fi
else
    echo "[1/6] Skipped OS package installation (--skip-pkg)."
fi

# 2. Rust toolchain & wasm32-wasip2 target
echo "[2/6] Checking rustup and wasm32-wasip2 target..."
if ! command -v rustup >/dev/null 2>&1; then
    echo "ERROR: rustup not found. Install from https://rustup.rs" >&2
    exit 1
fi
rustup target add wasm32-wasip2

# 3. Developer CLI tools
echo "[3/6] Checking sccache, just, cargo-nextest, wasm-tools..."
install_if_missing() {
    local bin="$1"
    local crate="$2"
    if command -v "$bin" >/dev/null 2>&1; then
        echo "  ok: $bin"
    else
        echo "  installing $crate..."
        cargo install "$crate" --locked
    fi
}
install_if_missing sccache sccache
install_if_missing just just
install_if_missing cargo-nextest cargo-nextest
install_if_missing wasm-tools wasm-tools

# 4. User-level ~/.cargo/config.toml template
echo "[4/6] Checking ~/.cargo/config.toml..."
USER_CARGO_CFG="${CARGO_HOME:-$HOME/.cargo}/config.toml"
TEMPLATE="$REPO_ROOT/scripts/dev/cargo-config.linux.toml"
if [ "$INSTALL_CARGO_CONFIG" -eq 1 ]; then
    mkdir -p "$(dirname "$USER_CARGO_CFG")"
    if [ -f "$USER_CARGO_CFG" ] && [ "$FORCE_CARGO_CONFIG" -eq 0 ]; then
        echo "  exists: $USER_CARGO_CFG (pass --force-cargo-config to overwrite; template at $TEMPLATE)"
    else
        if [ -f "$USER_CARGO_CFG" ]; then
            cp "$USER_CARGO_CFG" "$USER_CARGO_CFG.bak.$(date +%Y%m%d%H%M%S)"
        fi
        cp "$TEMPLATE" "$USER_CARGO_CFG"
        echo "  installed $TEMPLATE -> $USER_CARGO_CFG"
    fi
else
    if [ ! -f "$USER_CARGO_CFG" ]; then
        echo "  tip: re-run with --install-cargo-config or copy $TEMPLATE to $USER_CARGO_CFG"
    else
        echo "  ok: $USER_CARGO_CFG present (compare against $TEMPLATE)"
    fi
fi

# 5. inotify watch limit (important when running rust-analyzer / T3 across many worktrees)
echo "[5/6] Checking fs.inotify.max_user_watches..."
if [ -r /proc/sys/fs/inotify/max_user_watches ]; then
    watches="$(cat /proc/sys/fs/inotify/max_user_watches)"
    if [ "$watches" -lt 524288 ]; then
        echo "  WARNING: fs.inotify.max_user_watches=$watches (< 524288). Multi-worktree editors/watchers may fail."
        echo "  Fix: echo 'fs.inotify.max_user_watches=524288' | sudo tee /etc/sysctl.d/99-ironclaw-inotify.conf && sudo sysctl --system"
    else
        echo "  ok: fs.inotify.max_user_watches=$watches"
    fi
fi

# 6. Check /tmp tmpfs and filesystem reflink capability
echo "[6/6] Checking /tmp and worktree filesystem..."
if command -v df >/dev/null 2>&1; then
    tmp_fs="$(df -T /tmp 2>/dev/null | awk 'NR==2 {print $2}' || true)"
    if [ "$tmp_fs" = "tmpfs" ]; then
        echo "  NOTE: /tmp is mounted on tmpfs (RAM). Under heavy parallel test runs, set TMPDIR to a disk-backed directory (e.g. export TMPDIR=\"\$HOME/.cache/tmp\")."
    fi
    repo_fs="$(df -T "$REPO_ROOT" 2>/dev/null | awk 'NR==2 {print $2}' || true)"
    case "$repo_fs" in
        btrfs|xfs)
            echo "  ok: repo filesystem is $repo_fs (supports fast copy-on-write reflinks via scripts/dev/seed-worktree-target.sh)"
            ;;
        *)
            echo "  NOTE: repo filesystem is ${repo_fs:-unknown} (no reflinks; worktrees rely on sccache + isolated build-dir)."
            ;;
    esac
fi

echo ""
echo "=== Linux bootstrap complete ==="
echo "Next: just check-backend && just check-app"
