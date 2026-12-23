//! What stands in the garden this frame: every body with its matter, light
//! and place, the lines between them, and the names that would like to be
//! read.

use std::f32::consts::TAU;

use rune::{Color, LineCap};

use super::super::model::NodeId;
use super::super::sky::{Sign, Sky};
use super::flight::ring_at;
use super::glide::{ease, mix, mix3};
use super::labels::{Named, SHORTER, Shade};
use super::lens::{Lens, Seen, V3};
use super::pack::{Body, Inlay, Matter, SWEEP};
use super::rig::*;
use super::scene::Air;

/// The ringed glaze's place among the ten.
const RINGED: usize = 5;
/// How far out a chosen moon's pebbles go.
pub(super) const PEBBLES_OUT: f32 = 31.;

fn oklch(l: f32, c: f32, h: f32) -> [f32; 3] {
    let lin = Color::from_oklab([l, c * h.cos(), c * h.sin(), 1.]);
    [lin.r, lin.g, lin.b].map(|x| {
        let x = x.clamp(0., 1.);
        if x <= 0.003_130_8 {
            x * 12.92
        } else {
            1.055 * x.powf(1. / 2.4) - 0.055
        }
    })
}

/// The colour of a planet as a flat mark elsewhere in the page.
pub fn tint(hue: f32, much: f32) -> Color {
    let c = 0.09 * much + 0.008;
    Color::from_oklab([0.62, c * hue.cos(), c * hue.sin(), 1.])
}

/// The glow of a small lantern that says `sign`.
fn glow(sign: Sign, light: bool) -> [f32; 3] {
    match (sign, light) {
        (Sign::Asks, false) => [0.78, 0.95, 0.44],
        (Sign::Asks, true) => [0.62, 0.86, 0.16],
        (Sign::Broken, false) => [0.95, 0.27, 0.17],
        (Sign::Broken, true) => [0.93, 0.26, 0.16],
        _ => [0., 0., 0.],
    }
}

/// What is new to read: a pearl, white in the dark garden and black on the
/// white one, where a white one was lost against the sand.
fn pearl(light: bool) -> [f32; 3] {
    if light {
        [0.13, 0.125, 0.12]
    } else {
        [0.95, 0.94, 0.91]
    }
}

/// Whose name is served first: what asks, then what broke, down to what is
/// still. Within each the nearer goes first (a depth adds less than a step).
fn turn_of(sign: Sign) -> f32 {
    match sign {
        Sign::Asks => 0.,
        Sign::Broken => 0.1,
        Sign::News => 0.2,
        Sign::Working => 0.3,
        Sign::Still => 0.4,
    }
}

/// Less of a body than this and it takes no press: another stands there.
const IN_REACH: f32 = 0.3;
/// Over or under its moon a name begins this far before it.
const OVER: f32 = 12.;

/// Everything `frame` puts in the scene, and what the names need of it.
#[derive(Default)]
pub(super) struct Set {
    light: bool,
    pub(super) bodies: Vec<Body>,
    /// Lines between bodies, limb to limb: ends, ink, which kind.
    pub(super) links: Vec<([f32; 2], [f32; 2], f32, Sign)>,
    pub(super) names: Vec<Named>,
    pub(super) shades: Vec<Shade>,
}

/// How far apart the points of an inlay stand that the names look out for,
/// in points of the page, and what it costs to write on one.
const MARKS_APART: f32 = 14.;
const ON_A_LINE: f32 = 1.;
/// The same for the ring every inlay starts from, and for a planet's own.
const RING_MARKS: usize = 28;
const ON_A_RING: f32 = 5.;
/// A moon seen from afar.
const ON_A_MOON: f32 = 2.;

