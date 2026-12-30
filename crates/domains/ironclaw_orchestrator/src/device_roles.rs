//! Which linked computer does what, as the engine keeps to it
//! (`ironclaw_product_contracts::device_roles`; contract:
//! `docs/internal/reborn/contracts/device-roles.md`).
//!
//! - **One Nova.** A turn in a thread of the `nova` profile runs on the COO
//!   alone. [`Engine::refuse_moved`], which every entry point asks before it
//!   writes anything, refuses it elsewhere (`nova_elsewhere`).
//! - **The fence.** Every Mission Control request between two computers says
//!   who sends it and which roles it holds. The receiver takes the newer
//!   record, then answers only the COO it knows, or, asked to decide, only
//!   when it is the COO ([`Engine::check_sender`]).
//! - **Spreading.** A record taken here is told at once to every computer
//!   with a full link; configuration sync reaches the ones that were off.
//! - **Her chat goes with her.** The computer she left carries it to the one
//!   she runs on, and tries again until it is there ([`follow`]).

use std::sync::{Arc, Weak};
use std::time::Duration;

use ironclaw_host_api::ids::ThreadId;
use ironclaw_product_contracts::device_roles::{
    DeviceRoles, DeviceRolesError, DeviceRolesService, MapDevices, NOVA_ELSEWHERE, RolesOffered,
};
use ironclaw_product_contracts::environment_access::{EnvironmentId, PeerLinkAccess};
use ironclaw_product_contracts::peer::PeerCaller;
use ironclaw_product_contracts::profiles::NOVA_PROFILE_ID;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::sync::watch;

use crate::engine::{Engine, Result};
use crate::error::OrchestratorError;
use crate::model::{ProfileId, ThreadRecord};
use crate::peer::peer_error;
use crate::profiles::ProfileOwner;
use crate::store::{Cols, Store, s};

/// Mission request that only tells the other computer the roles, which every
/// request carries beside it, and hears its own.
const ROLES_OP: &str = "roles";
/// Mission request a computer makes of the COO, not the COO of it.
pub const DECIDE_OP: &str = "decide";
/// How long one computer may take to be told.
const TELL_WAIT: Duration = Duration::from_secs(20);
/// Between tries to carry Nova's chat: at first, and at most, as the
/// computer she runs on may be off for long.
const CARRY_AGAIN: Duration = Duration::from_secs(60);
const CARRY_AGAIN_MAX: Duration = Duration::from_secs(10 * 60);
/// While a turn of hers still runs here.
const CARRY_AFTER_TURN: Duration = Duration::from_secs(5);

impl From<DeviceRolesError> for OrchestratorError {
    fn from(error: DeviceRolesError) -> Self {
        match error {
            DeviceRolesError::Invalid(_) => Self::invalid(error.to_string()),
            DeviceRolesError::Unavailable(_) => Self::Store(error.to_string()),
        }
    }
}

/// A part a computer can be given.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DevicePart {
    /// Nova runs on it.
    Coo,
    /// The person works from it.
    Shell,
}

/// How far Nova's chat is on its way after her.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Carried {
    /// Nothing of hers is left to go.
    Done,
    /// A turn of hers is let finish first.
    AfterHerTurn,
    /// The computer she runs on does not know it yet.
    NotYet,
}

fn op_of(input: &Value) -> &str {
    input["op"].as_str().unwrap_or_default()
}

fn novas_chat_key(owner: &ProfileOwner) -> String {
    format!(
        "nova_chat:{}:{}",
        owner.tenant_id.as_str(),
        owner.user_id.as_str()
    )
}

impl Store {
    /// The owner's one conversation with Nova here, if there is one: the one
    /// that was made it, else the oldest. One that went to another computer,
    /// or has not wholly arrived from one, is none.
    pub async fn nova_thread_id(&self, owner: &ProfileOwner) -> Result<Option<ThreadId>> {
        let chosen = self.meta(&novas_chat_key(owner)).await?.unwrap_or_default();
        let nova = ProfileId::new(NOVA_PROFILE_ID)?;
        self.row(
            "SELECT t.thread_id FROM orch_threads t \
             WHERE t.tenant_id = ?1 AND t.user_id = ?2 AND t.profile_id = ?3 \
               AND NOT EXISTS (SELECT 1 FROM orch_thread_moves m WHERE m.thread_id = t.thread_id) \
               AND NOT EXISTS (SELECT 1 FROM orch_thread_arrivals a \
                               WHERE a.thread_id = t.thread_id AND a.complete = 0) \
             ORDER BY (t.thread_id = ?4) DESC, t.created_at ASC LIMIT 1",
            vec![
                s(owner.tenant_id.as_str()),
                s(owner.user_id.as_str()),
                s(nova.as_str()),
                s(chosen),
            ],
            |r| Ok(ThreadId::new(Cols::new(r).text()?)?),
        )
        .await
    }

