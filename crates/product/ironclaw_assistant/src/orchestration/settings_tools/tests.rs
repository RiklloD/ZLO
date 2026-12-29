//! `zlo_settings` / `zlo_settings_change` through the CLI bridge's MCP route,
//! over the real orchestrating surface (profiles) and a recorded inner one.
//! IronClaw's own loop is driven whole in
//! `tests/integration/unattended_surface.rs`.

use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use ironclaw_cli_providers::bridge::{CliBridge, GateAnswer, GateView};
use ironclaw_host_api::ids::{TenantId, ThreadId};
use ironclaw_orchestrator::model::{Author, ThreadScope};
use ironclaw_orchestrator::profiles::{ProfileOwner, parse_profile_slug};
use ironclaw_product_contracts::profiles::{ApprovalMode, ProfileSettings, ProfileSupermemory};
use ironclaw_product_contracts::surface::{
    ProductSurface, ProductSurfaceError, ProductSurfaceInvokeRequest, ProductSurfaceInvokeResponse,
    ProductSurfaceQueryPage, ProductSurfaceQueryRequest,
};
use ironclaw_product_contracts::task_models::{
    TASK_MODELS_GET_COMMAND_ID, TASK_MODELS_SET_COMMAND_ID,
};

use ironclaw_product_contracts::app_settings::{
    APP_SETTINGS_ANSWER_COMMAND, AppSetting, AppSettingsAnswer,
};
use ironclaw_product_contracts::mission::MissionHintEvent;

use super::keys::PROFILE_FIELDS;
use super::*;
use crate::mission_hints::MissionHintBus;
use crate::orchestration::cli_manager_bridge::tests::{Route, engine, thread};
use crate::orchestration::nova_bridge::tests::Loop;
use crate::orchestration::{OrchestratedProductSurface, ProfileHome};

/// The product behind the orchestrator: keeps the task models, records what
/// it was asked, says how the change tool is set, and answers nothing else.
#[derive(Default)]
struct Inner {
    tasks: Mutex<Value>,
    asked: Mutex<Vec<(String, bool)>>,
    tool_off: AtomicBool,
}

#[async_trait]
impl ironclaw_product_contracts::surface::ProductSurfaceDouble for Inner {
    async fn invoke(
        &self,
        caller: ProductSurfaceCaller,
        request: ProductSurfaceInvokeRequest,
    ) -> Result<ProductSurfaceInvokeResponse, ProductSurfaceError> {
        let operation = request.operation_id.as_str().to_string();
        let mut tasks = self.tasks.lock().unwrap();
        match operation.as_str() {
            TASK_MODELS_GET_COMMAND_ID => {}
            TASK_MODELS_SET_COMMAND_ID => *tasks = request.input,
            _ => return Err(ProductSurfaceError::not_found()),
        }
        self.asked
            .lock()
            .unwrap()
            .push((operation, caller.operator_config));
        let output = if tasks.is_null() {
            json!({})
        } else {
            tasks.clone()
        };
        Ok(ProductSurfaceInvokeResponse { output })
    }

    async fn query(
        &self,
        _: ProductSurfaceCaller,
        request: ProductSurfaceQueryRequest,
    ) -> Result<ProductSurfaceQueryPage, ProductSurfaceError> {
        if request.input == json!({"key": "tool.builtin.zlo_settings_change"}) {
            let off = self.tool_off.load(Ordering::SeqCst);
            let state = if off { "disabled" } else { "default" };
            return Ok(ProductSurfaceQueryPage {
                items: vec![json!({"entry": {"value": {"state": state}}})],
                next_cursor: None,
            });
        }
        Err(ProductSurfaceError::service_unavailable(false))
    }
}

struct Rig {
    _dir: tempfile::TempDir,
    surface: Arc<dyn ProductSurface>,
    hints: Arc<MissionHintBus>,
    config: PathBuf,
    inner: Arc<Inner>,
    route: Route,
    thread: ThreadId,
}