impl Rig {
    /// Every body where it is this frame, and every name that would like to
    /// be read.
    pub(super) fn set_out(&mut self, look: &Look, lens: &Lens, garden: f32, snap: bool) -> Set {
        let mut set = Set {
            light: look.light,
            ..Set::default()
        };
        let depth = self.depth.x;
        let inside = depth.clamp(0., 1.);
        let entered = self.entered.clone();
        // Where the camera is going to stand, not where it passes: what is out
        // of its way there stays all along the flight.
        let anchor: V3 = std::array::from_fn(|i| self.anchor[i].to);
        // From the garden's middle out through the entered planet: what
        // stands on the camera's side of it makes way.
        let out = {
            let d = anchor[0].hypot(anchor[2]).max(1.);
            [anchor[0] / d, anchor[2] / d]
        };
        // Beside an open moon the camera stands over its planet's shoulder:
        // the half of the garden on that side would lie across the view.
        let towards = (self.depth.to > 1.5).then(|| {
            let yaw = self.heading.to + self.ring.to;
            [yaw.sin(), yaw.cos()]
        });
        let lamp = lens.see(self.lantern().0);
        if let Some(seen) = lamp {
            set.shades.push(Shade {
                at: seen.at,
                r: LAMP_R * seen.scale,
                depth: seen.depth,
                cost: None,
            });
        }
        // How near a body is, is judged against the garden's own middle, so
        // a small window dims nobody.
        let middle = lens.see([0., 0., 0.]).map_or(1., |s| s.scale.max(0.01));
        let middle = mix(middle, 1., inside);
        if inside < 0.5 {
            for step in 0..RING_MARKS {
                let (sin, cos) = (TAU * step as f32 / RING_MARKS as f32).sin_cos();
                if let Some(on) = lens.see([START_RING * cos, 0., START_RING * sin]) {
                    set.shades.push(Shade {
                        at: on.at,
                        r: 4.,
                        depth: on.depth,
                        cost: Some(ON_A_LINE),
                    });
                }
            }
        }
        let ids: Vec<String> = self.globes.keys().cloned().collect();
        let dawn = self.dawn;
        for id in &ids {
            let Some((at, r)) = self.globe_at(id) else {
                continue;
            };
            let mine = entered.as_deref() == Some(id.as_str());
            let mut stays = 1.;
            if !mine && inside > 0. {
                let ahead = (at[0] - anchor[0]) * out[0] + (at[2] - anchor[2]) * out[1];
                let beside = (at[0] - anchor[0]).hypot(at[2] - anchor[2]);
                let near = towards.map_or(1., |t| {
                    let nearer = (at[0] - anchor[0]) * t[0] + (at[2] - anchor[2]) * t[1];
                    ease(0., -70., nearer)
                });
                let keep = ease(20., -80., ahead) * ease(120., 200., beside) * near;
                // Nor does anything but the lantern pass behind the titlebar.
                let clear = lens.see(at).map_or(0., |s| {
                    ease(
                        look.stage[1] - 10.,
                        look.stage[1] + 30.,
                        s.at[1] - r * s.scale,
                    )
                });
                // Dimmed or gone: nothing rests as a smudge in between.
                let left = keep * clear;
                let left = ease(0.3, 0.6, left) * mix(0.5, 1., left);
                stays = mix(1., left, inside);
            }
            let Some(globe) = self.globes.get_mut(id) else {
                continue;
            };
            // From planet to planet the one left bows out: it dims and draws
            // in to a point, and is never seen through.
            globe.stays.to = stays;
            if snap {
                globe.stays.snap();
            }
            // What goes round it comes and goes with it.
            let (came, swell) = dawn.map_or((1., 1.), |d| {
                d.came(at[0].hypot(at[2]), at[2].atan2(at[0]), garden)
            });
            globe.seen = globe.show.x * globe.stays.x * came;
            let drawn = r * mix(0.15, 1., ease(0.05, 0.75, globe.stays.x)) * swell;
            let show = globe.seen;
            let globe = &self.globes[id];
            let (hue, much) = self.hues.get(id).copied().unwrap_or((0., 0.));
            let light = look.light;
            let tint = oklch(if light { 0.62 } else { 0.58 }, 0.075 * much + 0.008, hue);
            let second = oklch(0.86, 0.03 * much + 0.008, hue + 0.55);
            let dial = self.dials.get(id).copied().unwrap_or(0);
            let Some(seen) = lens.see(at) else { continue };
            set.bodies.push(Body {
                pos: at,
                r: drawn,
                matter: Matter::of_dial(dial),
                seed: (id
                    .bytes()
                    .fold(7u32, |h, b| h.wrapping_mul(31) + u32::from(b))
                    % 61) as u8,
                tint,
                second,
                presence: show,
                spin: self.spin,
                rake: mix(2.5, 3.4, globe.open.x),
                inlay: match self.signs.get(id).copied().unwrap_or_default() {
                    Sign::Still => Inlay::Quiet,
                    Sign::Working => Inlay::Working,
                    Sign::News => Inlay::News,
                    Sign::Broken => Inlay::Broken,
                    Sign::Asks => Inlay::Asks,
                },
                // Up close the garden's other lines step back.
                // (At launch the light draws the line out ahead of it.)
                laid: globe.show.x * globe.stays.x * mix(1., if mine { 0.8 } else { 0.3 }, inside),
                bright: globe.held.x * (1. - inside),
                ..Body::default()
            });
            let rs = r * seen.scale;
            if show > 0.35 {
                set.shades.push(Shade {
                    at: seen.at,
                    r: rs,
                    depth: seen.depth,
                    cost: None,
                });
                if dial == RINGED {
                    set.shades.push(Shade {
                        at: seen.at,
                        r: rs * 1.7,
                        depth: seen.depth,
                        cost: Some(ON_A_RING),
                    });
                }
            }
            // Its inlay, which a name had better not be written across.
            if show > 0.35 && inside < 0.5 {
                let (len, turn) = (at[0].hypot(at[2]).max(1.), at[2].atan2(at[0]));
                let from = (START_RING / len).min(1.);
                let marks = ((len - START_RING).max(0.) * middle / MARKS_APART).ceil() as usize;
                for step in 0..marks {
                    let out = mix(from, 1., step as f32 / marks as f32);
                    let a = turn + SWEEP * out.ln();
                    let mark = [len * out * a.cos(), 0., len * out * a.sin()];
                    if let Some(on) = lens.see(mark) {
                        set.shades.push(Shade {
                            at: on.at,
                            r: 4.,
                            depth: on.depth,
                            cost: Some(ON_A_LINE),
                        });
                    }
                }
            }
            // Its name hangs under it, larger the nearer the person is.
            let far = ease(0.62, 1.12, seen.scale / middle);
            let k = mix(mix(0.92, 1.06, far), 1.62, globe.open.x);
            let ring = if dial == RINGED { 1.25 } else { 1. };
            let gap = rs * ring + mix(9., 12., globe.open.x);
            let under = seen.at[1] + gap;
            // One line when it has nothing to say, two when it has.
            let tall = match self.signs.get(id) {
                None | Some(Sign::Still) => 18.,
                Some(_) => 34.,
            } * k;
            let over = seen.at[1] - rs - 7. - tall;
            // A long name is cut, and sooner close to the stage's edge.
            let (left, right) = (self.stage[0].to, look.size[0] - self.stage[2].to);
            let free = 2. * ((seen.at[0] - left).min(right - seen.at[0]) + 24.) / k;
            let free = ((free / 12.).floor() * 12.).clamp(SHORT_W, NAME_W);
            let resting = self.yaw.x == self.yaw.to && self.depth.x == self.depth.to;
            // Its name, and the line under it, which is never cut.
            let (name, said) = self.letters.get(id).copied().unwrap_or((8, 0));
            let across = |letters: usize| letters.max(10) as f32 * 7.4 + 12.;
            let (name, said) = (across(name), across(said).min(NAME_W));
            // Past the moons that go close round it, where no word meets one.
            let past = self
                .moons
                .values()
                .filter(|m| &m.home == id)
                .map(|m| ring_at(r, m.ring.x, 0.))
                .fold(0., f32::max);
            let low = lens
                .see([at[0], 7., at[2] + past])
                .filter(|_| past > 0.)
                .map_or(under, |edge| under.max(edge.at[1] + 9.));
            let want = show
                * if mine {
                    1.
                } else {
                    mix(mix(0.5, 1., far), 0.55, inside)
                };
            let tag = self.tags.entry(NodeId::Profile(id.clone())).or_default();
            if globe.open.x > 0.02 {
                tag.spot = 0;
            }
            // One in sight is not built anew at every step of a flight.
            if snap || resting || !tag.met {
                tag.wide = free;
            }
            // Beside the lantern a name steps out of its light.
            let aside = |top: f32, half: f32| {
                let Some(l) = &lamp else { return 0. };
                let r = LAMP_R * l.scale * 1.08 + 8.;
                let off = (l.at[1] - (top + tall)).max(top - l.at[1]).max(0.);
                let wide = (r * r - off * off).max(0.).sqrt();
                let side = (seen.at[0] - l.at[0]).signum();
                let over = wide + half - (seen.at[0] - l.at[0]).abs();
                side * over.clamp(0., half) * ease(r * 1.2, r * 0.95, off) * (1. - inside)
            };
            let place = |top: f32, half: f32| {
                let x = seen.at[0] + aside(top, half);
                [x - half, top, x + half, top + tall]
            };
            // Beside it on the side away from the lantern first, and there
            // level with it or a little higher or lower.
            let outer = match &lamp {
                Some(l) if seen.at[0] < l.at[0] => -1.,
                _ => 1.,
            };
            let level = seen.at[1] - tall / 2.;
            let step = (rs * 0.6).max(tall * 0.4);
            // Whole if it can be, else shorter.
            let at_width = |most: f32| {
                let half = name.min(most).max(said) / 2. * k;
                let beside = |side: f32, down: f32| {
                    let x = seen.at[0] + side * (rs * ring + 8. + half);
                    [x - half, level + down, x + half, level + down + tall]
                };
                [
                    place(under, half),
                    place(over, half),
                    beside(outer, 0.),
                    place(low, half),
                    beside(-outer, 0.),
                    beside(outer, -step),
                    beside(outer, step),
                    beside(-outer, -step),
                    beside(-outer, step),
                ]
            };
            let (whole, short) = (at_width(tag.wide), at_width(SHORT_W));
            let places: [[f32; 4]; 2 * SHORTER] = std::array::from_fn(|i| {
                if i < SHORTER {
                    whole[i]
                } else {
                    short[i - SHORTER]
                }
            });
            let most = if tag.spot < SHORTER {
                tag.wide
            } else {
                SHORT_W
            };
            // One that is whole either way is not built anew for its room.
            tag.room = if name <= most { NAME_W } else { most };
            let rect = places[tag.spot];
            tag.name.snap([(rect[0] + rect[2] - NAME_W) / 2., rect[1]]);
            tag.name_k.snap(k);
            if show > IN_REACH {
                tag.place_disc(seen.at, rs * 1.08);
            } else {
                tag.no_disc();
            }
            set.names.push(Named {
                id: NodeId::Profile(id.clone()),
                rect,
                places: (globe.open.x <= 0.02).then_some(places),
                want: want * (1. - (depth - 1.).clamp(0., 1.)),
                rank: if mine {
                    -1.
                } else {
                    turn_of(self.signs.get(id).copied().unwrap_or_default()) + seen.depth * 1e-5
                },
                depth: seen.depth,
            });
        }
        self.set_moons(look, lens, inside, &mut set);
        self.set_sparks(&mut set);
        if let Some(seen) = lamp {
            let (_, r) = self.lantern();
            self.lamp.place_disc(seen.at, r * seen.scale);
            self.lamp
                .name
                .snap([seen.at[0] - NAME_W / 2., seen.at[1] + r * seen.scale + 10.]);
        }
        set
    }

