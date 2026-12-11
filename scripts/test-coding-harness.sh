#!/usr/bin/env bash
# Native harness regression scenarios. No external model, network or credentials.
set -euo pipefail
cd "$(dirname "$0")/.."
cargo test -p ironclaw_host_runtime \
  --test first_party_builtin_tools_coding \
  --test first_party_builtin_tools_coding_batch \
  --test first_party_builtin_tools_coding_edits \
  --test first_party_builtin_tools_shell \
  --test first_party_coding_tools
cargo test -p ironclaw_agent_loop --lib -- --show-output
cargo test -p ironclaw_orchestrator --lib goal_checks
cargo test -p ironclaw_integration_tests --test reborn_group_multiuser
cargo test -p ironclaw_integration_tests --test reborn_integration_suite_tools process_port::
