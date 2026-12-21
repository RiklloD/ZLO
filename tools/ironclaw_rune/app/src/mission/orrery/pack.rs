//! The garden as the shader reads it: a small picture whose pixels are
//! numbers. A body is ten texels; after the bodies comes a grid of screen
//! tiles, each naming the few bodies that can touch it, farthest first, and
//! last a ring of bearings, each naming the planet whose inlay is there. The
//! shader looks at its tile's bodies only, so what a frame costs follows
//! what is on screen and never how much there is.

use std::f32::consts::TAU;

use rune::Pixels;

use super::lens::Lens;

/// The picture is this wide; texel `n` is at `(n % WIDTH, n / WIDTH)`.
const WIDTH: usize = 128;
/// Texels per body, and the most bodies one frame draws.
const STRIDE: usize = 10;
pub const MAX_BODIES: usize = 250;
/// The screen's tiles, and the bodies each can name (three per texel).
pub const TILES: [usize; 2] = [56, 36];
pub(super) const PER_TILE: usize = 12;
const NONE: u8 = 255;
/// How many bearings round Nova the floor's inlays are looked up by.
pub(super) const BEARINGS: usize = 256;
/// The inlays sweep out as one family of equal spirals, so no two cross.
pub(super) const SWEEP: f32 = 0.42;
const SPOKES: usize = MAX_BODIES * STRIDE + TILES[0] * TILES[1] * (PER_TILE / 3);
const TEXELS: usize = SPOKES + BEARINGS;

/// The brass laid in the floor from Nova to a planet: what runs along it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
#[repr(u8)]
pub enum Inlay {
    #[default]
    None = 0,
    /// Bare metal.
    Quiet = 1,
    /// Light runs out along it.
    Working = 2,
    News = 3,
    Asks = 4,
    Broken = 5,
}

/// What a body is made of. The ten a profile can wear come first, in the
/// saved order of its dial.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
#[repr(u8)]
pub enum Matter {
    #[default]
    Glaze = 0,
    Banded = 1,
    Dipped = 2,
    Marble = 3,
    Strata = 4,
    Ringed = 5,
    Pocked = 6,
    Speckled = 7,
    Swirl = 8,
    Fluted = 9,
    /// A project's moon and a task's pebble: plain unglazed clay.
    Clay = 10,
    /// A finished answer nobody has read: lit porcelain.
    Porcelain = 11,
    /// A small paper lantern: something asks for the person, or broke.
    Lamp = 12,
}

impl Matter {
    pub fn of_dial(index: usize) -> Self {
        [
            Self::Glaze,
            Self::Banded,
            Self::Dipped,
            Self::Marble,
            Self::Strata,
            Self::Ringed,
            Self::Pocked,
            Self::Speckled,
            Self::Swirl,
            Self::Fluted,
        ][index % 10]
    }
}

#[derive(Clone, Copy, Debug, Default)]
pub struct Body {
    pub pos: [f32; 3],
    pub r: f32,
    pub matter: Matter,
    pub seed: u8,
    /// Its own colour and the second one its matter uses, sRGB 0 to 1.
    pub tint: [f32; 3],
    pub second: [f32; 3],
    /// The light it gives off, sRGB; black gives none.
    pub glow: [f32; 3],
    /// How far its light reaches over the floor, in its own radii.
    pub reach: f32,
    /// 1 as itself, 0 gone into the dark.
    pub presence: f32,
    /// Its own turn, 0 to 1 of a circle.
    pub spin: f32,
    /// How far out the rings raked round it go, in its own radii.
    pub rake: f32,
    pub inlay: Inlay,
    /// How much of its inlay shows.
    pub laid: f32,
    /// How much more light runs in it: the pointer is on the planet.
    pub bright: f32,
    /// How much of its light falls on what is round it.
    pub spill: f32,
}

fn byte(v: f32) -> u8 {
    (v.clamp(0., 1.) * 255.).round() as u8
}

struct Sheet(Vec<u8>);

impl Sheet {
    fn put(&mut self, n: usize, rgb: [u8; 3]) {
        let at = n * 4;
        if let Some(px) = self.0.get_mut(at..at + 3) {
            px.copy_from_slice(&rgb);
        }
    }

