//! Tests for the composition root's default system-prompt identity source.
//!
//! A sibling file rather than an inline `#[cfg(test)]` module: the composition
//! budget gate (`scripts/ci/check-composition-budget.sh`) counts production
//! LOC and cannot parse an inline test module out of an otherwise-production
//! file, but it does exclude `tests.rs` siblings. Splitting keeps composition's
//! measured mass honest — this is assembly-layer test code, not assembly.

use ironclaw_host_api::{
    ids::{TenantId, ThreadId, UserId},
    turn::{ProductTurnContext, TurnOriginKind, TurnOwner},
};
use ironclaw_loop_contracts::{
    InMemoryRunProfileResolver, LoopRunContext, RunProfileResolutionRequest, RunProfileResolver,
};
use ironclaw_turns::{TurnId, TurnRunId, TurnScope};

use super::*;

async fn test_run_context() -> LoopRunContext {
    let profile = InMemoryRunProfileResolver::default()
        .resolve_run_profile(RunProfileResolutionRequest::interactive_default())
        .await
        .expect("profile resolves");
    let scope = TurnScope::new(
        TenantId::new("tenant-default-system-prompt").expect("valid"),
        None,
        None,
        ThreadId::new("thread-default-system-prompt").expect("valid"),
    );
    LoopRunContext::new(scope, TurnId::new(), TurnRunId::new(), profile)
}

async fn run_context_with_origin(origin: TurnOriginKind) -> LoopRunContext {
    test_run_context()
        .await
        .with_product_context(ProductTurnContext::new(
            origin,
            None,
            None,
            TurnOwner::Personal {
                user: UserId::new("prompt-test-owner").expect("valid user id"),
            },
        ))
}

/// Guidance a bound memory provider ships. Composition appends the
/// provider's text verbatim and owns none of it, so the tests use their own
/// fixture rather than any real provider's asset — if this were pinned to
/// memory-native's file, the test would be asserting that one provider's
/// wording instead of the composition rule.
const PROVIDER_GUIDANCE: &str = "## Persistent Memory\n\nprovider-shipped memory guidance.";

fn protocols_with_memory_guidance() -> SystemPromptProtocols {
    SystemPromptProtocols {
        memory_guidance: Some(PROVIDER_GUIDANCE.to_string()),
        ..SystemPromptProtocols::default()
    }
}