/// `user`'s thread on the Full-access profile `work`, on the ZLO of `owner`.
async fn rig(user: &str, owner: &str) -> Rig {
    let (dir, engine) = engine().await;
    let thread = thread(&engine, "thread-a", user).await;
    let scope = ThreadScope {
        tenant_id: TenantId::new("t").unwrap(),
        user_id: UserId::new(user).unwrap(),
        agent_id: None,
        project_id: None,
    };
    let work = parse_profile_slug("work").unwrap();
    let settings = ProfileSettings {
        display_name: "Work".into(),
        soul: "Be brief.".into(),
        approval_mode: Some(ApprovalMode::FullAccess),
        ..ProfileSettings::default()
    };
    let store = engine.store();
    store
        .create_profile(&ProfileOwner::from(&scope), &work, &settings)
        .await
        .unwrap();
    store.set_thread_profile(&thread, &work).await.unwrap();

    let inner = Arc::new(Inner::default());
    let hints = Arc::new(MissionHintBus::new());
    let surface: Arc<dyn ProductSurface> = Arc::new(
        OrchestratedProductSurface::new(
            Arc::clone(&inner) as Arc<dyn ProductSurface>,
            Arc::clone(&engine),
            None,
        )
        .with_home(ProfileHome::new(dir.path().to_path_buf()))
        .with_mission_hints(Arc::clone(&hints)),
    );
    let handle = Arc::new(NovaSurfaceHandle::owned_by(UserId::new(owner).unwrap()));
    handle.bind(&surface);
    let config = dir.path().join("config.toml");
    handle.keeps_config_at(config.clone());
    let bridge = CliBridge::new(Duration::from_secs(10));
    bridge.record_to(engine.store().clone());
    bridge.turn_started(&thread, "r");
    register_settings_bridge_tools(&bridge, &engine, &handle);
    Rig {
        _dir: dir,
        surface,
        hints,
        config,
        inner,
        route: Route::new(bridge, engine, &thread),
        thread,
    }
}

impl Rig {
    async fn change(&self, key: &str, value: Value) -> (bool, Value) {
        self.route
            .call(
                SETTINGS_CHANGE_TOOL_NAME,
                json!({"key": key, "value": value}),
            )
            .await
    }

    async fn value(&self, key: &str) -> Value {
        let (failed, said) = self
            .route
            .call(SETTINGS_TOOL_NAME, json!({"action": "get", "key": key}))
            .await;
        assert!(!failed, "{key}: {said}");
        said["value"].clone()
    }

    fn gate(&self) -> Option<GateView> {
        let live = self.route.bridge.snapshot(&self.thread)?;
        live.gates.first().cloned()
    }

