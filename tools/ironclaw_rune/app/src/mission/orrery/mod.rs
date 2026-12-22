//! The orrery: the one lit scene Mission Control is. Profiles are planets of
//! clay and glaze resting over a raked floor, their projects are moons, their
//! tasks pebbles, and Nova is the paper lantern that lights them all.
//!
//! | File | Job |
//! |---|---|
//! | `lens.rs` | the camera's maths, shared by the shader and the names |
//! | `glide.rs` | one number on a spring |
//! | `rig.rs` | what moves: the camera, the bodies, the places of the names |
//! | `dawn.rs` | the opening at launch |
//! | `flight.rs` | one frame of it: the springs and the camera |
//! | `cast.rs` | what stands in the garden that frame |
//! | `labels.rs` | which names have room to be read |
//! | `pack.rs` | the bodies as numbers in a small picture, and the screen tiles |
//! | `scene.rs` | the shader's inputs and the element that shows it |
//! | `orrery.wgsl` | the scene, per pixel |

mod cast;
mod dawn;
mod flight;
mod glide;
mod labels;
mod lens;
mod pack;
mod rig;
mod scene;
#[cfg(test)]
mod tests;

pub use cast::tint;
pub use rig::{DISC, Look, NAME_W, PEBBLE_W, Rig, Tag};