    fn set_moons(&mut self, look: &Look, lens: &Lens, inside: f32, set: &mut Set) {
        let light = look.light;
        let ids: Vec<String> = self.moons.keys().cloned().collect();
        for id in ids {
            let Some(at) = self.moon_at(&id) else {
                continue;
            };
            let sat = &self.moons[&id];
            let Some(globe) = self.globes.get(&sat.home) else {
                continue;
            };
            let open = globe.open.x;
            // Far from the entered planet the small things go first.
            let others = if open > 0.02 { 1. } else { 1. - inside * 0.8 };
            let beside = if sat.chosen.to > 0. || sat.chosen.x > 0.01 {
                1.
            } else {
                mix(1., 0.45, (self.depth.x - 1.).clamp(0., 1.))
            };
            let show = sat.show.x * globe.seen * others * beside;
            let node = NodeId::Project(id.clone());
            let small = if sat.parked { 0.72 } else { 1. };
            // Many together are each a little smaller.
            let many = self.crowd.get(&sat.home).copied().unwrap_or(0) as f32;
            let small = small * mix(1., 0.62, ease(5., 13., many));
            let entered = 6.4 + (sat.pebbles.len() as f32).sqrt() * 0.7;
            let base = mix(3.5, entered, open) * small;
            let r = base * mix(1., 1.45, sat.lit.x * (1. - open * 0.7)) * mix(1., 1.16, sat.held.x);
            let mut body = Body {
                pos: [at[0], at[1] + sat.lit.x * (1. - open) * 5., at[2]],
                r,
                presence: show,
                seed: (id.len() % 37) as u8,
                rake: 0.,
                ..Body::default()
            };
            match sat.sign {
                _ if sat.away => {
                    // Nearly the sand it stands over.
                    body.matter = Matter::Clay;
                    body.tint = if light {
                        [0.8, 0.77, 0.73]
                    } else {
                        [0.27, 0.25, 0.23]
                    };
                }
                Sign::Asks | Sign::Broken => {
                    body.matter = Matter::Lamp;
                    // Up close a little of it goes a long way.
                    body.glow = glow(sat.sign, light);
                    body.spill = mix(1., 0.5, open);
                    body.reach = mix(9., 7., open);
                }
                Sign::News => {
                    body.matter = Matter::Porcelain;
                    body.tint = pearl(light);
                }
                Sign::Working => {
                    body.matter = Matter::Clay;
                    body.tint = if light {
                        [0.36, 0.34, 0.32]
                    } else {
                        [0.82, 0.78, 0.71]
                    };
                }
                Sign::Still => {
                    body.matter = Matter::Clay;
                    body.tint = if light {
                        [0.62, 0.59, 0.54]
                    } else {
                        [0.47, 0.43, 0.38]
                    };
                }
            }
            set.bodies.push(body);
            // Work is a light that goes round it, with a tail.
            if sat.sign == Sign::Working {
                let round = r * mix(2.2, 1.6, open);
                for i in 0..6u8 {
                    let i = f32::from(i);
                    let a = self.drift * TAU - i * 0.2 + sat.angle.x;
                    set.bodies.push(Body {
                        pos: [
                            at[0] + round * a.cos(),
                            body.pos[1] + round * a.sin() * 0.55,
                            at[2] + round * a.sin() * 0.84,
                        ],
                        r: r * mix(0.3, 0.13, open) * (1. - 0.12 * i),
                        matter: Matter::Lamp,
                        glow: if light {
                            [0.93, 0.62, 0.24]
                        } else {
                            [1., 0.88, 0.68]
                        },
                        presence: show * (1. - 0.165 * i),
                        ..Body::default()
                    });
                }
            }
            let Some(seen) = lens.see(body.pos) else {
                continue;
            };
            self.set_pebbles(&id, body.pos, [r, show], look, lens, set);

            let rs = r * seen.scale;
            let sat = &self.moons[&id];
            let globe = &self.globes[&sat.home];
            let center = lens.see(self.globe_at(&sat.home).map_or([0.; 3], |g| g.0));
            let side = self.rests_beside(sat.angle.x + self.ring.x);
            // Its pebbles go close round it: the name starts past them.
            let past = if sat.pebbles.is_empty() { 0. } else { 6.4 };
            let room = self.room_beside(
                look,
                entered * small + past,
                ring_at(globe.r.to, sat.ring.to, 1.),
                sat.angle.to + self.ring.to,
            );
            if let (Some(c), Some(g)) = (center, self.globe_at(&sat.home))
                && open > 0.02
            {
                let from = g.1 * c.scale * 1.02 + 5.;
                set.links.extend(
                    limb(c.at, from, seen.at, rs + 5.)
                        .map(|(a, b)| (a, b, show * ease(0.25, 1., open), sat.sign)),
                );
            }
            // From afar it is named while it is pointed at, where that hides
            // the least.
            let afar = open <= IN_REACH;
            let pointed = afar && look.hover == Some(&node);
            // Left again, it goes where it stands.
            let fades = afar && self.tags.get(&node).is_some_and(|t| t.fade.x >= 0.01);
            let (side, room, drop) = if pointed || fades {
                self.clearest(look, lens, &seen, center.as_ref(), rs + 9.)
            } else if afar {
                (side, NAME_W, 0.)
            } else {
                (side, room, 0.)
            };
            let tag = self.tags.entry(node.clone()).or_default();
            let was = tag.left;
            // It changes sides only when it is out of sight.
            if (side < 0.) != was && (tag.fade.x < 0.02 || !tag.met) {
                tag.left = side < 0.;
            }
            tag.room = room;
            let turned = (side < 0.) != tag.left;
            let chosen = sat.chosen.x;
            let wide = ((sat.letters.clamp(8, 30) as f32) * 6.9 + 8.).min(room);
            let round = if sat.pebbles.is_empty() {
                0.
            } else {
                (r + past) * seen.scale * ease(0.35, 1., open)
            };
            let gap = if drop == 0. {
                rs.max(round) + 9.
            } else {
                -OVER
            };
            let y = seen.at[1] - 10. + drop;
            let x = if tag.left {
                seen.at[0] - gap - NAME_W
            } else {
                seen.at[0] + gap
            };
            tag.name.snap([x, y]);
            tag.name_k.snap(1.);
            // Easy to press however small it is, less so among many: from
            // afar they stand close, and not one that its planet hides.
            let hidden = center.as_ref().is_some_and(|c| {
                let r = self.globes[&sat.home].r.x * c.scale;
                let off = (c.at[0] - seen.at[0]).hypot(c.at[1] - seen.at[1]);
                seen.depth > c.depth && off < r
            });
            if show > IN_REACH && !hidden {
                let hand = mix(
                    mix(11., 7., ease(5., 13., many)),
                    mix(21., 15., ease(5., 13., many)) * open,
                    ease(IN_REACH * 0.5, IN_REACH * 1.5, open),
                );
                tag.place_disc(seen.at, (rs * 1.25).max(hand));
            } else {
                tag.no_disc();
            }
            let want = if turned {
                0.
            } else if pointed {
                show
            } else {
                // Once it is chosen the crumbs and the sheet carry its name.
                show * ease(0.55, 1., globe.open.x) * (1. - chosen)
            };
            let rect = if tag.left {
                [seen.at[0] - gap - wide, y - 2., seen.at[0] - gap, y + 33.]
            } else {
                [seen.at[0] + gap, y - 2., seen.at[0] + gap + wide, y + 33.]
            };
            // Seen from afar a moon is too small to cost anybody a name, but
            // one is better read clear of it.
            if open <= 0.3 && show > 0.35 {
                set.shades.push(Shade {
                    at: seen.at,
                    r: rs + 2.,
                    depth: seen.depth,
                    cost: Some(ON_A_MOON),
                });
            }
            if open > 0.3 {
                set.shades.push(Shade {
                    at: seen.at,
                    r: rs * show,
                    depth: seen.depth,
                    cost: None,
                });
            }
            set.names.push(Named {
                id: node,
                rect,
                places: None,
                want,
                rank: if pointed {
                    -2.
                } else {
                    turn_of(sat.sign) + if sat.parked { 0.1 } else { 0. } + seen.depth * 1e-5
                },
                depth: seen.depth,
            });
        }
    }

