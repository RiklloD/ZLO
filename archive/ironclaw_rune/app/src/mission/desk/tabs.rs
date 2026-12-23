//! Picking a place: five glyphs that keep their places, and the picked one's
//! name at the row's end. One wash lies behind the picked glyph and glides to
//! the next.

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
/// A button, at its widest and at the narrowest that leaves room for a name.
const WIDEST: f32 = 40.;
const NARROWEST: f32 = 30.;
/// Between the last glyph and the name.
const BESIDE: f32 = 14.;

/// How wide each glyph's button is, and whether the picked one is named
/// beside them. The room for a name is the longest one's, so nothing moves
/// from one place to the next: a glyph is where the hand last found it.
fn slots(room: f32) -> (f32, bool) {
    let name = |place: &Place| phrase::width(place.name(), &optics::word()).ceil() + 1.;
    let longest = Place::ALL.iter().map(name).fold(0., f32::max);
    let n = Place::ALL.len() as f32;
    let beside = (room - longest - BESIDE) / n;
    if beside >= NARROWEST {
        (beside.min(WIDEST).floor(), true)
    } else {
        ((room / n).min(WIDEST).floor(), false)
    }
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
    let (w, named) = slots(super::width(s) - 2. * INSET);
    let waits = {
        let asked = &s.mission.store.map.attention;
        asked.iter().any(|a| a.kind != AttentionKind::Broken)
    };
    let mut wash = None;
    let mut line = row().key("mc-desk-tabs").w_full().h(H);
    for (n, place) in Place::ALL.into_iter().enumerate() {
        let on = picked == Some(place);
        if on {
            wash = Some(
                el().key("mc-desk-wash")
                    .pin(Some(n as f32 * w), Some(0.), None, None)
                    .size(w, H)
                    .radius(H / 2.)
                    .fill(optics::wash_hover(p))
                    .inert()
                    .a11y_hidden()
                    .motion(motion::pill())
                    .transition(rune::Transition::opacity()),
            );
        }
        let mut glyph = el()
            .key(format!("mc-desk-glyph-{}", place.id()))
            .size(GLYPH, GLYPH)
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
        line = line.child(
            row()
                .key(format!("mc-desk-{}", place.id()))
                .w(w)
                .h(H)
                .center()
                .radius(H / 2.)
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
                .child(glyph),
        );
    }
    if let Some(place) = picked.filter(|_| named) {
        line = line.child(
            row()
                .key(format!("mc-desk-name-{}", place.id()))
                .grow(1.)
                .h(H)
                .justify_end()
                .center_y()
                // Its end is the edge everything under it keeps to.
                .pr(super::parts::GUTTER - INSET)
                .inert()
                .a11y_hidden()
                .transition(
                    rune::Transition::opacity()
                        .springs(rune::SpringPair::new(motion::pill(), rune::Spring::NONE)),
                )
                .child(text(place.name()).font(optics::word()).color(p.text_muted)),
        );
    }
    // The wash first: the glyphs stand on it.
    let mut all = el().w_full().h(H);
    if let Some(wash) = wash {
        all = all.child(wash);
    }
    el().w_full().px(INSET).pt(4.).child(all.child(line))
}
