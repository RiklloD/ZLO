//! Nova runs on one computer (`crate::device_roles`): on another no turn of
//! hers starts, whichever way it would have, and automatic work keeps off
//! the computer the person works from.

use std::sync::Mutex as StdMutex;

use async_trait::async_trait;
use ironclaw_product_contracts::device_roles::{
    DeviceRoles, DeviceRolesError, DeviceRolesService, MapDevices, RolesOffered,
};
use ironclaw_product_contracts::environment_access::EnvironmentId;
use tokio::sync::watch;

use super::schedules_and_goals::FakePlanner;
use super::*;
use crate::model::SendMode;
use crate::profiles::ProfileOwner;

/// A register in memory.
pub(crate) struct Register {
    here: EnvironmentId,
    roles: StdMutex<DeviceRoles>,
    changes: watch::Sender<DeviceRoles>,
}

impl Register {
    pub(crate) fn of(here: &str, coo: Option<&str>, shell: Option<&str>) -> Arc<Self> {
        let id = |raw: &str| EnvironmentId::new(raw).unwrap();
        let roles = DeviceRoles {
            coo: coo.map(id),
            shell: shell.map(id),
            term: 1,
            set_at: 1,
        };
        Arc::new(Self {
            here: id(here),
            roles: StdMutex::new(roles),
            changes: watch::Sender::new(DeviceRoles::default()),
        })
    }
}

#[async_trait]
impl DeviceRolesService for Register {
    async fn devices(&self) -> Result<MapDevices, DeviceRolesError> {
        Ok(MapDevices {
            here: self.here.clone(),
            roles: self.roles.lock().unwrap().clone(),
            portable: None,
            manages: Vec::new(),
        })
    }
    async fn offer(&self, offered: &DeviceRoles) -> Result<RolesOffered, DeviceRolesError> {
        *self.roles.lock().unwrap() = offered.clone();
        Ok(RolesOffered {
            taken: true,
            devices: self.devices().await?,
        })
    }
    async fn has_novas_chat(&self) -> Result<bool, DeviceRolesError> {
        Ok(false)
    }
    async fn set_has_novas_chat(&self, _: bool) -> Result<(), DeviceRolesError> {
        Ok(())
    }
    fn changes(&self) -> watch::Receiver<DeviceRoles> {
        self.changes.subscribe()
    }
}

const HERE: &str = "2d9e3b80-3c4d-4e5f-a0b1-223344556677";
const COO: &str = "1c8d2a7f-2b3c-4d5e-9fa0-112233445566";

#[tokio::test]
async fn no_turn_of_novas_starts_where_she_does_not_run() {
    let h = harness_with(FakeRuntime {
        closes: true,
        ..FakeRuntime::default()
    })
    .await;
    h.engine.set_schedule_planner(Arc::new(FakePlanner));
    let store = h.engine.store();
    let owner = ProfileOwner::from(&scope());
    let nova = store.ensure_nova_profile(&owner).await.unwrap().profile_id;
    let (hers, other) = (tid("nova-thread"), tid("ordinary"));
    for thread in [&hers, &other] {
        h.engine
            .ensure_thread(thread, &scope(), None)
            .await
            .unwrap();
    }
    store.set_thread_profile(&hers, &nova).await.unwrap();
    let (novas, others) = (ctx("nova-thread"), ctx("ordinary"));
    let made = h.engine.schedule_action(
        &novas,
        json!({"action": "create", "title": "Daily", "prompt": "check",
               "schedule": {"type": "interval", "everyMs": 3_600_000}}),
    );
    let schedule = made.await.unwrap()["schedule"]["id"].clone();
    // A turn of hers is under way as she moves, and a message waits.
    let record = || async { store.thread(&hers).await.unwrap().unwrap() };
    h.engine.user_turn(&record().await, "first").await.unwrap();
    store
        .queue_add(&hers, "waiting", Author::User)
        .await
        .unwrap();
    h.engine
        .set_device_roles(Register::of(HERE, Some(COO), Some(HERE)));

    let refused = |code: &str| assert_eq!(code, "nova_elsewhere");
    let steer = h.engine.send(&others, &hers, "psst", SendMode::Steer);
    refused(steer.await.unwrap_err().code());
    finish(&h.engine, &hers, TurnOutcome::completed(None)).await;
    // The person, another agent, a routine, and what waited.
    let person = h.engine.user_turn(&record().await, "second").await;
    refused(person.unwrap_err().code());
    for mode in [SendMode::Auto, SendMode::Queue, SendMode::Restart] {
        let sent = h.engine.send(&others, &hers, "psst", mode);
        refused(sent.await.unwrap_err().code());
    }
    let queued = h.engine.queue_add(&hers, "third", Author::User).await;
    refused(queued.unwrap_err().code());
    let fired = h
        .engine
        .schedule_action(&others, json!({"action": "run_now", "id": schedule}));
    if let Err(error) = fired.await {
        refused(error.code());
    }
    h.engine.tick().await;
    assert_eq!(h.rt.starts_on(&hers), ["first"]);
    assert!(h.rt.steered_on(&hers).is_empty());
    let waits = store.queue(&hers, false).await.unwrap();
    assert_eq!(waits.len(), 1, "kept for the computer she runs on");

    // Everybody else's thread goes on, and so does she once she lives here.
    let ordinary = store.thread(&other).await.unwrap().unwrap();
    h.engine.user_turn(&ordinary, "hello").await.unwrap();
    assert_eq!(h.rt.starts_on(&other), ["hello"]);
    let back = Register::of(HERE, Some(HERE), None)
        .devices()
        .await
        .unwrap();
    h.engine.offer_device_roles(&back.roles).await.unwrap();
    assert!(h.engine.refuse_moved(&hers).await.is_ok());
}