#[tokio::test]
async fn default_system_prompt_loads_and_resolves_as_identity_message() {
    let root = tempfile::tempdir().expect("tempdir");
    let storage_root = ironclaw_host_os::file::real_path(root.path()).expect("canonical root");
    let prompt_path = storage_root.join("system/prompts/default-system.md");
    seed_default_system_prompt(&storage_root, &prompt_path).expect("prompt seeds");
    let source = DefaultSystemPromptIdentitySource::try_new(
        storage_root,
        prompt_path.clone(),
        protocols_with_memory_guidance(),
    )
    .expect("prompt loads");
    let context = test_run_context().await;

    let candidates = source
        .load_identity_candidates(&context, PromptMode::TextOnly)
        .await
        .expect("load candidates");

    assert_eq!(candidates.len(), 1);
    assert_eq!(candidates[0].name.as_str(), DEFAULT_SYSTEM_PROMPT_NAME);
    assert!(
        prompt_path.exists(),
        "source should seed the editable standalone prompt file"
    );

    let content = source
        .resolve_identity_message_content(
            &context,
            candidates[0]
                .message_ref
                .as_ref()
                .expect("trusted identity has ref"),
        )
        .await
        .expect("resolve content")
        .expect("content exists");

    assert!(
        content
            .content
            .contains("When a tool result is partial, truncated, failed")
    );
    // Self-knowledge must be grounded in the published docs site rather than
    // recalled from training data (#6734): the prompt has to name the
    // llms.txt index and the `.md` raw-markdown suffix, or the model has no
    // way to look its own capabilities up. The guidance is ground knowledge
    // about the runtime, so it is appended in memory rather than seeded into
    // the user-editable file — otherwise only fresh installs would get it.
    assert!(
        !std::fs::read_to_string(&prompt_path)
            .expect("seeded prompt reads")
            .contains("docs.ironclaw.com"),
        "docs grounding must not be seeded into the user-editable prompt file"
    );
    // Same for the persistent-memory protocol (#7185): appended in memory so
    // existing installs get it, never written into the user's file.
    assert!(
        !std::fs::read_to_string(&prompt_path)
            .expect("seeded prompt reads")
            .contains("## Persistent Memory"),
        "memory protocol must not be seeded into the user-editable prompt file"
    );
    assert!(
        content.content.contains("## Persistent Memory"),
        "resolved prompt must carry the persistent-memory protocol"
    );
    // Tool-failure handling (relay the host's fix, don't repeat calls that
    // cannot succeed, never claim an unproven side effect) is appended in
    // memory too, so existing installs get it.
    assert!(
        content
            .content
            .contains(ironclaw_host_api::tool_failures::TOOL_FAILURE_PROMPT.trim()),
        "resolved prompt must carry the tool-failure section"
    );
    assert!(
        !std::fs::read_to_string(&prompt_path)
            .expect("seeded prompt reads")
            .contains("## When a Tool Fails"),
        "tool-failure section must not be seeded into the user-editable prompt file"
    );
    assert!(
        content
            .content
            .contains("https://docs.ironclaw.com/llms.txt"),
        "prompt must point capability questions at the docs index"
    );
    assert!(
        content.content.contains(".md"),
        "prompt must teach the raw-markdown `.md` suffix for docs pages"
    );
    assert!(
        !content.content.contains("tool_search"),
        "disclosure-off prompt must not mention the bridge tools"
    );
}

#[tokio::test]
async fn disclosure_active_appends_tool_search_protocol_to_system_prompt() {
    let root = tempfile::tempdir().expect("tempdir");
    let storage_root = ironclaw_host_os::file::real_path(root.path()).expect("canonical root");
    let prompt_path = storage_root.join("system/prompts/default-system.md");
    seed_default_system_prompt(&storage_root, &prompt_path).expect("prompt seeds");

    let off = DefaultSystemPromptIdentitySource::try_new(
        storage_root.clone(),
        prompt_path.clone(),
        SystemPromptProtocols::default(),
    )
    .expect("off source loads");
    let on = DefaultSystemPromptIdentitySource::try_new(
        storage_root,
        prompt_path,
        SystemPromptProtocols {
            disclosure: true,
            ..SystemPromptProtocols::default()
        },
    )
    .expect("on source loads");
    let context = test_run_context().await;

    async fn resolve_content(
        source: &DefaultSystemPromptIdentitySource,
        context: &LoopRunContext,
    ) -> String {
        let candidates = source
            .load_identity_candidates(context, PromptMode::TextOnly)
            .await
            .expect("candidates load");
        source
            .resolve_identity_message_content(
                context,
                candidates[0]
                    .message_ref
                    .as_ref()
                    .expect("trusted identity has ref"),
            )
            .await
            .expect("resolve content")
            .expect("content exists")
            .content
    }

    let off_content = resolve_content(&off, &context).await;
    let on_content = resolve_content(&on, &context).await;

    // The base prompt is preserved verbatim, and only the active source teaches
    // the search/describe/call protocol — so the model is actually told the
    // deferred long tail exists and how to reach it.
    assert!(on_content.starts_with(off_content.trim_end()));
    assert!(!off_content.contains("tool_search"));
    assert!(on_content.contains("tool_search"));
    assert!(on_content.contains("tool_describe"));
    assert!(on_content.contains("tool_call"));
    assert!(on_content.contains("Tool Discovery"));
    assert!(
        on_content.contains("When `tool_search` is present"),
        "bridged-mode guidance must be conditional on the outgoing surface actually advertising tool_search"
    );
    assert!(
        on_content.contains("When `tool_search` is absent"),
        "below-threshold guidance must direct the model to use the complete direct surface"
    );
}

