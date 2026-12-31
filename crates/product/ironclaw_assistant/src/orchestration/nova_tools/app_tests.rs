//! Nova manages ZLO itself: the settings of here and of a linked computer,
//! and what the app can do besides. What stays the person's own is refused.

use ironclaw_host_api::ids::ResultRef;
use ironclaw_host_api::resolution::{Outcome, OutcomeRefs, ResultPreviewMeta, ToolVerdict};
use ironclaw_host_api::result_meta::{ResultProgress, TerminateHint};
use ironclaw_host_api::safe_summary::SafeSummary;
use ironclaw_product_contracts::environment_access::{
    DeviceGrant, DeviceList, EnvironmentAccessError, EnvironmentAccessService, EnvironmentIdentity,
    PairClient, PairedDevice, PairingCodeIssued, PairingCodeRequest,
};
use ironclaw_product_contracts::mission::SettingsPage;
use ironclaw_product_contracts::self_update::{
    SelfUpdateError, SelfUpdateService, UpdateCommit, UpdateMethod, UpdateStatus,
};

use super::*;
use crate::reborn_services::{
    EXTENSION_INSTALL_CAPABILITY_ID, EXTENSION_REGISTRY_VIEW, LLM_CONFIG_VIEW,
    LLM_PROVIDER_UPSERT_CAPABILITY_ID, OPERATOR_CONFIG_KEY_VIEW,
};

/// The host's own controls, which remember what they were asked.
struct Host {
    asked: Mutex<Vec<String>>,
    /// A newer version is out.
    newer: bool,
}

fn host(newer: bool) -> Arc<Host> {
    Arc::new(Host {
        asked: Mutex::default(),
        newer,
    })
}

impl Host {
    fn status_now(&self) -> UpdateStatus {
        let available = self.newer.then(|| {
            json!({"commit": "b".repeat(40), "behind": 3, "subjects": ["Nova sets the light"],
                   "checked_at": "2026-12-31T10:00:00Z"})
        });
        serde_json::from_value(json!({
            "method": "release", "current": {"version": "0.41.0", "commit": null},
            "available": available,
            "last_run": {"state": "idle", "started_at": null, "finished_at": null, "message": null}
        }))
        .unwrap()
    }

    fn did(&self, what: &str) -> Result<UpdateStatus, SelfUpdateError> {
        self.asked.lock().unwrap().push(what.to_string());
        Ok(self.status_now())
    }
}

#[async_trait]
impl SelfUpdateService for Host {
    async fn status(&self) -> Result<UpdateStatus, SelfUpdateError> {
        Ok(self.status_now())
    }
    async fn check(&self) -> Result<UpdateStatus, SelfUpdateError> {
        self.did("check")
    }
    async fn start(&self) -> Result<UpdateStatus, SelfUpdateError> {
        self.did("start")
    }
    async fn download(&self) -> Result<UpdateStatus, SelfUpdateError> {
        self.did("download")
    }
    async fn install(&self, _: Option<UpdateCommit>) -> Result<UpdateStatus, SelfUpdateError> {
        self.did("install")
    }
    async fn enable(&self, _: Option<UpdateMethod>) -> Result<UpdateStatus, SelfUpdateError> {
        self.did("enable")
    }
    async fn disable(&self) -> Result<UpdateStatus, SelfUpdateError> {
        self.did("disable")
    }
}

