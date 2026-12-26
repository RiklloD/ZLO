#!/usr/bin/env bash
# Defensive: explicitly disable command-trace so a future edit adding
# `set -x` (or an inherited `-x` from the caller) can't interpolate
# job-level secrets that appear in environment-derived command args
# into workflow logs. See
# `.github/workflows/live-canary.yml` auth-live-seeded / auth-browser-
# consent lanes — sensitive secrets are materialised to files in the
# runner tempdir, and callers read them via
# `scripts/live_canary/common.py::env_secret`, but this guard is
# belt-and-braces for anything else that might transit env vars.
set +x
set -euo pipefail

# Unified live-canary dispatcher.
#
# Lanes write artifacts under artifacts/live-canary/.

if [[ -n "${LANE:-}" ]]; then
  lane_value="${LANE}"
elif [[ $# -gt 0 && "$1" != --* ]]; then
  lane_value="$1"
  shift
else
  lane_value="reborn-webui-v2-live-qa"
fi

if [[ -n "${SCENARIO:-}" ]]; then
  scenario_value="${SCENARIO}"
elif [[ $# -gt 0 && "$1" != --* ]]; then
  scenario_value="$1"
  shift
else
  scenario_value=""
fi

LANE="${lane_value}"
SCENARIO="${scenario_value}"
passthrough_args=("$@")

PROVIDER="${PROVIDER:-default}"
PLAYWRIGHT_INSTALL="${PLAYWRIGHT_INSTALL:-auto}"
PYTHON_BIN="${PYTHON_BIN:-python3}"
COMMAND_TIMEOUT="${COMMAND_TIMEOUT:-90m}"
ARTIFACT_ROOT="${ARTIFACT_ROOT:-artifacts/live-canary}"
TIMESTAMP="${TIMESTAMP:-$(date -u +%Y%m%dT%H%M%SZ)}"
RUN_DIR="${RUN_DIR:-${ARTIFACT_ROOT}/${LANE}/${PROVIDER}/${TIMESTAMP}}"

mkdir -p "${RUN_DIR}"

LOG_FILE="${RUN_DIR}/test-output.log"
SUMMARY_FILE="${RUN_DIR}/summary.md"
ENV_FILE="${RUN_DIR}/env-summary.txt"
RESULTS_FILE="${RUN_DIR}/results.json"

: > "${LOG_FILE}"

started_at="$(date -u +%Y-%m-%dT%H:%M:%SZ)"
status=0

log() {
  echo "$@" | tee -a "${LOG_FILE}"
}

finish() {
  status=$?
  write_summary || true
  log "[live-canary] summary=${SUMMARY_FILE}"
  log "[live-canary] log=${LOG_FILE}"
  exit "${status}"
}

write_env_summary() {
  {
    echo "lane=${LANE}"
    echo "scenario=${SCENARIO:-<default>}"
    echo "provider=${PROVIDER}"
    echo "started_at=${started_at}"
    echo "sha=$(git rev-parse HEAD 2>/dev/null || true)"
    echo "branch=$(git rev-parse --abbrev-ref HEAD 2>/dev/null || true)"
    echo "rustc=$(rustc --version 2>/dev/null || true)"
    echo "cargo=$(cargo --version 2>/dev/null || true)"
    echo "IRONCLAW_LIVE_TEST=${IRONCLAW_LIVE_TEST:-<unset>}"
    echo "LLM_BACKEND=${LLM_BACKEND:-<unset>}"
    echo "LLM_MODEL=${LLM_MODEL:-<unset>}"
    echo "ANTHROPIC_MODEL=${ANTHROPIC_MODEL:-<unset>}"
    echo "OPENAI_MODEL=${OPENAI_MODEL:-<unset>}"
    echo "GEMINI_MODEL=${GEMINI_MODEL:-<unset>}"
    echo "DATABASE_BACKEND=${DATABASE_BACKEND:-<unset>}"
    echo "LIBSQL_PATH=${LIBSQL_PATH:-<unset>}"
    echo "playwright_install=${PLAYWRIGHT_INSTALL}"
    echo "python_bin=${PYTHON_BIN}"
    echo "cases=${CASES:-<default>}"
    echo "reborn_webui_v2_live_qa_harness_ref=${REBORN_WEBUI_V2_LIVE_QA_HARNESS_REF:-<checkout>}"
    echo "reborn_webui_v2_live_qa_build_source=${REBORN_WEBUI_V2_LIVE_QA_BUILD_SOURCE:-<local>}"
    echo "skip_build=${SKIP_BUILD:-0}"
    echo "skip_python_bootstrap=${SKIP_PYTHON_BOOTSTRAP:-0}"
  } > "${ENV_FILE}"
}

run_with_timeout() {
  log "[live-canary] running: $*"
  if command -v timeout >/dev/null 2>&1; then
    timeout --signal=INT --kill-after=30s "${COMMAND_TIMEOUT}" "$@" 2>&1 | tee -a "${LOG_FILE}"
  else
    "$@" 2>&1 | tee -a "${LOG_FILE}"
  fi
  return "${PIPESTATUS[0]}"
}

write_summary() {
  local finished_at
  finished_at="$(date -u +%Y-%m-%dT%H:%M:%SZ)"
  {
    echo "## Live Canary Summary"
    echo
    echo "| Field | Value |"
    echo "| --- | --- |"
    echo "| Lane | \`${LANE}\` |"
    echo "| Scenario | \`${SCENARIO:-<default>}\` |"
    echo "| Provider | \`${PROVIDER}\` |"
    echo "| Status | \`${status}\` |"
    echo "| Started | \`${started_at}\` |"
    echo "| Finished | \`${finished_at}\` |"
    echo "| Commit | \`$(git rev-parse HEAD 2>/dev/null || true)\` |"
    echo
    echo "Artifacts:"
    echo "- \`${LOG_FILE}\`"
    echo "- \`${ENV_FILE}\`"
    if [[ -f "${RESULTS_FILE}" ]]; then
      echo "- \`${RESULTS_FILE}\`"
    fi
    if [[ -f "${RUN_DIR}/case-manifest.json" ]]; then
      echo "- \`${RUN_DIR}/case-manifest.json\`"
    fi
    if [[ -f "${RUN_DIR}/preflight.json" ]]; then
      echo "- \`${RUN_DIR}/preflight.json\`"
    fi
  } > "${SUMMARY_FILE}"
}

build_common_args() {
  common_args=(--output-dir "${RUN_DIR}")
  if [[ "${SKIP_BUILD:-0}" == "1" ]]; then
    common_args+=(--skip-build)
  fi
  if [[ "${SKIP_PYTHON_BOOTSTRAP:-0}" == "1" ]]; then
    common_args+=(--skip-python-bootstrap)
  fi
}

build_case_args() {
  case_args=()
  if [[ -n "${CASES:-}" ]]; then
    IFS=',' read -ra raw_cases <<< "${CASES}"
    for case_name in "${raw_cases[@]}"; do
      trimmed="$(echo "$case_name" | xargs)"
      if [[ -n "${trimmed}" ]]; then
        if [[ "${trimmed}" == "all" || "${trimmed}" == "ALL" || "${trimmed}" == "*" ]]; then
          if [[ "${LANE}" == "reborn-webui-v2-live-qa" ]]; then
            case_args+=(--non-telegram-qa-cases)
          else
            case_args+=(--all-cases)
          fi
        else
          case_args+=(--case "${trimmed}")
        fi
      fi
    done
  fi
}

run_python_lane() {
  local script="$1"
  shift
  build_common_args
  build_case_args
  local -a python_cmd=("${PYTHON_BIN}" "${script}" "${common_args[@]}" "$@")
  if [[ ${#case_args[@]} -gt 0 ]]; then
    python_cmd+=("${case_args[@]}")
  fi
  if [[ ${#passthrough_args[@]} -gt 0 ]]; then
    python_cmd+=("${passthrough_args[@]}")
  fi
  run_with_timeout "${python_cmd[@]}"
}

main() {
  write_env_summary

  log "[live-canary] lane=${LANE} scenario=${SCENARIO:-<default>} provider=${PROVIDER}"
  log "[live-canary] artifacts=${RUN_DIR}"

  case "${LANE}" in
    auth-live-seeded)
      run_python_lane scripts/auth_live_canary/run_live_canary.py --mode seeded --playwright-install "${PLAYWRIGHT_INSTALL}"
      ;;
    auth-browser-consent)
      run_python_lane scripts/auth_live_canary/run_live_canary.py --mode browser --playwright-install "${PLAYWRIGHT_INSTALL}"
      ;;
    reborn-webui-v2-live-qa)
      run_python_lane scripts/reborn_webui_v2_live_qa/run_live_qa.py \
        --playwright-install "${PLAYWRIGHT_INSTALL}"
      ;;
    *)
      echo "Unknown live canary lane: ${LANE}" >&2
      echo "Known lanes: auth-live-seeded, auth-browser-consent, reborn-webui-v2-live-qa" >&2
      return 2
      ;;
  esac
}

trap finish EXIT
main
