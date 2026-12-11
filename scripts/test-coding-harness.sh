#!/usr/bin/env bash
# Native harness regression scenarios. No external model, network or credentials.
set -euo pipefail
cd "$(dirname "$0")/.."
cargo test -p ironclaw_host_runtime --test integration_suite -- \
  first_party_builtin_tools_coding \
  first_party_builtin_tools_coding_batch \
  first_party_builtin_tools_coding_edits \
  first_party_builtin_tools_shell \
  first_party_coding_tools
cargo test -p ironclaw_agent_loop --lib -- --show-output
cargo test -p ironclaw_orchestrator --lib goal_checks
cargo test -p ironclaw_integration_tests --test reborn_group_multiuser
cargo test -p ironclaw_integration_tests --test reborn_integration_suite_tools process_port::
