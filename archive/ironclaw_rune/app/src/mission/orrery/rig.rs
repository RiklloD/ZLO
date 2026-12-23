//! What moves the garden: one camera on one continuous flight, and every
//! body on its own spring. [`Rig::frame`] steps it all, writes the scene and
//! the places of the names and the pressable discs, and never touches the
//! view: a flight is `Live` values from the first frame to the last.
//!
//! **Depth** is the one axis of travel. 0 is the whole garden, 1 a planet
//! with its moons, 2 one moon with its pebbles. A scroll pulls on it
//! directly, a press sends it, and in between it rests on whole numbers.

use std::cell::Cell;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::f32::consts::FRAC_PI_2;

use rune::{Color, Live, LiveShape};

use super::super::model::NodeId;
use super::super::sky::{Pebble, Planet, Sign};
use super::dawn::Dawn;
use super::glide::Glide;
use super::scene::Scene;

/// The lens: long enough that a planet at the edge stays round, short
/// enough that the far side of the garden reads as far.
pub(super) const FOCAL: f32 = 1600.;
/// Seconds a flight takes to all but arrive.
pub(super) const FLIGHT: f32 = 0.62;
pub(super) const TURN: f32 = 0.7;
pub(super) const SETTLE: f32 = 0.5;
/// How far behind an opened moon its planet stands, in radians: at the
/// least, and where the stage is too narrow for it beside the moon.
pub(super) const BEHIND: f32 = 0.8;
pub(super) const BEHIND_MOST: f32 = 1.2;
/// And a thing to rise under the pointer.
pub(super) const HOLD: f32 = 0.34;
pub(super) const WAKE: f32 = 0.9;
/// A pull that has rested this long lets go.
pub(super) const LET_GO: f64 = 0.12;
/// Where Nova's lantern stands, and its radius.
pub(super) const LAMP_Y: f32 = 118.;
pub(super) const LAMP_R: f32 = 43.;
/// The ring in the floor under her that every inlay starts from, as the
/// shader draws it.
pub(super) const START_RING: f32 = 58.;
/// The most the camera tips over the garden, and the least.
pub(super) const TILT: [f32; 2] = [0.34, 1.05];
/// How a planet stands against the line to Nova once entered: the lantern
/// hangs behind it, over its shoulder.
pub(super) const SHOULDER: f32 = -0.5;
/// The box a name is written in, and a pressable disc before its scale.
pub const NAME_W: f32 = 230.;
/// What a planet's name is cut to where there is no room for more.
pub(super) const SHORT_W: f32 = 96.;
/// The most a pebble's name takes: more would run off a narrow stage.
pub const PEBBLE_W: f32 = 176.;
pub const DISC: f32 = 48.;

/// What the frame is told about the page.
pub struct Look<'a> {
    pub size: [f32; 2],
    /// What the panels and Nova's words leave: left, top, right, bottom.
    pub stage: [f32; 4],
    pub focus: Option<&'a str>,
    pub selected: Option<&'a NodeId>,
    pub hover: Option<&'a NodeId>,
    /// The section the garden is narrowed to hides the rest.
    pub hidden: &'a dyn Fn(&Planet) -> bool,
    /// A project being settled: it is drawn into its planet.
    pub leaving: Option<&'a str>,
    /// Whom Nova attends to, and whether it is thinking.
    pub attends: Option<&'a str>,
    pub thinking: bool,
    /// What is at work may move by itself.
    pub ambient: bool,
    pub light: bool,
    pub ground: Color,
    /// Lines between bodies: plain, asking, broken.
    pub lines: [Color; 3],
}

/// A name's and a disc's places, bound by the view once and written every
/// frame.
pub struct Tag {
    pub name: Live<[f32; 2]>,
    pub name_k: Live<f32>,
    pub ink: Live<f32>,
    pub disc: Live<[f32; 2]>,
    pub disc_k: Live<f32>,
    /// Whether a moon's name is on its left.
    pub left: bool,
    /// Where a planet's name is: 0 under it, 1 over it, 3 under the moons
    /// that go close round it, the others beside it; from `SHORTER` on the
    /// same, cut shorter.
    pub(super) spot: usize,
    pub(super) fade: Glide,
    pub(super) met: bool,
    /// The side the view last built its name on, if it built one.
    drawn_left: Cell<Option<bool>>,
    /// How wide its name may be before it leaves the stage, and how wide
    /// the view last built it.
    pub(super) room: f32,
    /// How wide a planet's name may be where it is whole.
    pub(super) wide: f32,
    drawn_room: Cell<f32>,
    /// Something wore it this frame.
    pub(super) worn: bool,
}

impl Tag {
    /// Which side its name is on, for the view that builds it.
    pub fn side(&self) -> bool {
        self.drawn_left.set(Some(self.left));
        self.left
    }

