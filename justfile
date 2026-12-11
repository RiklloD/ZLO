# Unified local-first task runner for ZLO / IronClaw Reborn.
# Run `just --list` to see all available commands.

set shell := ["bash", "-euo", "pipefail", "-c"]

# List available recipes
default:
    @just --list

# First-time local setup: WASM target, git hooks, tool checks, backend check
setup:
    ./scripts/dev-setup.sh

# Format all Rust crates
fmt:
    cargo fmt --all

# Verify formatting without modifying files
fmt-check:
    cargo fmt --all -- --check

# Fast workspace typecheck (all targets, all features)
check:
    cargo check --workspace --all-targets --all-features

# Fast single-crate typecheck (e.g. `just check-pkg ironclaw_orchestrator`)
check-pkg PKG *ARGS:
    SKIP_FRONTEND_BUILD=1 cargo check -p {{PKG}} --all-targets {{ARGS}}

# Fast ZLO backend binary check (skips WebUI frontend build; no Node/pnpm needed)
check-backend *ARGS:
    SKIP_FRONTEND_BUILD=1 cargo check --locked -p ironclaw --bin zlo {{ARGS}}

# Fast ZLO Rune desktop app check (pass `client` to check only zlo_client, `full` for clippy + tests)
check-rune MODE="check":
    @if [ "{{MODE}}" = "client" ]; then \
        cd tools/ironclaw_rune && cargo check --locked -p zlo_client --all-targets; \
    else \
        sh tools/ironclaw_rune/linux-check.sh {{MODE}}; \
    fi

# Cross-check the active hot areas on Linux (native on Linux, Docker on macOS)
check-linux MODE="check":
    sh tools/ironclaw_rune/linux-check.sh {{MODE}} --with-backend-hotspots

# Zero-warnings Clippy across the entire workspace
lint:
    cargo clippy --all --benches --tests --examples --all-features -- -D warnings

# Run tests (prefers cargo-nextest when installed, falls back to cargo test)
test *ARGS:
    @if command -v cargo-nextest >/dev/null 2>&1; then \
        cargo nextest run {{ARGS}}; \
    else \
        cargo test {{ARGS}}; \
    fi

# Run tests for a single crate (e.g. `just test-pkg ironclaw_hooks`)
# Skips the WebUI Vite frontend build for non-webui crates so backend tests stay fast.
test-pkg PKG *ARGS:
    @if [ "{{PKG}}" = "ironclaw_webui" ]; then \
        if command -v cargo-nextest >/dev/null 2>&1; then \
            cargo nextest run -p {{PKG}} {{ARGS}}; \
        else \
            cargo test -p {{PKG}} {{ARGS}}; \
        fi; \
    else \
        if command -v cargo-nextest >/dev/null 2>&1; then \
            SKIP_FRONTEND_BUILD=1 cargo nextest run -p {{PKG}} {{ARGS}}; \
        else \
            SKIP_FRONTEND_BUILD=1 cargo test -p {{PKG}} {{ARGS}}; \
        fi; \
    fi

# Run unit tests (`--lib`) for a single crate without linking integration test binaries or building the WebUI SPA
test-lib PKG *ARGS:
    @if command -v cargo-nextest >/dev/null 2>&1; then \
        SKIP_FRONTEND_BUILD=1 cargo nextest run --lib -p {{PKG}} {{ARGS}}; \
    else \
        SKIP_FRONTEND_BUILD=1 cargo test --lib -p {{PKG}} {{ARGS}}; \
    fi

# Run architecture boundary & ratchet tests
test-arch *ARGS:
    @if command -v cargo-nextest >/dev/null 2>&1; then \
        cargo nextest run -p ironclaw_architecture_tests --no-fail-fast {{ARGS}}; \
    else \
        cargo test -p ironclaw_architecture_tests --no-fail-fast {{ARGS}}; \
    fi

