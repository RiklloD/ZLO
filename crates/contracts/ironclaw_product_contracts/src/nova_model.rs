//! The model Nova runs on: a setting of her own, of the computer she runs on.
//! No profile's model and no default of ZLO's changes it. It goes with her
//! chat when she moves to another computer, and is no part of what linked
//! computers keep alike (`docs/internal/reborn/contracts/device-roles.md`).

use serde::{Deserialize, Serialize};

use crate::descriptors::{ProductSurfaceCommandDescriptor, ProductView};

/// A provider and one of its models. Kept with the id of the vendor's
/// provider (`openai_codex`), never "the one ZLO's own loop is on".
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NovaModelChoice {
    pub provider: String,
    /// `None`: the first the provider lists.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
}

/// A signed-in provider Nova can run on, and its models.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NovaModelOption {
    pub provider: String,
    pub name: String,
    /// The coding-agent program or vendor whose logo it has.
    pub brand: String,
    pub models: Vec<String>,
}

/// How it stands. `chosen` is `None` until she first ran or was given one.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct NovaModelView {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub chosen: Option<NovaModelChoice>,
    /// `chosen` cannot run here now (signed out, removed): she runs on
    /// something else until it can.
    #[serde(default)]
    pub standing_in: bool,
    #[serde(default)]
    pub options: Vec<NovaModelOption>,
    /// Agents ZLO runs that she cannot, by name: nothing sure switches
    /// their own tools off.
    #[serde(default)]
    pub left_out: Vec<String>,
}

/// Input `{}`.
pub const NOVA_MODEL_VIEW_ID: &str = "mission.nova.model";
pub const NOVA_MODEL_VIEW: ProductView<serde_json::Value, NovaModelView> =
    ProductView::new(NOVA_MODEL_VIEW_ID, false);

/// From the next message on.
pub const NOVA_MODEL_SET_COMMAND_ID: &str = "mission.nova.model.set";
pub const NOVA_MODEL_SET_COMMAND: ProductSurfaceCommandDescriptor<NovaModelChoice, NovaModelView> =
    ProductSurfaceCommandDescriptor::new(NOVA_MODEL_SET_COMMAND_ID);
