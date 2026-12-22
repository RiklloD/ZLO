//! The window's own frame on Linux. There the window opens without the
//! system's title bar: the app runs to its edges, as it does under macOS's
//! transparent one, and draws what that bar would have held where macOS
//! has its traffic lights, so every screen is laid out once. This module is
//! those three buttons, the edges the window is resized by, and its round
//! corners.

use rune::{Cursor, Cx, El, ResizeEdge, Tx, WindowOptions, el, icon, row};

use crate::icons;
use crate::state::State;

/// Whether the app draws the window's frame itself.
pub const OWN: bool = cfg!(target_os = "linux");

/// The corners of a window that fills neither the screen nor half of it.
const CORNER: f32 = 12.;
/// How far in from an edge a press resizes the window, and at a corner.
const EDGE: f32 = 4.;
const EDGE_CORNER: f32 = 12.;
/// A button's sign, the room it is pressed in, and where the first one
/// starts: macOS's sizes, so both look alike.
const DOT: f32 = 12.;
const REACH: f32 = 20.;
const FROM: f32 = 12.;

/// The window's options: without the system's frame when the app draws one.
/// Its round corners need a window that can be seen through.
pub fn options(translucent: bool) -> WindowOptions {
    let options = WindowOptions::default();
    if OWN {
        options.borderless(true).transparent(true)
    } else {
        options.transparent(translucent)
    }
}

/// `app` in the window's frame.
pub fn around(s: &State, cx: &Cx<State>, app: El) -> El {
    if !OWN {
        return app;
    }
    let full = cx.is_full_screen();
    if !full && !rune::is_headless() {
        crate::window_state::drawn(cx.window_size(), cx.is_maximized());
    }
    let fills = full || cx.is_maximized();
    let tiled = cx.tiled_edges().is_some_and(|edges| edges.any());
    let mut frame = el().key("window-frame").w_full().h_full().child(app);
    if !fills && !tiled {
        // No shadow falls from such a window: a hairline holds it off what
        // is behind it.
        let line = el()
            .key("window-line")
            .pin(Some(0.), Some(0.), Some(0.), Some(0.))
            .raise()
            .inert()
            .radius(CORNER)
            .border(1., s.palette.text.alpha(0.12));
        frame = frame.clip_rounded(CORNER).child(line);
    }
    if !full {
        frame = frame.child(buttons(s));
    }
    if !fills {
        frame = frame.children(edges());
    }
    frame
}

/// Close, minimise, maximise: quiet dots that say what they are when the
/// pointer is near.
fn buttons(s: &State) -> El {
    let p = &s.palette;
    let here = crate::workspace::window_active(s);
    let button = |key: &str, name: &str, sign: &'static rune::Icon, act: fn(&mut Tx)| {
        el().key(format!("window-{key}"))
            .size(REACH, crate::design::TITLEBAR_HEIGHT)
            .center()
            .role("button")
            .label(name.to_string())
            .cursor(Cursor::Pointer)
            .no_window_drag()
            .on_press(move |_: &mut State, tx: &mut Tx| act(tx))
            .child(
                el().size(DOT, DOT)
                    .radius(DOT / 2.)
                    .center()
                    .fill(p.text.alpha(if here { 0.2 } else { 0.1 }))
                    .hover_fill(p.text.alpha(0.42))
                    .child(icon(sign, 8.).color(p.bg).group_opacity(0., 1.)),
            )
    };
    row()
        .key("window-buttons")
        .pin(Some(FROM), Some(0.), None, None)
        .raise()
        .hover_group()
        .role("group")
        .label("Window")
        .child(button("close", "Close", &icons::CLOSE, Tx::close_window))
        .child(button("minimise", "Minimise", &icons::MINUS, Tx::minimize))
        .child(button(
            "maximise",
            "Maximise",
            &icons::MAXIMIZE,
            Tx::toggle_maximized,
        ))
}

/// The edges and corners the window is resized by.
fn edges() -> impl Iterator<Item = El> {
    use ResizeEdge::*;
    let sides = [
        (North, [Some(0.), Some(0.), Some(0.), None]),
        (South, [Some(0.), None, Some(0.), Some(0.)]),
        (West, [Some(0.), Some(0.), None, Some(0.)]),
        (East, [None, Some(0.), Some(0.), Some(0.)]),
        (NorthWest, [Some(0.), Some(0.), None, None]),
        (NorthEast, [None, Some(0.), Some(0.), None]),
        (SouthWest, [Some(0.), None, None, Some(0.)]),
        (SouthEast, [None, None, Some(0.), Some(0.)]),
    ];
    sides.into_iter().map(|(edge, [left, top, right, bottom])| {
        let grip = el()
            .key(format!("window-edge-{edge:?}"))
            .pin(left, top, right, bottom)
            .raise()
            .a11y_hidden()
            .window_resize(edge);
        match edge {
            North | South => grip.h(EDGE),
            West | East => grip.w(EDGE),
            _ => grip.size(EDGE_CORNER, EDGE_CORNER),
        }
    })
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use rune::{App, AppSpec, Env, Runtime};

    use super::*;
    use crate::mission::desk::{Place, scenes};

    const SIZE: (f32, f32) = (1280., 800.);

    fn window() -> Runtime<State> {
        let app = App::new(AppSpec::<State>::new(
            "window",
            SIZE,
            || unreachable!("the test builds the state itself"),
            crate::view,
        ));
        let mut s = State::new(crate::jobs::Rt::new(app.handle()));
        scenes::day(&mut s, Place::Activity);
        let mut rt = app
            .init(move || s)
            .headless_runtime(SIZE, Env::new(true, 1.));
        rt.frame(0.);
        rt
    }

    fn rect(rt: &Runtime<State>, key: &str) -> Option<[f32; 4]> {
        let all = rt.elements();
        let found = all
            .iter()
            .find(|e| e.key.as_deref() == Some(key) && !e.exiting);
        found.map(|e| e.rect)
    }

    #[test]
    fn its_buttons_stand_clear_of_the_sidebars_own() {
        let rt = window();
        let [x, y, w, h] = rect(&rt, "window-buttons").expect("the window's buttons");
        let [toggle, ty, _, th] = rect(&rt, "sidebar-toggle").expect("the sidebar's button");
        assert!(x >= 8. && x + w < toggle, "{} then {toggle}", x + w);
        assert!((y + h / 2. - (ty + th / 2.)).abs() < 1.5, "on one line");
    }

    #[test]
    fn it_is_resized_by_its_edges_unless_it_fills_the_screen() {
        let mut rt = window();
        for (x, y, edge) in [
            (1., 400., ResizeEdge::West),
            (1279., 400., ResizeEdge::East),
            (640., 799., ResizeEdge::South),
            (1276., 796., ResizeEdge::SouthEast),
        ] {
            rt.pointer_down(x, y);
            assert_eq!(rt.take_resize_action(), Some(edge));
            rt.pointer_up(x, y);
        }
        rt.pointer_down(640., 400.);
        assert_eq!(rt.take_resize_action(), None);
        rt.pointer_up(640., 400.);

        rt.set_maximized(true);
        rt.frame(1. / 60.);
        assert!(rect(&rt, "window-edge-West").is_none());
        assert!(rect(&rt, "window-line").is_none(), "square to the edges");
        assert!(rect(&rt, "window-buttons").is_some());
    }
}
