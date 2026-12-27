# Parked features

These features were written but never switched on: no product path called them.
They were taken out of the tree because unused code still has to be compiled,
tested and kept in step with every change around it. They are listed here because
the idea may be wanted later.

Nothing is lost. Every file is in the history of `main` at commit `daf3e88567`:

```bash
git show daf3e88567:<path>              # read one file
git checkout daf3e88567 -- <path>       # bring a whole file or folder back
git log -S'<name>' -- <path>            # find the change that removed a name
```

A restored file will need its `mod` line, its exports and its dependencies back,
and a caller. Bring a feature back together with the product path that uses it.

| Feature | What it did | Where it was (at `daf3e88567`) | What was missing |
|---|---|---|---|
| Text to speech | Spoke text through OpenAI or ElevenLabs | `crates/domains/ironclaw_llm/src/speech/` | A setting, a tool or button, and a caller |
| Speech to text | Turned a voice recording into text (OpenAI Whisper or a chat model) | `crates/domains/ironclaw_llm/src/transcription/`, `IncomingAttachment` in `crates/contracts/ironclaw_common/src/attachment.rs` | Channels hand voice notes on as files; nothing asked for a transcript |
| Hooks that react to stored events | Ran an extension hook after an event was recorded | `crates/loop/ironclaw_hooks/src/points/event_triggered.rs`, `EventTriggered` in `crates/loop/ironclaw_hooks/src/dispatch/mod.rs` | Nothing subscribed the dispatcher to the event log |
| Hooks the agent writes itself | Let a run register a hook for its own duration | `crates/loop/ironclaw_hooks/src/self_authored.rs` | A tool to register one, and the sign-off channel its design asks for |
| Hooks that pause a run | Let a hook stop a tool call until a person answers | `crates/loop/ironclaw_turn_runner/src/hook_gate_refs.rs`; design in `crates/loop/ironclaw_hooks/docs/successors/01-prod-gate-ref-factory.md` | Nothing passed the gate factory to the hook middleware, so such a hook refuses instead |
| Read-only shell commands | Recognised shell commands that cannot change anything | `crates/kernel/ironclaw_host_runtime/src/first_party_tools/shell_read_only.rs` | No permission rule used the answer. Review the word list before trusting it |
| Skill sign-in block | Let a `SKILL.md` declare API keys and OAuth in its header | `SkillCredentialSpec` in `crates/domains/ironclaw_skills/src/types.rs`, checks in `validation.rs` | Nothing registered the keys. Files that have the block still load; it is ignored |
| Claude cache markers in the generic adapter | Marked what Claude may cache when called through `RigAdapter` | `with_cache_retention` in `crates/domains/ironclaw_llm/src/rig_adapter.rs`, `build_rig_request` in `rig_adapter/request.rs` | Replaced for all shipped providers by the native Anthropic transport, which caches the same way |
| Trace credit notices to a channel | Queued a message about new Trace Commons credit for sending later | `TraceCreditNoticeOutbox*` in `crates/domains/ironclaw_trace_commons/src/contribution/queue.rs` and `notice.rs` | No sender. The CLI still prints the summary. An old `credit_notice_outbox.json` stays on disk and is not read |
| Pictures in assistant messages | Showed images attached to an assistant message in the web chat | `generatedImages` and the image role under `crates/product/ironclaw_webui/frontend/src/` | The server never sends them |
| QA workbook checks | Compared a private QA spreadsheet with the routes and test evidence | `scripts/reborn_qa_matrix/` | The spreadsheet is not in the repository, and nothing ran the scripts |

## Removed for good

These were second versions of something the product does another way, so there is
no reason to bring them back: the extension activation transaction and the
removal-cleanup adapter framework, the MCP discovery authority, the failure lane
and retry classifiers, the second skill context source, the web app file store,
the unused file-backed budget store (spending limits themselves are unchanged),
the capability dispatch registry, the hot capability catalog, the outbound
`fetch_snapshot` call on event streams, the direct secret-store lease in runtime
HTTP requests (it was already refused), the self-hosted runner image, and the
Notion schema and prompt files that nothing read.
