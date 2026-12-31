# IronClaw E2E Tests

> **Adding, removing, renaming, or materially re-scoping a scenario here? Update
> `tests/AGENTS.md`** — the repo-wide scenario coverage map (what each scenario
> proves, in plain English, and where the gaps are). Its maintenance rule is
> binding: the row changes in the same commit.
> §6 of that map is the exhaustive inventory of this directory, including each
> scenario's current or pending-migration status — the single source for "what
> does this test file cover"; this file does not duplicate that inventory.

Python/Playwright test suite that runs against a live ironclaw instance. Added in PR #553 ("Trajectory benchmarks and e2e trace test rig").

**The live surface is the Reborn `ironclaw serve` WebChat v2 SPA** (`/`,
`/api/webchat/v2/*`), driven via the `reborn_webui_harness` / `reborn_v2_*`
fixtures and `SEL_V2` selectors. This is the only surface the Reborn coverage
gate (`reborn_coverage_tests.txt`, run by `reborn-e2e.yml`) exercises. When
adding a browser test, use the `reborn_v2_*` fixtures — see
`test_reborn_webui_v2_smoke.py` for the canonical example.

## Setup

```bash
cd tests/e2e

# Create virtualenv (one-time)
python -m venv .venv
source .venv/bin/activate   # or .venv\Scripts\activate on Windows

# Install the locked dependencies with the CI-pinned uv version (0.14.0)
uv sync --locked
source .venv/bin/activate

# Install browser binaries (one-time)
playwright install chromium
```

Dependencies: `pytest`, `pytest-asyncio`, `pytest-playwright`, `pytest-timeout`, `playwright`, `aiohttp`, `httpx`. Requires Python >= 3.11. Emulate-backed provider tests also require Node.js. CI installs Node 24, builds the `serrrfirat/emulate` commit pinned by [the Reborn E2E workflow](../../.github/workflows/reborn-e2e.yml), and passes its CLI through `IRONCLAW_EMULATE_CLI`. Without that override, unrelated local Emulate tests retain the `emulate@0.7.0` fallback.

## Running Tests

```bash
# Activate venv first
source .venv/bin/activate

# Run all scenarios (conftest.py builds the binary and starts all servers automatically)
pytest scenarios/

# Run a specific scenario
pytest scenarios/test_reborn_webui_v2_smoke.py
pytest scenarios/test_reborn_webui_v2_sso.py

# Run with verbose output
pytest scenarios/ -v

# Run with a specific timeout (default is 120s per test, set in pyproject.toml)
pytest scenarios/ --timeout=60

# Run with a headed browser (useful for debugging)
HEADED=1 pytest scenarios/
```

## Reborn Playwright diagnostics

Set `IRONCLAW_E2E_ARTIFACT_DIR` to preserve diagnostics from the shared Reborn
browser and server fixtures. Leave it unset for ordinary local runs, where the
harness keeps logs under pytest's temporary directory and does not enable
Playwright trace, screenshot, or video capture.

```bash
IRONCLAW_E2E_ARTIFACT_DIR=tests/e2e/artifacts/local-debug \
  pytest scenarios/test_reborn_webui_v2_smoke.py
```

The harness writes server stdout/stderr beneath `server-logs/`. Each browser
context gets a directory beneath `browser/` whose name is derived from the
sanitized pytest node ID plus a short unique suffix. A context bundle contains
final page screenshots, a screenshot-only Playwright trace (DOM snapshots and
source capture are disabled), and 960×540 video. The nightly workflow uploads
these diagnostics only when its shard fails.

The complete uploaded artifact tree has a 256 MiB per-shard hard budget.
Override it with a positive byte count in
`IRONCLAW_E2E_ARTIFACT_MAX_BYTES`. Server stdout and stderr streams retain
bounded tails while the process is running. Browser context bundles remain
protected while their test outcome is pending, and failed bundles are pruned
after successful bundles. If protected bundles alone exceed the hard limit,
their largest files are removed last so the complete upload tree still fits.
Nightly servers also run at warn-level logging to limit volume.

## Reborn E2E coverage gate

