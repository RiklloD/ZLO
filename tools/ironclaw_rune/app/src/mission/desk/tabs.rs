//! Picking a place: five glyphs, the picked one named. One wash lies behind
//! the picked one and glides to the next.

use rune::{Cursor, El, Tx, el, row, text};
use zlo_client::mission::AttentionKind;

use super::Place;
use crate::design::motion;
use crate::mission::{optics, phrase};
use crate::state::State;

const H: f32 = 34.;
const GLYPH: f32 = 17.;
/// From the column's edge to the first glyph's button.
const INSET: f32 = 10.;
/// A button with only its glyph, at its widest and its narrowest.
const WIDEST: f32 = 40.;
const NARROWEST: f32 = 19.;
/// Beside the picked glyph and past its name.
const SIDE: f32 = 12.;
const BESIDE: f32 = 8.;

/// How wide the picked button is.
fn named(place: Place) -> f32 {
    let name = phrase::width(place.name(), &optics::word()).ceil();
    SIDE + GLYPH + BESIDE + name + SIDE + 2.
}

/// The key that goes to `place`, as its tooltip says it.
fn chord(place: Place) -> String {
    let n = Place::ALL.iter().position(|p| *p == place).unwrap_or(0) + 1;
    if cfg!(target_os = "macos") {
        format!("{}  ⌘{n}", place.name())
    } else {
        format!("{}  Ctrl+{n}", place.name())
    }
}

pub fn view(s: &State) -> El {
    let p = &s.palette;
    let picked = s.mission.desk.over.is_none().then(|| Place::of(s));
    let room = super::width(s) - 2. * INSET;
    let widest = picked.map_or(0., named);
    let bare = ((room - widest) / 4.).clamp(NARROWEST, WIDEST);
    let waits = {
        let asked = &s.mission.store.map.attention;
        asked.iter().any(|a| a.kind != AttentionKind::Broken)
    };
    let mut at = 0.;
    let mut wash = None;
    let mut line = row().key("mc-desk-tabs").w_full().h(H);
    for place in Place::ALL {
        let on = picked == Some(place);
        let w = if on { widest } else { bare };
        if on {
            wash = Some(
                el().key("mc-desk-wash")
                    .pin(Some(at), Some(0.), None, None)
                    .size(w, H)
                    .radius(H / 2.)
                    .fill(optics::wash_hover(p))
                    .inert()
                    .a11y_hidden()
                    .motion(motion::pill())
                    .transition(rune::Transition::opacity()),
            );
        }
        at += w;
        let mut glyph = el()
            .key(format!("mc-desk-glyph-{}", place.id()))
            .size(GLYPH, GLYPH)
            .motion(motion::pill())
            .child(
                rune::icon(place.glyph(), GLYPH)
                    .color(if on { p.text } else { p.text_muted })
                    .group_color(p.text),
            );
        if place == Place::Activity && waits && !on {
            // Lime, as everywhere: something waits on the person.
            glyph = glyph.child(
                el().key("mc-desk-waits")
                    .pin(None, Some(-2.), Some(-3.), None)
                    .size(6., 6.)
                    .radius(3.)
                    .fill(optics::orange(p))
                    .transition(motion::glyph_pop()),
            );
        }
        let mut tab = row()
            .key(format!("mc-desk-{}", place.id()))
            .w(w)
            .h(H)
            .pl(if on { SIDE } else { (w - GLYPH) / 2. })
            .gap(BESIDE)
            .center_y()
            .radius(H / 2.)
            .motion(motion::pill())
            .hover_group()
            .press_scale(motion::press())
            .role("button")
            .cursor(Cursor::Pointer)
            .label(place.name())
            .help(chord(place))
            .on_press(move |s: &mut State, tx: &mut Tx| {
                motion::tick(tx);
                super::pick(s, place, tx);
            })
            .child(glyph);
        if on {
            tab = tab.child(
                text(place.name())
                    .key(format!("mc-desk-name-{}", place.id()))
                    .font(optics::word())
                    .color(p.text)
                    // It fades in where it settles; the one before it is
                    // gone at once, before the next glyph glides over it.
                    .transition(
                        rune::Transition::opacity()
                            .springs(rune::SpringPair::new(motion::pill(), rune::Spring::NONE)),
                    ),
            );
        }
        line = line.child(tab);
    }
    // The wash first: the glyphs stand on it.
    let mut all = el().w_full().h(H);
    if let Some(wash) = wash {
        all = all.child(wash);
    }
    el().w_full().px(INSET).pt(4.).child(all.child(line))
}
