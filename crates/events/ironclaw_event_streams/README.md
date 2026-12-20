# ironclaw_event_streams

The transport-neutral stream manager: subscription authorization, RAII
admission control, bounded live/replay stitching, and lag and rebase handling.
It never sends. It is a separate crate because keeping it apart from
projections means subscription state can never leak into fold logic.

- **Family / layer:** `crates/events/` / `substrates` · **Package:** `ironclaw_event_streams` · **Manifest:** `crates/events/ironclaw_event_streams/Cargo.toml`
- **Use this when:** a product surface needs a projection subscription
  authorized, admitted, and fed — snapshot, replay, or live — without knowing
  its transport.
- **Don't use this when:** you need SSE/WebSocket/channel framing (→ the
  transport crates in `crates/product/`), projection folding (→
  `ironclaw_event_projections`), or outbound *delivery* (→
  `ironclaw_outbound` and the product delivery coordinator).

## Public surface

- `EventStreamManager` — the construction entry point, generic over its
  injected collaborators: projection access policy, subscription admission
  policy, live-update source, redaction validator.
- The RAII admission permit family (an abandoned subscription always releases
  its slot) and the bounded-buffer subscription types with explicit lag and
  rebase signals (`types`, `admission`).
- `ProjectionRedactionValidator` + `NoExposureProjectionRedactionValidator` —
  the stream-boundary redaction check that runs before anything crosses a
  wire.
- `ProjectionStreamError`; the update-source seam (`update_source`).

## Depends on / consumed by

- **Internal deps (normal):** `ironclaw_event_projections`,
  `ironclaw_host_api` (including its turn vocabulary), and
  `ironclaw_outbound` — the last only for the `ProjectionUpdateRef` type on
  the delivery-status payload (`ironclaw_event_log` appears only as a dev-dependency).
- **Consumed by 1 workspace crate** (reproduce:
  `grep -rl '^ironclaw_event_streams = ' --include=Cargo.toml crates`):
  `ironclaw_assistant`, which adapts subscriptions into product transports.

## Invariants

- **Authorize before anything.** The actor/scope/view/target check must pass
  before any snapshot, replay, or live delivery is returned; tenant/user scope
  is authority-bearing.
- **Replay says how complete it is.** `ProjectionUpdateSource::replay_after`
  returns a `ProjectionReplayPage` whose outcome is `Complete`,
  `MoreAvailable`, or `RebaseRequired`. The manager pages through
  `MoreAvailable`; on `RebaseRequired` it reloads the durable snapshot
  (a `RebaseRequired` item on a cursor resume) and replays from its cursor,
  and ends the stream with `Lagged` if the gap is still there. Only
  reconstructible envelopes count as a gap: an evicted `ThreadLiveUpdate` is
  an ephemeral hint, served from whatever window is retained.
- **Watch and push are two decisions.** Subscription authorization never
  implies delivery eligibility; this crate plans no pushes, and a write path
  into outbound from here is always a defect.
- **Fails closed at the boundary** on raw prompts, tool input/output, secrets,
  host paths, provider errors, invocation fingerprints, approval reasons,
  lease material, and backend diagnostics (redaction validator).
- **No transport, no sends, no durable store, no direct evidence access** —
  the `BoundaryRule` in `reborn_dependency_boundaries.rs` forbids
  `ironclaw_event_log`, `ironclaw_event_store`, `ironclaw_filesystem`, and
  every transport/product crate; same-layer edges pinned in
  `reborn_same_layer_edge_inventory.rs` (`event_streams →
  {event_projections, outbound}`).
- **Test through `EventStreamManager`** when a helper gates access, admission,
  redaction, or source subscription — not the helper alone.

## Tests

```bash
cargo test -p ironclaw_event_streams
cargo test -p ironclaw_architecture_tests
```

## See also

- Working rules: [`AGENTS.md`](./AGENTS.md) (canonical crate guidance;
  `CLAUDE.md` points here).
- Family boundary: [`../AGENTS.md`](../AGENTS.md).
- Design record: PROPOSAL §6.3.4;
  `docs/internal/reborn/target-architecture/families/events.md`.
