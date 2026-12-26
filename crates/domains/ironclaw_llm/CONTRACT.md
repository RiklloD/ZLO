# LLM Module

Multi-provider LLM integration with circuit breaker, retry, failover, and response caching.

## File Map

| File | Role |
|------|------|
| `lib.rs` | Provider factory (`create_llm_provider`, `build_provider_chain`); registry-protocol dispatch |
| `config.rs` | LLM config types (`LlmConfig`, `RegistryProviderConfig`, `NearAiConfig`, `BedrockConfig`) |
| `error.rs` | `LlmError` enum used by all providers |
| `embeddings/mod.rs` | `EmbeddingProvider` trait, `EmbeddingRequest`/`EmbeddingResponse`/`EmbeddingLimits`/`EmbeddingError`, `EmbeddingsConfig` + registry resolution (`ResolvedEmbeddingEndpoint`), known model dimensions |
| `embeddings/openai_compatible.rs` | `OpenAiCompatibleEmbeddings` — `POST {base}/embeddings` over `ironclaw_network`'s policy egress |
| `provider.rs` | `LlmProvider` trait, `ChatMessage`, `ToolCall`, `CompletionRequest`, `sanitize_tool_messages` |
| `agent_message.rs` | Canonical parts-list message vocabulary (`AgentMessage`) with validity/pairing/bounds validation |
| `nearai_chat.rs` | NEAR AI Chat Completions provider (dual auth: session token or API key) |
| `nearai_tool_message_flattening.rs` | NEAR AI compatibility rewrite for tool-call history |
| `codex_auth.rs` | Reads Codex CLI `auth.json`, extracts tokens, refreshes ChatGPT OAuth access tokens |
| `codex_chatgpt.rs` | Custom Responses API provider for Codex ChatGPT backend (`/backend-api/codex`) |
| `openai_codex_provider.rs` | OpenAI Responses API engine (native SSE streaming) for three routes: Codex ChatGPT backend (JWT + account header), Sign in with ChatGPT plan (subscription billing), and the `OPENAI_API_KEY` platform route (Bearer key, per-token billing); API-key wire tests in `openai_codex_provider/api_key_tests.rs` |
| `openai_codex_session.rs` | OAuth 2.0 session manager for OpenAI Codex (device code flow, token persistence) |
| `chatgpt_plan.rs` | Sign in with ChatGPT plan usage: browser PKCE registration (`dynamic_agent_client`), loopback callback, ID-token claims check, plan-scope refresh |
| `token_refreshing.rs` | Token-refreshing `LlmProvider` decorator for OpenAI Codex (pre-emptive refresh, zero-cost billing) |
| `reasoning.rs` | Model-response text cleanup (`clean_response` — thinking-tag stripping) and textual tool-call recovery (`contains_codex_text_tool_call_syntax`, `recover_codex_text_tool_calls_from_tool_names`) |
| `session.rs` | NEAR AI session token management with disk + DB persistence, OAuth login flow |
| `circuit_breaker.rs` | Circuit breaker: Closed → Open → HalfOpen state machine |
| `retry.rs` | Exponential backoff retry wrapper; `is_retryable()` classification |
| `failover.rs` | `FailoverProvider` — tries providers in order with per-provider cooldown |
| `response_cache.rs` | In-memory LLM response cache with TTL and LRU eviction (keyed by SHA-256) |
| (cost table moved) | The per-model cost table + usage pricing now lives in `ironclaw_common::llm_costs` (shared by every surface that reports cost). Providers import it as `use ironclaw_common::llm_costs as costs;`. |
| `rig_adapter.rs` + `rig_adapter/` | Adapter bridging rig-core `CompletionModel` → `LlmProvider`; used by OpenAI-compatible Chat Completions endpoints (including `openai` with a custom base URL), Ollama, DeepSeek, OpenRouter, and native Gemini. Root holds `RigAdapter` and its builder; `convert.rs` (message/tool/reasoning conversion), `request.rs` (rig request building, prompt caching, finish reasons), `provider_impl.rs` (the `LlmProvider` impl), `models_endpoint.rs` (model discovery), `errors.rs` (rig error mapping); unit tests under `tests.rs` + `tests/` |
| `smart_routing.rs` | `SmartRoutingProvider` — 13-dimension complexity scorer routes cheap vs primary model |
| `recording.rs` | `RecordingLlm` — trace capture for E2E replay testing (`IRONCLAW_RECORD_TRACE`) |
| `bedrock.rs` + `bedrock/prompt_cache.rs` | AWS Bedrock provider via native Converse API (feature-gated: `--features bedrock`); `prompt_cache.rs` places Converse `cachePoint` blocks |
| `anthropic_oauth.rs` + `anthropic_oauth/stream.rs` | Anthropic Messages API provider (`AnthropicProvider`) for **both** credentials — `ANTHROPIC_API_KEY` (`x-api-key`) and `claude login` OAuth tokens (Bearer + beta, used when no real API key is set); native SSE streaming (`stream.rs` accumulates events, reports semantic progress, captures signed thinking) |
| `gemini_oauth.rs` | Gemini OAuth provider (Cloud OAuth credentials → `generativelanguage.googleapis.com`) |
| `github_copilot.rs` | GitHub Copilot Chat provider (uses dedicated reqwest client, not `RigAdapter`) |
| `github_copilot_auth.rs` | Copilot session-token exchange and refresh (`CopilotTokenManager`) |
| `runtime.rs` | `SwappableLlmProvider` + `LlmReloadHandle` for hot-reloading the provider chain on settings change |
| `provider_routing.rs` | `ProviderRouter`: sends a request whose model is `<provider_id>::<model>` to that configured provider (built by a `RoutedProviderSource`), everything else to the primary |
| `registry.rs` | Provider registry (`ProviderDefinition`, `ProviderProtocol`); resolves backend strings to clients |
| `resolution.rs` | Full `LlmConfig` resolution for composition roots that select from `providers.json` and need dedicated providers plus the shared provider chain |
| `tool_args.rs` | Shared sub-step primitives for provider tool-call parsing: fail-loud and silent-fallback JSON arg parsing (Layer 2 of RC3/M9 framework) |
| `tool_schema.rs` | Tool schema normalization policies: `StrictOpenAi` for OpenAI strict-mode targets (OpenAI-compatible Chat Completions, OpenRouter `openai/*`, Responses API), `FlattenOnly` for NEAR AI, Anthropic, Gemini, Ollama, and non-OpenAI OpenRouter models |
| `transcription/{mod,openai,chat_completions}.rs` | Audio transcription pipeline (Whisper / chat-completions back-ends) |
| `speech/{mod,openai,elevenlabs}.rs` | Text-to-speech: the `SpeechSynthesisProvider` trait with OpenAI and ElevenLabs back-ends; nothing in the gateway wires it yet |
| `vision_models.rs` | Vision-capable model registry for attachment routing |
| `reasoning_models.rs` | Reasoning-capable model registry (Codex, R1, o-series, etc.) used for thinking-mode dispatch |
| `reasoning_effort.rs` | Which reasoning efforts each model takes (`efforts_for`, what the model picker offers) and how each rig-backed protocol spells a routed effort on the wire |
| `models.rs` | Provider-neutral discovered-model capability types (`DiscoveredModel`, `ModelModality`) |
| `testing/` | `StubLlm`, `StubErrorKind`, `fault_injection` — gated behind the `test-support` cargo feature for downstream test harnesses |

## Sub-owner map

