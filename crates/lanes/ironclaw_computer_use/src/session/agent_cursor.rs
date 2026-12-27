//! The agent's cursor for an engine of the generic dialect. Such an engine
//! names no windows, so the viewer shows one synthetic window per session
//! fed from its screenshots; after an acting call, an engine that offers
//! `get_agent_cursor_state` (a read-only tool) is asked once where its
//! cursor is, and the answer becomes the viewer's pointer on that picture,
//! as the cursor observation file does for Open Computer Use. Bounded and
//! best effort: a slow, failed or empty answer only leaves the pointer
//! where it was.

use std::time::Duration;

use serde_json::{Value, json};

use crate::engine::Engine;
use crate::stdio::StdioServer;

/// The engine's read-only cursor query (Cua Driver's name for it).
const CURSOR_TOOL: &str = "get_agent_cursor_state";
/// How long the cursor query may take; past it the pointer stays put.
const PROBE_TIMEOUT: Duration = Duration::from_millis(800);

/// A region of the screen: x, y, width, height in top-left screen points.
pub(super) type Region = (f64, f64, f64, f64);

/// The engine offers the cursor query, and it only reads.
pub(super) fn offers_cursor(engine: &Engine) -> bool {
    engine
        .tool(CURSOR_TOOL)
        .is_some_and(|spec| spec.reads_only())
}

/// What a generic call's screenshot shows, from its arguments: the window
/// it names (`window_id`), else the main display for a whole-desktop
/// capture. `None` when that cannot be told. Cheap; [`Picture::region`]
/// asks the window server.
pub(super) fn picture(tool: &str, arguments: &Value) -> Option<Picture> {
    let window_id = arguments
        .get("window_id")
        .and_then(Value::as_u64)
        .and_then(|id| u32::try_from(id).ok());
    match window_id {
        Some(window_id) => Some(Picture::Window(window_id)),
        None if tool == "get_desktop_state" => Some(Picture::MainDisplay),
        None => None,
    }
}

/// The subject of a generic call's screenshot.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Picture {
    Window(u32),
    MainDisplay,
}

impl Picture {
    /// Where it is on screen now. Blocking (it lists every window through
    /// CoreGraphics): call it off the async threads.
    pub(super) fn region(self) -> Option<Region> {
        match self {
            Self::Window(window_id) => crate::windows::window_bounds(window_id),
            Self::MainDisplay => crate::windows::main_display_bounds(),
        }
    }
}

/// The pointer kind the viewer draws for a generic acting tool; a batch
/// (`run_steps`) draws as its last step.
pub(super) fn pointer_kind(tool: &str, arguments: &Value) -> &'static str {
    let last_step = || {
        let step = arguments.get("steps")?.as_array()?.last()?;
        Some((
            step.get("tool")?.as_str()?,
            step.get("args").unwrap_or(&Value::Null),
        ))
    };
    let (tool, arguments) = match tool {
        "run_steps" => last_step().unwrap_or((tool, arguments)),
        _ => (tool, arguments),
    };
    match tool {
        "click" => click_kind(arguments),
        "double_click" => "double_click",
        "right_click" => "right_click",
        "drag" => "drag",
        "scroll" => "scroll",
        "type_text" | "press_key" | "hotkey" | "set_value" => "focus",
        _ => "move",
    }
}

/// Cua Driver from 0.82 has one `click` tool: `button` and `count` say which
/// click it is. Earlier versions also had `double_click` and `right_click`.
fn click_kind(arguments: &Value) -> &'static str {
    if arguments.get("button").and_then(Value::as_str) == Some("right") {
        return "right_click";
    }
    match arguments.get("count").and_then(Value::as_u64) {
        Some(2..) => "double_click",
        _ => "click",
    }
}

/// The engine session the acting call named (`session`, a public label
/// the engine's guide asks the model to repeat on every call): its cursor is
/// that session's, not the process's implicit one. `None` when it named none.
pub(super) fn session_label(arguments: &Value) -> Option<String> {
    arguments
        .get("session")
        .and_then(Value::as_str)
        .filter(|label| !label.is_empty())
        .map(str::to_string)
}

/// The cursor query's arguments: the acting call's session label, if any
/// (without one the engine answers for the process's implicit session).
fn query(session: Option<&str>) -> Value {
    match session {
        Some(label) => json!({"session": label}),
        None => json!({}),
    }
}

/// Ask the engine where engine session `session`'s cursor is:
/// `structuredContent.position` of the cursor query, in screen points
/// (top-left). `None` on any failure; the process stays usable (a late
/// answer carries an id no later request waits for).
pub(super) async fn probe(server: &mut StdioServer, session: Option<&str>) -> Option<(f64, f64)> {
    let result = server
        .request(
            "tools/call",
            json!({"name": CURSOR_TOOL, "arguments": query(session)}),
            PROBE_TIMEOUT,
        )
        .await
        .map_err(|error| tracing::debug!(%error, "computer-use cursor query failed"))
        .ok()?; // silent-ok: best effort, traced above
    position(&result)
}