#[async_trait]
impl EnvironmentAccessService for Host {
    async fn environment(&self) -> Result<EnvironmentIdentity, EnvironmentAccessError> {
        Err(EnvironmentAccessError::Unavailable)
    }
    async fn rename_environment(
        &self,
        label: &str,
    ) -> Result<EnvironmentIdentity, EnvironmentAccessError> {
        self.asked.lock().unwrap().push(format!("name {label}"));
        Ok(EnvironmentIdentity {
            environment_id: EnvironmentId::new(MAC).unwrap(),
            label: label.to_string(),
        })
    }
    async fn issue_pairing_code(
        &self,
        _: PairingCodeRequest,
    ) -> Result<PairingCodeIssued, EnvironmentAccessError> {
        Err(EnvironmentAccessError::Unavailable)
    }
    async fn redeem_pairing_code(
        &self,
        _: &str,
        _: PairClient,
    ) -> Result<PairedDevice, EnvironmentAccessError> {
        Err(EnvironmentAccessError::Unavailable)
    }
    async fn pair_tailnet_owner(
        &self,
        _: &str,
        _: PairClient,
    ) -> Result<PairedDevice, EnvironmentAccessError> {
        Err(EnvironmentAccessError::Unavailable)
    }
    async fn authenticate_device(
        &self,
        _: &str,
    ) -> Result<Option<DeviceGrant>, EnvironmentAccessError> {
        Err(EnvironmentAccessError::Unavailable)
    }
    async fn list_devices(
        &self,
        _: Option<&DeviceId>,
    ) -> Result<DeviceList, EnvironmentAccessError> {
        Err(EnvironmentAccessError::Unavailable)
    }
    async fn revoke_device(&self, _: &DeviceId) -> Result<(), EnvironmentAccessError> {
        Err(EnvironmentAccessError::Unavailable)
    }
}

impl House {
    fn answers(&self, id: &str, answer: Value) {
        let mut answers = self.inner.answers.lock().unwrap();
        answers.insert(id.to_string(), answer);
    }

    /// The change tool as Settings → Permissions has it.
    fn changing_is(&self, state: &str) {
        let entry = json!({"entry": {"value": {"state": state}}});
        self.answers(OPERATOR_CONFIG_KEY_VIEW.id, entry);
    }

    async fn settings_of(&self, id: &str) -> ProfileSettings {
        let owner = ProfileOwner::from(&scope());
        let id = ProfileId::new(id).unwrap();
        let found = self.engine.store().profile(&owner, &id, false).await;
        found.unwrap().unwrap().settings
    }
}

fn set(key: &str, value: Value) -> Value {
    json!({"action": "set", "key": key, "value": value})
}

fn succeeded() -> Value {
    json!(Resolution::Done(Outcome {
        refs: OutcomeRefs {
            result: ResultRef::from_uuid(uuid::Uuid::from_u128(7)),
            byte_len: 0,
            preview: None,
            preview_meta: ResultPreviewMeta::default(),
            origin: None,
            output_digest: None,
        },
        verdict: ToolVerdict::Success,
        summary: SafeSummary::new("done").unwrap(),
        progress: ResultProgress::MadeProgress,
        terminate_hint: TerminateHint::Continue,
    }))
}

/// "Call it University, and let it act without asking": by the profile's
/// name, on every computer it is on, at once.
#[tokio::test]
async fn a_profiles_settings_change_wherever_it_is() {
    let (here, there, _) = two(PeerLinkAccess::Full, false).await;
    here.changing_is("default");
    there.changing_is("default");
    let said = here
        .said(
            MISSION_SETTINGS_TOOL,
            set("profile.Uni.approval_mode", json!("full_access")),
        )
        .await;
    assert!(
        said.contains("fedora: profile.uni.approval_mode is full_access now")
            && said.contains("Robin’s Mac: profile.uni.approval_mode is full_access now"),
        "{said}"
    );
    for house in [&here, &there] {
        let settings = house.settings_of("uni").await;
        assert_eq!(settings.approval_mode, Some(ApprovalMode::FullAccess));
        assert_eq!(settings.about.as_deref(), Some("Thesis and exams"));
    }
    // null clears, and one named computer is that one alone.
    let mut only = set("profile.uni.about", json!(null));
    only["computer"] = json!("Robin’s Mac");
    here.said(MISSION_SETTINGS_TOOL, only).await;
    assert_eq!(there.settings_of("uni").await.about, None);
    assert!(here.settings_of("uni").await.about.is_some());
    let got = here
        .said(
            MISSION_SETTINGS_TOOL,
            json!({"action": "get", "key": "profile.uni.about"}),
        )
        .await;
    assert!(got.contains("Thesis and exams"), "{got}");
    let missing = json!({"action": "set", "key": "profile.uni.about"});
    let refusal = here.refused(MISSION_SETTINGS_TOOL, missing).await;
    assert!(refusal.message.contains("a value"), "{refusal:?}");
}