    /// A number between -4096 and 4096 to a two-thousandth: 24 bits.
    fn number(&mut self, n: usize, v: f32) {
        let q = (((v + 4096.) / 8192.).clamp(0., 1.) * 16_777_215.).round() as u32;
        self.put(n, [(q >> 16) as u8, (q >> 8) as u8, q as u8]);
    }
}

/// The page rectangle a body can change: itself, its shadows away from the
/// lantern, its light and its rings on the floor.
fn touches(body: &Body, lens: &Lens, lamp: [f32; 3]) -> Option<[f32; 4]> {
    let seen = lens.see(body.pos)?;
    let mut rect = {
        let r = body.r * seen.scale * 1.15 + 3.;
        let r = if body.matter == Matter::Ringed {
            r * 2.1
        } else {
            r
        };
        [
            seen.at[0] - r,
            seen.at[1] - r,
            seen.at[0] + r,
            seen.at[1] + r,
        ]
    };
    let mut add = |p: [f32; 3], r: f32| {
        if let Some(s) = lens.see(p) {
            let r = r * s.scale;
            rect = [
                rect[0].min(s.at[0] - r),
                rect[1].min(s.at[1] - r),
                rect[2].max(s.at[0] + r),
                rect[3].max(s.at[1] + r),
            ];
        }
    };
    // Its light reaches bodies as well as the floor. What is a light casts
    // no shadow.
    if body.reach > 0. {
        add(body.pos, body.r * body.reach);
    }
    if body.matter == Matter::Lamp {
        return Some(rect);
    }
    let foot = [body.pos[0], 0., body.pos[2]];
    add(foot, body.r * body.rake.max(2.9));
    // The room's soft shadow, down along the light it comes by (`key_dir`
    // in the shader).
    let key: [f32; 3] =
        std::array::from_fn(|i| lens.right[i] * -0.46 + lens.up[i] * 0.74 - lens.ahead[i] * 0.5);
    let len = key.iter().map(|x| x * x).sum::<f32>().sqrt();
    let down = body.pos[1] / (key[1] / len).max(0.2);
    add(
        std::array::from_fn(|i| body.pos[i] - key[i] / len * down),
        body.r * 1.2 + down * 0.34,
    );
    // The lantern's shadow: from the foot straight away from the light, as
    // far as the line over the body's top runs before it lands.
    let away = [body.pos[0] - lamp[0], body.pos[2] - lamp[2]];
    let from = (away[0] * away[0] + away[1] * away[1]).sqrt().max(1.);
    let top = body.pos[1] + body.r;
    let run = if lamp[1] > top + 1. {
        from * lamp[1] / (lamp[1] - top)
    } else {
        from * 3.
    };
    let run = run.max(from + body.r * 5.).min(from + body.r * 11.);
    let end = [
        lamp[0] + away[0] / from * run,
        0.,
        lamp[2] + away[1] / from * run,
    ];
    add(end, body.r * 2.9);
    Some(rect)
}