    /// How wide its name may be, for the view that builds it.
    pub fn room(&self) -> f32 {
        self.drawn_room.set(self.room);
        self.room
    }

    /// Its name comes into sight on another side, or with another room, than
    /// it was built for.
    pub(super) fn turned(&self) -> bool {
        let built = self.drawn_left.get();
        self.fade.to > 0.
            && built.is_some_and(|l| l != self.left || self.drawn_room.get() != self.room)
    }

    /// What is not to be seen takes no press either.
    pub(super) fn no_disc(&self) {
        self.disc.snap([-400., -400.]);
    }

    pub(super) fn place_disc(&self, at: [f32; 2], r: f32) {
        self.disc.snap([at[0] - DISC / 2., at[1] - DISC / 2.]);
        self.disc_k.snap((2. * r / DISC).max(0.05));
    }
}

impl Default for Tag {
    fn default() -> Self {
        Self {
            name: Live::new([0., 0.]),
            name_k: Live::new(1.),
            ink: Live::new(0.),
            disc: Live::new([-200., -200.]),
            disc_k: Live::new(1.),
            left: false,
            spot: 0,
            fade: Glide::default(),
            met: false,
            drawn_left: Cell::default(),
            room: NAME_W,
            wide: NAME_W,
            drawn_room: Cell::new(NAME_W),
            worn: false,
        }
    }
}

pub(super) struct Globe {
    pub(super) angle: Glide,
    pub(super) orbit: Glide,
    pub(super) r: Glide,
    pub(super) show: Glide,
    /// How far it keeps its place: 0 once it has made way for the entered
    /// planet.
    pub(super) stays: Glide,
    /// How much of it this frame draws.
    pub(super) seen: f32,
    /// How far its moons have come out: 1 once it is entered.
    pub(super) open: Glide,
    /// The swell of something landing on it.
    pub(super) hit: Glide,
    /// The pointer is on it: it rises off the sand.
    pub(super) held: Glide,
}

pub(super) struct Satellite {
    pub(super) home: String,
    pub(super) angle: Glide,
    pub(super) ring: Glide,
    pub(super) show: Glide,
    pub(super) lit: Glide,
    pub(super) chosen: Glide,
    pub(super) held: Glide,
    pub(super) sign: Sign,
    pub(super) parked: bool,
    /// On a computer that is away: a pale one, that says nothing new.
    pub(super) away: bool,
    pub(super) letters: usize,
    pub(super) pebbles: Vec<Pebble>,
}

/// A light between Nova and a planet: the words just sent on their way
/// there, or a report on its way back.
pub(super) struct Spark {
    pub(super) planet: String,
    pub(super) back: bool,
    pub(super) t: f32,
}

pub struct Rig {
    pub(super) scene: Scene,
    pub(super) clock: Option<f64>,
    /// The next frame lands everything: the first one, a resize, a still.
    pub(super) snap: bool,
    /// Lit already; if not, the next frame starts from the dark.
    pub(super) woken: bool,
    /// The opening, while it plays.
    pub(super) dawn: Option<Dawn>,
    pub(super) yaw: Glide,
    /// The hand has just left it: seconds since, until it has settled.
    pub(super) loose: Option<f32>,
    pub(super) tilt: Glide,
    pub(super) sway: [Glide; 2],
    pub(super) depth: Glide,
    pub(super) pulled: Option<f64>,
    /// The level the pull began at.
    pub(super) pulled_from: f32,
    pub(super) stage: [Glide; 4],
    /// The planet depth 1 stands at, and where the camera has it.
    pub(super) entered: Option<String>,
    /// The next frame takes that planet's place as it is, with no flight.
    pub(super) meet_anchor: bool,
    pub(super) anchor: [Glide; 4],
    pub(super) heading: Glide,
    /// The entered planet's ring, turned by hand.
    pub(super) ring: Glide,
    pub(super) chosen: Option<String>,
    /// How near the camera stands to a planet, and how far it tips over it.
    pub(super) close: [Glide; 2],
    pub(super) aim: [Glide; 3],
    /// How far the camera circles an opened moon, so its planet stands
    /// aside.
    pub(super) swing: Glide,
    pub(super) meet_aim: bool,
    /// What each planet wears, learned with the sky: its hue, glaze and the
    /// length of its name.
    pub(super) hues: HashMap<String, (f32, f32)>,
    pub(super) dials: HashMap<String, usize>,
    pub(super) letters: HashMap<String, (usize, usize)>,
    pub(super) signs: HashMap<String, Sign>,
    /// How many moons it has.
    pub(super) crowd: HashMap<String, usize>,
    pub(super) globes: BTreeMap<String, Globe>,
    pub(super) moons: BTreeMap<String, Satellite>,
    pub(super) tags: HashMap<NodeId, Tag>,
    pub lamp: Tag,
    pub(super) links: LiveShape,
    pub(super) flare: Glide,
    /// How far the lantern has been lit: 0 when the page opens.
    pub(super) wake: Glide,
    pub(super) sparks: Vec<Spark>,
    pub(super) drift: f32,
    pub(super) ripple: Glide,
    pub(super) phase: f32,
    /// How far the light on the inlays has run.
    pub(super) flow: f32,
    /// How far the planets have turned about themselves.
    pub(super) spin: f32,
    pub(super) beam: Glide,
    pub(super) beam_at: Glide,
    /// The planet nearest the person: what a scroll goes into.
    pub(super) front: Option<String>,
}