    /// From now on `thread` is the owner's conversation with Nova here. Any
    /// other stays in the history.
    pub(crate) async fn choose_novas_chat(
        &self,
        owner: &ProfileOwner,
        thread: &ThreadId,
    ) -> Result<()> {
        self.set_meta(&novas_chat_key(owner), thread.as_str()).await
    }

    /// Everybody who has a thread of Nova's here.
    pub(crate) async fn owners_with_nova(&self) -> Result<Vec<ProfileOwner>> {
        self.rows(
            "SELECT DISTINCT tenant_id, user_id FROM orch_threads WHERE profile_id = ?1",
            vec![s(NOVA_PROFILE_ID)],
            |r| {
                let mut c = Cols::new(r);
                Ok(ProfileOwner {
                    tenant_id: ironclaw_host_api::ids::TenantId::new(c.text()?)?,
                    user_id: ironclaw_host_api::ids::UserId::new(c.text()?)?,
                })
            },
        )
        .await
    }
}

impl Engine {
    /// Plug in the register (first call wins), and keep to it.
    pub fn set_device_roles(&self, roles: Arc<dyn DeviceRolesService>) {
        let changes = roles.changes();
        if self.device_roles.set(roles).is_err() {
            return;
        }
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            handle.spawn(follow(self.me.clone(), changes));
        }
    }

    pub fn device_roles(&self) -> Option<Arc<dyn DeviceRolesService>> {
        self.device_roles.get().cloned()
    }

    /// The roles as this computer knows them; `None` where the host keeps
    /// none.
    pub async fn devices(&self) -> Result<Option<MapDevices>> {
        match self.device_roles.get() {
            Some(roles) => Ok(Some(roles.devices().await?)),
            None => Ok(None),
        }
    }

    /// The same for the map, with the computers this one can manage.
    pub async fn map_devices(&self) -> Result<Option<MapDevices>> {
        let Some(mut devices) = self.devices().await? else {
            return Ok(None);
        };
        let links = self.usable_links().await?.into_iter();
        devices.manages = links
            .filter(|link| link.access == PeerLinkAccess::Full)
            .filter_map(|link| EnvironmentId::new(link.environment_id).ok()) // silent-ok: an id no map names either
            .collect();
        Ok(Some(devices))
    }

    /// Keep `offered` if it supersedes the record held here.
    pub async fn offer_device_roles(&self, offered: &DeviceRoles) -> Result<RolesOffered> {
        let roles = self.device_roles.get().ok_or_else(|| {
            OrchestratorError::request("unavailable", "This computer keeps no roles.")
        })?;
        Ok(roles.offer(offered).await?)
    }

    /// Whether Nova runs on this computer: it is the COO, or nobody chose.
    pub async fn nova_lives_here(&self) -> Result<bool> {
        Ok(self.devices().await?.is_none_or(|d| d.nova_lives_here()))
    }

    /// The person gave a part to the computer they call `computer` (its name
    /// or id); `None`: to none, which only the shell can be. Refused with
    /// words for one that could not play it.
    pub async fn assign_role(
        &self,
        part: DevicePart,
        computer: Option<&str>,
    ) -> Result<MapDevices> {
        let Some(devices) = self.devices().await? else {
            return Err(OrchestratorError::request(
                "unavailable",
                "This computer keeps no roles.",
            ));
        };
        let chosen = match computer {
            Some(computer) => Some(self.fit_for(part, computer, &devices).await?),
            None if part == DevicePart::Shell => None,
            None => {
                return Err(OrchestratorError::invalid(
                    "Nova runs on one computer: name it.",
                ));
            }
        };
        let DeviceRoles { coo, shell, .. } = devices.roles.clone();
        let (coo, shell) = match part {
            DevicePart::Coo => (chosen, shell),
            DevicePart::Shell => (coo, chosen),
        };
        if (&coo, &shell) == (&devices.roles.coo, &devices.roles.shell) {
            return Ok(devices);
        }
        let next = devices.roles.next(coo, shell, crate::model::now_ms());
        let kept = self.offer_device_roles(&next).await?;
        if !kept.taken {
            return Err(OrchestratorError::request(
                "changed_meanwhile",
                "Somebody chose at the same time. Read it again first.",
            ));
        }
        Ok(kept.devices)
    }

    /// The id of the computer called `name`, if it can play `part` now.
    async fn fit_for(
        &self,
        part: DevicePart,
        name: &str,
        devices: &MapDevices,
    ) -> Result<EnvironmentId> {
        let here = self.local_label().await;
        let is_here = devices.here.as_str() == name
            || here.is_some_and(|label| label.eq_ignore_ascii_case(name));
        if is_here {
            return Ok(devices.here.clone());
        }
        let link = self.resolve_link(name).await?;
        let id = EnvironmentId::new(link.environment_id.clone())
            .map_err(|error| OrchestratorError::invalid(error.to_string()))?;
        if part == DevicePart::Shell {
            return Ok(id);
        }
        if link.access != PeerLinkAccess::Full {
            return Err(OrchestratorError::request(
                "needs_full_link",
                format!(
                    "The link to {} does not have full access, which Nova needs to run there.",
                    link.label
                ),
            ));
        }
        // It answers, and is new enough to know that she runs in one place.
        if self.hear_roles(&link.environment_id).await?.is_none() {
            return Err(OrchestratorError::request(
                "too_old",
                format!("{} runs an older ZLO: update it first.", link.label),
            ));
        }
        Ok(id)
    }

    /// The names of the computers that can be given a part, this one first.
    pub async fn computers(&self) -> Result<Vec<String>> {
        let links = self.usable_links().await?;
        let here = self.local_label().await;
        Ok(here
            .into_iter()
            .chain(links.into_iter().map(|link| link.label))
            .collect())
    }

    /// The name of a computer by its id, as it is known here.
    pub async fn computer_label(&self, environment_id: &str) -> Option<String> {
        let peers = self.peer_links.get()?;
        if let Ok((here, label)) = peers.local_environment().await
            && here.as_str() == environment_id
        {
            return Some(label);
        }
        let links = peers.links().await.ok()?; // silent-ok: a label only
        links
            .into_iter()
            .find(|link| link.environment_id == environment_id)
            .map(|link| link.label)
    }

    /// Refused with `nova_elsewhere`, naming the COO, where Nova does not run.
    pub async fn refuse_nova_elsewhere(&self) -> Result<()> {
        let Some(devices) = self.devices().await? else {
            return Ok(());
        };
        if devices.nova_lives_here() {
            return Ok(());
        }
        Err(self.nova_elsewhere(&devices).await)
    }

    async fn nova_elsewhere(&self, devices: &MapDevices) -> OrchestratorError {
        let label = match &devices.roles.coo {
            Some(coo) => self.computer_label(coo.as_str()).await,
            None => None,
        };
        let label = label.unwrap_or_else(|| "another computer".to_string());
        OrchestratorError::request(
            NOVA_ELSEWHERE,
            format!("Nova runs on {label}. Talk to her there."),
        )
    }

    /// [`Self::refuse_nova_elsewhere`] for a turn on `thread`: nothing for
    /// any thread but Nova's.
    pub(crate) async fn refuse_nova_turn(&self, thread: &ThreadId) -> Result<()> {
        // Asked first: where she lives, no thread is looked at.
        let refused = match self.refuse_nova_elsewhere().await {
            Ok(()) => return Ok(()),
            Err(refused) => refused,
        };
        match self.store.thread(thread).await? {
            Some(thread) if thread.host_tools_only() => Err(refused),
            _ => Ok(()),
        }
    }

    /// The person's own words are about to run on `thread`. Written to Nova
    /// where she lives now, they make that conversation the one that goes on.
    pub async fn person_spoke_on(&self, thread: &ThreadId) -> Result<()> {
        let Some(roles) = self.device_roles.get() else {
            return Ok(());
        };
        let devices = roles.devices().await?;
        if devices.roles.coo.as_ref() != Some(&devices.here) || roles.has_novas_chat().await? {
            return Ok(());
        }
        self.make_novas_chat(roles.as_ref(), thread).await?;
        Ok(())
    }

    /// `thread` has wholly arrived from another computer. Nova's chat goes on
    /// in it, unless the person began another here since she moved.
    pub async fn novas_chat_landed(&self, thread: &ThreadId) -> Result<bool> {
        let Some(roles) = self.device_roles.get() else {
            return Ok(false);
        };
        let devices = roles.devices().await?;
        if devices.roles.coo.as_ref() != Some(&devices.here) || roles.has_novas_chat().await? {
            return Ok(false);
        }
        self.make_novas_chat(roles.as_ref(), thread).await
    }

    async fn make_novas_chat(
        &self,
        roles: &dyn DeviceRolesService,
        thread: &ThreadId,
    ) -> Result<bool> {
        let Some(record) = self.store.thread(thread).await? else {
            return Ok(false);
        };
        if !record.host_tools_only() {
            return Ok(false);
        }
        let owner = ProfileOwner::from(&record.scope);
        self.store.choose_novas_chat(&owner, thread).await?;
        roles.set_has_novas_chat(true).await?;
        Ok(true)
    }

    /// The fence on a request of `caller`'s, which is on a full link: take
    /// the newer record of the two, then answer only the COO, or only as it.
    /// `Some`: the request was about the roles alone, and this is the answer.
    pub(crate) async fn check_sender(
        &self,
        caller: &PeerCaller,
        input: &Value,
    ) -> Result<Option<Value>> {
        let (Some(roles), Some(sender)) = (self.device_roles.get(), &caller.devices) else {
            // One of the two knows nothing of roles: as before there were any.
            return Ok(None);
        };
        // Only a record that was chosen is one: `term` 0 is nobody's.
        let held = if sender.roles.term > 0 {
            roles.offer(&sender.roles).await?.devices
        } else {
            roles.devices().await?
        };
        if held.roles.is_coo(sender.here.as_str()) {
            for listener in self.turn_listeners() {
                listener.nova_answers();
            }
        }
        let fits = match op_of(input) {
            ROLES_OP => return Ok(Some(serde_json::to_value(&held)?)),
            DECIDE_OP => held.nova_lives_here(),
            _ => held.roles.nova_lives_on(&sender.here),
        };
        if fits {
            return Ok(None);
        }
        let coo = match &held.roles.coo {
            Some(coo) => self.computer_label(coo.as_str()).await,
            None => None,
        };
        let coo = coo.unwrap_or_else(|| "another computer".to_string());
        Err(OrchestratorError::NotTheCoo {
            message: format!("Nova runs on {coo} now, and only she is answered here."),
            roles: Box::new(held.roles),
        })
    }

    /// What a request to another computer says of this one. `Err` when it is
    /// one only the COO makes and this computer is not it (any more).
    pub(crate) async fn as_sender(&self, input: &Value) -> Result<Option<MapDevices>> {
        let Some(devices) = self.devices().await? else {
            return Ok(None);
        };
        if !matches!(op_of(input), ROLES_OP | DECIDE_OP) && !devices.nova_lives_here() {
            return Err(self.nova_elsewhere(&devices).await);
        }
        Ok(Some(devices))
    }

    /// Whether to send again after `answer`: it refused this computer as not
    /// the COO, the newer record is taken now, and it still is.
    pub(crate) async fn is_still_coo(&self, answer: &Value) -> Result<bool> {
        use ironclaw_product_contracts::device_roles::NOT_THE_COO;
        if answer["ok"] != Value::Bool(false) || answer["error"] != NOT_THE_COO {
            return Ok(false);
        }
        let theirs: DeviceRoles = match serde_json::from_value(answer["roles"].clone()) {
            Ok(theirs) => theirs,
            Err(error) => {
                tracing::debug!(%error, "the roles in a refusal did not read");
                return Ok(false);
            }
        };
        let held = self.offer_device_roles(&theirs).await?.devices;
        Ok(held.roles.coo.as_ref() == Some(&held.here))
    }

    /// Tell `environment_id` the roles held here, and take its own if they
    /// are newer. `false`: it holds others, or its ZLO keeps none.
    async fn tell_roles(&self, environment_id: &str) -> Result<bool> {
        let theirs = self.hear_roles(environment_id).await?;
        let ours = self.devices().await?;
        Ok(theirs.is_some_and(|theirs| ours.is_some_and(|ours| ours.roles == theirs.roles)))
    }

    /// Tell `environment_id` the roles held here and hear what it holds then;
    /// `None`: its ZLO is older and keeps none.
    async fn hear_roles(&self, environment_id: &str) -> Result<Option<MapDevices>> {
        let thread = ThreadId::new("mission-control")?;
        let said = self.ask_mission(&thread, environment_id, true, json!({"op": ROLES_OP}));
        let answer = tokio::time::timeout(TELL_WAIT, said)
            .await
            .map_err(|_| OrchestratorError::request("no_answer", "It did not answer in time."))??;
        // An older ZLO refuses the request and stays without roles.
        let Ok(theirs) = serde_json::from_value::<MapDevices>(answer) else {
            return Ok(None);
        };
        if theirs.roles.term > 0 {
            self.offer_device_roles(&theirs.roles).await?;
        }
        Ok(Some(theirs))
    }

    /// Tell every computer with a full link, side by side.
    async fn spread_roles(&self) {
        let links = match self.usable_links().await {
            Ok(links) => links,
            Err(error) => {
                tracing::debug!(%error, "linked computers unreadable; roles not told");
                return;
            }
        };
        let full = links
            .iter()
            .filter(|link| link.access == PeerLinkAccess::Full);
        let told = full.map(|link| async move {
            if let Err(error) = self.tell_roles(&link.environment_id).await {
                // Configuration sync, or the first request between the two,
                // makes up for it.
                tracing::debug!(%error, to = %link.label, "a computer was not told the roles");
            }
        });
        futures::future::join_all(told).await;
    }

    /// Carry Nova's chat to the computer she runs on, if it is here and she
    /// is not.
    async fn carry_novas_chat(&self) -> Result<Carried> {
        let Some(roles) = self.device_roles.get() else {
            return Ok(Carried::Done);
        };
        let devices = roles.devices().await?;
        let (Some(coo), false) = (&devices.roles.coo, devices.nova_lives_here()) else {
            return Ok(Carried::Done);
        };
        if !roles.has_novas_chat().await? {
            return Ok(Carried::Done);
        }
        for owner in self.store.owners_with_nova().await? {
            let Some(id) = self.store.nova_thread_id(&owner).await? else {
                continue;
            };
            let Some(thread) = self.store.thread(&id).await? else {
                continue;
            };
            if thread.is_running() {
                return Ok(Carried::AfterHerTurn);
            }
            // Only once she is known to live there: what arrives before that
            // is an old conversation like any other.
            if !self.tell_roles(coo.as_str()).await? {
                return Ok(Carried::NotYet);
            }
            self.carry_one(&thread, coo.as_str()).await?;
        }
        roles.set_has_novas_chat(false).await?;
        Ok(Carried::Done)
    }

    async fn carry_one(&self, thread: &ThreadRecord, to: &str) -> Result<()> {
        let id = &thread.thread_id;
        // Words that waited go along in what the thread takes with it
        // (`Engine::move_header`); here they never run.
        let carried = self
            .peers()?
            .carry_thread(id.as_str(), to)
            .await
            .map_err(peer_error)?;
        if carried["status"] != "moved" {
            return Err(OrchestratorError::request(
                "move_unconfirmed",
                "It landed there, and is not closed here yet.",
            ));
        }
        self.store.queue_clear(id).await?;
        tracing::debug!(thread_id = %id, "Nova's chat went to the computer she runs on");
        Ok(())
    }
}

/// Keep to the register for as long as `engine` lives: tell a record taken
/// here to the others, and send Nova's chat after her. Asleep between changes.
async fn follow(engine: Weak<Engine>, mut changes: watch::Receiver<DeviceRoles>) {
    let mut taken = false;
    let mut wait_for = CARRY_AGAIN;
    loop {
        let again = {
            let Some(engine) = engine.upgrade() else {
                return;
            };
            if taken {
                engine.spread_roles().await;
            }
            match engine.carry_novas_chat().await {
                Ok(Carried::Done) => None,
                Ok(Carried::AfterHerTurn) => Some(CARRY_AFTER_TURN),
                not_yet => {
                    tracing::debug!(?not_yet, "Nova's chat stays here for now");
                    let again = wait_for;
                    wait_for = (again * 2).min(CARRY_AGAIN_MAX);
                    Some(again)
                }
            }
        };
        let wait = async {
            match again {
                Some(again) => tokio::time::sleep(again).await,
                None => std::future::pending().await,
            }
        };
        tokio::select! {
            changed = changes.changed() => {
                if changed.is_err() {
                    return;
                }
                (taken, wait_for) = (true, CARRY_AGAIN);
            }
            () = wait => taken = false,
        }
    }
}
