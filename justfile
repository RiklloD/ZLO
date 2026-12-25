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

# The desktop app's checks: types, lint, tests (all parts, or only those named: `just check-app kit client`)
check-app *PARTS:
    tools/ironclaw_blood/check.sh {{PARTS}}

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

# Reclaim disk space: dry-run by default; pass `--apply` to remove idle target/ dirs and Blood stores in other worktrees
gc *ARGS:
    scripts/dev/gc.sh {{ARGS}}

# Cut a release using the canonical release script
release-cut *ARGS:
    @PY=$(command -v python3.13 || command -v python3.12 || command -v python3.11 || echo python3); "$PY" scripts/ci/cut_ironclaw_release.py {{ARGS}}