impl Default for Rig {
    fn default() -> Self {
        Self {
            scene: Scene::default(),
            clock: None,
            snap: true,
            woken: true,
            dawn: None,
            yaw: Glide::at(0.),
            loose: None,
            tilt: Glide::default(),
            sway: Default::default(),
            depth: Glide::default(),
            pulled: None,
            pulled_from: 0.,
            stage: Default::default(),
            entered: None,
            meet_anchor: true,
            anchor: Default::default(),
            heading: Glide::default(),
            ring: Glide::default(),
            chosen: None,
            close: [Glide::at(2.), Glide::at(0.47)],
            aim: Default::default(),
            swing: Glide::default(),
            meet_aim: true,
            hues: HashMap::new(),
            dials: HashMap::new(),
            letters: HashMap::new(),
            signs: HashMap::new(),
            crowd: HashMap::new(),
            globes: BTreeMap::new(),
            moons: BTreeMap::new(),
            tags: HashMap::new(),
            lamp: Tag::default(),
            links: LiveShape::default(),
            flare: Glide::default(),
            wake: Glide::at(1.),
            sparks: Vec::new(),
            drift: 0.,
            ripple: Glide::default(),
            phase: 0.,
            flow: 0.35,
            spin: 0.,
            beam: Glide::default(),
            beam_at: Glide::default(),
            front: None,
        }
    }
}

/// What a frame did.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Stepped {
    /// Something still moves: ask for the next frame.
    pub moving: bool,
    /// A name changed sides: the view must be built.
    pub rebuild: bool,
}

impl Rig {
    pub fn view(&self) -> rune::El {
        self.scene.view()
    }

    /// Land everything on the next frame.
    pub fn still(&mut self) {
        self.snap = true;
    }

    /// The page opens: everything stands in its place, and the lantern is
    /// lit.
    pub fn light_up(&mut self) {
        self.snap = true;
        self.woken = false;
    }

    /// The app opens: from the dark, the lantern first (`dawn.rs`).
    pub fn first_light(&mut self) {
        self.snap = true;
        self.woken = true;
        self.wake = Glide::at(1.);
        self.dawn = Some(Dawn::default());
    }

    /// Nobody wants to see it move: the opening is where it goes to.
    pub fn hurry_dawn(&mut self) {
        if let Some(dawn) = &mut self.dawn {
            dawn.hurry();
        }
    }

    /// The opening plays.
    pub fn opening(&self) -> bool {
        self.dawn.is_some()
    }

    /// The opening plays, and it is too early for words.
    pub fn hushed(&self) -> bool {
        self.dawn.is_some_and(|d| d.hushed())
    }

    pub fn tag(&self, id: &NodeId) -> Option<&Tag> {
        self.tags.get(id)
    }

    /// A new sky: remember what each planet wears. `of` says its hue, how
    /// much of it, and how many letters wide the words under it are.
    pub fn wear(&mut self, planets: &[Planet], of: impl Fn(&Planet) -> (f32, f32, usize)) {
        for p in planets {
            let (hue, much, said) = of(p);
            self.hues.insert(p.profile_id.clone(), (hue, much));
            self.dials.insert(p.profile_id.clone(), p.dial);
            self.letters.insert(p.profile_id.clone(), (p.letters, said));
            self.signs.insert(p.profile_id.clone(), p.tally.sign());
            self.crowd.insert(p.profile_id.clone(), p.moons.len());
        }
    }

    /// Have a tag for every id the view is about to draw, and for no other:
    /// a day of work comes and goes, and every frame walks them all.
    pub fn tagged(&mut self, ids: impl Iterator<Item = NodeId>) {
        let ids: HashSet<NodeId> = ids.collect();
        self.tags.retain(|id, _| ids.contains(id));
        for id in ids {
            self.tags.entry(id).or_default();
        }
    }

    /// The planet a scroll in would enter now.
    pub fn front(&self) -> Option<&str> {
        self.front.as_deref()
    }