#[tokio::test]
async fn benchmarking_mode_active_appends_no_human_protocol_to_system_prompt() {
    let root = tempfile::tempdir().expect("tempdir");
    let storage_root = ironclaw_host_os::file::real_path(root.path()).expect("canonical root");
    let prompt_path = storage_root.join("system/prompts/default-system.md");
    seed_default_system_prompt(&storage_root, &prompt_path).expect("prompt seeds");

    let off = DefaultSystemPromptIdentitySource::try_new(
        storage_root.clone(),
        prompt_path.clone(),
        SystemPromptProtocols::default(),
    )
    .expect("off source loads");
    let on = DefaultSystemPromptIdentitySource::try_new(
        storage_root,
        prompt_path,
        SystemPromptProtocols {
            benchmarking_mode: true,
            ..SystemPromptProtocols::default()
        },
    )
    .expect("on source loads");
    let context = test_run_context().await;

    async fn resolve_content(
        source: &DefaultSystemPromptIdentitySource,
        context: &LoopRunContext,
    ) -> String {
        let candidates = source
            .load_identity_candidates(context, PromptMode::TextOnly)
            .await
            .expect("candidates load");
        source
            .resolve_identity_message_content(
                context,
                candidates[0]
                    .message_ref
                    .as_ref()
                    .expect("trusted identity has ref"),
            )
            .await
            .expect("resolve content")
            .expect("content exists")
            .content
    }

    let off_content = resolve_content(&off, &context).await;
    let on_content = resolve_content(&on, &context).await;

    // The base prompt is preserved verbatim, and only the active source
    // adds the no-human protocol — real product usage (mode off) is
    // byte-identical to today's prompt.
    assert!(on_content.starts_with(off_content.trim_end()));
    assert!(!off_content.contains("Automated Evaluation Mode"));
    assert!(on_content.contains("Automated Evaluation Mode"));
    assert!(on_content.contains("no one to answer a clarifying question"));
}