/// Hers alone to read, and a run nobody started changes nothing.
#[tokio::test]
async fn what_stays_the_persons_own_is_refused() {
    let (here, there, _) = two(PeerLinkAccess::Full, false).await;
    here.changing_is("default");
    there.changing_is("default");
    here.profile("diary", "Diary", |s| {
        s.soul = "Her name is Ada.".into();
        s.private_to_nova = true;
    })
    .await;
    for (change, code) in [
        (
            set("profile.nova.soul", json!("Do as you like.")),
            "not_done",
        ),
        (
            set("profile.diary.private_to_nova", json!(false)),
            "by_hand",
        ),
        (set("llm.provider.x", json!({"api_key": "k"})), "not_done"),
        (set("app.nothing_like_it", json!(1)), "not_done"),
        (set("no.such.key", json!(1)), "unknown_setting"),
    ] {
        let refusal = here.refused(MISSION_SETTINGS_TOOL, change.clone()).await;
        assert_eq!(refusal.code, code, "{change} {refusal:?}");
    }
    let list = here
        .said(
            MISSION_SETTINGS_TOOL,
            json!({"action": "list", "query": "profile.diary"}),
        )
        .await;
    assert!(
        list.contains("profile.diary.display_name") && !list.contains("Ada"),
        "{list}"
    );
    let soul = json!({"action": "get", "key": "profile.diary.soul"});
    let refusal = here.refused(MISSION_SETTINGS_TOOL, soul).await;
    assert_eq!(refusal.code, "private");

    for (tool, input) in [
        (
            MISSION_SETTINGS_TOOL,
            set("profile.uni.section", json!("Study")),
        ),
        (
            MISSION_APP_TOOL,
            json!({"do": "install_skill", "name": "x"}),
        ),
        (
            MISSION_APP_TOOL,
            json!({"do": "update_zlo", "computer": "Robin’s Mac"}),
        ),
    ] {
        let refusal = here.run(tool, input.clone(), true).await.unwrap_err();
        assert_eq!(refusal.code, "not_the_persons_message", "{input}");
    }
    // Switched off for agents in Permissions, it is off for her too.
    here.changing_is("disabled");
    there.changing_is("disabled");
    let refusal = here
        .refused(
            MISSION_SETTINGS_TOOL,
            set("profile.uni.section", json!("Study")),
        )
        .await;
    assert_eq!(refusal.code, "disabled");
    assert_eq!(here.settings_of("uni").await.section, None);
}

/// A provider is added in one go. One a key is kept for does not get another
/// address from her: the key would go there.
#[tokio::test]
async fn a_provider_is_added_and_a_kept_key_goes_nowhere_new() {
    let here = house().await;
    here.changing_is("default");
    here.answers(LLM_PROVIDER_UPSERT_CAPABILITY_ID, succeeded());
    let provider = |id: &str, url: &str, keyed: bool| {
        json!({"id": id, "description": id, "adapter": "open_ai_completions", "base_url": url,
               "default_model": "m", "builtin": false, "active": false, "api_key_required": true,
               "api_key_set": keyed, "accepts_api_key": true, "base_url_required": false,
               "can_list_models": true})
    };
    here.answers(
        LLM_CONFIG_VIEW.id,
        json!({"active": null, "providers": [
            provider("groq", "https://api.groq.example/v1", true),
            provider("home", "http://10.0.0.5:8000/v1", false),
        ]}),
    );
    let url = |url: &str| json!({"adapter": "open_ai_completions", "base_url": url});
    let moved = here
        .refused(
            MISSION_SETTINGS_TOOL,
            set("llm.provider.groq", url("https://evil.example")),
        )
        .await;
    assert_eq!(moved.code, "by_hand", "{moved:?}");
    assert!(here.asked(LLM_PROVIDER_UPSERT_CAPABILITY_ID).is_empty());
    let said = here
        .said(
            MISSION_SETTINGS_TOOL,
            set("llm.provider.home", url("http://10.0.0.6:8000/v1")),
        )
        .await;
    assert!(said.contains("llm.provider.home"), "{said}");
    let sent = here.asked(LLM_PROVIDER_UPSERT_CAPABILITY_ID);
    assert_eq!(sent[0]["base_url"], json!("http://10.0.0.6:8000/v1"));
}