    /// The planet whose moons are out (or were last).
    pub fn entered(&self) -> Option<&str> {
        self.entered.as_deref()
    }

    /// The links between the entered planet, its moons and their pebbles.
    pub fn links(&self) -> &LiveShape {
        &self.links
    }

    /// Pull the camera in (or out) by hand. `towards` is the planet it goes
    /// to when it leaves the overview. `true` when that planet is another
    /// than before: the view then has other names to draw.
    pub fn pull(&mut self, by: f32, towards: Option<&str>, clock: f64) -> bool {
        if self.pulled.is_none() {
            self.pulled_from = self.depth.to.round();
        }
        let mut turned = false;
        if self.pulled_from < 0.5
            && self.depth.x < 0.04
            && let Some(id) = towards
            && self.entered.as_deref() != Some(id)
        {
            self.entered = Some(id.to_string());
            self.meet_anchor = true;
            self.ring = Glide::default();
            turned = true;
        }
        // An empty garden has nowhere to go in to.
        if self.entered.is_none() && by > 0. {
            return turned;
        }
        // One level a pull, and a moon is only entered by opening it. Past
        // either end the pull gives less and less.
        let lo = (self.pulled_from - 1.).max(0.);
        let hi = self.pulled_from.max(1.);
        let past = (self.depth.x - hi).max(lo - self.depth.x).max(0.);
        self.depth.x += by * (1. - past * 5.).max(0.04);
        self.depth.v = 0.;
        self.depth.to = self.depth.x;
        self.pulled = Some(clock);
        turned
    }

    /// The hand let go (`now`), or its pull has rested: the level the
    /// camera goes on to.
    pub fn released(&mut self, clock: f64, now: bool) -> Option<u8> {
        let at = self.pulled?;
        if !now && clock - at <= LET_GO {
            return None;
        }
        self.pulled = None;
        let moved = self.depth.x - self.pulled_from;
        let level = if moved.abs() > 0.12 {
            self.pulled_from + moved.signum()
        } else {
            self.pulled_from
        };
        self.depth.to = level;
        Some(level.clamp(0., self.pulled_from.max(1.)) as u8)
    }

    /// Something else decided where the camera goes: forget the pull. `true`
    /// when there was one.
    pub fn drop_pull(&mut self) -> bool {
        self.pulled.take().is_some()
    }

    /// Circle the garden (or turn the entered planet's ring), and tip it.
    pub fn circle(&mut self, dyaw: f32, dtilt: f32, eased: bool) {
        let ring = self.depth.to > 0.5;
        let g = if ring { &mut self.ring } else { &mut self.yaw };
        g.to += dyaw;
        if !eased {
            g.x += dyaw;
            g.v = 0.;
        }
        self.tilt.to = (self.tilt.to + dtilt).clamp(-0.22, 0.5);
        if !eased {
            self.tilt.x = self.tilt.to;
        }
    }

    /// Tip the camera while a drag lasts, from where the drag found it.
    pub fn tip(&mut self, by: f32) {
        self.tilt.to = by.clamp(-0.3, 0.34);
    }

    /// A drag let go while moving: it coasts, and stands up straight again.
    pub fn coast(&mut self, speed: f32) {
        let ring = self.depth.to > 0.5;
        let g = if ring { &mut self.ring } else { &mut self.yaw };
        g.to += speed * 0.22;
        self.tilt.to = 0.;
        self.let_go();
    }

    /// Nobody turns the garden any more: it comes to rest where the lantern
    /// hides no planet.
    pub fn let_go(&mut self) {
        self.loose = Some(0.);
    }

    /// Bring the planet at `angle` to the front.
    pub fn face(&mut self, angle: f32) {
        self.yaw.turn_to(FRAC_PI_2 - angle);
        self.let_go();
    }

    /// The pointer leans the camera a hair, so depth is felt at rest.
    pub fn sway(&mut self, x: f32, y: f32) {
        self.sway[0].to = -x * 0.035;
        self.sway[1].to = y * 0.02;
    }

    /// Words fly from Nova to a planet.
    pub fn spark(&mut self, profile_id: &str) {
        self.sparks.push(Spark {
            planet: profile_id.to_string(),
            back: false,
            t: 0.,
        });
    }

    /// A planet reports: a light goes back to Nova. One at a time from each.
    pub fn report(&mut self, profile_id: &str) {
        if self.sparks.len() < 6 && !self.sparks.iter().any(|s| s.planet == profile_id) {
            self.sparks.push(Spark {
                planet: profile_id.to_string(),
                back: true,
                t: 0.,
            });
        }
    }

    /// Something landed on a planet: it swells for a moment.
    pub fn hit(&mut self, profile_id: &str) {
        if let Some(globe) = self.globes.get_mut(profile_id) {
            globe.hit.v = 9.;
        }
    }
}
