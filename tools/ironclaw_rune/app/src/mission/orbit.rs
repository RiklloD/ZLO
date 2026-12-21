//! 3D orbital planet projection for the Mission Control overview.
//!
//! At L0/L1 (no focused profile), profiles gravitate on concentric tilted
//! elliptical shells around the center of the free stage. Scrolling or
//! dragging orbits `yaw` and `pitch` so the user can circle around the
//! system and bring any planet to the front — large, crisp, and fully named.
//! Focusing a profile enters the flat L2/L3 detail workspace.

use std::f32::consts::{FRAC_PI_2, TAU};

use rune::{El, LineCap, Shape, el};

use super::layout::PlacedProfile;
use super::optics;
use crate::design::Palette;
use crate::state::State;

pub const DEFAULT_PITCH: f32 = 0.48;
pub const MIN_PITCH: f32 = 0.16;
pub const MAX_PITCH: f32 = 1.18;
pub const MIN_ZOOM: f32 = 0.60;
pub const MAX_ZOOM: f32 = 1.95;

const FOV: f32 = 1180.;
/// World-space radii for the three concentric orbital shells.
const SHELL_RADII: [f32; 3] = [235., 390., 535.];
/// Slight distinct orbital inclinations (radians) so the rings feel sculptural.
const SHELL_TILTS: [f32; 3] = [0.045, -0.055, 0.035];
/// Golden-ish phase offsets per shell so planets never line up behind each other.
const SHELL_PHASES: [f32; 3] = [0.42, 1.04, 0.72];

/// Whether the 3D orbital overview is active right now.
pub fn active(s: &State) -> bool {
    let m = &s.mission;
    m.focus.is_none() && m.camera.level <= super::camera::Level::L1 && !m.placed.profiles.is_empty()
}

/// One profile's 3D-projected orbital state on screen.
#[derive(Clone, Copy, Debug)]
pub struct Planet {
    pub index: usize,
    pub screen: [f32; 2],
    /// Perspective scale relative to nominal size (~0.56 back .. ~1.22 front).
    pub scale: f32,
    /// Atmospheric depth opacity (~0.38 back .. 1.0 front).
    pub alpha: f32,
    /// Rotated depth (smaller = closer to viewer; sort descending to paint back-to-front).
    pub z: f32,
    /// Normalized front-ness (`0.0` far back .. `1.0` closest front).
    pub depth: f32,
    /// Which orbital shell (`0` inner, `1` middle, `2` outer).
    pub shell: usize,
}

#[derive(Clone, Copy)]
struct OrbitSeat {
    shell: usize,
    radius: f32,
    tilt: f32,
    theta: f32,
}

/// Rotate a 3D point `(x, y, z)` by `yaw` (around Y) then `pitch` (around X).
/// `+z` points toward the viewer, placing front planets lower and larger on screen.
fn rotate(pt: [f32; 3], yaw: f32, pitch: f32) -> [f32; 3] {
    let (sy, cy) = yaw.sin_cos();
    let x1 = pt[0] * cy - pt[2] * sy;
    let z1 = pt[0] * sy + pt[2] * cy;
    let (sp, cp) = pitch.sin_cos();
    let y2 = pt[1] * cp + z1 * sp;
    let z2 = -pt[1] * sp + z1 * cp;
    [x1, y2, z2]
}

fn shell_point(radius: f32, tilt: f32, theta: f32) -> [f32; 3] {
    let x = radius * theta.cos();
    let z0 = radius * theta.sin();
    let (st, ct) = tilt.sin_cos();
    [x, z0 * st, z0 * ct]
}

