# ironclaw_filesystem guardrails

`ironclaw_filesystem` is the **universal storage dispatch fabric** for IronClaw.
There is one trait (`RootFilesystem`), one entry type (`Entry`), one mount
table (`CompositeRootFilesystem`). Every persistence concern in the workspace
(secrets, leases, processes, memory documents, project files, event logs,
engine state, settings, …) lives behind a single set of ops: `put` / `get` /
`delete` / `list_dir` / `list_dir_page` / `query` / `ensure_index` / `stat` / `begin` /
`append` / `tail`.

This supersedes the earlier "bytes mount; structured records stay typed"
boundary. The current rule is codified in
`docs/internal/reborn/contracts/filesystem.md` and `docs/internal/reborn/contracts/storage-placement.md`.

## What this crate owns

- `RootFilesystem` (`src/root.rs`) — the one trait every backend and the
  composite dispatcher implement.
- `Entry` / `VersionedEntry` / `RecordKind` / `RecordVersion` / `SeqNo` /
  `CasExpectation` / `ContentType` (`src/record.rs`) — the universal stored
  thing and its associated primitives.
- `IndexSpec` / `IndexName` / `IndexKey` / `IndexValue` / `IndexKind` /
  `Filter` / `Page` (`src/index.rs`) — declarative index/query primitives.
  No SQL strings cross this boundary.
- `BackendCapabilities` / `Capability` / `TxnCapability`
  (`src/types.rs`) — declared up front; mount-time validation refuses a
  backend that cannot serve what a consumer demands.
- `StorageTxn` / `EventRecord` (`src/backend.rs`) — supporting handle types.
- `CompositeRootFilesystem` / `MountDescriptor` / `PathPlacement`
  (`src/catalog.rs`) — the longest-prefix mount table and inherent catalog inspection.
- `ScopedFilesystem` (`src/scoped.rs`) — the invocation-scoped view that
  higher-level stores accept in their constructor. Performs the permission
  check against `MountView` before any backend dispatch.
- Backends: `DiskFilesystem`, `PostgresRootFilesystem`,
  `LibSqlRootFilesystem`, `InMemoryBackend`, `HsmBackend`. All implement
  `RootFilesystem` (re-derive with
  `rg -n "impl RootFilesystem for" src/`).