    /// Where the name of a moon goes that is pointed at from afar: which side
    /// of it (under 0 on the left), how wide it may be there, and how far up
    /// or down (0 is beside it), so that it hides neither the lantern nor a
    /// planet.
    fn clearest(
        &self,
        look: &Look,
        lens: &Lens,
        moon: &Seen,
        home: Option<&Seen>,
        gap: f32,
    ) -> (f32, f32, f32) {
        let (left, right) = (look.stage[0], look.size[0] - look.stage[2]);
        let lamp = [(self.lantern(), 20.)];
        let globes = self
            .globes
            .keys()
            .filter_map(|id| Some((self.globe_at(id)?, 6.)));
        let faces: Vec<([f32; 2], f32, f32)> = lamp
            .into_iter()
            .chain(globes)
            .filter_map(|((at, r), cost)| {
                let seen = lens.see(at)?;
                Some((seen.at, r * seen.scale, cost))
            })
            .collect();
        let out = if home.is_some_and(|h| moon.at[0] < h.at[0]) {
            -1.
        } else {
            1.
        };
        let mut best = (f32::INFINITY, (out, NAME_W, 0.));
        for (habit, side) in [(0., out), (2.5, -out)] {
            let edge = if side < 0. {
                moon.at[0] - left
            } else {
                right - moon.at[0]
            };
            let room = (((edge - gap - 6.) / 12.).floor() * 12.).clamp(96., NAME_W);
            for (more, drop) in [(0., 0.), (1.5, 22.), (2., -40.)] {
                let near = moon.at[0] + side * if drop == 0. { gap } else { -OVER };
                let far = near + side * room;
                let (x0, x1) = (near.min(far), near.max(far));
                let (y0, y1) = (moon.at[1] - 10. + drop, moon.at[1] + 23. + drop);
                let hides: f32 = faces
                    .iter()
                    .filter(|(at, r, _)| {
                        let x = at[0].clamp(x0, x1);
                        let y = at[1].clamp(y0, y1);
                        (at[0] - x).hypot(at[1] - y) < *r
                    })
                    .map(|(_, _, cost)| cost)
                    .sum();
                let cost = habit + more + hides + (NAME_W - room) / 40.;
                if cost < best.0 {
                    best = (cost, (side, room, drop));
                }
            }
        }
        best.1
    }

