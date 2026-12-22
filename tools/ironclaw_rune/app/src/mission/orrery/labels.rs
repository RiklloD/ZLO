//! Which names are read: the ones that matter most first, each where there
//! is room for it.

use super::super::model::NodeId;
use super::cast::Set;
use super::rig::*;

/// Something with a name, before it is known whether the name has room.
pub(super) struct Named {
    pub(super) id: NodeId,
    pub(super) rect: [f32; 4],
    /// Every place a planet's name can take, the best first; none for what
    /// has only the one.
    pub(super) places: Option<[[f32; 4]; 2 * SHORTER]>,
    pub(super) want: f32,
    /// Served in this order.
    pub(super) rank: f32,
    pub(super) depth: f32,
}

pub(super) struct Shade {
    pub(super) at: [f32; 2],
    pub(super) r: f32,
    pub(super) depth: f32,
    /// A ring: better not covered, but it may be.
    pub(super) thin: bool,
}

/// How much of a planet is its face, as a share of its radius: of one the
/// person stands in front of, all but its very edge.
const FACE: f32 = 0.6;
const FACE_UP_CLOSE: f32 = 0.95;
const UP_CLOSE: f32 = 80.;

/// From this place on a planet's name is the shorter one, in the same places.
pub(super) const SHORTER: usize = 4;

fn overlaps(a: [f32; 4], b: [f32; 4]) -> bool {
    a[0] < b[2] && b[0] < a[2] && a[1] < b[3] && b[1] < a[3]
}

impl Rig {
    /// Give the names their room, the ones that matter most first: one that
    /// would lie on another, on something nearer, across a planet's face or
    /// off the stage waits unseen.
    pub(super) fn name(&mut self, look: &Look, mut set: Set, dt: f32, snap: bool) -> (bool, bool) {
        set.names.sort_by(|a, b| a.rank.total_cmp(&b.rank));
        let mut taken: Vec<[f32; 4]> = Vec::new();
        let mut moving = false;
        let mut rebuild = false;
        for tag in self.tags.values_mut() {
            tag.fade.to = 0.;
            tag.worn = false;
        }
        let (left, right) = (self.stage[0].to, look.size[0] - self.stage[2].to);
        let top = self.stage[1].to - 8.;
        let resting = self.yaw.x == self.yaw.to && self.depth.x == self.depth.to;
        for named in &set.names {
            // A name nobody is to read needs no place looked for.
            if named.want <= 0. {
                if let Some(tag) = self.tags.get_mut(&named.id) {
                    tag.worn = true;
                }
                continue;
            }
            let pointed = look.hover == Some(&named.id);
            // 0: no room there. 1: over something farther off. 2: free.
            let room = |rect: &[f32; 4]| {
                if rect[2] > right + 30.
                    || rect[0] < left - 30.
                    || rect[1] < top
                    || taken.iter().any(|r| overlaps(*r, *rect))
                {
                    return 0;
                }
                let mut most = 2;
                for s in &set.shades {
                    let x = s.at[0].clamp(rect[0], rect[2]);
                    let y = s.at[1].clamp(rect[1], rect[3]);
                    let off = (s.at[0] - x).hypot(s.at[1] - y);
                    // The edge of what stands farther off may be written on,
                    // its face not: that would hide a planet behind a word.
                    let nearer = s.depth < named.depth - 4.;
                    let face = s.r * if s.r > UP_CLOSE { FACE_UP_CLOSE } else { FACE };
                    // One that is pointed at is read all the same.
                    if !s.thin && !pointed && off < if nearer { s.r } else { face } {
                        return 0;
                    }
                    if off < s.r {
                        most = 1;
                    }
                }
                most
            };
            // The whole name rather than a shorter one, wherever it stands.
            let worth = |spot: usize, rect: &[f32; 4]| match room(rect) {
                0 => 0,
                room if spot < SHORTER => room + 2,
                room => room,
            };
            let spot = self.tags.get(&named.id).map_or(0, |tag| tag.spot);
            let here = worth(spot, &named.rect);
            // The best place there is, an earlier one over a later.
            let best = named.places.as_ref().and_then(|places| {
                let mut spots = 0..;
                let rooms = places
                    .each_ref()
                    .map(|rect| worth(spots.next().unwrap_or(0), rect));
                let most = rooms.iter().copied().max().filter(|r| *r > here)?;
                let spot = rooms.iter().position(|r| *r == most)?;
                Some((spot, places[spot]))
            });
            let Some(tag) = self.tags.get_mut(&named.id) else {
                continue;
            };
            tag.worn = true;
            let mut rect = named.rect;
            // It moves unseen, and for a merely better place only once the
            // garden rests.
            let moves = snap || here == 0 || resting;
            match best {
                Some((spot, place)) if moves && (snap || tag.fade.x < 0.02) => {
                    tag.spot = spot;
                    tag.fade.to = named.want;
                    tag.name
                        .snap([(place[0] + place[2] - NAME_W) / 2., place[1]]);
                    rect = place;
                }
                Some(_) if moves => {}
                _ if here > 0 => tag.fade.to = named.want,
                _ => {}
            }
            if tag.fade.to > 0.05 {
                taken.push(rect);
            }
        }
        for tag in self.tags.values_mut() {
            if snap {
                tag.fade.snap();
            }
            moving |= tag.fade.step(dt, 0.22, 0.01);
            tag.ink.snap(tag.fade.x * self.wake.x.clamp(0., 1.));
            if !tag.worn {
                tag.no_disc();
            }
            rebuild |= tag.turned();
            tag.met = true;
        }
        (moving, rebuild)
    }
}