The Code Coverage workflow does **not** run the entire historical Python E2E
tree. It reads `tests/e2e/reborn_coverage_tests.txt`, which is limited to
scenarios that start the standalone `ironclaw serve` binary and exercise
the Reborn WebChat v2 or OpenAI-compatible API surface. The manifest may use
pytest node IDs to include only the Reborn binary/API checks from a broader
scenario file.

That lane builds the shipping binary under branch-aware LLVM instrumentation,
fails if the run emits zero profile files, and uploads
`reborn-shipping-binary-e2e-coverage`. A passing Pytest result without binary
coverage is therefore not a passing coverage lane.

Direct Emulate provider-contract tests are excluded from the Reborn coverage
gate because they primarily validate the fixture provider.

**Provider-contract / full-path (Emulate-backed):**

| File | What it tests |
|------|--------------|
| `test_emulate_reborn_provider_contracts.py` | Reborn Emulate fixture contracts: Google account isolation and stateful reads/writes, Slack QA 9/10 provider shapes and strict-scope failures, and GitHub identity plus positive/negative state transitions |
| `test_provider_fault_proxy.py` | Harness self-tests for reusable provider status, response, timeout, connection-reset, and lost-acknowledgement profiles plus safe request evidence and reset |
| `test_provider_capability_inventory.py` | Fast completeness gate derived from shipped first-party manifests. Every static provider capability must be tested, live-only, unsupported, or covered by an owned waiver in `fixtures/provider_capability_coverage.toml`; non-Emulate evidence names its exact Cargo target, source, and executable test. |
| `test_journey_coverage.py` | Fast whole-path completeness gate. Harvested provider traces are typed `JourneyCase` entries, while representative WebUI, Slack, Telegram, and scheduled-trigger journeys name exact executable Pytest or Cargo evidence. Production channel manifests cannot add an inbound or outbound surface without journey evidence. |
| `test_product_surface_coverage.py` | Generated-report contract and sabotage tests. The report joins the production capability inventory, typed operation/journey/fault registries, and owned backlog into JSON and Markdown without copying their denominators. |
| `test_reborn_qa_trace_full_path.py` | Harvested and typed provider operations through standalone Reborn and Emulate, including representative read/idempotent-write/non-idempotent-write fault cases with provider readback |

## `helpers.py`

Shared constants and utilities imported by every test file and `conftest.py`.

- **`SEL_V2`**: CSS/ID selectors of the live SPA. Update it when frontend HTML changes; tests import selectors from here rather than hardcoding them.
- **`REBORN_V2_AUTH_TOKEN`**: the bearer token the `reborn_v2_*` servers are started with (`IRONCLAW_REBORN_WEBUI_TOKEN`). `AUTH_TOKEN` is only a stand-in for harness self-tests that never reach a real server.
- **`wait_for_ready(url, timeout, interval)`**: polls a URL until HTTP 200 or timeout; used to wait for `zlo serve` and the mock LLM to become available.
- **`wait_for_port_line(process, pattern, timeout)`** — reads a subprocess's stdout line-by-line until a regex match; used to extract the dynamically assigned mock LLM port from `MOCK_LLM_PORT=XXXX`.

## `conftest.py` and Fixtures

The binary, mock LLM and provider fixtures are defined in `tests/e2e/conftest.py`; the `reborn_v2_*` ones live in `tests/e2e/reborn_webui_harness.py`. Running `pytest scenarios/` from the `tests/e2e/` directory picks up this conftest automatically (it is one level above `scenarios/`).

### Session-scoped fixtures (run once per `pytest` invocation)