    /// A moon's tasks: close round it until it is chosen, then out on a
    /// ring of their own, each with its name.
    fn set_pebbles(
        &mut self,
        id: &str,
        at: V3,
        [moon_r, show]: [f32; 2],
        look: &Look,
        lens: &Lens,
        set: &mut Set,
    ) {
        let sat = &self.moons[id];
        let open = self.globes.get(&sat.home).map_or(0., |g| g.open.x);
        let near = ease(0.35, 1., open);
        if near <= 0.01 || sat.pebbles.is_empty() {
            return;
        }
        let chosen = sat.chosen.x;
        let front = self.faces();
        let ring = mix(moon_r + 4.6, PEBBLES_OUT, chosen) * near;
        let light = set.light;
        let pebbles = sat.pebbles.clone();
        for pebble in &pebbles {
            let a = front + pebble.angle + self.ring.x * 0.4;
            let pos = [at[0] + ring * a.cos(), at[1] - 0.5, at[2] + ring * a.sin()];
            let lit = matches!(pebble.sign, Sign::Asks | Sign::Broken);
            let r = mix(1.35, 3., chosen) * if lit { 1.25 } else { 1. };
            let mut body = Body {
                pos,
                r,
                matter: Matter::Clay,
                presence: show * near,
                tint: if light {
                    [0.52, 0.49, 0.45]
                } else {
                    [0.5, 0.46, 0.41]
                },
                ..Body::default()
            };
            match pebble.sign {
                Sign::Asks | Sign::Broken => {
                    body.matter = Matter::Lamp;
                    body.glow = glow(pebble.sign, light);
                    body.spill = 0.6;
                    body.reach = 5.;
                }
                Sign::News => {
                    body.matter = Matter::Porcelain;
                    body.tint = pearl(light);
                }
                Sign::Working => {
                    body.tint = if light {
                        [0.3, 0.28, 0.26]
                    } else {
                        [0.86, 0.82, 0.75]
                    };
                }
                Sign::Still => {}
            }
            set.bodies.push(body);
            let Some(seen) = lens.see(pos) else { continue };
            let node = NodeId::Task(pebble.thread_id.clone());
            if let Some(m) = lens.see(at) {
                set.links.extend(
                    limb(m.at, moon_r * m.scale + 3., seen.at, r * seen.scale + 3.)
                        .map(|(a, b)| (a, b, show * near * mix(0.7, 1., chosen), pebble.sign)),
                );
            }
            let left = self.rests_beside(pebble.angle + self.ring.x * 0.4) < 0.;
            let tag = self.tags.entry(node.clone()).or_default();
            if tag.left != left && (tag.fade.x < 0.02 || !tag.met) {
                tag.left = left;
            }
            let rs = r * seen.scale;
            let gap = rs + 9.;
            let y = seen.at[1] - 10.;
            tag.name.snap([
                if tag.left {
                    seen.at[0] - gap - NAME_W
                } else {
                    seen.at[0] + gap
                },
                y,
            ]);
            tag.name_k.snap(1.);
            if show * near > IN_REACH {
                tag.place_disc(seen.at, (rs * 1.4).max(11.));
            } else {
                tag.no_disc();
            }
            let named = if look.hover == Some(&node) { near } else { 0. };
            set.names.push(Named {
                id: node,
                rect: if tag.left {
                    [seen.at[0] - gap - PEBBLE_W, y, seen.at[0] - gap, y + 33.]
                } else {
                    [seen.at[0] + gap, y, seen.at[0] + gap + PEBBLE_W, y + 33.]
                },
                places: None,
                want: show * ease(0.55, 1., chosen).max(named),
                rank: -0.5 + seen.depth * 1e-5,
                depth: seen.depth,
            });
        }
    }