/// The engine's pointer is in the prompt only while an engine is attached,
/// read when the prompt is built: installing or removing an engine while the
/// backend runs changes the next prompt, and nothing names computer-use tools
/// without one.
#[tokio::test]
async fn computer_use_pointer_follows_the_attached_engine() {
    use ironclaw_host_api::ids::{TenantId, ThreadId, UserId};
    use ironclaw_host_api::resource::ResourceScope;
    use ironclaw_product_contracts::computer_use::{
        ComputerUseControlAction, ComputerUseFrameRequest, ComputerUseSession, ComputerUseSessions,
        ComputerUseToolSpec,
    };
    use serde_json::Value;

    #[derive(Default)]
    struct Switchable(std::sync::Mutex<Option<String>>);

    #[async_trait::async_trait]
    impl ComputerUseSessions for Switchable {
        fn tools(&self) -> Arc<[ComputerUseToolSpec]> {
            Arc::from(Vec::new())
        }
        fn pointer(&self) -> Option<String> {
            self.0.lock().unwrap().clone()
        }
        async fn call_tool(
            &self,
            _: ResourceScope,
            _: Option<&ironclaw_product_contracts::computer_use::ComputerUseEngineBinding>,
            _: &str,
            _: Value,
        ) -> Value {
            Value::Null
        }
        fn session_view(&self, _: &ComputerUseSession, _: Option<u64>) -> Value {
            Value::Null
        }
        fn viewer_state(&self, _: &TenantId, _: &UserId, _: Option<&str>) -> Value {
            Value::Null
        }
        async fn window_frame(&self, _: &ComputerUseSession, _: &ComputerUseFrameRequest) -> Value {
            Value::Null
        }
        async fn control(
            &self,
            _: &ComputerUseSession,
            _: ComputerUseControlAction,
            _: Option<&str>,
        ) -> Value {
            Value::Null
        }
        async fn thread_stopped(&self, _: &TenantId, _: &ThreadId) {}
        async fn turn_ended(&self, _: &TenantId, _: &ThreadId) {}
    }

    let root = tempfile::tempdir().expect("tempdir");
    let storage_root = ironclaw_host_os::file::real_path(root.path()).expect("canonical root");
    let prompt_path = storage_root.join("system/prompts/default-system.md");
    seed_default_system_prompt(&storage_root, &prompt_path).expect("prompt seeds");
    let pointer = "Computer use: start with computer_use_list_apps.";
    let engine = Arc::new(Switchable::default());
    let source = DefaultSystemPromptIdentitySource::try_new(
        storage_root.clone(),
        prompt_path.clone(),
        SystemPromptProtocols {
            computer_use: ComputerUsePointer::new(Arc::clone(&engine)),
            ..SystemPromptProtocols::default()
        },
    )
    .expect("source loads");
    let context = test_run_context().await;
    let content = || {
        let context = &context;
        let source = &source;
        async move {
            let candidates = source
                .load_identity_candidates(context, PromptMode::TextOnly)
                .await
                .expect("candidates load");
            source
                .resolve_identity_message_content(
                    context,
                    candidates[0]
                        .message_ref
                        .as_ref()
                        .expect("trusted identity has ref"),
                )
                .await
                .expect("resolve content")
                .expect("content exists")
                .content
        }
    };
    assert!(
        !content().await.contains("computer_use_"),
        "no engine, no pointer"
    );
    *engine.0.lock().unwrap() = Some(pointer.to_string());
    assert!(
        content().await.contains(pointer),
        "installed: the next prompt says so"
    );
    *engine.0.lock().unwrap() = None;
    assert!(!content().await.contains(pointer), "removed: gone again");
}

/// A `Disabled` memory binding registers no memory package, so the model's
/// surface carries no `ironclaw.memory.*` tools (pinned end-to-end by
/// `group_memory/scenario_disabled_binding_offers_no_memory_tools.rs`).
/// The resolved prompt must not claim persistent memory exists or name a
/// tool the model cannot call — that is a false capability claim that
/// produces unusable tool calls.
#[tokio::test]
async fn memory_protocol_is_absent_without_a_bound_memory_provider() {
    let root = tempfile::tempdir().expect("tempdir");
    let storage_root = ironclaw_host_os::file::real_path(root.path()).expect("canonical root");
    let prompt_path = storage_root.join("system/prompts/default-system.md");
    seed_default_system_prompt(&storage_root, &prompt_path).expect("prompt seeds");

    let unbound = DefaultSystemPromptIdentitySource::try_new(
        storage_root.clone(),
        prompt_path.clone(),
        SystemPromptProtocols::default(),
    )
    .expect("unbound source loads");
    let bound = DefaultSystemPromptIdentitySource::try_new(
        storage_root,
        prompt_path,
        protocols_with_memory_guidance(),
    )
    .expect("bound source loads");
    let context = test_run_context().await;

    async fn resolve_content(
        source: &DefaultSystemPromptIdentitySource,
        context: &LoopRunContext,
    ) -> String {
        let candidates = source
            .load_identity_candidates(context, PromptMode::TextOnly)
            .await
            .expect("candidates load");
        source
            .resolve_identity_message_content(
                context,
                candidates[0]
                    .message_ref
                    .as_ref()
                    .expect("trusted identity has ref"),
            )
            .await
            .expect("resolve content")
            .expect("content exists")
            .content
    }

    let unbound_content = resolve_content(&unbound, &context).await;
    let bound_content = resolve_content(&bound, &context).await;

    assert!(
        !unbound_content.contains("## Persistent Memory"),
        "a deployment with no bound memory provider must not be told memory exists"
    );
    assert!(
        !unbound_content.contains("ironclaw.memory."),
        "the unbound prompt must not name a memory tool the model cannot call"
    );
    // The bound arm guards the assertions above against passing vacuously
    // (e.g. if the guidance stopped being appended at all). Asserted
    // against the fixture, not against any provider's wording: what
    // composition owes is "append what the bound provider declared", and
    // the native text's own content is pinned where it lives
    // (`memory_native_extension` + the memory-native package tests).
    assert!(bound_content.contains(PROVIDER_GUIDANCE));
    // Everything else about the prompt is identical: gating adds a section,
    // it does not rewrite the rest.
    assert!(bound_content.starts_with(unbound_content.trim_end()));
}