/// Write the bodies and the tiles of a `size` page into `out`.
pub fn pack(out: &Pixels, bodies: &[Body], lens: &Lens, size: [f32; 2], lamp: [f32; 3]) {
    let rows = TEXELS.div_ceil(WIDTH);
    let mut sheet = Sheet(vec![255; WIDTH * rows * 4]);

    // Farthest first: the shader paints over what it has.
    let mut order: Vec<(usize, f32)> = bodies
        .iter()
        .enumerate()
        .filter(|(_, b)| b.presence > 0.003 && b.r > 0.01)
        .map(|(i, b)| (i, lens.see(b.pos).map_or(0., |s| s.depth)))
        .filter(|(_, depth)| *depth > 0.)
        .collect();
    // More than there is room for: the smallest go, never a planet.
    if order.len() > MAX_BODIES {
        order.sort_by(|a, b| bodies[b.0].r.total_cmp(&bodies[a.0].r));
        order.truncate(MAX_BODIES);
    }
    order.sort_by(|a, b| b.1.total_cmp(&a.1));

    let tiles = TILES[0] * TILES[1];
    let mut lists = vec![[NONE; PER_TILE]; tiles];
    let mut counts = vec![0usize; tiles];
    // The smallest body in a full tile, by its radius: most that come after
    // are smaller still and need not look further.
    let mut floor = vec![0f32; tiles];
    let step = [
        size[0].max(1.) / TILES[0] as f32,
        size[1].max(1.) / TILES[1] as f32,
    ];
    for (slot, (index, _)) in order.iter().enumerate() {
        let b = &bodies[*index];
        let n = slot * STRIDE;
        sheet.number(n, b.pos[0]);
        sheet.number(n + 1, b.pos[1]);
        sheet.number(n + 2, b.pos[2]);
        sheet.number(n + 3, b.r);
        sheet.put(n + 4, [b.matter as u8, b.seed, byte(b.spin)]);
        sheet.put(n + 5, b.tint.map(byte));
        sheet.put(n + 6, b.second.map(byte));
        sheet.put(n + 7, b.glow.map(byte));
        sheet.put(
            n + 8,
            [byte(b.presence), byte(b.reach / 32.), byte(b.rake / 8.)],
        );
        // The kind in the low three bits, the brightness over them.
        let bright = (b.bright.clamp(0., 1.) * 31.).round() as u8;
        sheet.put(
            n + 9,
            [b.inlay as u8 | bright << 3, byte(b.laid), byte(b.spill)],
        );
        let Some(rect) = touches(b, lens, lamp) else {
            continue;
        };
        let lo = [
            (rect[0] / step[0]).floor().max(0.) as usize,
            (rect[1] / step[1]).floor().max(0.) as usize,
        ];
        if rect[2] < 0. || rect[3] < 0. {
            continue;
        }
        let hi = [
            ((rect[2] / step[0]) as usize).min(TILES[0] - 1),
            ((rect[3] / step[1]) as usize).min(TILES[1] - 1),
        ];
        for y in lo[1]..=hi[1] {
            for x in lo[0]..=hi[0] {
                let t = y * TILES[0] + x;
                let (list, count) = (&mut lists[t], &mut counts[t]);
                if *count == PER_TILE {
                    // Full: the smallest there gives way, or stays out.
                    if b.r <= floor[t] {
                        continue;
                    }
                    let size =
                        |slot: u8| order.get(slot as usize).map_or(0., |(i, _)| bodies[*i].r);
                    let least = (0..PER_TILE)
                        .min_by(|a, b| size(list[*a]).total_cmp(&size(list[*b])))
                        .unwrap_or(0);
                    floor[t] = size(list[least]);
                    if floor[t] < b.r {
                        list[least..].rotate_left(1);
                        list[PER_TILE - 1] = slot as u8;
                        floor[t] = 0.;
                    }
                } else {
                    list[*count] = slot as u8;
                    *count += 1;
                }
            }
        }
    }
    let base = MAX_BODIES * STRIDE;
    for (t, list) in lists.iter().enumerate() {
        let (threes, _) = list.as_chunks::<3>();
        for (i, three) in threes.iter().enumerate() {
            sheet.put(base + t * (PER_TILE / 3) + i, *three);
        }
    }
    // Each bearing's nearest inlay.
    let laid: Vec<(usize, f32)> = order
        .iter()
        .enumerate()
        .map(|(slot, (i, _))| (slot, &bodies[*i]))
        .filter(|(_, b)| b.inlay != Inlay::None)
        .map(|(slot, b)| {
            let far = b.pos[0].hypot(b.pos[2]).max(1.);
            let bearing = b.pos[2].atan2(b.pos[0]) - SWEEP * far.ln();
            (slot, bearing.rem_euclid(TAU))
        })
        .collect();
    for bin in 0..BEARINGS {
        let at = (bin as f32 + 0.5) / BEARINGS as f32 * TAU;
        // Both lie within one turn: the short way round is one or the other.
        let off = |a: f32| (a - at).abs().min(TAU - (a - at).abs());
        let slot = laid
            .iter()
            .min_by(|a, b| off(a.1).total_cmp(&off(b.1)))
            .map_or(NONE, |(slot, _)| *slot as u8);
        sheet.put(SPOKES + bin, [slot, 0, 0]);
    }
    out.set(WIDTH as u32, rows as u32, sheet.0);
}
