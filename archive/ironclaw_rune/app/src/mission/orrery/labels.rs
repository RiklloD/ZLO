//! Which names are read: the ones that matter most first, each where there
//! is room for it.

use super::super::model::NodeId;
use super::cast::Set;
use super::rig::*;

/// Something with a name, before it is known whether the name has room.
pub(super) struct Named {
    pub(super) id: NodeId,
    pub(super) rect: [f32; 4],
    /// Every place a planet's name can take, the likeliest first; none for
    /// what has only the one.
    pub(super) places: Option<[[f32; 4]; 2 * SHORTER]>,
    pub(super) want: f32,
    /// Served in this order.
    pub(super) rank: f32,
    pub(super) depth: f32,
}

/// Something in the garden a name should not be written on.
pub(super) struct Shade {
    pub(super) at: [f32; 2],
    pub(super) r: f32,
    pub(super) depth: f32,
    /// What it costs to write on it; none for a body, whose face is never
    /// written on.
    pub(super) cost: Option<f32>,
}

/// What it costs to write on the edge of a planet that stands farther off.
const EDGE: f32 = 3.;
/// What it costs to cut a name shorter: more than most of what it could lie
/// on.
const CUT: f32 = 24.;
/// What each place costs by itself, in the order they are given.
const HABIT: [f32; SHORTER] = [0., 0.4, 0.8, 0.6, 1.2, 1., 1., 1.4, 1.4];
/// How much better another place has to be before a name that is read moves.
const WORTH_MOVING: f32 = 2.5;

/// How much of a planet is its face, as a share of its radius: of one the
/// person stands in front of, all but its very edge.
const FACE: f32 = 0.6;
const FACE_UP_CLOSE: f32 = 0.95;
const UP_CLOSE: f32 = 80.;

/// From this place on a planet's name is the shorter one, in the same places.
pub(super) const SHORTER: usize = 9;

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
            // What a place costs if that is less than `most`, or none, as
            // where there is no room at all.
            let cost = |spot: usize, rect: &[f32; 4], most: f32| {
                if rect[2] > right + 30.
                    || rect[0] < left - 30.
                    || rect[1] < top
                    || taken.iter().any(|r| overlaps(*r, *rect))
                {
                    return None;
                }
                let mut sum = HABIT[spot % SHORTER] + if spot < SHORTER { 0. } else { CUT };
                for s in &set.shades {
                    if sum >= most {
                        return None;
                    }
                    let x = s.at[0].clamp(rect[0], rect[2]);
                    let y = s.at[1].clamp(rect[1], rect[3]);
                    let off = (s.at[0] - x).hypot(s.at[1] - y);
                    if off >= s.r {
                        continue;
                    }
                    if let Some(cost) = s.cost {
                        sum += cost;
                        continue;
                    }
                    // The edge of what stands farther off may be written on,
                    // its face not: that would hide a planet behind a word.
                    let nearer = s.depth < named.depth - 4.;
                    let face = s.r * if s.r > UP_CLOSE { FACE_UP_CLOSE } else { FACE };
                    // One that is pointed at is read all the same.
                    if !pointed && (nearer || off < face) {
                        return None;
                    }
                    sum += EDGE;
                }
                (sum < most).then_some(sum)
            };
            let tag = self.tags.get(&named.id);
            let spot = tag.map_or(0, |tag| tag.spot);
            let read = !snap && tag.is_some_and(|tag| tag.fade.x >= 0.02);
            let here = cost(spot, &named.rect, f32::INFINITY);
            // The cheapest place there is, an earlier one over a later.
            let mut most = here.map_or(f32::INFINITY, |c| c - if read { WORTH_MOVING } else { 0. });
            let mut best = None;
            for (ix, rect) in named.places.iter().flatten().enumerate() {
                if let Some(less) = cost(ix, rect, most) {
                    most = less;
                    best = Some((ix, *rect));
                }
            }
            let Some(tag) = self.tags.get_mut(&named.id) else {
                continue;
            };
            tag.worn = true;
            let mut rect = named.rect;
            // It moves unseen, and for a merely better place only once the
            // garden rests.
            let moves = snap || here.is_none() || resting;
            match best {
                Some((spot, place)) if moves && (snap || tag.fade.x < 0.02) => {
                    tag.spot = spot;
                    tag.fade.to = named.want;
                    tag.name
                        .snap([(place[0] + place[2] - NAME_W) / 2., place[1]]);
                    rect = place;
                }
                Some(_) if moves => {}
                _ if here.is_some() => tag.fade.to = named.want,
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