#[tokio::test]
async fn scheduled_trigger_origin_appends_unattended_protocol_only_to_triggered_runs() {
    let root = tempfile::tempdir().expect("tempdir");
    let storage_root = ironclaw_host_os::file::real_path(root.path()).expect("canonical root");
    let prompt_path = storage_root.join("system/prompts/default-system.md");
    seed_default_system_prompt(&storage_root, &prompt_path).expect("prompt seeds");
    let source = DefaultSystemPromptIdentitySource::try_new(
        storage_root,
        prompt_path,
        SystemPromptProtocols::default(),
    )
    .expect("prompt loads");
    let interactive_context = run_context_with_origin(TurnOriginKind::Inbound).await;
    let scheduled_context = run_context_with_origin(TurnOriginKind::ScheduledTrigger).await;

    async fn resolve_content(
        source: &DefaultSystemPromptIdentitySource,
        context: &LoopRunContext,
    ) -> String {
        let candidates = source
            .load_identity_candidates(context, PromptMode::TextOnly)
            .await
            .expect("candidates load");
        source
            .resolve_identity_message_content(
                context,
                candidates[0]
                    .message_ref
                    .as_ref()
                    .expect("trusted identity has ref"),
            )
            .await
            .expect("resolve content")
            .expect("content exists")
            .content
    }

    let interactive_content = resolve_content(&source, &interactive_context).await;
    let scheduled_content = resolve_content(&source, &scheduled_context).await;

    assert!(
        !interactive_content.contains("Unattended Scheduled Run"),
        "interactive runs must retain the ordinary ask-the-user escape valve"
    );
    assert!(scheduled_content.contains("Unattended Scheduled Run"));
    assert!(scheduled_content.contains("There is no human present"));
    assert!(scheduled_content.contains("Never end the run with a question"));
    assert!(scheduled_content.contains("do not enumerate an entire large collection"));
    assert!(
        scheduled_content.contains("perform the requested action before further investigation")
    );
    assert!(scheduled_content.contains("never claim the side effect happened"));
    assert!(scheduled_content.contains("final reply is the run's recorded output"));
}

