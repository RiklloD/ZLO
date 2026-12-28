//! One Nova over several computers: where she runs, what the others do with
//! what is hers, and her chat on its way after her
//! (`docs/internal/reborn/contracts/device-roles.md`).

use std::collections::BTreeSet;
use std::time::Duration;

use ironclaw_filesystem::InMemoryBackend;
use ironclaw_orchestrator::model::Author;
use ironclaw_product_contracts::device_roles::{
    DEVICE_ROLES_OFFER_COMMAND_ID, DEVICE_ROLES_VIEW_ID, DeviceRoles, DeviceRolesService,
    MapDevices,
};
use ironclaw_product_contracts::environment_access::{
    DeviceGrant, DeviceList, EnvironmentAccessError, EnvironmentAccessService, EnvironmentIdentity,
    PairClient, PairedDevice, PairingCodeIssued, PairingCodeRequest,
};
use ironclaw_product_contracts::thread_move::*;

use super::super::{garden, kept};
use super::care::keeper;
use super::*;
use crate::config_sync::notes::SettingsNotes;
use crate::device_roles::DeviceRolesStore;
use crate::orchestration::AgentLoopRuntime;

const FEDORA: &str = "2d9e3b80-3c4d-4e5f-a0b1-223344556677";

struct Identity(&'static str);

#[async_trait]
impl EnvironmentAccessService for Identity {
    async fn environment(&self) -> Result<EnvironmentIdentity, EnvironmentAccessError> {
        Ok(EnvironmentIdentity {
            environment_id: id(self.0),
            label: "test".into(),
        })
    }
    async fn issue_pairing_code(
        &self,
        _: PairingCodeRequest,
    ) -> Result<PairingCodeIssued, EnvironmentAccessError> {
        Err(EnvironmentAccessError::InvalidCode)
    }
    async fn redeem_pairing_code(
        &self,
        _: &str,
        _: PairClient,
    ) -> Result<PairedDevice, EnvironmentAccessError> {
        Err(EnvironmentAccessError::InvalidCode)
    }
    async fn pair_tailnet_owner(
        &self,
        _: &str,
        _: PairClient,
    ) -> Result<PairedDevice, EnvironmentAccessError> {
        Err(EnvironmentAccessError::InvalidCode)
    }
    async fn authenticate_device(
        &self,
        _: &str,
    ) -> Result<Option<DeviceGrant>, EnvironmentAccessError> {
        Ok(None)
    }
    async fn list_devices(
        &self,
        _: Option<&DeviceId>,
    ) -> Result<DeviceList, EnvironmentAccessError> {
        Err(EnvironmentAccessError::DeviceNotFound)
    }
    async fn revoke_device(&self, _: &DeviceId) -> Result<(), EnvironmentAccessError> {
        Err(EnvironmentAccessError::DeviceNotFound)
    }
}

fn id(raw: &str) -> EnvironmentId {
    EnvironmentId::new(raw).unwrap()
}

/// The full link of one computer to the other, over which threads go too.
struct Wire {
    here: (&'static str, &'static str),
    there: (&'static str, &'static str),
    receiver: PeerReceiver,
    ours: Arc<dyn ProductSurface>,
    theirs: Arc<dyn ProductSurface>,
    /// Computers that do not answer now, and cannot ask either.
    asleep: Arc<Mutex<BTreeSet<&'static str>>>,
    /// How far both links reach.
    access: Arc<Mutex<PeerLinkAccess>>,
}

impl Wire {
    fn is_cut(&self) -> bool {
        let asleep = self.asleep.lock().unwrap();
        asleep.contains(self.here.0) || asleep.contains(self.there.0)
    }

    async fn on(surface: &Arc<dyn ProductSurface>, operation: &str, input: Value) -> Value {
        let request = ProductSurfaceInvokeRequest {
            operation_id: ironclaw_host_api::ids::CapabilityId::new(operation).unwrap(),
            input,
            activity_id: ironclaw_host_api::ids::ActivityId::new(),
        };
        let answer = surface.invoke(House::caller(), request).await.unwrap();
        answer.output
    }
}

#[async_trait]
impl PeerLinkService for Wire {
    async fn local_environment(&self) -> Result<(EnvironmentId, String), PeerLinkError> {
        Ok((id(self.here.0), self.here.1.into()))
    }
    async fn links(&self) -> Result<Vec<PeerLinkSummary>, PeerLinkError> {
        let access = *self.access.lock().unwrap();
        Ok(vec![link(self.there.0, self.there.1, access)])
    }
    async fn link(&self, _: LinkEnvironmentRequest) -> Result<PeerLinkSummary, PeerLinkError> {
        Err(PeerLinkError::Unavailable)
    }
    async fn forget(&self, _: &str) -> Result<bool, PeerLinkError> {
        Err(PeerLinkError::Unavailable)
    }
    async fn set_preference(
        &self,
        _: &str,
        _: BalancePreference,
    ) -> Result<PeerLinkSummary, PeerLinkError> {
        Err(PeerLinkError::Unavailable)
    }
    async fn call_tool(
        &self,
        environment_id: &str,
        tool: &str,
        request: PeerToolRequest,
    ) -> Result<Value, PeerLinkError> {
        if self.is_cut() || environment_id != self.there.0 {
            return Err(PeerLinkError::Unreachable(environment_id.into()));
        }
        let caller = PeerCaller {
            device_id: DeviceId::new("00112233445566778899aabbccddeeff").unwrap(),
            label: self.here.1.into(),
            access: *self.access.lock().unwrap(),
            caller_key: request.caller_key.clone(),
            unattended: request.reads_unattended(),
            devices: request.devices,
        };
        let answer = self.receiver.call_peer_tool(caller, tool, request.input);
        let answer = answer.await;
        // Who fell asleep over it does not hear the answer.
        if self.is_cut() {
            return Err(PeerLinkError::Unreachable(environment_id.into()));
        }
        Ok(answer)
    }
    async fn resources(&self, _: &str) -> Result<EnvironmentResources, PeerLinkError> {
        Err(PeerLinkError::Unavailable)
    }

    /// As the real carrier: every part, source to target, then the close.
    async fn carry_thread(&self, thread: &str, to: &str) -> Result<Value, PeerLinkError> {
        if self.is_cut() || to != self.there.0 {
            return Err(PeerLinkError::Unreachable(to.into()));
        }
        let mut part = 0;
        let mut header = None;
        let landed = loop {
            let ask = json!({"thread_id": thread, "part": part, "to_environment_id": to});
            let page = Self::on(&self.ours, THREAD_MOVE_EXPORT_COMMAND_ID, ask).await;
            if page["ok"] == json!(false) {
                return Err(PeerLinkError::Refused(page["message"].to_string()));
            }
            let page: ThreadMoveExportPage = serde_json::from_value(page).unwrap();
            header = page.header.or(header);
            let next = page.next_part;
            let import = ThreadMoveImportRequest {
                from_environment_id: self.here.0.into(),
                from_label: self.here.1.into(),
                header: header.clone().unwrap(),
                first_row: page.first_row,
                rows: page.rows,
                file: page.file,
                done: next.is_none(),
            };
            let import = serde_json::to_value(import).unwrap();
            let landed = Self::on(&self.theirs, THREAD_MOVE_IMPORT_COMMAND_ID, import).await;
            if landed["ok"] == json!(false) {
                return Err(PeerLinkError::Refused(landed["message"].to_string()));
            }
            match next {
                Some(next) => part = next,
                None => break landed["thread_id"].clone(),
            }
        };
        let done = json!({
            "thread_id": thread, "to_environment_id": to, "to_label": self.there.1,
            "to_thread_id": landed,
        });
        let done = Self::on(&self.ours, THREAD_MOVE_DONE_COMMAND_ID, done).await;
        if done["ok"] == json!(false) {
            return Ok(json!({"status": "moved_unconfirmed", "remote_thread_id": landed}));
        }
        Ok(json!({"status": "moved", "remote_thread_id": landed}))
    }
}

struct Pair {
    fedora: House,
    mac: House,
    asleep: Arc<Mutex<BTreeSet<&'static str>>>,
    access: Arc<Mutex<PeerLinkAccess>>,
}

/// fedora and the Mac, linked both ways. Nobody was chosen, and Nova was
/// spoken with on both.
async fn pair() -> Pair {
    let (fedora, mac) = tokio::join!(house(), house());
    let asleep: Arc<Mutex<BTreeSet<&'static str>>> = Arc::default();
    let access = Arc::new(Mutex::new(PeerLinkAccess::Full));
    for (house, other, here, there) in [
        (&fedora, &mac, (FEDORA, "fedora"), (MAC, "Mac")),
        (&mac, &fedora, (MAC, "Mac"), (FEDORA, "fedora")),
    ] {
        house.engine.set_peer_links(Arc::new(Wire {
            here,
            there,
            receiver: PeerReceiver::new(Arc::clone(&other.engine), scope()),
            ours: Arc::clone(&house.surface),
            theirs: Arc::clone(&other.surface),
            asleep: Arc::clone(&asleep),
            access: Arc::clone(&access),
        }));
        let notes = SettingsNotes::new(Arc::new(InMemoryBackend::new()));
        house
            .engine
            .set_device_roles(Arc::new(DeviceRolesStore::new(
                Arc::new(notes),
                Arc::new(Identity(here.0)),
            )));
        // A thread that arrives is made, and read, by the agent loop.
        let inner = Arc::clone(&house.inner) as Arc<dyn ProductSurface>;
        let agent_loop = AgentLoopRuntime::new(inner, None, None).unwrap();
        house.engine.register_runtime(Arc::new(agent_loop));
        house.profile("lab", "Lab", |_| {}).await;
    }
    Pair {
        fedora,
        mac,
        asleep,
        access,
    }
}

impl Pair {
    fn sleeps(&self, computer: &'static str, asleep: bool) {
        let mut set = self.asleep.lock().unwrap();
        match asleep {
            true => set.insert(computer),
            false => set.remove(computer),
        };
    }

    /// Nova on fedora, the person at the Mac, and both know it.
    async fn nova_on_fedora(&self) -> DeviceRoles {
        let roles = DeviceRoles::default().next(Some(id(FEDORA)), Some(id(MAC)), 10);
        assert!(self.fedora.offer(&roles).await);
        self.mac.knows(&roles).await;
        roles
    }
}

impl House {
    fn register(&self) -> Arc<dyn DeviceRolesService> {
        self.engine.device_roles().unwrap()
    }

    /// The person's choice, as the app makes it.
    async fn offer(&self, roles: &DeviceRoles) -> bool {
        let caller = Self::caller().with_operator_config(true);
        let request = ProductSurfaceInvokeRequest {
            operation_id: ironclaw_host_api::ids::CapabilityId::new(DEVICE_ROLES_OFFER_COMMAND_ID)
                .unwrap(),
            input: serde_json::to_value(roles).unwrap(),
            activity_id: ironclaw_host_api::ids::ActivityId::new(),
        };
        let answer = self.surface.invoke(caller, request).await.unwrap();
        answer.output["taken"] == json!(true)
    }

    async fn knows(&self, roles: &DeviceRoles) {
        until("it hears of the roles", async || {
            self.engine.devices().await.unwrap().unwrap().roles == *roles
        })
        .await;
    }

    /// Why the surface refused `operation`.
    async fn turned_away(&self, operation: &str, input: Value) -> ProductSurfaceError {
        let request = ProductSurfaceInvokeRequest {
            operation_id: ironclaw_host_api::ids::CapabilityId::new(operation).unwrap(),
            input,
            activity_id: ironclaw_host_api::ids::ActivityId::new(),
        };
        let refused = self.surface.invoke(Self::caller(), request).await;
        refused.unwrap_err()
    }

    async fn says_to_nova(&self, chat: &str, words: &str) {
        let words = json!({"thread_id": chat, "content": words, "client_action_id": words});
        self.invoke(SUBMIT_TURN_COMMAND_ID, words).await;
    }
}

async fn until(what: &str, mut is: impl AsyncFnMut() -> bool) {
    let is_so = async {
        while !is().await {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    };
    // Long for a busy machine, and shorter than the first try again of what
    // is carried: that would hide a try that failed.
    let waited = tokio::time::timeout(Duration::from_secs(30), is_so).await;
    assert!(waited.is_ok(), "never: {what}");
}

/// Where she does not run nothing of hers begins, whoever asks, and nothing
/// is written before the refusal. The old chat stays to be read.
#[tokio::test]
async fn nova_runs_on_one_computer_and_is_refused_on_the_others() {
    let Pair { fedora, mac, .. } = &pair().await;
    // While nobody chose, each computer has its own, as always.
    for house in [fedora, mac] {
        let map = house.map().await;
        assert_eq!(map.nova_thread_id.as_deref(), Some(house.nova.as_str()));
        assert_eq!(map.devices.unwrap().roles.term, 0);
    }
    // Queued on the Mac before anybody knew.
    let queue = mac.engine.queue_add(&mac.nova, "before", Author::User);
    queue.await.unwrap();
    let mut hints = mac.register().changes();
    let revision = mac.hints.revision();
    crate::orchestration::devices::tell_apps(&mac.engine, &mac.hints);

    let roles = DeviceRoles::default().next(Some(id(FEDORA)), Some(id(MAC)), 10);
    let forbidden = mac.turned_away(
        DEVICE_ROLES_OFFER_COMMAND_ID,
        serde_json::to_value(&roles).unwrap(),
    );
    assert_eq!(forbidden.await.status_code, 403, "the operator's to choose");
    assert!(fedora.offer(&roles).await);
    mac.knows(&roles).await;
    assert!(hints.changed().await.is_ok());
    until("the apps are told", async || {
        mac.hints.revision() > revision
    })
    .await;

    let map = mac.map().await;
    assert_eq!(map.nova_thread_id, None);
    let devices = map.devices.unwrap();
    assert_eq!((devices.here, devices.roles), (id(MAC), roles.clone()));
    let map = fedora.map().await;
    assert_eq!(map.nova_thread_id.as_deref(), Some(fedora.nova.as_str()));

    let chat = mac.nova.as_str();
    for (operation, input) in [
        (MISSION_NOVA_THREAD_COMMAND_ID, json!({})),
        (
            SUBMIT_TURN_COMMAND_ID,
            json!({"thread_id": chat, "content": "hello", "client_action_id": "a"}),
        ),
        (
            crate::reborn_services::RETRY_RUN_COMMAND_ID,
            json!({"thread_id": chat, "run_id": "run-1"}),
        ),
    ] {
        let refused = mac.turned_away(operation, input).await;
        assert_eq!(refused.status_code, 409, "{operation}");
        assert_eq!(refused.field.as_deref(), Some("nova_elsewhere"));
    }
    assert!(mac.asked(SUBMIT_TURN_COMMAND_ID).is_empty());
    let queue = mac.engine.queue_add(&mac.nova, "after", Author::User).await;
    let refused = queue.unwrap_err();
    assert_eq!(refused.code(), "nova_elsewhere");
    assert!(refused.to_string().contains("fedora"), "{refused}");
    let waiting = mac.engine.store().queue(&mac.nova, false).await.unwrap();
    assert_eq!(
        waiting.len(),
        1,
        "what waited is kept, and nothing is added"
    );

    // Any other thread runs on, and she does where she lives.
    mac.project(FLATS, "lab", "The poster").await;
    mac.says_to_nova(FLATS, "Make the poster").await;
    fedora.says_to_nova(fedora.nova.as_str(), "hello").await;
}

/// A former COO that was cut off stops at the first computer it reaches, and
/// has changed nothing there.
#[tokio::test]
async fn a_deposed_nova_is_told_so_by_the_first_computer_she_reaches() {
    let pair = pair().await;
    let first = pair.nova_on_fedora().await;
    let Pair { fedora, mac, .. } = &pair;
    mac.project(FLATS, "lab", "The poster").await;
    let tell = json!({"project": "97fe1a5b", "message": "Make it blue"});
    fedora.said(MISSION_TELL_TOOL, tell.clone()).await;
    let reached = mac.asked(SUBMIT_TURN_COMMAND_ID).len();
    assert_eq!(reached, 1, "the COO it knows is answered");

    // The person moves her to the Mac while fedora is cut off.
    pair.sleeps(FEDORA, true);
    let moved = first.next(Some(id(MAC)), Some(id(MAC)), 5);
    assert!(mac.offer(&moved).await);
    pair.sleeps(FEDORA, false);
    let held = fedora.engine.devices().await.unwrap().unwrap();
    assert!(held.nova_lives_here(), "it has not heard");
    // Looking is refused as well as doing.
    let look = garden::read_state(&fedora.engine, &fedora.nova, MAC, false).await;
    assert_eq!(look.unwrap_err().code, "not_the_coo");
    assert_eq!(mac.asked(SUBMIT_TURN_COMMAND_ID).len(), reached);
    fedora.knows(&moved).await;
    let refusal = fedora.refused(MISSION_TELL_TOOL, tell).await;
    assert_eq!(refusal.code, "nova_elsewhere", "{refusal:?}");
}

/// The words that hold reach every computer, though only hers looks at the
/// others.
#[tokio::test]
async fn what_the_person_said_holds_on_both() {
    let pair = pair().await;
    pair.nova_on_fedora().await;
    let owner = ProfileOwner::from(&scope());
    for (house, words) in [
        (&pair.fedora, "Texts are in German"),
        (&pair.mac, "Metric units"),
    ] {
        let store = house.engine.store();
        store.keep_rule(&owner, None, words).await.unwrap();
    }
    kept::look_around(&pair.mac.engine, pair.mac.handle.memory()).await;
    let on = async |house: &House| house.engine.store().rules(&owner).await.unwrap().len();
    assert_eq!(on(&pair.mac).await, 1, "she does not run there");
    kept::look_around(&pair.fedora.engine, pair.fedora.handle.memory()).await;
    assert_eq!((on(&pair.fedora).await, on(&pair.mac).await), (2, 2));
}

/// She decides on her own computer about a project on another, whose hands
/// carry it out. While she is away nobody decides in her place.
#[tokio::test]
async fn a_project_is_decided_on_by_the_one_nova_and_waits_while_she_is_away() {
    let pair = pair().await;
    pair.nova_on_fedora().await;
    let Pair { fedora, mac, .. } = &pair;
    mac.project(FLATS, "lab", "Fix the parser").await;
    mac.says_to_nova(FLATS, "Fix the parser").await;
    mac.finished(FLATS, "Fixed. Shall I commit?").await;
    let (keeper, on_mac) = keeper(mac, &["Do: done\nSay: The wrong one decided."]);
    let (_hers, on_fedora) = self::keeper(fedora, &["Do: tell\nSay: Commit it."]);
    let hers: Arc<dyn ProductSurface> = on_fedora.clone();
    fedora.handle.bind(&hers);
    mac.engine.add_turn_listener(Arc::new(keeper.ended()));

    pair.sleeps(FEDORA, true);
    let mut next = 0;
    for _ in 0..6 {
        next = keeper.pass().await.unwrap();
    }
    assert!(next > now_ms() + 60_000, "some minutes, not at once again");
    assert!(
        on_mac.asked.lock().unwrap().is_empty(),
        "no model of the Mac's"
    );
    let care = async || {
        let care = mac.engine.store().care(&tid(FLATS)).await.unwrap().unwrap();
        care.state
    };
    use ironclaw_orchestrator::care::CareState;
    assert_eq!(care().await, CareState::Looking, "no try has failed");

    // Back again: the first word from her computer is enough.
    pair.sleeps(FEDORA, false);
    keeper.pass().await;
    assert!(
        on_fedora.asked.lock().unwrap().is_empty(),
        "not asked too soon"
    );
    kept::look_around(&fedora.engine, fedora.handle.memory()).await;
    keeper.pass().await;
    let prompt = on_fedora.asked.lock().unwrap()[0].prompt.clone();
    assert!(prompt.contains("<the_person_said>"), "{prompt}");
    let queue = mac.engine.store().queue(&tid(FLATS), false).await.unwrap();
    assert_eq!(queue.len(), 1);
    assert!(queue[0].text.ends_with("Commit it."), "{}", queue[0].text);
    assert!(on_mac.asked.lock().unwrap().is_empty());
}

/// A link that does not let her decide is no sleep to wait out: the person
/// hears of it. The map says beforehand whom a computer can manage.
#[tokio::test]
async fn a_link_that_reaches_too_short_is_said_and_not_waited_for() {
    let pair = pair().await;
    pair.nova_on_fedora().await;
    let Pair { mac, .. } = &pair;
    let manages = async || mac.map().await.devices.unwrap().manages;
    assert_eq!(manages().await, vec![id(FEDORA)]);
    *pair.access.lock().unwrap() = PeerLinkAccess::Operate;
    assert!(manages().await.is_empty());

    mac.project(FLATS, "lab", "Fix the parser").await;
    mac.says_to_nova(FLATS, "Fix the parser").await;
    mac.finished(FLATS, "Fixed. Shall I commit?").await;
    let (keeper, on_mac) = keeper(mac, &["Do: done\nSay: The wrong one decided."]);
    for _ in 0..12 {
        keeper.pass().await;
    }
    assert!(
        on_mac.asked.lock().unwrap().is_empty(),
        "never in her place"
    );
    let care = mac.engine.store().care(&tid(FLATS)).await.unwrap().unwrap();
    use ironclaw_orchestrator::care::CareState;
    assert_ne!(care.state, CareState::Looking, "it waits on the person now");
}

/// Moved to the Mac, she goes on there with the chat she had, and with what
/// was written to her and not read. The chat the Mac had is in its history.
#[tokio::test]
async fn her_chat_goes_with_her() {
    let pair = pair().await;
    let first = pair.nova_on_fedora().await;
    let Pair { fedora, mac, .. } = &pair;
    let chat = fedora.nova.as_str();
    fedora.says_to_nova(chat, "Remember the dentist").await;
    fedora
        .engine
        .store()
        .set_hold(
            &fedora.nova,
            Some(ironclaw_orchestrator::model::HoldReason::User),
        )
        .await
        .unwrap();
    let waits = fedora
        .engine
        .queue_add(&fedora.nova, "And the bakery", Author::User);
    waits.await.unwrap();

    let moved = first.next(Some(id(MAC)), None, 20);
    assert!(mac.offer(&moved).await);
    until("the chat arrives", async || {
        let live = mac.map().await.nova_thread_id;
        live.is_some_and(|live| live != mac.nova.as_str())
    })
    .await;
    let live = tid(&mac.map().await.nova_thread_id.unwrap());
    let record = mac.engine.store().thread(&live).await.unwrap().unwrap();
    assert!(record.host_tools_only(), "still hers");
    let handoff = mac.engine.take_next_message_context(&live).await.unwrap();
    assert!(handoff.unwrap().contains("And the bakery"));
    // Opening her there opens that one, and the old one is still kept.
    let opened = mac.invoke(MISSION_NOVA_THREAD_COMMAND_ID, json!({})).await;
    assert_eq!(opened["thread_id"], json!(live.as_str()));
    let old = mac.engine.store().thread(&mac.nova).await.unwrap();
    assert!(old.is_some());

    until("fedora has let go of it", async || {
        !fedora.register().has_novas_chat().await.unwrap()
    })
    .await;
    assert_eq!(fedora.map().await.nova_thread_id, None);
    let gone = fedora.engine.store().moved_to(&fedora.nova).await.unwrap();
    assert_eq!(gone.unwrap().thread_id, live.as_str());

    // And back: the same chat again, not the one it left behind.
    assert!(fedora.offer(&moved.next(Some(id(FEDORA)), None, 30)).await);
    until("it comes back", async || {
        let owner = ProfileOwner::from(&scope());
        let here = fedora.engine.store().nova_thread_id(&owner).await.unwrap();
        here.is_some_and(|here| here != fedora.nova)
            && fedora.register().has_novas_chat().await.unwrap()
    })
    .await;
}

/// What the person already began with her on the new computer goes on; the
/// chat that comes after is history there.
#[tokio::test]
async fn a_chat_that_comes_late_does_not_push_out_a_new_one() {
    let pair = pair().await;
    let first = pair.nova_on_fedora().await;
    let Pair { fedora, mac, .. } = &pair;
    pair.sleeps(FEDORA, true);
    assert!(mac.offer(&first.next(Some(id(MAC)), None, 20)).await);
    mac.says_to_nova(mac.nova.as_str(), "Hello from the train")
        .await;
    pair.sleeps(FEDORA, false);
    // fedora hears of it as soon as it looks at the Mac.
    kept::look_around(&fedora.engine, fedora.handle.memory()).await;
    until("the chat has moved", async || {
        let moved = fedora.engine.store().moved_to(&fedora.nova).await;
        moved.unwrap().is_some()
    })
    .await;
    let live = mac.map().await.nova_thread_id;
    assert_eq!(live.as_deref(), Some(mac.nova.as_str()));
}

/// New work goes past the computer the person works from, unless they name
/// it, and "this" is looked for on the computer it is on.
#[tokio::test]
async fn the_computer_the_person_works_from_is_spared() {
    let pair = pair().await;
    let Pair { fedora, mac, .. } = &pair;
    let both = DeviceRoles::default().next(Some(id(FEDORA)), Some(id(FEDORA)), 10);
    assert!(fedora.offer(&both).await);
    mac.knows(&both).await;
    fedora.profile("home", "Home", |_| {}).await;
    let start = |profile: &str, computer: Option<&str>| json!({"goal": "The poster", "prompt": "Make it", "profile": profile, "computer": computer});
    fedora.said(MISSION_START_TOOL, start("lab", None)).await;
    assert_eq!(mac.asked(SUBMIT_TURN_COMMAND_ID).len(), 1);
    assert!(fedora.asked(SUBMIT_TURN_COMMAND_ID).is_empty());
    fedora
        .said(MISSION_START_TOOL, start("lab", Some("fedora")))
        .await;
    fedora.said(MISSION_START_TOOL, start("home", None)).await;
    assert_eq!(fedora.asked(SUBMIT_TURN_COMMAND_ID).len(), 2);

    // The same reference on both: the app says which one was on the screen.
    fedora.project(FLATS, "lab", "Here").await;
    mac.project(FLATS, "lab", "There").await;
    for (computer, title) in [(Some(MAC), "There"), (Some(FEDORA), "Here"), (None, "Here")] {
        let from = json!({"from": {"thread_id": FLATS, "computer": computer}});
        fedora.invoke(MISSION_NOVA_THREAD_COMMAND_ID, from).await;
        let state = fedora.briefing(false).await;
        let said = state.lines().find(|l| l.starts_with("THE PERSON CAME"));
        assert!(
            said.unwrap().contains(&format!("Lab · {title}")),
            "{said:?}"
        );
        assert!(state.contains("the one the person works from"), "{state}");
        assert!(!state.contains("You run on this one."), "{state}");
    }
    // Where she runs elsewhere, she is told whose "this computer" is.
    let apart = both.next(Some(id(FEDORA)), Some(id(MAC)), 20);
    assert!(fedora.offer(&apart).await);
    let state = fedora.briefing(false).await;
    assert!(state.contains("You run on this one."), "{state}");
}

/// An agent gives a part by a computer's name, once the person allowed it.
#[tokio::test]
async fn a_part_is_given_by_name() {
    use ironclaw_orchestrator::device_roles::DevicePart;
    let pair = pair().await;
    let Pair { fedora, mac, .. } = &pair;
    let give = async |part, name: Option<&str>| fedora.engine.assign_role(part, name).await;
    let nobody = give(DevicePart::Coo, None).await;
    assert!(nobody.is_err(), "she runs somewhere");
    assert_eq!(
        give(DevicePart::Coo, Some("office"))
            .await
            .unwrap_err()
            .code(),
        "not_linked"
    );
    let given = give(DevicePart::Coo, Some("mac")).await.unwrap();
    assert_eq!(
        (given.roles.coo.clone(), given.roles.term),
        (Some(id(MAC)), 1)
    );
    mac.knows(&given.roles).await;
    let given = give(DevicePart::Shell, Some("this is no computer")).await;
    assert!(given.is_err());
    let given = give(DevicePart::Shell, Some("fedora")).await.unwrap();
    assert_eq!(given.roles.shell, Some(id(FEDORA)));
    assert_eq!(given.roles.coo, Some(id(MAC)), "the other part stays");
    let none = give(DevicePart::Shell, None).await.unwrap();
    assert_eq!((none.roles.shell, none.roles.term), (None, 3));
    // Asleep it cannot be asked whether she can run there.
    pair.sleeps(MAC, true);
    give(DevicePart::Coo, Some("fedora")).await.unwrap();
    assert!(give(DevicePart::Coo, Some("Mac")).await.is_err());

    let request = ProductSurfaceQueryRequest {
        view_id: DEVICE_ROLES_VIEW_ID.to_string(),
        input: json!({}),
        cursor: None,
        limit: None,
    };
    let page = fedora
        .surface
        .query(House::caller(), request)
        .await
        .unwrap();
    let held: MapDevices = serde_json::from_value(page.items[0].clone()).unwrap();
    assert_eq!(held.roles.coo, Some(id(FEDORA)));
}
