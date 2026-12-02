# Reborn Contract — Memory and Workspace Services

**Status:** Contract-freeze draft
**Date:** 2026-04-25
**Target crate:** `crates/domains/ironclaw_memory` (provider-neutral contract) + `crates/extensions/packages/memory-native` (native provider implementation), plus service composition crates
**Depends on:** [`host-api.md`](host-api.md), [`filesystem.md`](filesystem.md), [`storage-placement.md`](storage-placement.md), [`network.md`](network.md), [`secrets.md`](secrets.md), [`events-projections.md`](events-projections.md)

---

## 1. Purpose

`ironclaw_memory` owns durable memory/workspace document semantics for Reborn.

> **Crate split (#3537 lift):** `ironclaw_memory` is now the provider-neutral
> contract (the `MemoryService` trait, operation DTOs, and scope/path/metadata
> value types). The concrete native implementation of the responsibilities below
> — repository seams, chunking/indexing/full-text and hybrid search, prompt-context
> assembly, and seeding/bootstrap/profile sync — lives in
> `ironclaw_memory_native`. A provider crate depends on `ironclaw_memory`, never
> the reverse.

It is responsible for:

- memory-specific virtual path grammar;
- repository seams for DB-backed memory documents;
- memory backend plugin contracts;
- metadata and `.config` inheritance;
- chunking, indexing, embeddings (through an injected port), and search;
- memory service facades over shared backends;
- prompt-context assembly policy;
- seeding/bootstrap/profile sync policy;
- memory layers and multi-scope reads.

It is not responsible for:

- generic filesystem mount/catalog logic;
- authorization/grant evaluation;
- runtime dispatch;
- secret storage/injection;
- network policy enforcement internals;
- event transport protocols.

---

## 2. Scope model

Memory scope includes:

```text
tenant_id  required
user_id    required
agent_id   optional first-class scope
project_id optional
```

`AgentId` is preserved for production parity with the existing `memory_documents.agent_id` partition.

The canonical Reborn memory path should include agent scope:

```text
/memory/tenants/{tenant}/users/{user}/agents/{agent-or-_none}/projects/{project-or-_none}/{relative/path}
```

The current implementation path without `agents/{agent}` is transitional. Contract-finalizing implementation work must add `AgentId` before declaring memory service parity complete.

Rules:

- `_none` is reserved and means an absent optional scope;
- backends receive a host-resolved `MemoryContext` and must not widen authority;
- memory plugins do not decide tenant/user/project/agent authority;
- all persistence, search, events, resources, and audit records must carry the relevant memory scope.

---

## 3. Source-of-truth storage

Built-in memory source of truth reuses existing production schema where viable:

```text
memory_documents
memory_chunks
memory_chunks_fts        # libSQL FTS5
memory_document_versions
```

Mapping:

```text
MemoryScope
  tenant_id + user_id + optional agent_id + optional project_id

Existing DB shape
  user_id  = scoped owner key, e.g. tenant:{tenant}:user:{user}
  agent_id = optional AgentId when present
  path     = relative path, with project prefix where needed
```

Project mapping may continue to use:

```text
projects/{project_id}/{relative_path}
```

until a migration changes the physical schema. Any migration must preserve read compatibility for existing rows.

---

## 4. Low-level backend contracts

The low-level public contracts are:

```rust
MemoryBackend
MemoryBackendCapabilities
MemoryContext
MemorySearchRequest
MemorySearchResult
RepositoryMemoryBackend
MemoryDocumentScope
MemoryDocumentPath
MemoryDocumentRepository
MemoryDocumentIndexRepository
MemoryDocumentIndexer
```

`MemoryBackendCapabilities` are backend support declarations, not extension capability declarations and not authority grants.

The distinction is intentional:

- extension capability declarations describe caller-visible actions such as `github.search_issues` and feed authorization, approval, lease, and runtime dispatch;
- memory backend support declarations describe what an already-selected backend can safely perform;
- backend support declarations never grant access by themselves. Host scope, authorization, leases, and filesystem mount authority are checked first.

Backend support declarations are still enforcement inputs. Unsupported behavior fails before backend side effects.

Examples:

- `file_documents = false` means file operations fail closed;
- `full_text_search = false` means search fails closed;
- plugin errors must be sanitized and scoped.

The current type name is `MemoryBackendCapabilities` for implementation continuity. A future cleanup may rename it to `MemoryBackendSupport` or similar, but the contract meaning is support declaration, not extension capability authority.

---

## 5. Service split

Reborn memory should expose focused services over the shared backend, not one monolithic production `Workspace` clone.

### 5.1 `MemoryDocumentService`

Owns user-facing document operations:

```text
read
read_primary
exists
write
append
append_memory
append_daily_log
delete
list
list_all
patch
```

Rules:

- writes target the primary scope unless explicitly routed through a layer;
- append and patch validate the final content, not only the delta;
- write/append/patch version previous content before mutation according to version policy;
- write/append/patch reindex after mutation according to metadata policy;
- system-prompt-file write safety is delegated to kernel-mediated prompt safety policy hooks;
- model-facing reads return a content hash; a rewrite may supply that hash as
  its expected prior state;
- scheduled loop runs must supply that expectation for full-document
  replacements; a scheduled run creates a new document through atomic append
  mode, while patch operations retain their operation-specific atomicity;
- the native provider enforces expected-content hashes atomically and returns a
  model-visible `conflict` when the document changed, without overwriting it;
- a native backend that cannot compare-and-write atomically fails closed rather
  than discarding the expectation;
- non-document providers may treat the expectation as best-effort only where
  their supported operation cannot overwrite prior content, and must document
  that limitation on their tool surface;

### 5.2 `MemorySearchService`

Owns:

```text
single-scope search
multi-scope search
full-text ranking
full-text + vector fusion (when an embedder is configured)
search config defaults
identity-document filtering
```

Rules:

- with no embedding provider configured (the default) search is full-text only: chunk hits are ranked by the backend, collapsed to one result per document by summed reciprocal rank, and normalized so the best document scores `1.0`;
- with an embedding provider configured (`[embeddings]`, 2026-11-11), the native provider receives a `MemoryEmbedder` port from composition (the tools, host-managed recall, and the WebUI Memory page all get the same one): the query is embedded and a `Filter::VectorNearest` branch runs beside full text; both branches' chunk hits feed the same reciprocal-rank sum (`1 / (60 + rank)` per hit), so a document found only by meaning still ranks and a document found by both ranks higher. `is_hybrid_match` is `true` exactly when both branches ranked the document;
- **relevance floor:** nearest-neighbour search always returns its top k, so vector hits below a minimum cosine similarity (`DEFAULT_MIN_VECTOR_SIMILARITY = 0.3`, per-request `with_min_vector_similarity`) are dropped before fusion. A query related to nothing returns nothing; unrelated documents are never injected into a prompt just because they are the least unrelated. Models whose unrelated pairs score high (`text-embedding-ada-002`, ~0.7) are only partly filtered at that floor;
- **vector-space identity:** every chunk vector is stored with its embedder's fingerprint (provider, model, dimension, request parameters such as a shortened `dimensions`) as the `embedding_fingerprint` indexed key, and the vector itself under a key derived from that fingerprint (`embedding_<128-bit hash>`), so the substrate's nearest-neighbour scan only ever sees vectors of the query's space (the space is the vector's key; the `embedding_fingerprint` label records the space the chunk was indexed with at write time, and a backfilled chunk can hold vectors of several) — switching to another model, even one of the same dimension, never mixes two spaces in one ranking. Vectors written before fingerprints existed (under the bare `embedding` key) are treated as incompatible: they are never read, the document is reached by full text, and its next write re-embeds it under the current fingerprint. Nothing is deleted to migrate; the old chunk rows are replaced by the ordinary chunk rewrite of that next write;
- **per-space vector index, read-lane re-declaration (2026-12-02):** search declares `IndexKind::Vector { dim }` named `memory_chunks_<space key>` at the scope prefix for the query's embedding space. Where the backend has a native ANN index (libSQL vector index, PostgreSQL pgvector HNSW) it proposes an oversampled candidate pool that is re-scored by exact cosine, so similarities, order and the relevance floor are unchanged and only recall can differ on very large scopes; otherwise the backend keeps its brute-force cosine scan (`crates/substrates/ironclaw_filesystem/CONTRACT.md` invariant 10). Re-declaring an existing index stays on the read lane (no DDL or libSQL writer per search), and a declaration failure only logs and falls back to the exact scan;
- **bounded waits:** a query embedding gets `QUERY_EMBEDDING_BUDGET` (1.5 s) and then searches full text only, so an embedding provider can delay a turn's prompt build by at most that; the two recall lanes of one prompt-context load share one query embedding (reused for the same scope + query for 10 s, failures included). A document reindex waits at most `INDEX_EMBEDDING_BUDGET` (20 s) for its chunk embeddings, in batches of at most 256 texts; a chunk over the embedder's per-input byte limit is stored without a vector on its own, and a batch that fails or times out leaves its chunks (and later ones) text-only while earlier batches keep their vectors. None of this fails the write;
- **re-embed backfill (2026-11-15):** a chunk with no vector in the current space — written before `[embeddings]` was enabled, after a failed embedding call, or under a previous model — is found by full text only until it gets one. `ironclaw_memory_native::MemoryReembedJob` gives it one without waiting for the next write: it scans every scope under `/memory/tenants`, embeds pending chunks in batches of `min(embedder max_batch, 256)` through the same host-injected embedder as `memory.write` (same mediated provider, network egress, and host-side key), paces calls, backs off on transient provider failures (HTTP 429/5xx, transport, timeout; the provider's `retry_after` is honored), and attaches each vector by a read-modify-write of the chunk's *current* record that inserts only the one vector key — vectors of other spaces included, nothing is deleted. The attach writes only while the document's content hash and the chunk's identity digest (body, indexed content, document path, chunk index, scope) still equal what was embedded: a rewrite deletes and recreates chunk paths, so versions restart and a version check alone could match a new chunk (ABA); a changed chunk is counted `superseded` and left untouched. Progress is a durable per-space CAS cursor at `/memory/.reembed/<vector key>`, so an interrupted run resumes; with no backlog a run calls no provider and writes nothing. Triggers: composition starts it in the background a minute after boot when the native binding has an embedder and the caller opted in — only `serve` does (`RebornRuntimeInput::with_background_memory_reembed`); one-shot commands, `zlo memory reembed` included, never start the worker (`MemoryReembedOptions::background()`: per run at most 2,000 chunk inputs sent — charged at dispatch, retries and later-superseded inputs included — and 64 provider calls, retries included; paused runs until done, `debug!` logging only), and the operator runs it with `zlo memory reembed` (`--dry-run` counts the backlog). Progress feeds `ironclaw_memory_reembed_chunks_total` / `ironclaw_memory_reembed_backlog_chunks` on the operator metrics scrape;
- **budgeted (2026-12-02):** every embedding call (index time, query time, re-embed backfill, and `/v1/embeddings`) is reserved against the caller's user and project usage accounts before it is sent, settled at the provider-reported tokens (the estimate when none is reported) and released on failure or cancellation — `ironclaw_loop_host::BudgetedEmbeddingProvider`, bound by composition to the same governor, seeding and overestimate factor as the model-call accountant (no accountant, e.g. the trusted-laptop profile: calls pass through unaccounted). The price is `[embeddings] price_per_1k_tokens_usd`, else the model catalog's (`text-embedding-3-small/large`, `text-embedding-ada-002`), else zero USD with tokens still counted. A reused query embedding (the 10 s reuse above) is not charged again. When the budget has no room nothing is sent: a write still stores the full text (searchable by keyword) and its result carries `degraded: {reason: "embedding_budget_exhausted", note}`; a search runs full text only and carries the same `degraded` field; `/v1/embeddings` answers `429`. The re-embed backfill treats a refusal as transient and backs off;
- secondary-scope identity/system-prompt documents are excluded from search results;
- Postgres should implement unified multi-scope search when practical;
- libSQL may use per-scope merge but must document score comparability limits.

### 5.3 `MemoryVersionService`

Owns:

```text
save version
get version
list versions
latest version lookup
prune versions
patch version behavior
```

Rules:

- empty previous content is not versioned;
- duplicate latest content hash is not versioned again;
- `skip_versioning` suppresses version creation;
- version attribution records the actor scope/user, not necessarily the target layer scope;
- caller-level APIs must verify ownership before using bare document IDs.

### 5.4 `MemoryLayerService`

Owns named read/write layers:

```text
private
shared/team
custom named layers
```

Rules:

- layer scopes must be namespaced and cannot collide with raw user IDs;
- layers declare readable/writable flags;
- writes to read-only layers fail closed;
- optional privacy classifiers may redirect sensitive shared-layer writes to private layers;
- redirects must be visible in the returned write result;
- layer metadata resolution happens in the target layer scope.

### 5.5 Prompt safety policy and reference prompt assembly

Prompt-injection write safety is kernel-mediated policy because these files can affect future execution context. Prompt assembly is loop/userland strategy over authorized memory reads, not a single kernel-owned behavior.

A reference prompt assembler may read prompt files such as:

```text
BOOTSTRAP.md
AGENTS.md
SOUL.md
USER.md
IDENTITY.md
SYSTEM.md
MEMORY.md
TOOLS.md
HEARTBEAT.md
context/profile.json
context/assistant-directives.md
```

Kernel-mediated safety rules:

- identity files are primary-scope only;
- stable identity files (`AGENTS.md`, `SOUL.md`, `IDENTITY.md`, `TOOLS.md`,
  and `BOOTSTRAP.md`) may be considered for default prompt assembly;
- personal identity files (`USER.md` and `context/assistant-directives.md`) are
  primary-scope only and excluded unless the resolved run profile explicitly
  allows personal context;
- `HEARTBEAT.md` is volatile routine/proactive context, not stable default-loop
  identity context;
- admin `SYSTEM.md` is admin-scope only and may be cached;
- `MEMORY.md` and daily logs may read configured secondary scopes only through explicit read-scope policy;
- group chat contexts exclude personal memory/profile/directives unless explicit policy allows them;
- writes to prompt-injected files are scanned by the safety sanitizer;
- empty writes used to clear bootstrap/profile state may bypass injection scanning only by explicit policy;
- raw prompt-injection details should not leak into unrelated events.

Loop/userland assembly rules:

- active loops may choose prompt order, summarization, model-specific formatting, and inclusion heuristics over authorized reads;
- loops that admit personal context must emit safe observability metadata such
  as admitted source count and source names, never raw file contents;
- that admission metadata is best-effort/eventually consistent; consumers must
  not rely on its absence before terminal turn events to prove personal context
  was not admitted;
- custom loops cannot bypass primary-scope identity filtering, group-chat privacy filtering, write-safety checks, or event/audit redaction;
- reference loop prompt assemblers are replaceable behavior, not memory backend source of truth.

### 5.6 `MemorySeedService`

Owns initial and upgrade seeding:

```text
README.md
MEMORY.md
IDENTITY.md
SOUL.md
AGENTS.md
USER.md
HEARTBEAT.md
TOOLS.md
.system/gateway/README.md
daily/.config
conversations/.config
.system/gateway/.config
BOOTSTRAP.md
```

Rules:

- seeds never overwrite user-authored content;
- fresh-workspace detection uses primary-scope identity docs;
- `BOOTSTRAP.md` is seeded only for truly fresh workspaces without an existing populated profile;
- import-from-directory is non-recursive unless explicitly extended and never overwrites existing docs.

### 5.7 `MemoryProfileService`

Owns:

```text
context/profile.json
USER.md profile section merge
context/assistant-directives.md
HEARTBEAT.md generation
profile prompt context inclusion
```

Rules:

- generated profile content uses delimiters and preserves user-authored sections;
- old auto-generated profile sections may be migrated;
- profile context is excluded from group chat;
- profile schema validation is explicit.

---

## 6. Metadata contract

`DocumentMetadata` supports:

```text
skip_indexing: Option<bool>
skip_versioning: Option<bool>
hygiene: Option<HygieneMetadata>
schema: Option<serde_json::Value>
extra fields preserved
```

Rules:

- metadata merges shallowly;
- document metadata overrides nearest ancestor `.config` metadata;
- `.config` lookup walks parent directories from nearest to root;
- `schema: null` means no schema;
- schema validation happens before persistence;
- schema validation errors are stable/sanitized and tied to virtual path, not host path.

---

## 7. Indexing

Indexing contract:

```text
write document
  -> resolve metadata
  -> validate schema
  -> persist document
  -> if skip_indexing delete chunks
  -> else chunk document
  -> if an embedder is configured, embed chunks (failure => text-only chunks)
  -> replace chunks if document content hash still matches
```

Rules:

- chunking preserves current production word-overlap behavior;
- chunk replacement is transactional per document;
- stale index replacement is skipped if document content changed during indexing;
- an index refresh failure after persistence should not corrupt stored document content or fail the write;
- production provider HTTP must go through `ironclaw_network`;
- provider credentials must be resolved through secret leases, not direct env leakage, unless the provider contract explicitly marks local no-secret operation.

The native provider writes text-only chunks (`embedding` unset). No embedding provider port or backfill exists.

---

## 8. Multi-scope read contract

A memory service has:

```text
primary scope       write target by default
secondary scopes    explicit read-only scopes
layer scopes        explicit named read/write scopes
```

Rules:

- primary scope is always first in precedence;
- secondary scopes never supply identity/system-prompt files;
- list/list_all merge and deduplicate results;
- if two scopes contain the same relative path, primary scope wins for direct reads;
- search excludes secondary identity/system-prompt docs;
- write APIs must never update a document found only through secondary read scope unless a layer write explicitly targets that layer.

---

## 9. Events and audit

Memory service events should use the durable event contract.

Minimum event classes:

```text
memory.document_written
memory.document_deleted
memory.document_indexed
memory.index_skipped
memory.search_performed
memory.layer_redirected
memory.prompt_context_built
memory.safety_rejected
```

Rules:

- events include tenant/user/project/agent scope;
- events do not include raw document contents by default;
- prompt context events do not include assembled prompts;
- sanitizer rejection events include stable reason categories, not full sensitive content;
- provider failures include sanitized provider/error kind.

---

## 10. Required acceptance tests

Delegated memory work must include relevant tests from this list:

- tenant/user/project/agent path isolation;
- legacy `agent_id` mapping compatibility;
- primary-only identity reads in multi-scope mode;
- secondary-scope identity filtering from list/search;
- layer namespace collision rejection;
- privacy redirect returns visible redirect metadata;
- `.config` inheritance and document override;
- `skip_indexing` deletes existing chunks;
- `skip_versioning` suppresses version creation;
- schema validation rejects before persistence;
- stale index replacement is skipped on concurrent content changes;
- full-text search ordering;
- provider HTTP path uses `ironclaw_network`;
- prompt-injected file sanitizer rejection through the service caller;
- PostgreSQL/libSQL parity for repository behavior.
