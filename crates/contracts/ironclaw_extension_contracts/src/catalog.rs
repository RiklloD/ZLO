//! How the catalog groups extensions for a person who is looking for one.

use serde::{Deserialize, Serialize};

/// What an extension is for. One per extension: the catalog lists it once.
/// Presentation only; nothing about authority or dispatch reads it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExtensionCategory {
    Communication,
    Productivity,
    Files,
    Meetings,
    Development,
    Design,
    Data,
    Sales,
    Marketing,
    Support,
    Finance,
    Research,
}
