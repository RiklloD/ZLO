//! The register of which computer does what
//! (`ironclaw_product_contracts::device_roles`), kept beside the notes of
//! configuration sync: one small document per installation, never synced as a
//! file. With it, in the same write, whether Nova's one chat is here.

use std::sync::Arc;

use async_trait::async_trait;
use ironclaw_product_contracts::device_roles::{
    DeviceRoles, DeviceRolesError, DeviceRolesService, MapDevices, RolesOffered,
};
use ironclaw_product_contracts::environment_access::{EnvironmentAccessService, EnvironmentId};
use serde::{Deserialize, Serialize};
use tokio::sync::{OnceCell, watch};

use crate::config_sync::notes::SyncNotes;

/// The sync note holding [`Kept`].
const ROLES_NOTE: &[&str] = &["roles"];
/// Tries at a change while others write.
const WRITES: usize = 8;

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
struct Kept {
    #[serde(flatten)]
    roles: DeviceRoles,
    /// [`DeviceRolesService::has_novas_chat`].
    #[serde(default)]
    novas_chat: bool,
}

impl Kept {
    /// With `offered` in the place of the roles held.
    fn taking(&self, offered: &DeviceRoles, here: &EnvironmentId) -> Self {
        // The first choice moves nothing: the chat of the computer that was
        // chosen is the one that goes on. A record that is not the next one
        // after what is held was not the first choice, only new to this
        // computer.
        let first = self.roles.coo.is_none() && offered.term == self.roles.term + 1;
        Self {
            roles: offered.clone(),
            novas_chat: if first {
                offered.coo.as_ref() == Some(here)
            } else {
                self.novas_chat
            },
        }
    }
}

/// [`DeviceRolesService`] over the sync notes.
pub struct DeviceRolesStore {
    notes: Arc<dyn SyncNotes>,
    environment: Arc<dyn EnvironmentAccessService>,
    /// What this computer is, which stays.
    this: OnceCell<(EnvironmentId, Option<bool>)>,
    changes: watch::Sender<DeviceRoles>,
}

fn unavailable(error: impl ToString) -> DeviceRolesError {
    DeviceRolesError::Unavailable(error.to_string())
}

impl DeviceRolesStore {
    pub fn new(notes: Arc<dyn SyncNotes>, environment: Arc<dyn EnvironmentAccessService>) -> Self {
        Self {
            notes,
            environment,
            this: OnceCell::new(),
            changes: watch::Sender::new(DeviceRoles::default()),
        }
    }

    async fn this(&self) -> Result<&(EnvironmentId, Option<bool>), DeviceRolesError> {
        self.this
            .get_or_try_init(|| async {
                let environment = self.environment.environment().await;
                let here = environment.map_err(unavailable)?.environment_id;
                let portable = tokio::task::spawn_blocking(ironclaw_host_os::battery::has_battery)
                    .await
                    .map_err(unavailable)?;
                Ok((here, portable))
            })
            .await
    }

    async fn read(&self) -> Result<(Kept, Option<Vec<u8>>), DeviceRolesError> {
        let bytes = self.notes.read(ROLES_NOTE).await.map_err(unavailable)?;
        let kept = match &bytes {
            Some(bytes) => serde_json::from_slice(bytes).map_err(unavailable)?,
            None => Kept::default(),
        };
        Ok((kept, bytes))
    }

    /// What is kept after `change`, which says `None` where nothing is to.
    async fn change(
        &self,
        change: impl Fn(&Kept) -> Option<Kept>,
    ) -> Result<Kept, DeviceRolesError> {
        for _ in 0..WRITES {
            let (held, was) = self.read().await?;
            let Some(next) = change(&held) else {
                return Ok(held);
            };
            let bytes = serde_json::to_vec(&next).map_err(unavailable)?;
            let wrote = self.notes.replace(ROLES_NOTE, was.as_deref(), &bytes).await;
            if wrote.map_err(unavailable)? {
                if next.roles != held.roles {
                    tracing::debug!(roles = ?next.roles, "the roles of the computers changed");
                    self.changes.send_replace(next.roles.clone());
                }
                return Ok(next);
            }
        }
        Err(unavailable("they kept changing"))
    }

    async fn as_devices(&self, roles: DeviceRoles) -> Result<MapDevices, DeviceRolesError> {
        let (here, portable) = self.this().await?.clone();
        Ok(MapDevices {
            here,
            roles,
            portable,
            manages: Vec::new(),
        })
    }
}

#[async_trait]
impl DeviceRolesService for DeviceRolesStore {
    async fn devices(&self) -> Result<MapDevices, DeviceRolesError> {
        let (kept, _) = self.read().await?;
        self.as_devices(kept.roles).await
    }

    async fn offer(&self, offered: &DeviceRoles) -> Result<RolesOffered, DeviceRolesError> {
        offered.validate().map_err(DeviceRolesError::Invalid)?;
        let (here, _) = self.this().await?;
        let kept = self
            .change(|held| {
                let newer = offered.supersedes(&held.roles);
                newer.then(|| held.taking(offered, here))
            })
            .await?;
        Ok(RolesOffered {
            taken: kept.roles == *offered,
            devices: self.as_devices(kept.roles).await?,
        })
    }

    async fn has_novas_chat(&self) -> Result<bool, DeviceRolesError> {
        Ok(self.read().await?.0.novas_chat)
    }

    async fn set_has_novas_chat(&self, here: bool) -> Result<(), DeviceRolesError> {
        self.change(|held| {
            (held.novas_chat != here).then(|| Kept {
                novas_chat: here,
                ..held.clone()
            })
        })
        .await?;
        Ok(())
    }

    fn changes(&self) -> watch::Receiver<DeviceRoles> {
        self.changes.subscribe()
    }
}