/// The cursor position in a cursor query's result.
fn position(result: &Value) -> Option<(f64, f64)> {
    if result.get("isError").and_then(Value::as_bool) == Some(true) {
        return None;
    }
    let point = result.get("structuredContent")?.get("position")?;
    let (x, y) = (point.get("x")?.as_f64()?, point.get("y")?.as_f64()?);
    (x.is_finite() && y.is_finite()).then_some((x, y))
}

/// `point` as fractions of `region`, when it lies on (or just beside) it.
pub(super) fn fraction(region: Region, point: (f64, f64)) -> Option<(f64, f64)> {
    let (x0, y0, width, height) = region;
    if width <= 0.0 || height <= 0.0 {
        return None;
    }
    let (fx, fy) = ((point.0 - x0) / width, (point.1 - y0) / height);
    ((-0.05..=1.05).contains(&fx) && (-0.05..=1.05).contains(&fy)).then_some((fx, fy))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What Cua Driver 0.70.6 answered after a background pixel click at
    /// (40, 120) in a 2x screenshot of Calculator's window at (268, 409):
    /// the window's origin plus the click in points (trimmed of theme and
    /// motion settings).
    #[test]
    fn reads_the_position_of_a_cua_cursor_answer() {
        let answer = json!({
            "content": [{"type": "text", "text": "Agent cursor state for session 'calc'."}],
            "structuredContent": {
                "badge": {"show_session_label": true},
                "enabled": true,
                "position": {"x": 288.0, "y": 469.0},
                "session": "calc",
                "visual_state": {"frame": 23, "modifiers": [], "phase": "loop",
                    "requested_action": "click", "resolved_action": "click"}
            }
        });
        assert_eq!(position(&answer), Some((288.0, 469.0)));
        let calculator = (268.0, 409.0, 230.0, 408.0);
        let (fx, fy) = fraction(calculator, (288.0, 469.0)).unwrap();
        assert!((fx - 20.0 / 230.0).abs() < 1e-9 && (fy - 60.0 / 408.0).abs() < 1e-9);
        let unmoved = json!({"structuredContent": {"enabled": true, "position": null}});
        assert_eq!(position(&unmoved), None);
        let failed = json!({"isError": true, "structuredContent": {"position": {"x": 1, "y": 2}}});
        assert_eq!(position(&failed), None);
    }

    #[test]
    fn the_query_names_the_session_the_call_named() {
        assert_eq!(
            session_label(&json!({"session": "calc", "x": 1})).as_deref(),
            Some("calc")
        );
        assert_eq!(session_label(&json!({"session": ""})), None);
        assert_eq!(session_label(&json!({"session": 7})), None);
        assert_eq!(session_label(&json!({})), None);
        assert_eq!(query(Some("calc")), json!({"session": "calc"}));
        assert_eq!(query(None), json!({}));
    }

    #[test]
    fn a_batch_draws_as_its_last_step() {
        let steps = json!({"steps": [{"tool": "click"}, {"tool": "drag"}]});
        assert_eq!(pointer_kind("run_steps", &steps), "drag");
        assert_eq!(pointer_kind("run_steps", &json!({"steps": []})), "move");
        assert_eq!(pointer_kind("right_click", &json!({})), "right_click");
        let steps = json!({"steps": [{"tool": "click", "args": {"count": 2}}]});
        assert_eq!(pointer_kind("run_steps", &steps), "double_click");
    }

    #[test]
    fn a_click_draws_by_its_button_and_count() {
        assert_eq!(pointer_kind("click", &json!({})), "click");
        assert_eq!(pointer_kind("click", &json!({"count": 1})), "click");
        assert_eq!(pointer_kind("click", &json!({"count": 2})), "double_click");
        assert_eq!(
            pointer_kind("click", &json!({"button": "right"})),
            "right_click"
        );
    }

    #[test]
    fn the_picture_comes_from_the_window_id_or_a_desktop_capture() {
        assert_eq!(
            picture("click", &json!({"window_id": 42})),
            Some(Picture::Window(42))
        );
        assert_eq!(
            picture("get_desktop_state", &json!({})),
            Some(Picture::MainDisplay)
        );
        assert_eq!(picture("click", &json!({"window_id": -1})), None);
        assert_eq!(picture("click", &json!({})), None);
    }

    #[test]
    fn a_point_maps_onto_its_window_and_off_it_is_dropped() {
        let window = (100.0, 50.0, 400.0, 200.0);
        assert_eq!(fraction(window, (300.0, 150.0)), Some((0.5, 0.5)));
        assert_eq!(fraction(window, (100.0, 50.0)), Some((0.0, 0.0)));
        assert_eq!(fraction(window, (900.0, 150.0)), None);
        assert_eq!(fraction((0.0, 0.0, 0.0, 10.0), (0.0, 0.0)), None);
    }
}