| Fixture | What it does |
|---------|-------------|
| `ironclaw_reborn_binary` | Reborn v2 binary. Builds `target/debug/zlo` with default features when stale/missing. Used by the v2 SPA and full-path fixture scenarios. |
| `reborn_v2_server` | Starts `ironclaw serve` (v2 SPA at `/`, `local-dev` profile) against `mock_llm_server`; config written via `_write_config_toml` (selects the `openai` provider pointed at the mock). Waits for `/api/health`; SIGINT teardown. (Module-scoped, defined in `test_reborn_webui_v2_smoke.py`.) |
| `reborn_v2_sso_server` | Starts the same standalone binary with the guarded debug-only Google endpoint seam pointed at `mock_oauth_idp`; queues Alice and Bob OIDC profiles for full SSO and scope-isolation coverage. (Module-scoped, defined in `reborn_webui_harness.py`.) |
| `reborn_v2_browser` | Chromium instance for the v2 scenarios (headless by default; set `HEADED=1` for headed; generous launch timeout + retry). |
| `mock_llm_server` | Starts `mock_llm.py --port 0`, reads the assigned port from stdout, waits for `/v1/models` to return 200. Yields the base URL. Serves canned responses including delayed ones (e.g. `"editable composer slow response"` → ~5s) so tests can act while a run is in flight. |
| `emulate_google_server` | Starts the Emulate CLI selected by `IRONCLAW_EMULATE_CLI`, or the `emulate@0.7.0` fallback, with `fixtures/emulate/google_gmail.yaml`; waits for the Gmail messages endpoint; and yields the base URL for HTTP rewrite maps. The pinned CI fork covers Gmail, Calendar, Drive, Docs, Sheets, and Slides. Local runs skip if neither the selected CLI nor `npx` is available; CI fails. |
| `emulate_slack_server` | Starts the selected Emulate CLI with `fixtures/emulate/slack.yaml`, waits for seeded token auth to pass `auth.test`, and yields the base URL for Slack provider-contract assertions, including `search.messages` with the pinned CI fork. |
| `emulate_github_server` | Starts the selected Emulate CLI with `fixtures/emulate/github.yaml`, waits for `/user` to return the seeded actor, and yields the base URL for GitHub provider-contract assertions. |
| `provider_fault_proxy_world` | Module-scoped. Starts one transparent aiohttp proxy per resettable Emulate provider. Reborn traffic crosses these proxies; setup and provider readback continue to use direct Emulate URLs. Faults and the safe request ledger reset independently from provider state. |

### Function-scoped fixtures

| Fixture | What it does |
|---------|-------------|
| `reborn_qa_emulate_provider_server` | Restores providers mutated by a QA journey while reusing the session-built binary and one module-scoped Reborn process. Google mutation cases restart the seeded provider on its stable port; Slack deliveries are deleted by provider-issued timestamp so the OAuth account remains valid. Read-only providers stay warm. |
| `reborn_provider_fault_server` | Clears provider fault rules and request evidence before and after each representative fault case, then restores the affected seeded provider. |
| `reborn_v2_page` | Reborn v2 SPA. Fresh context/page navigated to `/?token=<REBORN_V2_AUTH_TOKEN>`, waits for `SEL_V2["chat_composer"]` (authed `/chat` shell). Use this for browser tests. |

The function-scoped `reborn_v2_page` fixture means **each test gets a clean browser context** (cookies, storage, etc.) but reuses the same ironclaw server and browser process. Tests that need the server URL directly accept `reborn_v2_server` as an additional parameter.

### Provider world isolation: why the fixtures are shaped this way

Three questions come up every time someone touches these fixtures. The
answers are measured, not assumed.

**Why aren't the provider processes function-scoped?** Because the Reborn
process under test is configured with the provider base URLs when it starts,
and it outlives any one test. A function-scoped provider would hand each test
a new port, leaving the running server pointed at a dead socket. The suite
gets the same isolation a different way: module-scoped processes on *stable
reserved ports*, restarting only the services a test actually mutated. That
restart is a real process restart from the seed file, so it is as clean as a
fresh process. `scenarios/test_provider_world_isolation.py` pins the URL
stability directly -- if you convert these fixtures to `scope="function"`,
that test is the one that will tell you why you cannot.

**Is a reset/snapshot endpoint worth adding to Emulate?** No, on current
numbers. Emulate starts in ~0.2s, and a full reset through
`ResettableEmulateProviderWorld` (kill, restart from seed, re-bind the
reserved port) measures ~0.55s. The provider-operation lane performs roughly
one reset per case, so resets cost it about a minute in total. Revisit this
only if that lane grows several-fold; process startup is not what makes the
suite slow. (Measured on an M-series laptop against the pinned fork, three
runs per service: slack 0.18s, google 0.19s, github 0.20s.)

