//! Which linked computer does what: the COO, where Nova runs, and the shell,
//! which the person works from (`docs/internal/reborn/contracts/device-roles.md`).
//!
//! One register ([`DeviceRoles`]), replaced as a whole. Every installation
//! keeps its own copy and takes any that [`DeviceRoles::supersedes`] it,
//! however it hears of it, so all end at the same one.

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use tokio::sync::watch;

use crate::descriptors::{ProductSurfaceCommandDescriptor, ProductView};
use crate::environment_access::EnvironmentId;

/// Refusal of Nova's chat, or a turn in it, on a computer she does not run on.
pub const NOVA_ELSEWHERE: &str = "nova_elsewhere";
/// Refusal of a request of Nova's from a computer that is not the COO, or for
/// the COO by one that is not it. Carries the record held as `roles`.
pub const NOT_THE_COO: &str = "not_the_coo";

/// Latest `term` accepted: every number of the wire fits an `i64`, which the
/// app reads it as, and there is always a next one.
const MAX_TERM: u64 = 1 << 53;

/// Who does what. Nobody was chosen while `term` is 0.
// Read leniently (no `deny_unknown_fields`): a newer ZLO may say more.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeviceRoles {
    /// The only computer Nova runs on.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub coo: Option<EnvironmentId>,
    /// The computer the person works from, which is spared.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shell: Option<EnvironmentId>,
    /// One more with every change.
    #[serde(default)]
    pub term: u64,
    /// When it was chosen (ms since the epoch).
    #[serde(default)]
    pub set_at: i64,
}

impl DeviceRoles {
    /// The higher term, then the later time, then the larger ids: the same
    /// answer on every computer, whatever their clocks say.
    pub fn supersedes(&self, other: &Self) -> bool {
        self.order() > other.order()
    }

    fn order(&self) -> (u64, i64, Option<&str>, Option<&str>) {
        (
            self.term,
            self.set_at,
            self.coo.as_ref().map(EnvironmentId::as_str),
            self.shell.as_ref().map(EnvironmentId::as_str),
        )
    }

    /// Whether Nova runs on `here`: it is the COO, or there is none.
    pub fn nova_lives_on(&self, here: &EnvironmentId) -> bool {
        self.coo.as_ref().is_none_or(|coo| coo == here)
    }

    pub fn is_coo(&self, environment_id: &str) -> bool {
        self.coo
            .as_ref()
            .is_some_and(|id| id.as_str() == environment_id)
    }

    pub fn is_shell(&self, environment_id: &str) -> bool {
        self.shell
            .as_ref()
            .is_some_and(|id| id.as_str() == environment_id)
    }

    /// The record that takes the place of this one.
    pub fn next(&self, coo: Option<EnvironmentId>, shell: Option<EnvironmentId>, now: i64) -> Self {
        Self {
            coo,
            shell,
            term: self.term.saturating_add(1),
            set_at: now,
        }
    }

    /// Fit to keep: chosen by somebody, and there can be a next one.
    pub fn validate(&self) -> Result<(), String> {
        if self.term == 0 {
            return Err("term must be at least 1".into());
        }
        if self.term >= MAX_TERM {
            return Err("term is too large".into());
        }
        if self.set_at < 0 {
            return Err("set_at must not be negative".into());
        }
        Ok(())
    }
}

/// The roles as one computer knows them, and what that computer is.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MapDevices {
    /// The computer that says so.
    pub here: EnvironmentId,
    #[serde(flatten)]
    pub roles: DeviceRoles,
    /// It has a battery. `None`: not known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub portable: Option<bool>,
    /// The computers this one reaches with full access, as Nova needs. Said
    /// on the map only.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub manages: Vec<EnvironmentId>,
}

impl MapDevices {
    pub fn nova_lives_here(&self) -> bool {
        self.roles.nova_lives_on(&self.here)
    }

    pub fn is_shell(&self) -> bool {
        self.roles.shell.as_ref() == Some(&self.here)
    }
}