The File Map above says what each file *is*. This map says who **owns** it —
which of the crate's eleven concerns a change belongs to, and what must not drift
into it. PROPOSAL §6.4.13 asks for this map and names five sub-owners
(providers / auth-sessions / registry / decorators / recording); measured
against the tree those five cover 28 of 48 files, so five more are named here
to reach 100%. See the amendment on §6.4.13 for why each addition is not one
of the original five.

**This table is enforced.** `tests/module_charter.rs` asserts every `.rs` file
under `src/` appears in exactly one row and every path in a row exists, so the
map cannot rot in either direction — a new file fails until it is given an
owner, and a deleted one fails until its entry goes.

| Sub-owner | Owns | Never contains | Files |
|---|---|---|---|
| `core-contract` | The `LlmProvider` trait, the request/response vocabulary, the error taxonomy, the config types, shared HTTP hardening, and the factory that assembles everything | A vendor protocol, or reliability behavior | `lib.rs`, `provider.rs`, `agent_message.rs`, `error.rs`, `config.rs`, `url_check.rs` |
| `providers` | One concrete `LlmProvider` per vendor and the protocol shims used by that vendor alone | Cross-provider normalization (that is `normalization`), or credential lifecycle (that is `auth-sessions`) | `nearai_chat.rs`, `rig_adapter.rs`, `rig_adapter/convert.rs`, `rig_adapter/errors.rs`, `rig_adapter/live.rs`, `rig_adapter/live/answer.rs`, `rig_adapter/models_endpoint.rs`, `rig_adapter/provider_impl.rs`, `rig_adapter/request.rs`, `gemini_oauth.rs`, `codex_chatgpt.rs`, `bedrock.rs`, `openai_codex_provider.rs`, `anthropic_oauth.rs`, `anthropic_oauth/stream.rs`, `anthropic_oauth/prompt_cache.rs`, `bedrock/prompt_cache.rs`, `github_copilot.rs`, `github_copilot/tests.rs`, `nearai_tool_message_flattening.rs`, `responses_reasoning.rs`, `anthropic_thinking.rs` |
| `auth-sessions` | Acquiring, persisting, refreshing and revoking provider credentials | Request/response shaping | `auth.rs`, `session.rs`, `openai_codex_session.rs`, `chatgpt_plan.rs`, `github_copilot_auth.rs`, `codex_auth.rs`, `token_refreshing.rs` |
| `registry` | The **provider** catalog: definitions, protocols, base-URL and api-key resolution | Model facts (that is `model-catalog`) | `registry.rs`, `resolution.rs`, `resolution/tests.rs` |
| `decorators` | Anything that wraps `dyn LlmProvider` and is not credential work: retry, breaker, failover, cache, hot-reload, cost routing | Vendor protocol | `retry.rs`, `circuit_breaker.rs`, `failover.rs`, `response_cache.rs`, `runtime.rs`, `smart_routing.rs`, `provider_routing.rs` |
| `normalization` | Cross-provider wire hygiene in all three directions: outbound tool schemas, inbound tool arguments, inbound content text | A fix that only one provider needs — that belongs beside it in `providers` | `tool_schema.rs`, `tool_schema/placeholder_stripping.rs`, `tool_args.rs`, `reasoning.rs` |
| `model-catalog` | Facts about **models**: what an endpoint lists, and which models see images or think natively | Provider identity or routing | `models.rs`, `reasoning_models.rs`, `reasoning_effort.rs`, `vision_models.rs` |
| `recording` | Trace capture and replay, and binding recorded tool arguments to earlier results | Live provider behavior | `recording.rs`, `trace_binding.rs` |
| `embeddings` | Text embeddings: the `EmbeddingProvider` trait (a **different trait** from `LlmProvider`), its request/response/limits/config vocabulary, registry resolution, and the OpenAI-compatible implementation over `ironclaw_network`'s policy egress | Chat vocabulary, a raw `reqwest` client, or credential lookup (the caller passes the key) | `embeddings/mod.rs`, `embeddings/openai_compatible.rs` |
| `transcription` | Speech in and out: the `TranscriptionProvider` (speech-to-text) and `SpeechSynthesisProvider` (text-to-speech) traits and their implementations — **different traits** from `LlmProvider`, sharing only transports | Anything implementing `LlmProvider` | `transcription/mod.rs`, `transcription/chat_completions.rs`, `transcription/openai.rs`, `speech/mod.rs`, `speech/openai.rs`, `speech/elevenlabs.rs` |
| `test-support` | Fixtures and fault injection, including the published `test-support` feature downstream harnesses consume | Production behavior | `testing/mod.rs`, `testing/fault_injection.rs`, `testing/embeddings.rs`, `codex_test_helpers.rs`, `rig_adapter/tests.rs`, `rig_adapter/tests/convert_tests.rs`, `rig_adapter/tests/error_tests.rs`, `rig_adapter/tests/models_endpoint_tests.rs`, `rig_adapter/tests/provider_tests.rs`, `rig_adapter/tests/request_tests.rs`, `rig_adapter/tests/schema_tests.rs`, `rig_adapter/tests/wire_tests.rs`, `rig_adapter/tests/finish_reason_tests.rs`, `rig_adapter/tests/timeout_tests.rs`, `anthropic_oauth/tests.rs`, `anthropic_oauth/tests/prompt_cache_tests.rs`, `anthropic_oauth/tests/api_key_tests.rs`, `openai_codex_provider/api_key_tests.rs`, `factory_tests.rs`, `live_answer_tests.rs`, `sse_test_server.rs` |

Four placement calls worth stating, because each is a file whose *shape*
suggests one owner and whose *purpose* is another:

- **`token_refreshing.rs` is `auth-sessions`, not `decorators`.** It is a
  decorator by construction, but its whole body is pre-emptive OAuth refresh
  and retry-once-on-`AuthFailed`; nothing in it is reliability. (The File Map
  above calls it a decorator; `AGENTS.md` files it under auth. This is the
  ruling.)
- **`runtime.rs` and `smart_routing.rs` are `decorators`** even though neither
  is a *reliability* wrapper — which is why this table's definition is "wraps
  `dyn LlmProvider` and is not credential work" rather than the narrower
  "retry/breaker/failover/cache".
- **`url_check.rs` is `core-contract`** on the strength of `build_http_client`
  being shared egress plumbing. Its SSRF policy (`check_models_url`) is
  security-relevant and has three in-crate consumers; if it ever grows a second
  concern it should become its own sub-owner rather than be split.
- **`gemini_oauth.rs` is the one genuinely two-owner file.** Its
  `CredentialManager`/`OAuthCredential` half is `auth-sessions` and its
  `GeminiOauthProvider` half is `providers`. A file-granular map has to pick
  one, so it is charged to `providers` (the larger half). Splitting it is owed
  work, not a defect in this map.

## Provider Selection

Set via `LLM_BACKEND` env var:

| Value | Provider | Key env vars |
|-------|----------|-------------|
| `nearai` (default) | NEAR AI Chat Completions | `NEARAI_SESSION_TOKEN` or `NEARAI_API_KEY` |
| `openai` | OpenAI (Responses API on the standard endpoint; Chat Completions for a custom `base_url`) | `OPENAI_API_KEY` |
| `anthropic` | Anthropic Messages API (native streaming) | `ANTHROPIC_API_KEY`, `ANTHROPIC_CACHE_RETENTION` |
| `github_copilot` | GitHub Copilot Chat API | `GITHUB_COPILOT_TOKEN`, `GITHUB_COPILOT_MODEL` |
| `ollama` | Ollama local | `OLLAMA_BASE_URL` |
| `openai_compatible` | Any OpenAI-compatible endpoint | `LLM_BASE_URL`, `LLM_API_KEY`, `LLM_MODEL` |
| `tinfoil` | Tinfoil TEE inference | `TINFOIL_API_KEY`, `TINFOIL_MODEL` |
| `bedrock` | AWS Bedrock (requires `--features bedrock`) | `BEDROCK_REGION`, `BEDROCK_MODEL`, `AWS_PROFILE`, `BEDROCK_CACHE_RETENTION` |
| `openai_codex` | OpenAI Codex (ChatGPT subscription) | `OPENAI_CODEX_MODEL`, `OPENAI_CODEX_CLIENT_ID` |