**How does a journey get a known baseline?** By declaring the provider worlds
it mutates, which is what makes the fixture reset them afterwards. That
declaration is derived, not written by hand: `journey_cases.py` reads the
`external_write` effect from the shipped manifests
(`crates/extensions/packages/*/manifest.toml`), so a tool
that writes to a provider is treated as mutating whether or not anyone
remembered to list it. Two gates in
`scenarios/test_journey_coverage.py` keep that honest: one fails when a
production write belongs to no world the harness can reset, and one fails if
the derivation stops finding the writes it replaced -- a manifest key rename
would otherwise empty the mapping, skip every reset, and leave the suite
green.

### Emulate provider coverage

Use Emulate for provider APIs that map directly to Reborn features already in
this repo: Google Gmail/Calendar/Drive/Docs/Sheets/Slides, Slack
delivery/search/reactions/user lookup, and GitHub repository, issue, pull
request, review thread, contents, search, branch, release, fork, Git object,
and Actions workflows. The current provider contract covers
seeded reads plus stateful writes for Gmail send, Calendar event create/delete,
Drive upload/readback, Slack channel/thread/DM delivery/reactions, GitHub repo
create/list, release create/list/latest, issue create/read/comment/search, PR
create/read/list/files/review/comment/merge, branch/ref creation, Git
blob/tree/commit read/write, contents create/read/delete, fork create/list,
review-thread resolution, Actions dispatch/readback/reruns, and Slides
presentation/slide/text/shape/image mutation.

Direct provider-contract tests prove the Emulate fixture layer itself. Full-path
recorded-trace tests load harvested `LlmTrace` JSON through `mock_llm.py`'s
`/__mock/llm_trace` endpoint. `test_reborn_qa_trace_replay.py` replays every
model response from every case in the live-canary manifest. Its closed-set
assertions require new fixtures and provider operations to be classified
instead of silently losing coverage. `test_reborn_qa_trace_full_path.py`
discovers every manifest journey with an Emulate-supported provider call and
executes that provider leg through standalone `ironclaw serve`, installed and
authenticated first-party extensions, the credential/network boundaries, and
the pinned Emulate fork. Mutated provider state is reset or removed using
provider-issued evidence while read-only providers, the built binary, and the
Reborn process are reused; representative mutation journeys run a second time with
clean-baseline assertions to prevent order-dependent passes.
Cross-provider ordering is retained, fresh Docs and
Sheets IDs are bound from earlier real tool results, redacted provider IDs are
mapped to deterministic seeded resources, and assertions target capability
success plus provider readback rather than recorded final-answer wording.
`ProviderOperationCase` adds typed provider service, capability, argument,
baseline, and readback cases for operations not yet present in harvested
journeys. These cases reuse the same Reborn process and reset only their mutable
provider world.
`JourneyCase` is the small composition layer above those operation contracts.
It declares the trace (when recorded), provider worlds, ingress, execution
lane, delivery target, observable assertions, and exact executable evidence.
The harvested provider runner consumes these declarations directly. Its small
`ProviderJourneyReplayFacts` sidecar owns the few deterministic fixture choices
that differ by journey; runners must not branch on case names. Recorded JSON is
loaded as immutable input and compiled into an execution copy by
`provider_journey_trace.py`. Provider setup and readback live in the
`provider_journey_{google,github,slack}.py` helpers and the reusable
`provider_journey_world.py` builder rather than moving into a generic DSL.
`test_journey_coverage.py` blocks case-name branches and verifies compilation
does not mutate the recording. The journey coverage gate derives channel
ingress and delivery requirements from shipped manifests and adds the built-in
WebUI and scheduled-trigger surfaces.

Recorded-model parsing, request matching, exact result binding, and the
`/__mock/llm_trace` routes live in `mock_llm_trace.py`; `mock_llm.py` owns the
generic canned/scripted server and composes that trace module. Keep new replay
semantics with the trace owner instead of growing the server file again.
`ProviderFaultProfile` places a transparent proxy between that Reborn process
and Emulate. Reusable profiles cover HTTP 400/401/403/404/409/429/5xx,
timeout, connection reset, malformed/truncated/missing-field responses, and a
provider commit followed by a lost acknowledgement. The full-path matrix uses
representative read, idempotent-write, and non-idempotent-write operations,
asserts one wire attempt, and reads Emulate directly to distinguish no effect
from an unacknowledged committed effect. The proxy stores credential
fingerprints and body digests, never raw credentials or request bodies.
Debug E2E binaries honor `IRONCLAW_REBORN_TEST_HTTP_REWRITE_MAP` only for
loopback IP socket targets after the original destination has passed the normal
network policy and DNS checks. Release binaries fail startup if that test-only
environment variable is set.