    /// Make a change while the person answers the card it puts up.
    async fn answered(&self, key: &str, value: Value, answer: GateAnswer) -> (GateView, Value) {
        let person = async {
            loop {
                if let Some(gate) = self.gate() {
                    let bridge = &self.route.bridge;
                    assert!(bridge.resolve_gate(&self.thread, &gate.gate_ref, answer));
                    return gate;
                }
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        };
        let both = async { tokio::join!(person, self.change(key, value)) };
        let (gate, (_, said)) = tokio::time::timeout(Duration::from_secs(5), both)
            .await
            .expect("the change asks");
        (gate, said)
    }
}

/// On Full access a name changes at once; what decides what agents may do
/// waits for the person, who sees both values and may say no.
#[tokio::test]
async fn full_access_covers_a_name_and_never_the_permissions() {
    let rig = rig("u", "u").await;
    let (failed, said) = rig.change("profile.work.display_name", json!("Job")).await;
    assert!(!failed, "{said}");
    assert_eq!(said["before"], json!("Work"));
    assert_eq!(said["now"], json!("Job"));

    let key = "profile.work.approval_mode";
    let no = GateAnswer::Decline { feedback: None };
    let (gate, said) = rig.answered(key, json!("ask_first"), no).await;
    assert_eq!(gate.headline, "Change this ZLO setting?");
    let body = gate.body.unwrap();
    for shown in [key, "now: \"full_access\"", "new: \"ask_first\""] {
        assert!(body.contains(shown), "{shown}: {body}");
    }
    assert_eq!(said["error"], json!("not_approved"), "{said}");
    assert_eq!(rig.value(key).await, json!("full_access"));

    let (_, said) = rig
        .answered(key, json!("ask_first"), GateAnswer::Approve)
        .await;
    assert_eq!(said["now"], json!("ask_first"), "{said}");
    // The rest of the profile went back as it was.
    assert_eq!(rig.value("profile.work.soul").await, json!("Be brief."));
    assert_eq!(rig.value("profile.work.display_name").await, json!("Job"));
    // No longer on Full access, a name asks as well.
    let (_, said) = rig
        .answered(
            "profile.work.display_name",
            json!("Work"),
            GateAnswer::Approve,
        )
        .await;
    assert_eq!(said["now"], json!("Work"), "{said}");
}

/// Where new projects work is kept by the engine; the person allows a change
/// of it themselves, on Full access too.
#[tokio::test]
async fn own_worktrees_are_on_and_asked_about() {
    let rig = rig("u", "u").await;
    let key = "threads.own_worktrees";
    assert_eq!(rig.value(key).await, json!(true));
    let (gate, said) = rig.answered(key, json!(false), GateAnswer::Approve).await;
    let body = gate.body.unwrap();
    assert!(body.contains("folder itself"), "{body}");
    assert_eq!(
        (&said["before"], &said["now"]),
        (&json!(true), &json!(false))
    );
    assert_eq!(rig.value(key).await, json!(false));
}

/// Switched off by the person, the tool does nothing for a CLI either, on
/// Full access and for what always asks, and nobody is asked.
#[tokio::test]
async fn a_disabled_tool_changes_nothing() {
    let rig = rig("u", "u").await;
    rig.inner.tool_off.store(true, Ordering::SeqCst);
    for (key, value) in [
        ("profile.work.display_name", json!("Job")),
        ("profile.work.approval_mode", json!("ask_first")),
    ] {
        let (_, said) = rig.change(key, value).await;
        assert_eq!(said["error"], json!("disabled"), "{said}");
    }
    assert_eq!(rig.value("profile.work.display_name").await, json!("Work"));
}

/// The person reads one line per thing: a value cannot write lines of its own.
#[tokio::test]
async fn a_value_cannot_pose_as_part_of_the_card() {
    let rig = rig("u", "u").await;
    let (gate, _) = rig
        .answered(
            "profile.work.soul",
            json!("Hi\nnew: \"nothing much\""),
            GateAnswer::Decline { feedback: None },
        )
        .await;
    let body = gate.body.unwrap();
    let lines = body.lines().filter(|line| line.starts_with("new: "));
    assert_eq!(lines.count(), 1, "{body}");
}

/// Settings everybody shares are the operator's, told as such to the
/// product; another person's agent neither reads nor changes them.
#[tokio::test]
async fn shared_settings_are_the_operators_alone() {
    let titles = json!({"provider_id": "glm", "model": "glm-4.6"});
    let rig_of_owner = rig("u", "u").await;
    let (failed, said) = rig_of_owner
        .change("llm.task.thread_titles", titles.clone())
        .await;
    assert!(!failed, "{said}");
    assert_eq!(said["before"], json!(null));
    assert_eq!(said["now"], titles);
    let (_, said) = rig_of_owner.change("llm.task.outcomes", json!("off")).await;
    assert_eq!(said["now"], json!("off"), "{said}");
    assert_eq!(
        *rig_of_owner.inner.tasks.lock().unwrap(),
        json!({"thread_titles": titles, "outcomes_off": true}),
        "the other task keeps its model"
    );
    let asked = rig_of_owner.inner.asked.lock().unwrap().clone();
    assert!(asked.iter().all(|(_, operator)| *operator), "{asked:?}");

    let guest = rig("guest", "u").await;
    let (failed, said) = guest.change("llm.task.thread_titles", titles).await;
    assert!(failed);
    assert_eq!(said["error"], json!("operator_only"));
    let (_, said) = guest
        .route
        .call(
            SETTINGS_TOOL_NAME,
            json!({"action": "get", "key": "llm.default"}),
        )
        .await;
    assert_eq!(said["error"], json!("operator_only"));
    let (_, all) = guest
        .route
        .call(SETTINGS_TOOL_NAME, json!({"action": "list"}))
        .await;
    assert!(!all["settings"].to_string().contains("llm.task"), "{all}");
    let (_, said) = guest
        .change("skills.auto_activate_learned", json!(false))
        .await;
    assert_eq!(said["error"], json!("operator_only"), "{said}");
    assert!(guest.inner.asked.lock().unwrap().is_empty());
}

/// A field of `config.toml` is written to the file, and the agent hears that
/// it waits for a restart; what could keep ZLO from starting is not taken.
#[tokio::test]
async fn config_fields_are_written_and_wait_for_a_restart() {
    let rig = rig("u", "u").await;
    let key = "config.runner.worker_count";
    let (failed, said) = rig.change(key, json!(8)).await;
    assert!(!failed, "{said}");
    assert_eq!(
        (&said["before"], &said["now"]),
        (&json!(null), &json!(8)),
        "{said}"
    );
    assert!(said["takes_effect"].is_string(), "{said}");
    let file = std::fs::read_to_string(&rig.config).unwrap();
    assert!(file.contains("worker_count = 8"), "{file}");
    for (key, value, code) in [
        (key, json!(1_000_000), "invalid_value"),
        ("config.storage.backend", json!("postgres"), "by_hand"),
        ("config.budget.user_daily_usd", json!(0), "by_hand"),
    ] {
        let (_, said) = rig.change(key, value).await;
        assert_eq!(said["error"], json!(code), "{key}: {said}");
    }
    assert_eq!(std::fs::read_to_string(&rig.config).unwrap(), file);
    let (_, said) = self::rig("guest", "u").await.change(key, json!(8)).await;
    assert_eq!(said["error"], json!("operator_only"), "{said}");
}

/// The open app makes the change itself and says what it has then. Closed,
/// or with a value it does not take, nothing changed and the agent is told.
#[tokio::test]
async fn app_preferences_are_changed_by_the_open_app() {
    let rig = rig("u", "u").await;
    let key = "app.scheme";
    let (_, said) = rig.change(key, json!("light")).await;
    assert_eq!(said["error"], json!("app_not_open"), "{said}");

    let caller = ProductSurfaceCaller::new(
        TenantId::new("t").unwrap(),
        UserId::new("u").unwrap(),
        None,
        None,
    );
    let told = rig.hints.subscribe_for_caller(&caller);
    let surface = BoundProductSurface::new(Arc::clone(&rig.surface), caller);
    let app = tokio::spawn(async move {
        let mut scheme = json!("dark");
        while let Some(Ok(frame)) = told.next().await {
            for event in frame.events {
                let hint: MissionHintEvent = serde_json::from_value(event).unwrap();
                let Some(ask) = hint.app_settings else {
                    continue;
                };
                let mut problem = None;
                match ask.change {
                    Some(change) if change.value == json!("light") => scheme = change.value,
                    Some(_) => problem = Some("It is light or dark.".to_string()),
                    None => {}
                }
                let answer = AppSettingsAnswer {
                    ask_id: ask.ask_id,
                    settings: vec![AppSetting {
                        key: "app.scheme".into(),
                        value: scheme.clone(),
                        about: "Color scheme".into(),
                        options: vec![json!("light"), json!("dark")],
                    }],
                    problem,
                };
                APP_SETTINGS_ANSWER_COMMAND
                    .invoke_on(&surface, answer, ironclaw_host_api::ids::ActivityId::new())
                    .await
                    .unwrap();
            }
        }
    });
    let (failed, said) = rig.change(key, json!("light")).await;
    assert!(!failed, "{said}");
    assert_eq!(
        (&said["before"], &said["now"]),
        (&json!("dark"), &json!("light")),
        "{said}"
    );
    let (_, said) = rig.change(key, json!("plaid")).await;
    assert_eq!(said["message"], json!("It is light or dark."), "{said}");
    app.abort();
}

/// Refused with a reason and without asking anybody.
#[tokio::test]
async fn what_cannot_be_changed_is_refused_before_anybody_is_asked() {
    let rig = rig("u", "u").await;
    for (key, value, code) in [
        ("no.such.setting", json!(1), "unknown_setting"),
        ("profile.work.nonsense", json!(1), "unknown_setting"),
        ("tool.a\nnew: b", json!("always_allow"), "invalid_key"),
        ("agent.auto_approve_tools", json!("yes"), "invalid_value"),
        ("tool.builtin.shell", json!("sometimes"), "invalid_value"),
        ("profile.work.approval_mode", json!("yolo"), "invalid_value"),
        ("profile.work.display_name", json!(null), "invalid_value"),
        (
            "llm.provider.acme",
            json!({"adapter": "anthropic", "api_key": "sk-1"}),
            "secret_refused",
        ),
    ] {
        let (failed, said) = rig.change(key, value).await;
        assert!(failed, "{key}: {said}");
        assert_eq!(said["error"], json!(code), "{key}: {said}");
    }
    // Areas that do not answer are named; the others are still there.
    let (failed, all) = rig
        .route
        .call(
            SETTINGS_TOOL_NAME,
            json!({"action": "list", "query": "work"}),
        )
        .await;
    assert!(!failed, "{all}");
    let all_text = all["settings"].to_string();
    assert!(all_text.contains("profile.work.approval_mode"), "{all}");
    assert!(all["not_read"].to_string().contains("skill"), "{all}");
}

/// A run nobody started by hand, and a session with no turn here, change
/// nothing.
#[tokio::test]
async fn nobody_there_means_no_change() {
    let mut away = rig("u", "u").await;
    let (engine, bridge) = (
        Arc::clone(&away.route.engine),
        Arc::clone(&away.route.bridge),
    );
    away.thread = ThreadId::new("scheduled").unwrap();
    let scope = ThreadScope {
        tenant_id: TenantId::new("t").unwrap(),
        user_id: UserId::new("u").unwrap(),
        agent_id: None,
        project_id: None,
    };
    engine
        .ensure_thread(&away.thread, &scope, None)
        .await
        .unwrap();
    engine.register_runtime(Arc::new(Loop));
    engine
        .store()
        .queue_add(&away.thread, "Tidy the settings", Author::Schedule)
        .await
        .unwrap();
    engine.tick().await;
    bridge.turn_started(&away.thread, "r");
    away.route = Route::new(bridge, engine, &away.thread);
    let key = "profile.work.display_name";
    let (failed, said) = away.change(key, json!("Job")).await;
    assert!(failed);
    assert_eq!(said["error"], json!("nobody_here"), "{said}");
    assert_eq!(away.value(key).await, json!("Work"), "it still reads");

    let ended = rig("u", "u").await;
    let bridge = &ended.route.bridge;
    bridge.turn_ended(&ended.thread, "r", "completed", None);
    let (failed, said) = ended.change(key, json!("Job")).await;
    assert!(failed);
    assert_eq!(said["error"], json!("not_approved"), "{said}");
}

/// Every field a profile has can be named, and nothing it does not have.
#[test]
fn the_profile_fields_are_the_profiles() {
    let full = ProfileSettings {
        display_name: "d".into(),
        section: Some("s".into()),
        about: Some("a".into()),
        soul: "s".into(),
        allowed_capabilities: Some(vec![]),
        hidden_skills: vec!["x".into()],
        enabled_mcp_servers: Some(vec![]),
        default_provider: Some("p".into()),
        default_model: Some("m".into()),
        working_folder: Some("/w".into()),
        supermemory: Some(ProfileSupermemory {
            container: "c".into(),
            read_containers: vec![],
            instructions: None,
        }),
        approval_mode: Some(ApprovalMode::AskFirst),
        private_to_nova: true,
        managed_by_hand: true,
        in_games: true,
    };
    let full = serde_json::to_value(full).unwrap();
    let mut has: Vec<&str> = full
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    let mut named: Vec<&str> = PROFILE_FIELDS.iter().map(|field| field.name).collect();
    has.sort_unstable();
    named.sort_unstable();
    assert_eq!(named, has);
}

/// A key reads back as it is written, and each one that decides what agents
/// may do asks every time.
#[test]
fn keys_read_back_and_know_whether_they_always_ask() {
    for (raw, always) in [
        ("agent.auto_approve_tools", true),
        ("tool.builtin.shell", true),
        ("llm.provider.acme", true),
        ("profile.work.approval_mode", true),
        ("profile.work.soul", true),
        ("profile.work.hidden_skills", true),
        ("profile.work.working_folder", true),
        ("profile.work.allowed_capabilities", true),
        ("profile.work.default_model", false),
        ("llm.default", false),
        ("llm.model_policy", false),
        ("llm.model_preference", false),
        ("llm.task.thread_titles", false),
        ("llm.task.outcomes", false),
        ("skills.auto_activate_learned", false),
        ("threads.own_worktrees", true),
        ("devices.nova_runs_on", true),
        ("devices.shell", true),
        ("skill.my.skill.auto_activate", false),
        ("skill.pdf.listing", false),
        ("extension.weather.notify.on_failure", false),
        ("notifications.channels", false),
        ("config.trigger_poller.enabled", false),
        ("app.dark_theme", false),
    ] {
        let key = Key::parse(raw).unwrap();
        assert_eq!(key.to_string(), raw);
        assert_eq!(key.always_asks(), always, "{raw}");
    }
}