/// Deterministically assign each profile to an orbital shell:
/// urgent/broken/needs-you profiles sit on the inner shell, active next,
/// quiet profiles on the outer shell.
fn assign_seats(profiles: &[PlacedProfile]) -> Vec<OrbitSeat> {
    let n = profiles.len();
    if n == 0 {
        return Vec::new();
    }
    let mut order: Vec<usize> = (0..n).collect();
    order.sort_by_key(|&i| {
        let p = &profiles[i];
        let urgency = if p.broken > 0 {
            0
        } else if p.needs > 0 {
            1
        } else if p.working > 0 || p.fresh > 0 {
            2
        } else {
            3
        };
        (urgency, p.seat, p.profile_id.as_str())
    });

    // Pack shells cleanly so small systems (≤ 5) stay on 1–2 rings and
    // larger systems (15+) spread luxuriously across all 3 rings.
    let mut buckets: [Vec<usize>; 3] = Default::default();
    if n <= 5 {
        for &idx in &order {
            buckets[0].push(idx);
        }
    } else if n <= 10 {
        for (pos, &idx) in order.iter().enumerate() {
            let b = if pos < 3 { 0 } else { 1 };
            buckets[b].push(idx);
        }
    } else {
        for (pos, &idx) in order.iter().enumerate() {
            let b = if pos < 4 {
                0
            } else if pos < 10 {
                1
            } else {
                2
            };
            buckets[b].push(idx);
        }
    }

    let mut seats = vec![
        OrbitSeat {
            shell: 0,
            radius: SHELL_RADII[0],
            tilt: SHELL_TILTS[0],
            theta: 0.,
        };
        n
    ];
    for (shell, list) in buckets.iter().enumerate() {
        let count = list.len();
        if count == 0 {
            continue;
        }
        let radius = if n <= 5 {
            SHELL_RADII[0] + 65.
        } else {
            SHELL_RADII[shell]
        };
        let tilt = SHELL_TILTS[shell];
        let phase = SHELL_PHASES[shell];
        for (slot, &profile_idx) in list.iter().enumerate() {
            // Put the first urgent item right toward the front (positive z = FRAC_PI_2).
            let theta = FRAC_PI_2 + phase + TAU * (slot as f32) / (count as f32);
            seats[profile_idx] = OrbitSeat {
                shell,
                radius,
                tilt,
                theta,
            };
        }
    }
    seats
}

/// Center point and overall fit scale for the orbital system in viewport coords.
pub fn center_and_fit(s: &State) -> ([f32; 2], f32, f32) {
    let m = &s.mission;
    let [_, vh] = m.camera.viewport;
    let top = super::nova::room(s, super::panel_room(s))
        + if super::strip_shown(s) {
            super::STRIP_ROOM
        } else {
            0.
        };
    let [left, right] = super::stage_edges(s);
    let free_w = (right - left).max(1.);
    let free_h = (vh - top - 28.).max(1.);
    let cx = left + free_w * 0.5;
    let cy = top + free_h * 0.48;
    let used_shells = match m.placed.profiles.len() {
        0..=5 => 0,
        6..=10 => 1,
        _ => 2,
    };
    let max_r = if m.placed.profiles.len() <= 5 {
        SHELL_RADII[0] + 65.
    } else {
        SHELL_RADII[used_shells]
    };
    let fit_x = (free_w * 0.41) / max_r;
    let fit_y = (free_h * 0.34) / (max_r * 0.58).max(1.);
    let fit = fit_x.min(fit_y).clamp(0.42, 1.35) * m.camera.orbit_zoom();
    ([cx, cy], fit, max_r)
}

/// Project all visible profiles in section into 3D orbital planets,
/// sorted **back-to-front** (largest `z` first, closest front last).
pub fn planets(s: &State) -> Vec<Planet> {
    let m = &s.mission;
    let profiles = &m.placed.profiles;
    if profiles.is_empty() {
        return Vec::new();
    }
    let seats = assign_seats(profiles);
    let ([cx, cy], fit, max_r) = center_and_fit(s);
    let yaw = m.camera.orbit_yaw();
    let pitch = m.camera.orbit_pitch();

    let mut out = Vec::with_capacity(profiles.len());
    for (i, pp) in profiles.iter().enumerate() {
        if !super::in_section(s, pp.index) {
            continue;
        }
        let seat = seats[i];
        let world = shell_point(seat.radius, seat.tilt, seat.theta);
        let rot = rotate(world, yaw, pitch);
        let z = rot[2];
        // +z is closer to the viewer: subtract z so front planets scale UP.
        let denom = (FOV - z).max(FOV * 0.38);
        let persp = (FOV / denom) * fit;
        let sx = cx + rot[0] * persp;
        let sy = cy + rot[1] * persp;
        let depth = (0.5 + z / (2. * max_r.max(1.))).clamp(0., 1.);
        let scale = 0.56 + 0.62 * depth;
        let alpha = 0.38 + 0.62 * depth.powf(0.8);
        out.push(Planet {
            index: i,
            screen: [sx, sy],
            scale,
            alpha,
            z,
            depth,
            shell: seat.shell,
        });
    }
    // Painter's order: farthest (most negative z in our +z=front frame) drawn first.
    out.sort_by(|a, b| a.z.total_cmp(&b.z));
    out
}