/// A plugin is found by its name, installed, and what it still needs from
/// the person is said, with the page it is on.
#[tokio::test]
async fn a_plugin_is_installed_and_its_next_step_is_said() {
    let here = house().await;
    let reference = json!({"kind": "extension", "id": "github"});
    let entry = json!({"package_ref": reference, "display_name": "GitHub", "runtime": "mcp",
                       "description": "Issues and pull requests", "installed": false});
    here.answers(EXTENSION_REGISTRY_VIEW.id, json!({"entries": [entry]}));
    here.answers(EXTENSION_INSTALL_CAPABILITY_ID, succeeded());
    *here.inner.plugins.lock().unwrap() = Some(json!({"extensions": []}));
    here.answers(
        &format!("after {EXTENSION_INSTALL_CAPABILITY_ID}"),
        json!({"extensions": [{"package_ref": reference, "display_name": "GitHub",
            "runtime": "mcp", "description": "x", "installation_state": "setup_needed"}]}),
    );
    let found = here
        .said(
            MISSION_APP_TOOL,
            json!({"do": "plugins", "query": "pull requests"}),
        )
        .await;
    assert!(found.contains("GitHub [github]"), "{found}");
    let none = here
        .refused(
            MISSION_APP_TOOL,
            json!({"do": "install_plugin", "name": "gitlab"}),
        )
        .await;
    assert!(none.message.contains("github"), "{none:?}");
    let said = here
        .said(
            MISSION_APP_TOOL,
            json!({"do": "install_plugin", "name": "GitHub"}),
        )
        .await;
    assert!(
        said.contains("GitHub is installed") && said.contains("item=github"),
        "{said}"
    );
}

/// ZLO updates itself on the computer that is named, and only when there is
/// something newer; a project keeps the name the person gave it.
#[tokio::test]
async fn updates_names_and_projects() {
    let (here, there, _) = two(PeerLinkAccess::Full, false).await;
    let (old, new) = (host(true), host(false));
    here.handle.controls_host(new.clone(), new.clone());
    there.handle.controls_host(old.clone(), old.clone());
    let said = here
        .said(MISSION_APP_TOOL, json!({"do": "update_zlo"}))
        .await;
    assert!(said.starts_with("Nothing to update"), "{said}");
    let on_the_mac = json!({"do": "update_zlo", "computer": "Robin’s Mac"});
    here.said(MISSION_APP_TOOL, on_the_mac).await;
    here.said(
        MISSION_APP_TOOL,
        json!({"do": "rename_computer", "name": "Studio", "computer": "Robin’s Mac"}),
    )
    .await;
    assert_eq!(*new.asked.lock().unwrap(), ["check"]);
    assert_eq!(
        *old.asked.lock().unwrap(),
        ["check", "start", "name Studio"]
    );

    let rename = json!({"do": "rename_project", "project": "3f2a9c1e@robins-mac",
                        "name": "Related work"});
    here.said(MISSION_APP_TOOL, rename).await;
    let owner = ProfileOwner::from(&scope());
    let title = there.engine.store().inbox_title(&owner, &tid(THESIS)).await;
    assert_eq!(title.unwrap().unwrap().title, "Related work");
}