# Full local-first deterministic preflight gate (scripts + self-tests + arch + module charters)
gate *ARGS:
    bash scripts/preflight-gates.sh {{ARGS}}

# Fast static/script-only preflight gates (~1 min, no Rust compile)
gate-fast:
    bash scripts/preflight-gates.sh --layer script

# Supply-chain & dependency policy check (advisories, licenses, bans, sources)
deny:
    cargo deny check

# Detect unused dependencies across the workspace
shear:
    cargo shear

# Audit GitHub workflow hygiene locally (actionlint + zizmor + ws12 contracts)
workflows-check:
    @if command -v actionlint >/dev/null 2>&1; then actionlint; else echo "actionlint not installed (brew install actionlint)"; fi
    @if command -v zizmor >/dev/null 2>&1; then zizmor --offline .github/workflows .github/actions; else echo "zizmor not installed (brew install zizmor)"; fi
    @PY=$(command -v python3.13 || command -v python3.12 || command -v python3.11 || echo python3); "$PY" scripts/ci/ws12_workflow_contracts.py

# WebUI frontend lint, typecheck, unit tests, and bundle budget check
webui:
    cd crates/product/ironclaw_webui/frontend && pnpm lint && pnpm test && pnpm build

# Run the ZLO server locally with debug logging
serve *ARGS:
    RUST_LOG=ironclaw=debug cargo run -p ironclaw -- serve {{ARGS}}

# Reclaim disk space: dry-run by default; pass `--apply` to remove idle target/ dirs in other worktrees
gc *ARGS:
    #!/usr/bin/env bash
    set -euo pipefail
    APPLY=0
    for arg in {{ARGS}}; do
        case "$arg" in
            --apply) APPLY=1 ;;
            --dry-run) APPLY=0 ;;
            *) echo "Usage: just gc [--dry-run | --apply]" >&2; exit 2 ;;
        esac
    done
    CUR="$(git rev-parse --show-toplevel)"
    if [ "$APPLY" -eq 1 ]; then
        git worktree prune -v
        echo "==> Cleaning idle target/ directories in other worktrees (keeping $CUR)"
    else
        git worktree prune --dry-run -v
        echo "==> Dry run (pass 'just gc --apply' to delete idle targets; keeping $CUR)"
    fi
    if [ "$APPLY" -eq 1 ] && ! command -v lsof >/dev/null 2>&1; then
        echo "ERROR: lsof is required for 'just gc --apply' to verify no active Cargo builds hold target locks." >&2
        exit 1
    fi
    git worktree list --porcelain | awk '/^worktree /{print $2}' | while read -r wt; do
        [ "$wt" = "$CUR" ] && continue
        for t in "$wt/target" "$wt/tools/ironclaw_rune/target" "$wt/tools/ironclaw_silk_decoder/target"; do
            [ -d "$t" ] || continue
            active=0
            if command -v lsof >/dev/null 2>&1; then
                shopt -s nullglob
                for lock in "$t"/.cargo-lock "$t"/*/.cargo-lock "$t"/*/.cargo-build-lock; do
                    if lsof "$lock" >/dev/null 2>&1; then
                        active=1
                        break
                    fi
                done
                shopt -u nullglob
            fi
            if [ "$active" -eq 1 ]; then
                echo "  skip (active cargo build): $t"
                continue
            fi
            size="$(du -sh "$t" | cut -f1)"
            if [ "$APPLY" -eq 1 ]; then
                echo "  removing $t ($size)"
                rm -rf "$t"
            else
                echo "  would remove $t ($size)"
            fi
        done
    done
    if command -v sccache >/dev/null 2>&1; then
        echo "==> sccache stats:"
        sccache --show-stats | sed -n '1,12p'
    fi
    df -h /

# Cut a release using the canonical release script
release-cut *ARGS:
    @PY=$(command -v python3.13 || command -v python3.12 || command -v python3.11 || echo python3); "$PY" scripts/ci/cut_ironclaw_release.py {{ARGS}}