/// What became of an offered record.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RolesOffered {
    /// The offered record is the one held now.
    pub taken: bool,
    /// What is held after.
    pub devices: MapDevices,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum DeviceRolesError {
    #[error("not a record of roles: {0}")]
    Invalid(String),
    #[error("the roles of the computers cannot be read or kept: {0}")]
    Unavailable(String),
}

/// The register on this installation. Implemented over the settings store by
/// `ironclaw_assistant`; the orchestrator engine, configuration sync and the
/// product surface all go through the one the host plugged in.
#[async_trait]
pub trait DeviceRolesService: Send + Sync {
    async fn devices(&self) -> Result<MapDevices, DeviceRolesError>;

    /// Keep `offered` if it supersedes the record held.
    async fn offer(&self, offered: &DeviceRoles) -> Result<RolesOffered, DeviceRolesError>;

    /// Whether Nova's one chat is on this computer: it was hers at the first
    /// choice, it arrived, or the person began one here since. Never while
    /// nobody was chosen.
    async fn has_novas_chat(&self) -> Result<bool, DeviceRolesError>;

    /// The chat is here now, or it went elsewhere.
    async fn set_has_novas_chat(&self, here: bool) -> Result<(), DeviceRolesError>;

    /// Told of every record taken.
    fn changes(&self) -> watch::Receiver<DeviceRoles>;
}

/// The register as this computer holds it (nothing in).
pub const DEVICE_ROLES_VIEW_ID: &str = "operator.devices.roles";
pub const DEVICE_ROLES_VIEW: ProductView<serde_json::Value, MapDevices> =
    ProductView::unpaginated(DEVICE_ROLES_VIEW_ID);

/// The person chose: offer a record to this computer, which spreads it.
pub const DEVICE_ROLES_OFFER_COMMAND_ID: &str = "operator.devices.roles.offer";
pub const DEVICE_ROLES_OFFER_COMMAND: ProductSurfaceCommandDescriptor<DeviceRoles, RolesOffered> =
    ProductSurfaceCommandDescriptor::new(DEVICE_ROLES_OFFER_COMMAND_ID);

#[cfg(test)]
mod tests {
    use super::*;

    fn id(n: u8) -> EnvironmentId {
        EnvironmentId::new(format!("00000000-0000-0000-0000-0000000000{n:02x}")).expect("id")
    }

    #[test]
    fn term_decides_before_time_and_time_before_the_ids() {
        let first = DeviceRoles::default().next(Some(id(1)), None, 900);
        let later = first.next(Some(id(2)), Some(id(1)), 100);
        assert!(
            later.supersedes(&first),
            "a clock that runs behind loses nothing"
        );
        assert!(!first.supersedes(&later));
        assert!(!first.supersedes(&first.clone()));
        let same_term = DeviceRoles {
            set_at: 901,
            ..first.clone()
        };
        assert!(same_term.supersedes(&first));
        let larger = DeviceRoles {
            coo: Some(id(3)),
            ..first.clone()
        };
        assert!(larger.supersedes(&first) && !first.supersedes(&larger));
        assert!(DeviceRoles::default().validate().is_err());
        assert!(
            DeviceRoles {
                term: u64::MAX,
                ..first
            }
            .validate()
            .is_err()
        );
    }

    #[test]
    fn the_wire_is_flat_and_leaves_out_what_nobody_chose() {
        let devices = MapDevices {
            here: id(1),
            roles: DeviceRoles::default(),
            portable: Some(false),
            manages: Vec::new(),
        };
        assert!(devices.nova_lives_here());
        assert_eq!(
            serde_json::to_value(&devices).expect("json"),
            serde_json::json!({
                "here": id(1).as_str(), "term": 0, "set_at": 0, "portable": false,
            })
        );
        let chosen: MapDevices = serde_json::from_value(serde_json::json!({
            "here": id(1).as_str(), "coo": id(2).as_str(), "term": 3, "set_at": 5, "more": true,
        }))
        .expect("read");
        assert!(!chosen.nova_lives_here());
        assert_eq!(chosen.portable, None);
    }
}