    /// Draw the lines between what is entered.
    pub(super) fn tie(&self, look: &Look, links: &[([f32; 2], [f32; 2], f32, Sign)]) {
        self.links.update(|mut shape| {
            for (a, b, k, sign) in links {
                let ink = match sign {
                    Sign::Asks => look.lines[1],
                    Sign::Broken => look.lines[2],
                    _ => look.lines[0],
                };
                shape = shape.segment(*a, *b, 1., LineCap::Round, ink.alpha(ink.a * k));
            }
            shape
        });
    }

    fn set_sparks(&self, set: &mut Set) {
        let (from, _) = self.lantern();
        for spark in &self.sparks {
            let Some((to, _)) = self.globe_at(&spark.planet) else {
                continue;
            };
            let (from, to) = if spark.back { (to, from) } else { (from, to) };
            let glow = if spark.back {
                [0.92, 0.9, 0.86]
            } else {
                [1., 0.86, 0.62]
            };
            let size = if spark.back { 3.2 } else { 4.6 };
            for i in 0..5 {
                let t = (spark.t - i as f32 * 0.035).clamp(0., 1.);
                let t = t * t * (3. - 2. * t);
                let mut pos = mix3(from, to, t);
                pos[1] += (t * TAU / 2.).sin() * 70.;
                set.bodies.push(Body {
                    pos,
                    r: size * (1. - 0.17 * i as f32),
                    matter: Matter::Lamp,
                    glow,
                    reach: if i == 0 { 14. } else { 0. },
                    spill: 1.,
                    presence: ease(0., 0.12, t) * ease(1., 0.94, t),
                    ..Body::default()
                });
            }
        }
    }