The pinned `serrrfirat/emulate` fork adds the Google Calendar, Docs, Drive,
Sheets, and Slides operations; Slack `search.messages`; and GitHub Contents,
GraphQL review threads, and seeded Actions workflows used by the provider
contract catalog. Every shipped static provider capability is classified and
named in the inventory (the generated product-surface report carries the
current count — 131 as of the Slack standard-op completion), and
`github.handle_webhook`, `nearai.web_search`, `web-access.get_content`, and
`web-access.search` use Reborn integration tests at their actual local-WASM
or hosted-MCP seams. The inventory records the exact
Cargo target, source, and test for those non-Emulate cases and fails if that
evidence stops being executable. Manual QA rows that mention Telegram or
Twitter/X remain model-replay-only unless paired with their own provider
fixture.

**Being classified `tested` is not the same as being fully covered, and the
inventory now says so mechanically.** Coverage is counted per
*capability × outcome class*, not per capability:

- An `external_write` capability (the effect is declared in the shipped
  manifest, so the read/write split is production-derived) may not be
  evidenced by a harvested tool-call name. A recorded model response naming
  `slack__send_message` proves tool *choice*; it proves nothing about whether
  the provider committed the effect. Writes need a `ProviderOperationCase`
  with provider readback, an `integration_evidence` entry, or a
  `journey_evidence` entry naming the exact test, provider-owned assertion
  source, and assertion helper that performs the readback.
- A read capability needs both a seeded `success` case and an `empty`-result
  case, so the runtime is proven to distinguish "no results" from "the call
  failed". Status and transport failures stay with the reusable fault
  profiles; `outcome_class` covers only the per-operation semantic outcomes no
  fault profile can stand in for.

Everything not yet meeting those rules is listed in `coverage_backlog` with an
owner, reason, issue, and review condition. The backlog is a ratchet: entries
must be removed as coverage lands, and the gate fails if an entry names a write
that now has a case, or a read that now covers every required outcome class.
Use the generated product-surface report for the current count instead of
copying it into prose. That gap was previously invisible because a harvested
tool-call name satisfied the old gate.

### Product-surface coverage artifact

`product_surface_coverage.py` emits a stable JSON artifact and a human-readable
Markdown matrix with `contract`, `journey`, `faults`, `browser`, and `live`
columns. It derives capability IDs and operation kinds from shipped extension
manifests and imports the typed evidence registries. The only policy metadata
it consumes is the existing classification, waiver, and owned-backlog manifest.

The generator exits non-zero for an unclassified production capability or a
capability classified as tested with no executable evidence. Owned backlog
items, waivers, and live-only classifications remain visible in dedicated
sections without being laundered into missing coverage. The `live` column must
only use a stable live-result binding; the fact that a hermetic fixture was
originally harvested from live QA is provenance, not current live evidence.

Run it locally with:

```bash
python tests/e2e/product_surface_coverage.py \
  --json artifacts/product-surface-coverage/matrix.json \
  --markdown artifacts/product-surface-coverage/matrix.md
```

### Environment passed to ironclaw in tests

The `reborn_v2_*` server fixtures inject a minimal, deterministic environment
(`start_reborn_webui_v2_server` in `reborn_webui_harness.py`) and point the
server at the mock LLM through the `config.toml` they write. Coverage env vars
(`CARGO_LLVM_COV*`, `LLVM_*`, `CARGO_ENCODED_RUSTFLAGS`, `CARGO_INCREMENTAL`)
are forwarded from the outer environment when present.

## Mock LLM (`mock_llm.py`)

An `aiohttp`-based OpenAI-compatible server used by tests that need deterministic LLM responses without hitting a real provider.

```bash
# Start manually (port auto-selected, printed as MOCK_LLM_PORT=XXXX)
python mock_llm.py --port 0
```