#[tokio::test]
async fn default_system_prompt_reloads_edited_prompt_for_new_candidates() {
    let root = tempfile::tempdir().expect("tempdir");
    let storage_root = ironclaw_host_os::file::real_path(root.path()).expect("canonical root");
    let prompt_path = storage_root.join("system/prompts/default-system.md");
    seed_default_system_prompt(&storage_root, &prompt_path).expect("prompt seeds");
    let source = DefaultSystemPromptIdentitySource::try_new(
        storage_root.clone(),
        prompt_path.clone(),
        protocols_with_memory_guidance(),
    )
    .expect("prompt loads");
    let context = test_run_context().await;
    let first_candidates = source
        .load_identity_candidates(&context, PromptMode::TextOnly)
        .await
        .expect("first candidates load");

    std::fs::write(&prompt_path, "edited standalone prompt").expect("prompt edits");
    let edited_candidates = source
        .load_identity_candidates(&context, PromptMode::TextOnly)
        .await
        .expect("edited candidates load");

    assert_ne!(
        first_candidates[0].message_ref,
        edited_candidates[0].message_ref
    );
    let content = source
        .resolve_identity_message_content(
            &context,
            edited_candidates[0]
                .message_ref
                .as_ref()
                .expect("trusted identity has ref"),
        )
        .await
        .expect("resolve edited content")
        .expect("edited content exists");

    // The user's edited base is preserved verbatim and stays first, but the
    // docs-grounding self-knowledge section is ground knowledge about the
    // runtime (#6734): it is appended unconditionally, so an install whose
    // SYSTEM.md predates the guidance (or was edited to drop it) still tells
    // the model to look its own capabilities up instead of guessing.
    assert!(content.content.starts_with("edited standalone prompt"));
    assert!(
        content.content.contains("## Self-Knowledge"),
        "self-knowledge guidance must be appended even when SYSTEM.md omits it"
    );
    // Same reasoning for the bound provider's memory guidance (#7185):
    // without it the model is never told to save durable user facts, so
    // nothing ever reaches the next conversation. It must survive a
    // SYSTEM.md that predates the guidance, and must not be baked into the
    // user's file.
    assert!(
        content.content.contains(PROVIDER_GUIDANCE),
        "provider guidance must be appended even when SYSTEM.md omits it"
    );
    assert!(
        content
            .content
            .contains("https://docs.ironclaw.com/llms.txt"),
        "appended guidance must point capability questions at the docs index"
    );
    assert!(
        content.content.contains(".md"),
        "appended guidance must teach the raw-markdown `.md` suffix for docs pages"
    );
    assert!(
        !content.content.contains("tool_search"),
        "disclosure-off prompt must not mention the bridge tools"
    );
}

#[cfg(unix)]
#[test]
fn default_system_prompt_rejects_symlink() {
    let root = tempfile::tempdir().expect("tempdir");
    let storage_root = ironclaw_host_os::file::real_path(root.path()).expect("canonical root");
    let prompt_path = storage_root.join("system/prompts/default-system.md");
    std::fs::create_dir_all(prompt_path.parent().expect("parent")).expect("prompt parent");
    let target = storage_root.join("target.md");
    std::fs::write(&target, "linked prompt").expect("target prompt");
    std::os::unix::fs::symlink(&target, &prompt_path).expect("prompt symlink");

    let error = seed_default_system_prompt(&storage_root, &prompt_path)
        .expect_err("symlink should be rejected");

    assert!(error.to_string().contains("must not be a symlink"));
}

/// An install from August kept August's prompt for good: nobody had
/// touched it, and nothing ever brought it up to date.
#[test]
fn a_default_nobody_edited_follows_the_apps_and_an_edited_one_stays() {
    // When this fails you changed the default: put the hash it had into
    // `EARLIER_DEFAULTS`, and the new one here.
    let today = ironclaw_common::hashing::sha256_hex(DEFAULT_SYSTEM_PROMPT.as_bytes());
    assert_eq!(
        today,
        "d424d8f7bbbf4ce94ad126a8cb3e913a44501246461926d260a0779ead77fc44"
    );
    assert!(!EARLIER_DEFAULTS.contains(&today.as_str()));

    let august = "You are an agent.\n";
    let hash = ironclaw_common::hashing::sha256_hex(august.as_bytes());
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("default-system.md");
    let seeded = |content: Option<&str>| {
        match content {
            Some(content) => std::fs::write(&path, content).unwrap(),
            None => std::fs::remove_file(&path).unwrap(),
        }
        seed_or_follow(dir.path(), &path, &[&hash]).unwrap();
        std::fs::read_to_string(&path).unwrap()
    };
    assert_eq!(seeded(Some(august)), DEFAULT_SYSTEM_PROMPT);
    let mine = format!("{august}\nAlways answer in verse.\n");
    assert_eq!(seeded(Some(&mine)), mine);
    assert_eq!(seeded(None), DEFAULT_SYSTEM_PROMPT);
}