Codex auth reuse:
- Set `LLM_USE_CODEX_AUTH=true` to load credentials from `~/.codex/auth.json` (override with `CODEX_AUTH_PATH`).
- If Codex is logged in with API-key mode, IronClaw uses the standard OpenAI endpoint.
- If Codex is logged in with ChatGPT OAuth mode, IronClaw routes to the private `chatgpt.com/backend-api/codex` Responses API via `codex_chatgpt.rs`.
- ChatGPT mode supports one automatic 401 refresh using the refresh token persisted in `auth.json`.
- In ChatGPT mode the `/models` list is gated by the reported Codex `client_version`. It is auto-detected from the installed `codex` binary (`codex --version`), falling back to a bundled default. A stale value silently hides newer models (e.g. `gpt-5.5`) the account is entitled to.

## AWS Bedrock Provider

Uses the native Converse API via `aws-sdk-bedrockruntime` (`bedrock.rs`). Requires `--features bedrock` at build time — not in default features due to heavy AWS SDK dependencies.

**Auth:** Standard AWS credential chain — IAM credentials (`AWS_ACCESS_KEY_ID`/`AWS_SECRET_ACCESS_KEY`), SSO profiles (`AWS_PROFILE`), or instance roles. The SDK resolves auth automatically from the environment.

**Config:**
- `BEDROCK_REGION` — AWS region (default: `us-east-1`)
- `BEDROCK_MODEL` — Required model ID (e.g., `anthropic.claude-opus-4-6-v1`)
- `BEDROCK_CROSS_REGION` — Optional cross-region inference prefix (`us`, `eu`, `apac`, `global`)
- `BEDROCK_CACHE_RETENTION` — Converse prompt caching: `none`, `short` (default, 5m), or `long` (1h TTL)

**Prompt caching** (`bedrock/prompt_cache.rs`): on cache-capable models (Claude 3.5 Haiku, 3.7 Sonnet, Claude 4+ — a denylist of the older families — and Amazon Nova micro/lite/pro/premier) every Converse request carries three `cachePoint` blocks sharing one TTL: after the system prompt, after the last tool definition, and at the end of the last message. Any other model receives none (a `cachePoint` on an unsupported model is a validation error). Usage reports `cacheReadInputTokens` / `cacheWriteInputTokens`.

## GitHub Copilot Provider Notes

`github_copilot` uses a dedicated `GithubCopilotProvider` (`github_copilot.rs`) with
direct HTTP via `reqwest::Client`. It cannot use `RigAdapter` because the Copilot API
requires a two-step authentication flow: a long-lived GitHub OAuth token is exchanged
for a short-lived Copilot session token via `api.github.com/copilot_internal/v2/token`.
The session token is cached and auto-refreshed before expiry by `CopilotTokenManager`
in `github_copilot_auth.rs`.

The API endpoint is `https://api.githubcopilot.com/chat/completions` (OpenAI Chat
Completions format). Token source: `GITHUB_COPILOT_TOKEN` env var, or the
`oauth_token` from your IDE sign-in flow (`~/.config/github-copilot/apps.json`).
The setup wizard supports GitHub device login or manual token paste.

**Known risk:** The device login flow uses the VS Code Copilot OAuth client ID
(`Iv1.b507a08c87ecfe98`) and injects VS Code identity headers (`User-Agent`,
`Editor-Version`, `Editor-Plugin-Version`, `Copilot-Integration-Id`). GitHub could
rotate this client ID at any time. If GitHub publishes an official third-party client
ID, migrate to it immediately. Advanced users can override headers via
`GITHUB_COPILOT_EXTRA_HEADERS`.

## NEAR AI Provider Gotchas

**Dual auth modes:**
- **Session token** (default): `NEARAI_SESSION_TOKEN=sess_...`, base URL = `https://private.near.ai`. Tokens are persisted to `~/.ironclaw/session.json` (mode 0600) and optionally to the DB `settings` table (`nearai.session_token`). On 401 responses where the body contains "session" + "expired"/"invalid", `NearAiChatProvider` calls `session.handle_auth_failure()` which triggers the interactive OAuth login flow and retries once. Plain `AuthFailed` 401s are not retried.
- **API key**: Set `NEARAI_API_KEY` (from `cloud.near.ai`), base URL defaults to `https://cloud-api.near.ai`. 401s with API key auth are immediately returned as `LlmError::AuthFailed` — no renewal.

**Session renewal is interactive:** When `SessionExpired` triggers renewal, it blocks and prompts the user in the terminal (GitHub/Google OAuth or manual API key entry). This is unsuitable for headless/hosted deployments — set `NEARAI_SESSION_TOKEN` env var instead.

**Tool message flattening:** Current NEAR AI cloud-api deployments support standard Chat Completions tool history, including assistant `tool_calls` followed by `role: "tool"` results. `nearai_chat.rs` therefore defaults `flatten_tool_messages = false`. The legacy compatibility rewrite remains opt-in via `NearAiChatProvider::new_with_options(..., true, ...)` for old OpenAI-compatible deployments that reject tool-role messages. That rewrite drops assistant messages that only carry provider tool-call protocol and turns tool results into user-side observations using the shared `ironclaw_common::provider_transcript` grammar (`Tool result from <name>: <content>`), which should not be used on compliant endpoints.

**Tool schema normalization:** `nearai_chat.rs` uses the provider-safe `FlattenOnly` policy from `tool_schema.rs`: it still flattens top-level `oneOf`/`anyOf`/`allOf`/`enum`/`not` schemas that OpenAI-compatible tool APIs reject, but it does not rewrite optional object fields into required-nullable strict mode. `openai_codex_provider.rs` uses the stricter OpenAI policy; `RigAdapter::convert_tools` applies the adapter's per-factory `ToolSchemaPolicy` (strict for OpenAI-compatible Chat Completions and OpenRouter `openai/*`, flatten-only for Gemini, Ollama, and other OpenRouter upstreams), and the Anthropic provider sends flatten-only `input_schema`s.

**Pricing auto-fetch:** On startup, `NearAiChatProvider` fires a background task to fetch per-model pricing from `/v1/model/list`. If the fetch fails, it silently falls back to `costs::model_cost()` / `costs::default_cost()`. Pricing is stored in-memory only.

**HTTP request timeout:** Non-streaming NEAR AI requests have a 60-second total timeout (`DEFAULT_REQUEST_TIMEOUT_SECS` in `config.rs`). Streaming requests start one absolute progress deadline before sending the request; that same deadline covers response headers, non-success response body reads, and the wait for the first semantic model progress. After progress, it is re-armed only by nonempty text, reasoning, tool-call id/name/argument fragments, or a terminal finish reason. Empty SSE/keepalive events and usage-only frames do not reset it. There is no total wall-clock timeout; active long answers must not be cancelled merely because they exceed 60 seconds. The 10 s connect timeout and 30 s TCP keepalive from the shared hardened client also apply (see "Shared client timeout hygiene" below). Rate limit `Retry-After` headers are parsed (both delay-seconds and HTTP-date formats) and forwarded as `LlmError::RateLimited { retry_after }` for the `RetryProvider` to honor.