It serves `POST /v1/chat/completions` (streaming + non-streaming) and `GET /v1/models`. Responses are pattern-matched from `CANNED_RESPONSES` against the last user message. Unmatched messages return `"I understand your request."`. The model name reported is always `"mock-model"`.

It also hosts OAuth test endpoints:
- `POST /oauth/exchange` for hosted auth-code exchange
- `POST /oauth/refresh` for hosted refresh-token exchange
- `GET /__mock/oauth/state` and `POST /__mock/oauth/reset` so HTTP E2E scenarios can assert exact proxy payloads and reset counters between setup and refresh assertions

To add a new canned response:
```python
# In mock_llm.py
CANNED_RESPONSES = [
    (re.compile(r"your pattern", re.IGNORECASE), "Your response"),
    ...
]
```

## Configuration

`conftest.py` handles all server startup automatically; you do not need to start ironclaw manually before running `pytest`. It builds the binary, starts the mock LLM, and starts ironclaw with a fresh temp home on every `pytest` invocation.

If you need to test against a manually started ironclaw, you can skip conftest by running pytest with `--co` (collect-only) to understand what would run, or by calling the REST API directly without the browser fixtures.

## Writing New Scenarios

1. Create `scenarios/test_my_feature.py` <!-- check-guidance: path-ok --> (a new file — pick a name for the feature under test).
2. All async functions are automatically recognized as tests — `asyncio_mode = "auto"` is set globally in `pyproject.toml`. Do **not** add `@pytest.mark.asyncio`; it is redundant and raises a warning.
3. For a browser test against the live Reborn surface, use `reborn_v2_page` (or `reborn_v2_server` + `reborn_v2_browser` directly). Use `reborn_v2_server` for pure HTTP tests.
4. Import selectors from `helpers.SEL_V2` and the token from `helpers.REBORN_V2_AUTH_TOKEN` for Reborn v2 scenarios — do not hardcode selectors or tokens inline.
5. Use `httpx.AsyncClient` for REST calls; `aiohttp` for SSE streaming.
6. Keep new fixtures session-scoped where possible; server startup is expensive. Function-scoped fixtures (like `reborn_v2_page`) are fine for browser state that must be clean per test.

For a Reborn v2 browser test (the pattern `test_reborn_webui_v2_smoke.py` uses):
```python
from helpers import SEL_V2

async def test_my_ui_feature(reborn_v2_page):
    # reborn_v2_page is already navigated and authenticated
    chat_input = reborn_v2_page.locator(SEL_V2["chat_composer"])
    await chat_input.wait_for(state="visible", timeout=5000)
    # ... interact with the page ...
```

For a Reborn v2 HTTP test:
```python
import httpx
from helpers import REBORN_V2_AUTH_TOKEN

async def test_my_endpoint(reborn_v2_server):
    headers = {"Authorization": f"Bearer {REBORN_V2_AUTH_TOKEN}"}
    async with httpx.AsyncClient() as client:
        r = await client.get(f"{reborn_v2_server}/api/health", headers=headers)
        assert r.status_code == 200
```

### Gotchas

- **`asyncio_default_fixture_loop_scope = "session"`** — all async fixtures share one event loop. Do not use `asyncio.run()` inside fixtures; use `await` directly.
- **Raw SSE checks belong in `aiohttp`, not Playwright.** Browser `EventSource` does not expose keepalive comments, so keepalive and low-level reconnect/header scenarios should use the `sse_stream()` helper in `helpers.py`.
- **Browser is Chromium only.** `reborn_webui_harness.py` uses `p.chromium.launch()`; there is no Firefox or WebKit variant.
- **Default timeout is 120 seconds** (pyproject.toml). Individual `wait_for` calls inside tests use shorter timeouts (5–20s) for faster failure messages.
- **The server's home is a temp directory** created fresh per `pytest` invocation; tests do not share state across runs.

## CI Integration

E2E tests run in CI with `cargo-llvm-cov` for coverage collection. The CI workflow (`fix(ci): persist all cargo-llvm-cov env vars for E2E coverage` — PR #559) sets `LLVM_PROFILE_FILE` and related vars before spawning the ironclaw binary so coverage from E2E runs is captured.