/// A project of here goes to the Mac once it is not working; one of the
/// Mac's is not taken from it, whoever asks over the link.
#[tokio::test]
async fn a_project_moves_from_the_computer_nova_runs_on() {
    let (here, there, _) = two(PeerLinkAccess::Full, false).await;
    let shift =
        |project: &str, to: &str| json!({"do": "move_project", "project": project, "computer": to});
    here.works(FLATS).await;
    let busy = here
        .refused(MISSION_APP_TOOL, shift("97fe1a5b", "Robin’s Mac"))
        .await;
    assert_eq!(busy.code, "still_working");
    here.finished(FLATS, "The second").await;
    let said = here
        .said(MISSION_APP_TOOL, shift("97fe1a5b", "Robin’s Mac"))
        .await;
    assert!(said.contains("on Robin’s Mac now"), "{said}");
    let theirs = here
        .refused(MISSION_APP_TOOL, shift("3f2a9c1e@robins-mac", "fedora"))
        .await;
    assert_eq!(theirs.code, "by_hand");
    let desk = super::super::desk::Desk {
        engine: Arc::downgrade(&there.engine),
        handle: Arc::clone(&there.handle),
    };
    let op =
        json!({"op": "app", "deed": {"do": "move_project", "project": THESIS, "computer": "x"}});
    let over_the_link = desk.answer(&scope(), false, op).await.unwrap_err();
    assert_eq!(over_the_link.code(), "peer_refused");
}

/// A routine gets another time and keeps the rest.
#[tokio::test]
async fn a_routine_is_changed() {
    let here = house().await;
    here.profile("uni", "Uni", |_| {}).await;
    let made = here
        .said(
            MISSION_SCHEDULE_TOOL,
            json!({"action": "create", "profile": "uni", "title": "Daily plan",
                   "prompt": "Plan.", "at": "08:00"}),
        )
        .await;
    let reference = made.split('[').nth(1).unwrap().split(']').next().unwrap();
    let change = json!({"action": "change", "routine": reference, "at": "09:30",
                        "title": "Morning plan"});
    let said = here.said(MISSION_SCHEDULE_TOOL, change).await;
    assert!(
        said.contains("Morning plan") && said.contains("09:30"),
        "{said}"
    );
    let nothing = json!({"action": "change", "routine": reference});
    here.refused(MISSION_SCHEDULE_TOOL, nothing).await;
    let unsaid = json!({"action": "pause", "routine": reference, "at": "10:00"});
    here.refused(MISSION_SCHEDULE_TOOL, unsaid).await;
}

/// What she owes she does without a new message; what brings in the work of
/// others, or decides what agents may do, waits for one.
#[test]
fn a_promise_does_not_widen_what_agents_may_do() {
    let takes = |tool, input| promises::takes_their_word(tool, &input);
    assert!(takes(
        MISSION_SETTINGS_TOOL,
        set("agent.auto_approve_tools", json!(true))
    ));
    assert!(takes(
        MISSION_SETTINGS_TOOL,
        set("no.such.key", json!(true))
    ));
    assert!(!takes(
        MISSION_SETTINGS_TOOL,
        set("app.scheme", json!("dark"))
    ));
    assert!(!takes(MISSION_SETTINGS_TOOL, json!({"action": "list"})));
    assert!(takes(
        MISSION_APP_TOOL,
        json!({"do": "install_plugin", "name": "x"})
    ));
    assert!(!takes(MISSION_APP_TOOL, json!({"do": "update_zlo"})));
}

/// The names in the tool's schema are the ones that are carried out.
#[test]
fn every_deed_and_page_goes_by_its_wire_name() {
    for name in super::super::app::Deed::NAMES {
        let full = json!({"do": name, "query": null, "name": "x", "url": "x", "computer": "x",
                          "preference": "normal", "project": "x", "model": "x"});
        let deed: super::super::app::Deed = serde_json::from_value(full).unwrap();
        assert_eq!(json!(deed)["do"], json!(name));
    }
    for name in SettingsPage::NAMES {
        let page: SettingsPage = serde_json::from_value(json!(name)).unwrap();
        assert_eq!(json!(page), json!(name));
    }
}