**Interrupted streams:** A streamed response is complete only after an SSE `[DONE]` marker or an explicit provider finish reason. EOF, transport failure, or an idle timeout before either terminal signal is `LlmError::StreamInterrupted` even when partial text was received. Never reinterpret a partial response as success or issue a semantic continuation request: the runtime must receive the real failure, and only the original provider stream can preserve exact output and tool-call semantics. Completed malformed or empty responses use `InvalidResponse` / `EmptyResponse`; those are invalid model output, not provider availability.

**Stream visibility:** Retry, failover, and token-refresh decorators must suppress a second attempt after partial text becomes visible unless the sink supports safe replacement. A sink used only to select streaming transport may declare its text invisible; decorators propagate that declaration so discarded partial deltas do not suppress configured retries or fallback.

**Streamed reasoning:** Providers that parse thinking or reasoning-summary deltas (Anthropic, rig-backed providers, NEAR AI, both Codex routes) also pass each fragment to `CompletionStreamSink::reasoning_delta` as it arrives. Reasoning is display-only and append-only: it never counts as visible text for retry/failover suppression, and the completed response still carries the full reasoning. Decorators forward it unchanged; the default implementation drops it.

**Streamed tool calls:** The Anthropic stream (`content_block_stop` closing a `tool_use` block) and the OpenAI Responses engine (`response.output_item.done` closing a `function_call` item) call `CompletionStreamSink::tool_call_ready` as soon as a call is complete — id and name present, arguments valid JSON — while the response stream is still open, so callers can overlap read-only tool I/O with the rest of generation. A malformed or truncated call is never announced. Streamed calls are speculative and append-only: the completed response stays the authority and still carries every call in order, and the response carrying a streamed call may still fail, truncate (`Length`), or be replaced by a retry/failover attempt. A streamed call never counts as visible text, so it does not suppress retry or failover; consumers reconcile streamed calls against the final response by id, name, and arguments. Decorators (`FailoverStreamSink`, `AuthRetryStreamSink`) forward it unchanged; the default implementation drops it. The Codex ChatGPT plan route (`codex_chatgpt.rs`) does not announce calls yet.