    pub(super) fn write(&self, sky: &Sky, look: &Look, lens: &Lens, bodies: &[Body]) {
        let (lamp, lamp_r) = self.lantern();
        let look_at = self.beam_at.x;
        let beam = self.beam.x;
        let lean = 0.16 * beam.min(1.) + 0.05 * (beam - 1.).max(0.);
        let light = look.light;
        let talk = (self.phase * 1.7).sin() * self.ripple.x;
        let inside = self.depth.x.clamp(0., 1.);
        self.scene.write(
            bodies,
            lens,
            look.size,
            &Air {
                lamp,
                lamp_r,
                warm: [1., 0.79, 0.54],
                power: (if light { 0.9 } else { 1.05 })
                    * (1. + 0.12 * self.flare.x)
                    * self.wake.x.max(0.)
                    * self.dawn.map_or(1., |d| d.power()),
                squash: [1.08 - talk * 0.015, 0.92 + talk * 0.02],
                lean: [look_at.cos() * lean, look_at.sin() * lean],
                ripple: [self.phase, self.ripple.x],
                front: self.dawn.map_or(0., |d| d.front(sky.garden.max(300.))),
                key: if light { 0.85 } else { mix(0.34, 0.42, inside) },
                ground: [look.ground.r, look.ground.g, look.ground.b],
                garden: sky.garden.max(300.),
                beam: [look_at.cos(), look_at.sin(), beam * 0.55],
                foot: 0.7,
                orbits: sky.orbits,
                rake: 1.,
                haze: if light { 0.5 } else { 0.62 },
                // Up close names stand over it.
                ring: mix(1., 0.32, self.depth.x.clamp(0., 1.)),
                flow: self.flow,
                light,
            },
        );
    }
}

/// The line between two discs, from one's edge to the other's, if there is
/// any between them.
fn limb(a: [f32; 2], ra: f32, b: [f32; 2], rb: f32) -> Option<([f32; 2], [f32; 2])> {
    let d = [b[0] - a[0], b[1] - a[1]];
    let len = d[0].hypot(d[1]);
    if len < ra + rb + 2. {
        return None;
    }
    let u = [d[0] / len, d[1] / len];
    Some((
        [a[0] + u[0] * ra, a[1] + u[1] * ra],
        [b[0] - u[0] * rb, b[1] - u[1] * rb],
    ))
}