- `PostgresConnectionPool` (`src/postgres.rs`) — the workspace's own carrier for
  an opened `deadpool_postgres::Pool`. This crate is the Postgres substrate, so
  the driver is a chartered dependency *here*; crates above that only pass a
  pool along name this type instead, so a third-party type stops appearing in
  their public APIs (PROPOSAL §6.3.2/§11.2.6). It is a carrier, not an
  abstraction — `driver()` / `into_driver()` hand the pool to code that actually
  runs SQL — and it deliberately does **not** implement `Deref` (an implicit
  unwrap would let the driver back into a signature unnoticed) or a derived
  `Debug` (the driver's own `Debug` prints host/user/dbname/port).
  `crates/app/ironclaw_architecture_tests/tests/reborn_persistence_driver_boundary.rs`
  pins which crates may link the driver at all.
- Backend containment checks (symlink traversal, mount escape, raw-host
  path prevention).
- `FaultInjecting` (`src/fault.rs`, behind the `test-support` feature) — a
  fault-injecting + op-recording `RootFilesystem` decorator. Downstream tests
  wrap the real backend in it (`SecretStore::ephemeral_over`,
  `FaultInjecting::new(InMemoryBackend::new()).with_fault(...)`) and drive their
  **genuine** `Filesystem*Store` against injected backend faults — exercising
  the store's real encryption/CAS/`FilesystemError -> DomainError` mapping.
  **Do not hand-roll a per-crate `impl RootFilesystem for …Failing…` fault
  fake, and do not add a whole-trait `impl SomeStore for …Failing…`** that
  bypasses the production store: use this decorator so the fault flows through
  the real code path. Known limits (kept deliberately narrow): it gates by
  `FilesystemOperation` only — **not** by `CasExpectation` (can't fault "only
  versioned writes"), and it injects errors + records ops only — it is **not**
  a synchronization primitive (a test needing a read/write *interleaving*
  barrier keeps its own tiny delegating filesystem, which is not a fault fake).
  Genuinely **domain-behavioral** doubles stay hand-rolled and must carry a
  `// domain-state fake, not an I/O fault` comment: fakes that return
  valid-but-wrong records, drop reservation ids, or need a store method to
  return `Ok(None)`/a non-`FilesystemError` domain error a backend fault can't
  produce (e.g. `ProcessError::ProcessResultUnavailable`, TOCTOU
  present-then-absent). If migrating a fake changes which domain error the test
  sees, that is a real coverage finding — fix the assertion to the production
  error, don't keep the fake's fiction.

## What this crate does NOT do

- Define a separate "backend trait" parallel to `RootFilesystem`. There is
  one trait. `CompositeRootFilesystem` is itself a `RootFilesystem` that
  dispatches by mount; there is no two-tier `Backend` / `Dispatcher`
  split. Adding a parallel trait is exactly the duplication this rework
  removed.
- Own product-shaped paths or schemas. Path conventions (`/secrets/...`,
  `/memory/...`, `/engine/threads/...`) live in the consumer crates.
- Hold raw host paths in public types. `HostPath` stays backend-internal
  and is not serializable.
- Depend on `ironclaw_*` domain or system-service crates. The full workspace
  dependency set is `ironclaw_host_api`, `ironclaw_safety` (one
  sensitive-path redaction predicate), `ironclaw_libsql_runtime` (connection
  admission — this crate never builds its own pool), and
  `ironclaw_observability`; anything beyond that set is a boundary
  violation.

## Invariants new code must preserve

1. **One trait, one Entry, one dispatch fabric.** Adding a parallel
   trait/type to handle a special case is a sign to either widen `Entry`
   or extend `RootFilesystem`. Don't fork.
2. **CAS is the floor.** Every multi-step store operation (claim, consume,
   transition) is implemented with `put(_, _, CasExpectation::Version)` +
   retry on `FilesystemError::VersionMismatch`. Consumers must never assume
   `begin`/`StorageTxn` is available; backends that don't expose it return
   `Unsupported` and that must be a working path.

   **Use the shared `cas_update` helper — never a per-record mutex.** Every
   filesystem read-modify-write MUST go through
   [`ironclaw_filesystem::cas_update`](src/cas.rs) (bounded CAS-retry +
   jittered backoff + overall timeout + fail-closed capability gate). Do NOT
   wrap a filesystem RMW in a per-record `tokio::sync::Mutex`
   (`FILESYSTEM_RECORD_LOCKS`-style) held across the backend `get`/`put`
   `.await`: it is a redundant in-process serializer over a backend that
   already does versioned CAS, and under burst it convoys every same-scope
   writer behind one stalled writer (the 2026-06-24 runtime wedge). It also
   tends to leak (a strong-`Arc` map that is never pruned). A handful of
   pre-existing stores still guard their CAS loop with a per-key mutex map
   instead of going lock-free; those are tracked for the same migration and
   are not a model to copy. All NEW mount-backed durable read-modify-write
   code — and every store already brought under the `cas_update` migration
   — must go through `cas_update`; do not re-copy the retry/backoff loop
   into a store. `cas_update` fails **closed** on a non-CAS backend
   (`CasUpdateError::CasUnsupported`) rather than falling back to a blind
   `CasExpectation::Any` overwrite; all production store mounts resolve to
   CAS-capable db/in-memory backends (`DiskFilesystem` is byte-only and is
   structurally unreachable from those mounts), so fail-closed is correct.
   See `docs/internal/plans/2026-06-25-cas-migration.md`.

   **Pre-existing lock-free CAS retry loops (illustrative, not exhaustive):**
   several stores predate the `cas_update` helper and still drive their own
   local `put_with_cas` retry loop instead of calling it. The entries below
   are the ones actively tracked for migration today — they exist to orient
   you to the pattern, not as a complete inventory of every such site in the
   workspace. Do not copy any of these loops as a precedent for new code,
   and do not treat a store's absence from this list as license to write a
   new local retry loop instead of calling `cas_update`.

   - `ironclaw_threads::filesystem_service` drives `write_new_message`,
     `reserve_sequence_via_thread_record` (the legacy fallback for backends
     without native sequence reservation; `reserve_sequence` itself is now
     row-native), `apply_message_update`, `append_capability_display_preview`,
     `create_summary_artifact`, and the
     message-row writer through a local `put_with_cas` retry loop (lookup keys
     are indexed projections on that same row; only `ensure_thread` was
     migrated onto `cas_update`). These
     loops are already lock-free (no per-path mutex),
     so they are not the convoy hazard `cas_update` was introduced to fix;
     migration to `cas_update`'s fail-closed semantics is a deferred
     follow-up tracked as a sibling to #5274.
   - `ironclaw_conversations::conversation_state_store::save_state` and
     `ironclaw_assistant::filesystem_ledger`
     (`begin_or_replay` / `settle` / `release` / `try_acquire_prune_lease`)
     are further pre-existing examples of the same lock-free retry-loop
     pattern, pending the same migration.

   See `docs/internal/plans/2026-06-25-cas-migration.md` for the migration tracker.
3. **Capabilities are declared, not discovered.** A backend that cannot
   serve an `IndexKind::Vector` or a `Filter::Range` declares so up front
   via `BackendCapabilities`; mount-time validation refuses the attachment.
   Runtime `Unsupported` errors are a fallback, not the primary signal.
4. **Indexed projection is the only queryable surface.** Backends never
   parse `Entry::body` to evaluate filters. Everything queryable lives in
   `Entry::indexed`. This keeps the indexing contract portable across SQL,
   filesystem-sidecar, and HSM backends.
5. **Request queries are bounded index traversals.** Ordered request paths
   use `query_ordered`, name the declared exact/prefix index, and carry a
   keyset cursor. Backends fail closed when the equality-filter prefix,
   ordering key, and tie-breaker are not covered by that declaration. Do not
   reconstruct a materialized view by listing directories, offset-walking all
   rows, or sorting a full result set during a request or normal startup.
   Exact/prefix declarations install write-maintained ordered projections but
   never backfill rows already present, including in-memory, libSQL, and
   PostgreSQL backends. Historical backfills are explicit migration
   operations. Equality keys that identify the tenant/domain partition must
   lead the declared index; a path predicate applied after a global ordering
   key does not satisfy this rule.
6. **Encryption-at-rest is a backend decorator.** `EncryptedBackend`
   (forthcoming) wraps an inner backend and encrypts `Entry::body` plus any
   `IndexValue::Bytes` projection while letting scalar indexed projections
   (`scope`, `status`, …) pass through unencrypted. `SecretStore` and other
   sensitive-data stores never own encryption code — they write plaintext
   `Entry` values through a `ScopedFilesystem` whose mount happens to be
   wrapped in encryption.
7. **No raw host paths leak.** Backends translate `VirtualPath` /
   `ScopedPath` to host paths internally and never carry host paths in
   public types or error display output.
8. **Tenant/user virtual-path scoping is preserved.** Multi-tenant
   deployments rely on the path prefix to route to per-tenant mounts. New
   persistence behavior must keep the scope keys in the path, not
   exclusively in `Entry::indexed`.

9. **Versions never repeat for a path (2026-11-17).** A `RecordVersion`
   is the CAS token, so it must never return to a value a path already
   held — across delete + recreate included, or a token captured against a
   deleted incarnation authorizes a CAS write or a `delete_if_version`
   against the new one (ABA). Every delete keeps the removed record's
   version as the path's high-water mark — `InMemoryBackend`'s
   `version_floors`, the `root_filesystem_version_floors` table on libSQL
   and PostgreSQL (`migrations/V35__root_filesystem_version_floors.sql`) —
   written in the same transaction (libSQL) or the same statement
   (PostgreSQL) as the delete; every create (`put` `Absent`/`Any`,
   `create_subtree_atomic`, `write_file`, `append_file`) starts above it.
   Marks are never removed (a recreated path keeps raising its own), in
   keeping with "LLM data is never deleted". Values stay opaque: compare
   them only for equality; a never-deleted path still starts at the first
   version. Backends without record versions (`DiskFilesystem`, always 0,
   no `Version` CAS) are outside this invariant; `HsmBackend` inherits its
   inner backend's. Gate: `versions_never_repeat_across_delete_and_recreate_contract`
   in `tests/db_root_filesystem_contract.rs`, on all three backends.

   *PostgreSQL concurrency:* writers there run concurrently under READ
   COMMITTED, so a version computed from a statement snapshot could repeat
   (two writers suffice: A updates v1→v2 uncommitted, B's create computes 2,
   A deletes and commits, B inserts v2). Every entry write — record create,
   CAS update, delete, and the directory rows `create_dir_all` creates —
   therefore takes a transaction-scoped advisory lock on its path, and no
   writer bypasses it: `pg_advisory_xact_lock(1229080147, hashtext(path))`,
   the two-int form under this filesystem's namespace `0x49524653` ("IRFS"),
   which PostgreSQL keeps apart from every one-bigint advisory key
   (`migrations/V36__root_filesystem_record_path_locks.sql` lists the other
   advisory-lock users and why a collision only over-serializes). A create
   computes its version only after the lock is granted — inside the
   VOLATILE `root_filesystem_next_record_version`, whose query takes a fresh
   snapshot after the wait. The lock lives until the writer's transaction
   ends, so an open `StorageTxn` keeps a path serialized through all its
   statements. A conflict with a directory row is refused inside the write
   statement itself (`write_file`, `append_file`, `put`), never by a
   pre-check alone, so a directory row is never turned into a file.
   Deadlock-free for every single statement: each takes the path lock before
   any row lock, and multi-path statements take path locks in sorted path
   order (subtree `delete` locks every removed path `ORDER BY path`;
   `create_subtree_atomic` inserts in path order; `create_dir_all`
   allocates its prefixes `ORDER BY path`). A multi-statement `StorageTxn`
   that writes several paths in different orders can still deadlock, exactly
   as it already could on row locks; PostgreSQL detects that and aborts one
   transaction. A hash collision only makes two unrelated paths wait for
   each other. Cost: one advisory lock per entry write, taken inside the
   write statement — no extra round trip. Pinned by
   `tests/postgres_recreate_version_race.rs`, which replays that two-writer
   schedule and a `create_dir_all` landing between `append_file`'s
   directory pre-check and its insert. In-memory (one mutex) and libSQL (one
   writer lane) already serialize writers.

   *Floor growth:* one row per distinct deleted path, kept forever (no
   expiry): an expired mark would reopen the repeat it exists to prevent.
   That is the price of the invariant.

   *Compatibility / rollback:* the floors table is additive (created by the
   ordinary migration run; no existing row changes; old binaries ignore
   it). A path deleted *before* the upgrade has no mark, so its first
   recreate after the upgrade may restart at version 1 once — exactly the
   pre-upgrade behaviour, reachable only with a token captured before the
   upgrade against a record already deleted then; every delete after the
   upgrade records its mark. Rolling back is leaving the table (unused) or
   dropping it, which returns recreates to restarting at 1.

10. **Vector ANN only proposes; exact cosine decides (2026-12-02).**
   `Filter::VectorNearest` results are defined by exact cosine similarity
   over every rankable row under the query prefix (`src/vector.rs`:
   `score_indexed_embedding`, `rank_scored` — descending score, ascending
   path). A declared `IndexKind::Vector { dim }` may additionally carry a
   backend-native approximate nearest-neighbour side index — libSQL
   `libsql_vector_idx` (`src/libsql/vector_ann.rs`), PostgreSQL pgvector
   HNSW (`src/postgres/vector_ann.rs`) — but it only proposes an
   oversampled candidate pool (`ann_candidate_budget`: `max(4·limit, 64)`,
   capped at 1000; larger requests use the exact scan). Candidates are
   re-read from `root_filesystem_entries` and re-scored exactly, so scores,
   order, the rankable set, and any caller-side relevance floor are
   identical on both paths; only recall can differ, and only once a prefix
   holds more rankable rows than the pool.

   The side index is optional and never required: no native vector support
   (libSQL build without the extension; PostgreSQL without pgvector, or a
   role that cannot `CREATE EXTENSION`), a prefix outside
   `[A-Za-z0-9_/.-]`, or a failed build leaves the declaration in place and
   the query on the exact scan. It serves only a query whose prefix equals
   the declaring prefix and whose key and dimension match the spec — each
   spec has its own side table, which is how embedding spaces and
   dimensions stay apart. It is kept in sync by `AFTER INSERT/UPDATE/DELETE`
   triggers on `root_filesystem_entries` (so every write path is covered)
   and backfilled once when built; the build is the one-time, prefix-bounded
   index materialization, not a request-path scan. On PostgreSQL the build
   creates the triggers before the backfill inside one transaction under the
   one-bigint advisory lock `824_917_211`, so no concurrent write is missed;
   the trigger lock briefly holds writers to `root_filesystem_entries` until
   the build commits. Diagnostic: `vector_search_plan` on both SQL backends
   (`VectorSearchPlan::{Ann, BruteForce}`). Gate:
   `tests/vector_ann_parity.rs` (in-memory reference vs libSQL, PostgreSQL
   with pgvector, PostgreSQL without), including a recall/latency benchmark
   scaled by `IRONCLAW_VECTOR_ANN_BENCH_ROWS` / `_DIM`.

   *Compatibility / rollback:* additive objects only (side tables, ANN
   indexes, triggers, the `root_filesystem_embedding_vector` and
   `root_filesystem_vector_ann_sync` functions); no existing row or
   migration changes, and old binaries keep brute-forcing (the triggers keep
   maintaining the side tables meanwhile). Rolling back is leaving them or
   dropping the side tables and their triggers.

## Legacy bytes plane (transitional)

`read_file` / `write_file` / `append_file` / `list_dir` / `list_dir_page` / `stat` /
`delete` / `create_dir_all` remain on `RootFilesystem` during the
migration window. Default impls route reads/writes through `put`/`get` so
existing backends (and existing consumer code) continue to work without
changes. These methods will be removed entirely once
`src/db.rs` is dissolved (task #17 of the storage rework). Do not add new
consumers of the legacy methods — new code should call `put`/`get`/
`query`/etc. directly.

Explicit migration work that must discover entries whose indexed projection
may be absent uses `list_dir_page` with its stable child-name continuation.
Production backends implement that traversal with memory bounded by the page
limit; request paths continue to use declared indexed projections.

## When you're editing this crate

- Run the full crate tests:
  `cargo test -p ironclaw_filesystem`.
- New `Entry` shapes (record kinds, indexed projections) belong in the
  consumer crate, not here. This crate only owns the trait surface and
  shared primitives.
- New backend implementations live as siblings under `src/` and implement
  `RootFilesystem`. Declare capabilities accurately; the mount table
  enforces them.
- Any change to the trait surface needs an accompanying
  `InMemoryBackend` test demonstrating the new op in
  `src/in_memory.rs::tests`.