**Contentless progress:** `CompletionStreamSink::progress` (default no-op) says the call is alive but has nothing to show; hosts use it only to re-arm an idle watchdog (`ironclaw_turns`' 75 s model-call bound). Anthropic, NEAR AI, and both Codex routes send it for model-output frames that carry no text for the sink — tool-argument fragments above all, which used to let one large tool call starve the watchdog. `RigAdapter` sends it every 20 s while a buffered call waits under its own deadline (below). A provider must send it only for evidence that is itself bounded: a frame from the wire, or a wait under a hard deadline — never from an unbounded timer. Decorator sinks (`StreamingAttemptSink`, `FailoverStreamSink`, `AuthRetryStreamSink`) forward it.

**Shared client timeout hygiene:** Every production reqwest client in this crate starts from the shared hardened builders in `config.rs`, the single source of truth for connect-timeout (`CONNECT_TIMEOUT_SECS` = 10 s), TCP keepalive (`TCP_KEEPALIVE_SECS` = 30 s), and idle-pool bound (`POOL_IDLE_TIMEOUT_SECS` = 90 s). One-shot requests additionally use `hardened_client_builder(request_timeout_secs)` for a total timeout; streaming responses use `hardened_streaming_client_builder()` and apply the headers-to-first-content and semantic-progress idle bounds while consuming the stream. Callers chain site-specific options (`.redirect`, `.resolve_to_addrs`, `.default_headers`) onto the returned builder. Do not re-apply these settings inline — change them only in `config.rs`. Exception: the few infallible constructors that cannot return an error (`SessionManager::new_async`, the transcription providers in `transcription/openai.rs` and `transcription/chat_completions.rs`) build via the hardened builder but log a `tracing::error!` and degrade to a bare `Client::new()` on the rare `.build()` failure (e.g. TLS-backend init) rather than failing construction; making the hardened client the only constructable path in these sites is tracked as durable enforcement in issue #5214.

## Circuit Breaker

State machine in `circuit_breaker.rs`:
```
Closed (normal)
  → Open (after failure_threshold consecutive transient failures; default: 5)
    → HalfOpen (after recovery_timeout; default: 30s)
      → Closed (after half_open_successes_needed probe successes; default: 2)
      → Open (if any probe fails)
```

**Transient vs non-transient errors:** `RequestFailed`, `RateLimited`, `BadGateway`, `StreamInterrupted`, `SessionExpired`, and `SessionRenewalFailed` count toward the threshold. `Http` and `Io` count only when their concrete status/error kind carries transient connection evidence. `InvalidResponse`, `EmptyResponse`, `AuthFailed`, `ContextLengthExceeded`, `ModelNotAvailable`, `QuotaExceeded`, `ProviderNotConfigured`, and `Json` never trip the breaker.

Configure via `LlmConfig` fields: `circuit_breaker_threshold` (env: `LLM_CIRCUIT_BREAKER_THRESHOLD`, falls back to `CIRCUIT_BREAKER_THRESHOLD`; None = disabled), `circuit_breaker_recovery_secs` (env: `LLM_CIRCUIT_BREAKER_RECOVERY_SECS`; default: 30).

The circuit breaker wraps the retry/routing/failover chain (`apply_decorator_chain` applies `CircuitBreakerProvider` after `FailoverProvider`, so the breaker sits outside failover — see the assembly order below). When open, it immediately returns `LlmError::RequestFailed` with a message including remaining cooldown seconds; nothing beneath it runs, including the failover fallback, until the recovery window elapses and a half-open probe is admitted.

## Failover Chain

`FailoverProvider` in `failover.rs` wraps a list of `LlmProvider` instances. On a retryable error, it tries the next provider in the list. Providers that fail repeatedly enter a cooldown period and are skipped (unless all providers are in cooldown, in which case the least-recently-cooled one is tried). The provider that served a request is named on the response (`CompletionResponse::served_by_model` / `ToolCompletionResponse::served_by_model`); `effective_model_name()` on the failover reports the last-used provider and is not request-scoped, so anything that must attribute one call (operator metrics) reads the response field.

**Cooldown defaults:** `failure_threshold = 3` consecutive retryable failures → cooldown for `cooldown_duration = 300s`. Configure via `NearAiConfig` fields: `failover_cooldown_secs`, `failover_cooldown_threshold`.

**Current wiring:** The failover is set up between primary model and `NEARAI_FALLBACK_MODEL` (a different model name on the same NEAR AI backend), not across different LLM provider types. Cross-provider failover (e.g., NEAR AI → Anthropic) requires manual construction.

Route-specific model metadata follows the same explicit fallback index.
`model_metadata_for_route` selects the indexed child directly; it never infers
the route from mutable last-used state. Every provider decorator delegates this
method unchanged so host-side context budgeting sees the same model that the
next completion request will dispatch.

## Retry

`RetryProvider` in `retry.rs` wraps any `LlmProvider` with exponential backoff. Retries on: `RequestFailed`, `RateLimited`, `BadGateway`, `StreamInterrupted`, `SessionRenewalFailed`, plus `Http` / `Io` only with concrete transient evidence. Does **not** retry completed `InvalidResponse` / `EmptyResponse`, `AuthFailed`, `SessionExpired`, `ContextLengthExceeded`, `ModelNotAvailable`, `QuotaExceeded`, `ProviderNotConfigured`, or `Json`.

`ProviderNotConfigured` is the configuration-fault variant: no client can be built for the requested provider id (not in the provider catalog, no provider named, or no LLM configured at all — the placeholder provider whose id is `UNCONFIGURED_PROVIDER_ID`). Producers raise it instead of `RequestFailed` whenever retrying the identical request cannot succeed until someone picks or configures a model; the host model gateway maps it to a fail-fast `model_not_configured` run failure, unless the route has a configured fallback model left, in which case the run advances to that fallback first.

**Backoff schedule:** base 1s doubled per attempt with ±25% jitter, minimum floor 100ms. Attempt 0: ~1s, attempt 1: ~2s, attempt 2: ~4s. For `RateLimited`, uses the `retry_after` duration from the error (provider-supplied) instead of backoff.

Configure via `LlmConfig.max_retries` (env: `LLM_MAX_RETRIES`, falls back to `NEARAI_MAX_RETRIES`; default: 3). Set to 0 to disable.

## LlmProvider Trait

The full trait (all methods must be implemented or rely on defaults):

```rust
#[async_trait]
pub trait LlmProvider: Send + Sync {
    // Required
    fn model_name(&self) -> &str;
    fn cost_per_token(&self) -> (Decimal, Decimal);  // (input, output) per token
    async fn complete(&self, request: CompletionRequest) -> Result<CompletionResponse, LlmError>;
    async fn complete_with_tools(&self, request: ToolCompletionRequest) -> Result<ToolCompletionResponse, LlmError>;

    // Optional (have defaults)
    async fn list_models(&self) -> Result<Vec<String>, LlmError> { Ok(vec![]) }
    async fn list_model_catalog(&self) -> Result<Vec<DiscoveredModel>, LlmError> { /* IDs with optional directional modalities */ }
    async fn model_metadata(&self) -> Result<ModelMetadata, LlmError> { /* name only */ }
    async fn model_metadata_for_route(&self, fallback_index: u32, requested_model: Option<&str>) -> Result<ModelMetadata, LlmError> { /* selected route */ }
    fn effective_model_name(&self, requested_model: Option<&str>) -> String { /* uses active */ }
    fn active_model_name(&self) -> String { self.model_name().to_string() }
    fn set_model(&self, _model: &str) -> Result<(), LlmError> { /* Err: not supported */ }
    fn calculate_cost(&self, input_tokens: u32, output_tokens: u32) -> Decimal { /* uses cost_per_token */ }
}
```

Key notes:
- `model_name()` returns the configured model name; `active_model_name()` returns the currently active model (may differ if `set_model()` was called — only `NearAiChatProvider` supports this).
- `list_model_catalog()` is additive to `list_models()`: its default projects legacy model IDs with empty capability metadata. Provider decorators must delegate the detailed method so metadata survives the production chain. NEAR AI preserves recognized top-level or `architecture` input/output modalities from `/models`; unknown or absent modality values are ignored rather than failing discovery. Capabilities are display metadata only and never participate in routing or authorization.
- `cost_per_token()` returns `(Decimal, Decimal)` using `rust_decimal`. Look up via `costs::model_cost()` in your constructor; fall back to `costs::default_cost()` for unknowns.
- `RigAdapter` forwards per-request model overrides through rig-core's typed request model field. Do not put `model` in flattened `additional_params`, which would serialize a duplicate top-level JSON key.
- `complete_with_tools()` is never cached (tool calls can have side effects) — `CachedProvider` always passes them through.
- `model_metadata()` and `model_metadata_for_route()` must be static descriptions of the configured model: no network or credential I/O (no token refresh, no discovery call) and no lock shared with an in-flight call — the loop reapplies the selected route's window on every provider request, so any I/O there stalls or serializes behind it. Decorators (`TokenRefreshingProvider` and peers) delegate both unchanged rather than wrapping them with the pre-call work they add to the other trait methods.

To add a new provider:
1. Create `crates/domains/ironclaw_llm/src/myprovider.rs` implementing `LlmProvider` <!-- check-guidance: path-ok --> (prescriptive: the file you are about to add, not one that exists)
2. Add a `ProviderProtocol` variant in `registry.rs` (or wire a backend-string match in `lib.rs` for non-registry providers like `nearai`/`bedrock`/`openai_codex`)
3. Wire into the factory dispatch in `lib.rs` (`create_registry_provider_inner` for registry-backed protocols, top-level `create_llm_provider` for backend-string-keyed providers)
4. Add env vars to `.env.example` and to whichever crate reads them (✎ the v1 `src/config/llm.rs` is gone — deleted with the monolith)
5. If the provider needs persistent state (session tokens, refresh tokens, etc.), keep it behind the provider's own session type — never reach for `crate::db`, `crate::secrets`, or `crate::bootstrap`. The crate must stay independent of the binary.

## Embeddings

`EmbeddingProvider` (`embeddings/mod.rs`) is the provider-neutral text-embedding
contract. It is a separate trait from `LlmProvider`, like transcription:

```rust
#[async_trait]
pub trait EmbeddingProvider: Send + Sync {
    fn model_name(&self) -> &str;
    fn dimension(&self) -> u32;          // every returned vector has exactly this length
    fn limits(&self) -> EmbeddingLimits; // max inputs per call, max UTF-8 bytes per input
    fn fingerprint(&self) -> String;     // vector-space identity: provider, model, dimension, params
    async fn embed(&self, request: EmbeddingRequest) -> Result<EmbeddingResponse, EmbeddingError>;
}
```

Rules every implementation follows:

- **Bound before I/O.** `EmbeddingRequest::validate(limits)` runs first: no
  empty batch, no blank input, at most `min(limits.max_inputs, 2048)` inputs,
  each at most `min(limits.max_input_bytes, 32_000)` bytes. A provider cannot
  declare limits above those ceilings.
- **Validate the answer.** `EmbeddingResponse::validate` before returning: one
  vector per input, in input order, each exactly `dimension()` finite floats.
  A provider that ignores the requested model or truncates the batch is an
  `InvalidResponse`, never a silently short result.
- **Egress through `ironclaw_network`.** Implementations hold an
  `Arc<dyn NetworkHttpEgress>` and a `NetworkPolicy` that admits exactly the
  configured host. Private/loopback addresses stay denied unless the operator
  configured a loopback host itself (local Ollama / LM Studio) — then that one
  host:port is the only admitted target. This is the one part of the crate that
  does not use the `config.rs` hardened reqwest builders.
- **Credentials come from the caller, per call.** The provider holds an
  `Arc<dyn EmbeddingCredentialSource>` and reads the key on every request, so
  a key the operator sets or rotates applies without a restart. Composition
  implements the source over `LlmKeyStore` (the operator secret store, the same
  `llm_provider_<id>_api_key` handle the chat providers use);
  `StaticEmbeddingCredential` is the fixed/keyless form. A registry provider
  with `api_key_required` and no stored key fails the call with
  `MissingCredential` before any egress. The key is placed only in the
  `authorization` header; error messages never carry it or the provider body.
- **Wrappers delegate the complete trait**, `dimension`, `limits` and
  `fingerprint` included — consumers size vectors from `dimension()` and
  never compare vectors across different `fingerprint()`s.
- **Never leak through errors.** Response-parse failures report only a
  category and line/column (`serde_json::Error::classify`), never serde's
  message, which quotes offending values (an echoed input or key).

`EmbeddingsConfig { provider_id, model, dimension, base_url }` resolves against
the `ProviderRegistry`: the provider must speak `OpenAiCompletions`, `Ollama`
(served under `{default_base_url}/v1`) or `OpenRouter`; anything else
(Anthropic, Gemini native, Bedrock, Codex, …) is `InvalidConfig`. The base URL
is `base_url` or the registry default (OpenAI and OpenRouter have built-in API
roots); it must be `https` — plain `http` only to a loopback host, because
the request carries the API key — with no userinfo, query or fragment
(`validate_embedding_base_url`, re-checked by `OpenAiCompatibleEmbeddings::new`
because `ResolvedEmbeddingEndpoint` is publicly constructible). The dimension
is the configured one or `known_model_dimension(model)`; an unknown model
without one is `InvalidConfig`. A configured dimension below a known model's
native one is sent upstream as `dimensions` (`request_dimensions`) for models
that support shortened vectors (`text-embedding-3-*`) and is `InvalidConfig`
for any other known model. `provider = "openai"` with a custom `base_url`
sends the stored OpenAI key to that host. No embeddings config means no embedding provider exists —
every consumer keeps its non-embedding behavior.

`OpenAiCompatibleEmbeddings` is the one implementation: it covers every
OpenAI-shaped `/embeddings` endpoint, reorders `data` by `index` (all items
carry a distinct index forming a permutation, or none do — mixed presence and
duplicates are `InvalidResponse`), derives `limits().max_inputs` from the
dimension so the largest admitted batch's JSON fits the 64 MiB response cap
(~909 inputs at 3072 dims, the full 2048 only at small dimensions), maps
401/403 → `Unauthorized`, 429 → `RateLimited { retry_after }`, other non-2xx →
`Http`. The test double is `testing::embeddings::ConceptEmbeddings`
(`test-support`): deterministic bag-of-buckets vectors with declarable synonym
groups, so a test can make two words semantically close that full-text search
treats as unrelated.

## Response Cache

`CachedProvider` in `response_cache.rs` caches `complete()` responses. `complete_with_tools()` is never cached (side effects). Cache key is SHA-256 of `(model_name, messages_json, max_tokens, temperature, stop_sequences, response_format)`. The `response_format` identity includes an explicit ordinary-vs-structured variant marker and, for structured output, the complete `(name, schema, strict)` envelope. LRU eviction when `max_entries` is reached; TTL-based expiry on access. Streaming calls (`complete_streaming`) always go to the provider — a cached response has no deltas to replay — so in practice the cache serves only non-streaming callers (system inference; the interactive loop streams). A hit returns the stored response with `usage_source` set to `ModelUsageSource::ResponseCache` (`ironclaw_host_api::resource`): the token counts are the original call's, so context accounting keeps them, but nothing was billed — spend accounting (the budget accountant, `ironclaw_llm_tokens_total`) must not charge them. Every provider adapter reports `Provider`; every decorator passes the field through unchanged. `ToolCompletionResponse` carries no such field because tool completions are never cached.

**Defaults:** TTL = 1 hour, max entries = 1000. Configure via `LlmConfig` fields: `response_cache_enabled` (env: `LLM_RESPONSE_CACHE_ENABLED`, falls back to `RESPONSE_CACHE_ENABLED`), `response_cache_ttl_secs` (env: `LLM_RESPONSE_CACHE_TTL_SECS`), `response_cache_max_entries` (env: `LLM_RESPONSE_CACHE_MAX_ENTRIES`). Cache is in-memory only — evicted on restart.

## OpenAI-Compatible Custom Headers

Set `LLM_EXTRA_HEADERS=Key:Value,Key2:Value2` to inject headers into every request. Useful for OpenRouter attribution (`HTTP-Referer`, `X-Title`). Invalid header names/values are skipped with a warning (not a fatal error).

## OpenAI Codex Provider

Default (plan mode): OpenAI's documented Sign in with ChatGPT route for open-source/local apps — browser OAuth with PKCE registers IronClaw as a user-defined agent (`chatgpt_plan.rs`), inference goes to the public `https://api.openai.com/v1/responses` with `store: false`, `stream: true`, function tools grouped in one `namespace` tool, and no `chatgpt-account-id` header. Setting `OPENAI_CODEX_API_URL` to `https://chatgpt.com/backend-api/codex` selects the legacy route below (Codex CLI client id, device code).

**Auth flow:** Device code OAuth via `auth.openai.com/api/accounts/deviceauth/*` endpoints. On first run, displays a code for the user to enter at a URL. Tokens are persisted to `~/.ironclaw/openai_codex_session.json` (mode 0600) and auto-refreshed before expiry.

**Provider chain:** `OpenAiCodexProvider` → `TokenRefreshingProvider` (pre-emptive refresh + retry on 401) → standard decorator chain. The `TokenRefreshingProvider` intercepts `AuthFailed`/`SessionExpired` errors, refreshes the OAuth token, and retries once.

**Key differences from other providers:**
- Uses Responses API (not Chat Completions) — SSE streaming with different event types
- System messages are sent as `instructions` field, not in `input` array
- Tool schemas are shaped by `tool_schema.rs`: `NearAiChatProvider` uses `FlattenOnly` so top-level combinators still get flattened for OpenAI-compatible chat-completions requests, while `OpenAiCodexProvider` uses the strict OpenAI policy that also rewrites optional object fields into required-nullable strict mode (`RigAdapter` picks per factory — see `rig_adapter.rs Details`)
- `cost_per_token()` returns `(0, 0)` — subscription-based billing
- `set_model()` returns error — model is fixed at construction time
- Image attachments are silently dropped with a warning log

**Env vars:** `OPENAI_CODEX_MODEL` (default: `gpt-5.5` — must be a model the ChatGPT account is entitled to; codex-only slugs like `gpt-5.3-codex` are rejected with HTTP 400 in subscription mode), `OPENAI_CODEX_CLIENT_ID`, `OPENAI_CODEX_AUTH_URL`, `OPENAI_CODEX_API_URL`.

## Provider Chain Construction

`build_provider_chain()` in `lib.rs` is the entry point for chain construction: it creates the base provider (dispatching to `create_openai_codex_provider()` for codex, `create_llm_provider()` for everything else), then delegates the decorator stack to `pub(crate) async fn apply_decorator_chain(raw, config, session)` — the single source of truth for decorator assembly. Assemble the chain only through `apply_decorator_chain`; never apply these decorators inline or at a higher seam. It is crate-internal; the integration-test harness wraps a scripted raw provider beneath the real chain via the test-only `testing::provider_chain_over` re-export (gated by the `test-support` feature), so the production API is not widened. The decorators `apply_decorator_chain` assembles, in order (`RecordingLlm` is appended afterward by `build_provider_chain`, not by `apply_decorator_chain`):

```
Raw provider
  → RetryProvider           (per-provider backoff; wraps both primary and fallback)
  → SmartRoutingProvider    (cheap/primary split when `cheap_model_name()` is non-None; resolves `LLM_CHEAP_MODEL` first, then `NEARAI_CHEAP_MODEL` as NearAI-only fallback)
  → FailoverProvider        (fallback model; only when NEARAI_FALLBACK_MODEL is set)
  → CircuitBreakerProvider  (fast-fail; only when LLM_CIRCUIT_BREAKER_THRESHOLD is set)
  → CachedProvider          (response cache; only when LLM_RESPONSE_CACHE_ENABLED=true)
  → RecordingLlm            (trace capture; only when IRONCLAW_RECORD_TRACE is set)
```

Host-managed requests with an explicit fallback index dispatch through the
same routing/failover stack but use the equivalent single-attempt provider for
that selected route. The agent loop owns retry and fallback advancement for
those requests, preventing an inner `RetryProvider` from duplicating a vendor
call before recovery can advance the ordered chain.

`build_provider_chain()` also returns a separate standalone cheap LLM provider (for heartbeat/evaluation tasks — not part of the decorator chain).

## reasoning.rs Contents

`reasoning.rs` does **not** contain an `IntentClassifier`, and it is **not** a
reasoning *engine* — the v1 `Reasoning` struct and its planner/evaluator types
were deleted in the WS8 dead-surface sweep. What survives is a provider-quirk
cleanup module with exactly three public functions, all consumed by the model
gateway in `crates/loop/ironclaw_loop_host/src/model_gateway.rs` on the live
model-response path (the gateway moved out of `ironclaw_turn_runner`; this
line used to cite the old home):
- `clean_response()` — thinking-tag stripping: regex-based, code-region-aware removal of `<thinking>`, `<reflection>`, `<scratchpad>`, `<|think|>`, `<final>`, tool-call tags, and markdown-fenced/bracket tool-call residue from model responses before they reach the user
- `contains_codex_text_tool_call_syntax()` — detects Codex textual tool-call syntax (`to=tool.name json\n{…}`) outside code regions
- `recover_codex_text_tool_calls_from_tool_names()` — recovers those textual calls as structured `ToolCall`s when the name matches an advertised tool

Everything else in the file is private support for those three.

## Cost table (moved to `ironclaw_common::llm_costs`)

The static per-model cost table moved to `crates/contracts/ironclaw_common/src/llm_costs.rs`
so surfaces above `ironclaw_llm` (product workflow, WebChat v2) can price a run's
usage without depending on this whole crate. It provides `model_cost(model_id)`
→ `(input_cost, output_cost)` per token as `rust_decimal::Decimal` (provider
prefixes like `"openai/gpt-4o"` stripped; `None` for unknowns → `default_cost()`
≈ GPT-4o; Ollama-style ids price at zero), plus `price_usage(...)` /
`RunCost::from_usage(...)` — the single shared source for per-run USD pricing.
Providers in this crate import it as `use ironclaw_common::llm_costs as costs;`
(a plain import alias, **not** a re-export — see the relocation note in
`.claude/rules/type-placement.md`).

## Anthropic Prompt Caching

Both Anthropic credentials go through one transport, `anthropic_oauth.rs`
(`AnthropicProvider::build_request`), which emits explicit `cache_control`
breakpoints when `cache_retention` (env: `ANTHROPIC_CACHE_RETENTION`, default
`short`) is not `none` (#6984): system prompt block, last tool definition, and
the last content block the next request will repeat, all carrying the retention
TTL (`{"type":"ephemeral"}` for short, `+ "ttl":"1h"` for long). That last one
is the block before the trailing `Role::HostReminder` guidance: recalled memory
and the clock are rebuilt for every request, so an entry that contained them
could never be read. `anthropic_oauth/prompt_cache.rs` gives reminders a text
block of their own to make room for it. The fourth and last allowed
breakpoint sits 15 positions before it in longer conversations, because the
API looks back only 20 positions from each, and the host shortens tool results
close to the tail (`SECOND_BREAKPOINT_DISTANCE`). Every entry point
— buffered and streamed, with and without tools — builds its request there, so
streamed calls carry the same breakpoints as buffered ones (before the shared
builder, the OAuth streamed paths sent none, and API keys went through rig's
Anthropic client). The rig Anthropic marker logic in `rig_adapter/request.rs`
(`build_rig_request`, automatic marker + last-tool marker) remains for callers
that wrap rig-core's Anthropic client in `RigAdapter` themselves; no factory in
this crate does.

Claude models behind other APIs: OpenRouter `anthropic/*` models get
OpenRouter's top-level automatic `cache_control` marker under the same env
(`openrouter_cache_retention` in `lib.rs`); Bedrock uses Converse `cachePoint`
blocks under `BEDROCK_CACHE_RETENTION` (see AWS Bedrock Provider).

All markers within a request share one TTL, satisfying Anthropic's
longer-TTL-first ordering rule. `supports_prompt_cache` is a **denylist**:
every Claude model supports caching except the documented-unsupported
`claude-2*` and `claude-instant*` families, so a new model family (e.g.
`claude-fable-5-1`) caches by default without needing an allowlist update.
Downgrade-to-`none` decisions and their `tracing::warn!` go through the
single `effective_cache_retention` chokepoint, shared by `with_cache_retention`
and both transports' construction paths. Wire shape is pinned by
capture-server tests in both files.

**OpenAI Responses `prompt_cache_key`**: `openai_codex_provider.rs` and
`codex_chatgpt.rs` set `prompt_cache_key` on the wire to whatever value
`ToolCompletionRequest`/`CompletionRequest.metadata` carries under
`ironclaw_llm::PROMPT_CACHE_KEY_METADATA` — a stable per-conversation key
raises OpenAI's cache hit rate. The loop-host gateway
(`ironclaw_loop_host::model_gateway::add_request_metadata`) is the one seam
that inserts it, and it is **never the raw thread id**: `ThreadId` is
caller-authoritative free text, so the gateway derives a domain-separated
SHA-256 of `HostManagedModelRequest.thread_id`, hex-encoded and truncated to
32 characters (`derive_prompt_cache_key`), before it ever reaches an
outbound request. The field is omitted, never backfilled from `run_id`, when
no thread id is known (a per-run key would fragment the cache across a
conversation's turns).

**OpenAI-compatible Chat Completions `prompt_cache_key`**: the same
metadata-sourced value also reaches the three OpenAI-compatible Chat
Completions transports, so provider-side prefix caches route consistently
regardless of which wire shape a turn happens to use:

- `rig_adapter.rs` (`RigAdapter::prompt_cache_key`, called from all four
  `LlmProvider` methods): merged into rig-core's `additional_params` via the
  same `merge_additional_params` fill-missing-only helper used for provider
  defaults, so it never clobbers an existing key. Gated on
  `prompt_cache_key_supported`, a dedicated flag set `true` by the generic
  OpenAI-compatible, DeepSeek, and OpenRouter factories — every rig-core path
  here that serializes an OpenAI Chat Completions request. It stays **false**
  for the Anthropic protocol, where
  `prompt_cache_key` is meaningless and `additional_params` already carries
  `cache_control`, and for the native Gemini and Ollama protocols, whose
  request shapes are not OpenAI Chat Completions.
- `nearai_chat.rs` (`NearAiChatProvider::prompt_cache_key`): a
  `#[serde(skip_serializing_if = "Option::is_none")] prompt_cache_key: Option<String>`
  field on `ChatCompletionRequest`, populated from request metadata in all
  four `LlmProvider` methods.
- `github_copilot.rs` (`GithubCopilotProvider::prompt_cache_key`): same
  field/gate shape on `OpenAiRequest`, populated in `complete()` and
  `complete_with_tools()`.

**Kill switch**: `RegistryProviderConfig`/dedicated provider
`unsupported_params`
accepts `"prompt_cache_key"` (validated against `registry.rs`'s
shared `provider.rs::UnsupportedParam::VALID_NAMES`) so an operator can
suppress the field per provider when a server 400s on unknown fields. The
checked-in Groq definition uses this switch because Groq caches supported
models automatically and does not accept this request extension. The
shared `provider.rs::prompt_cache_key_from_metadata` helper applies that gate
before reading metadata for rig, NEAR AI, GitHub Copilot, Codex ChatGPT, and
OpenAI Codex adapters. Catalog resolution carries the same list through
`RegistryProviderConfig` or `ResolvedDedicatedProviderConfig`; the latter
populates `NearAiConfig` or `OpenAiCodexConfig` for the corresponding dedicated
backend.

## rig_adapter.rs Details

`RigAdapter<M>` bridges any rig-core `CompletionModel` to `LlmProvider`. It is used in production for the OpenAI-compatible Chat Completions providers (Tinfoil, Groq, … and `openai` with a custom `base_url`), Ollama, DeepSeek, OpenRouter, and native Gemini; Anthropic (both credentials) and `openai` on the standard endpoint use native providers instead. Key behaviors:
- **Per-request model overrides** are forwarded through rig-core's typed request model field, preserving one serialized top-level `model` key.
- **Provider-native tool schema policy** (`with_tool_schema_policy`, default `StrictOpenAi`): OpenAI strict-mode targets get `additionalProperties: false`, every property in `required`, and optional fields nullable via `"type": ["T", "null"]`; Gemini, Ollama, and non-`openai/*` OpenRouter models get `FlattenOnly` (top-level combinators flattened, optional fields left optional) so they neither receive bloated schemas nor spend output tokens on `"optional_field": null`. Unset-optional `null` placeholders are still stripped from returned calls.
- **OpenRouter Anthropic caching** (`with_automatic_prompt_cache`): `anthropic/*` models routed via OpenRouter carry OpenRouter's top-level automatic `cache_control` marker (`ANTHROPIC_CACHE_RETENTION`; `ttl: "1h"` under `long`) and are priced with the matching write multiplier / read discount. No explicit block markers: rig's Anthropic-native last-tool marker cannot ride an OpenAI-shaped request.
- **System messages** are extracted into the rig-core `preamble` field (concatenated with newlines if multiple).
- **Tool call IDs** are generated (`generated_tool_call_{seed}`) if the provider returns empty/whitespace IDs.
- **Tool name normalization**: strips `proxy_` prefix if it matches a known tool (handles some proxy implementations).
- **OpenAI-compatible reasoning-only responses**: rig-core 0.36 `reasoning_content` is preserved separately from assistant text by both plain and tool-capable non-streaming completions.
- **Rig's OpenAI client uses Chat Completions** (`completions_api()`), never rig's Responses path — that path panics when tool results are sent back (rig-core doesn't thread `call_id` through `ToolCall`). `openai` on the standard endpoint uses the crate's own Responses engine instead (`openai_codex_provider.rs`, API-key route), gated by `openai_responses_api_base` in `lib.rs`: only provider id `openai` with an empty base URL or `https://api.openai.com[/v1]` qualifies, so proxies and self-hosted OpenAI-compatible servers keep Chat Completions. The API-key route sends `max_output_tokens`, `temperature` (non-reasoning models only), and native JSON-object mode, strips `reasoning` / `text.verbosity` for non-reasoning models, and has no stop-sequence field (the Responses API does not take one, so `stop_sequences` is not sent).

## Streaming Support

`LlmProvider` exposes `complete_streaming()` and `complete_with_tools_streaming()` for provider text deltas. Native streaming is enabled only where IronClaw observes an authoritative terminal event and the provider's exact finish reason: the rig-backed providers (see below), NEAR AI, Anthropic (API key **and** OAuth — `message_stop` / `stop_reason`, mapped through `map_provider_finish_token`, so `max_tokens` → `Length`, `refusal` → `ContentFilter`), and the OpenAI Responses engine (Codex routes and the `OPENAI_API_KEY` route — `response.completed` / `response.incomplete` with `incomplete_details.reason`, refusals → `ContentFilter`; a `Length`/`ContentFilter` stop is never promoted to `ToolUse`).

**Rig-backed providers answer live below rig** (`rig_adapter/live.rs`): rig-core 0.36's own streams are not lossless (the shared OpenAI-compatible driver, OpenRouter, DeepSeek and Gemini drop the finish reason and cannot tell truncation from completion; Ollama's NDJSON reader splits on raw chunk boundaries and discards error bodies), and its buffered path is. So `LiveClient`, the HTTP client those factories hand to rig, sends a call made through a streaming entry point as a streamed request, tells every text and reasoning fragment to the sink as it arrives, and puts the fragments together into the body a whole answer would have had; rig parses that one. Finish reason, tool calls, reasoning artifacts and usage therefore come from the same code either way — `live_answer_tests.rs` compares the two for every protocol. An answer that ends without a finish reason, `[DONE]` or `done` is `LlmError::StreamInterrupted`; an error frame in the middle is classified as the HTTP refusal it stands for. A server that rejects streamed requests (a 4xx/501 that names the stream) is asked again for the whole answer, and from then on only for that; one that ignores `stream: true` and answers whole is taken at its word. A Chat Completions tool call whose arguments are no JSON does not cost the answer, live or whole (rig would refuse all of it): the call arrives with `ToolCall::arguments_parse_error` set, and the model gateway tells the model. Gemini OAuth, GitHub Copilot, and Bedrock remain buffered. rig's own streaming path (`native_streaming`) stays off.

**Streaming timeouts** (Anthropic, OpenAI Responses, NEAR AI): no total wall-clock cap. The shared streaming client (`hardened_streaming_client_builder`) bounds connect (10 s) and keepalive; `request_timeout_secs` (default 60 s, `LLM_REQUEST_TIMEOUT_SECS`) bounds response headers and then the gap between progress. Anthropic re-arms its idle deadline only on semantic progress (text, thinking, signature, tool-call id/name/argument fragments, the stop reason) — `ping`, `message_start`, and usage-only frames do not keep a stalled stream alive. The Responses engine re-arms on every SSE event (the API sends no keepalive frames). Buffered calls on the native providers keep the total request timeout.

**Rig buffered timeout:** the rig HTTP client is built from `hardened_streaming_client_builder` (no total timeout — it cut any answer that took longer than `request_timeout_secs`, 60 s by default). `RigAdapter::bounded_completion` bounds each buffered call instead: `config::buffered_completion_timeout` keeps an explicitly configured `LLM_REQUEST_TIMEOUT_SECS` as it is and raises the 60 s default to `BUFFERED_COMPLETION_TIMEOUT_SECS` (300 s). A timeout surfaces as `LlmError::RequestFailed`. A call answered live has no total bound: the same duration bounds how long the model may say nothing, before its first fragment and between two of them, and only model output re-arms it (comments that keep the line open do not). It reports `progress()` every 20 s while it waits.

**Anthropic thinking replay**: streamed and buffered Anthropic responses return signed `thinking` / `redacted_thinking` blocks as `reasoning_details`. A routed reasoning effort (`REASONING_EFFORT_METADATA`) sends `output_config.effort` and, where the request shape allows, adaptive thinking; on tool requests thinking is enabled only when the in-progress tool loop's last assistant message carries a signed block (`thinking_replay_safe`), which is then replayed verbatim ahead of its `tool_use`. Without a routed effort, tool requests keep thinking off (unchanged).

Text deltas are advisory UI progress; the returned response remains authoritative for text, tool calls, finish reason, reasoning artifacts, and usage. Provider decorators must forward both streaming methods. Retry or failover must not append a replacement after visible partial text unless the sink advertises atomic text-replacement support. The response cache bypasses lookup for streaming calls because a stored response cannot reproduce provider deltas honestly.

## Trace Recording

Set `IRONCLAW_RECORD_TRACE=1` to enable live trace recording via `RecordingLlm`. Traces are JSON files containing: memory snapshot, HTTP exchanges from tools, and LLM steps (user inputs, text responses, tool call responses). Replay these in E2E tests via `TraceLlm`. Configure output path with `IRONCLAW_TRACE_OUTPUT` (default: `trace_{timestamp}.json`).

Arguments derived from an earlier tool result use an exact `$trace_result`
marker with the original `tool_call_id` and an RFC 6901 JSON Pointer.