/// Projected screen point of a specific profile while orbiting, if visible.
pub fn screen_of_profile(s: &State, profile_id: &str) -> Option<[f32; 2]> {
    let profiles = &s.mission.placed.profiles;
    planets(s)
        .into_iter()
        .find(|pl| profiles.get(pl.index).is_some_and(|p| p.profile_id == profile_id))
        .map(|pl| pl.screen)
}

/// The frontmost planet (closest to viewer), used when zooming in from orbit.
pub fn frontmost_profile(s: &State) -> Option<String> {
    let profiles = &s.mission.placed.profiles;
    planets(s)
        .into_iter()
        .last()
        .and_then(|pl| profiles.get(pl.index).map(|p| p.profile_id.clone()))
}

/// Delicate 3D-projected elliptical orbital rings + subtle center star dot.
pub fn rings_layer(s: &State) -> El {
    let m = &s.mission;
    let p: &Palette = &s.palette;
    let [vw, vh] = m.camera.viewport;
    let ([cx, cy], fit, _) = center_and_fit(s);
    let yaw = m.camera.orbit_yaw();
    let pitch = m.camera.orbit_pitch();
    let n = m.placed.profiles.len();
    let bronze = optics::bronze(p);

    let shells: Vec<(f32, f32)> = if n <= 5 {
        vec![(SHELL_RADII[0] + 65., SHELL_TILTS[0])]
    } else if n <= 10 {
        vec![
            (SHELL_RADII[0], SHELL_TILTS[0]),
            (SHELL_RADII[1], SHELL_TILTS[1]),
        ]
    } else {
        vec![
            (SHELL_RADII[0], SHELL_TILTS[0]),
            (SHELL_RADII[1], SHELL_TILTS[1]),
            (SHELL_RADII[2], SHELL_TILTS[2]),
        ]
    };

    let mut sh = Shape::new();
    const SEGMENTS: usize = 72;
    for &(radius, tilt) in &shells {
        // Draw back half softer, front half crisper for instant 3D depth cue.
        for i in 0..SEGMENTS {
            let a0 = TAU * (i as f32) / (SEGMENTS as f32);
            let a1 = TAU * ((i + 1) as f32) / (SEGMENTS as f32);
            let p0 = rotate(shell_point(radius, tilt, a0), yaw, pitch);
            let p1 = rotate(shell_point(radius, tilt, a1), yaw, pitch);
            let d0 = (FOV / (FOV - p0[2]).max(FOV * 0.38)) * fit;
            let d1 = (FOV / (FOV - p1[2]).max(FOV * 0.38)) * fit;
            let z_mid = (p0[2] + p1[2]) * 0.5;
            let depth = (0.5 + z_mid / (2. * radius)).clamp(0., 1.);
            let alpha = 0.06 + 0.18 * depth;
            sh = sh.segment(
                [cx + p0[0] * d0, cy + p0[1] * d0],
                [cx + p1[0] * d1, cy + p1[1] * d1],
                0.9 + 0.5 * depth,
                LineCap::Round,
                bronze.alpha(alpha),
            );
        }
    }
    // Subtle center gravity mark.
    sh = sh
        .stroke_with(
            optics::circle_pts([cx, cy], 11., 28),
            true,
            1.0,
            LineCap::Round,
            bronze.alpha(0.28),
        )
        .fill(optics::circle_pts([cx, cy], 2.5, 16), bronze.alpha(0.75));

    el().key("mc-orbit-rings")
        .pin(Some(0.), Some(0.), Some(0.), Some(0.))
        .size(vw.max(1.), vh.max(1.))
        .inert()
        .a11y_hidden()
        .shape(sh)
}
