//! The form's "Allow reading the screen (computer use)" opt-in: off by
//! default, disabled with a pointer to Plugins while no engine is attached,
//! and when turned on it declares the attached engine's reading tools —
//! nothing else — on the save.

use zlo_client::schedules::{ComputerUseReads, ScheduleSpec};

use super::*;
use crate::pages::motion_b_tests::{click, live, scene, settle};

fn offer() -> ComputerUseReads {
    ComputerUseReads {
        engine: "cua-driver".into(),
        reads: vec![
            "computer_use.cua-driver.get_window_state".into(),
            "computer_use.cua-driver.screenshot".into(),
        ],
    }
}

fn read_screen(rt: &rune::Runtime<State>) -> bool {
    rt.state
        .pages
        .automations
        .form
        .as_ref()
        .expect("the form is open")
        .read_screen
}

#[test]
fn reading_the_screen_is_an_explicit_opt_in_for_the_attached_engines_reads() {
    // No engine attached: the opt-in is off, cannot be turned on, and
    // points to Plugins.
    let mut rt = scene("automation-form");
    assert!(
        live(&rt, "form-Screen").is_some(),
        "the Screen row is drawn"
    );
    assert!(live(&rt, "screen-open-plugins").is_some());
    click(&mut rt, "screen-toggle");
    settle(&mut rt);
    assert!(!read_screen(&rt), "a disabled opt-in stays off");
    let form = rt.state.pages.automations.form.as_ref().unwrap();
    assert_eq!(form.computer_use_reads(None), None, "nothing declared");

    // An engine attached: off until the person turns it on; then the
    // save declares exactly that engine's reading tools.
    rt.update(|s, _| s.pages.automations.computer_use = Some(offer()));
    settle(&mut rt);
    assert!(live(&rt, "screen-open-plugins").is_none());
    assert!(!read_screen(&rt));
    click(&mut rt, "screen-toggle");
    settle(&mut rt);
    assert!(read_screen(&rt), "turned on by the person");
    let form = rt.state.pages.automations.form.as_ref().unwrap();
    let write = form.write(ScheduleSpec::Webhook, Some(&offer()));
    assert_eq!(write.computer_use_reads, Some(offer().reads));
}

#[test]
fn an_edit_keeps_clears_or_leaves_the_stored_reads() {
    let stored: ScheduleInfo = serde_json::from_value(serde_json::json!({
        "id": "s1", "title": "Chats", "prompt": "summarize my chat list",
        "schedule": {"type": "interval", "everyMs": 3600000}, "enabled": true,
        "threadId": "t1", "nextRunAt": null, "lastRunAt": null, "lastError": null,
        "computerUseReads": ["computer_use.cua-driver.get_window_state"]
    }))
    .unwrap();
    let mut form = Form::new(Some(stored));
    assert!(form.read_screen, "a stored declaration opens turned on");
    // The engine is gone: the stored list is left as it is.
    assert_eq!(form.computer_use_reads(None), None);
    // Turned off: cleared.
    form.read_screen = false;
    assert_eq!(form.computer_use_reads(Some(&offer())), Some(Vec::new()));
    // A schedule that never declared reads sends nothing (an older backend
    // without the field still takes the save).
    assert_eq!(Form::new(None).computer_use_reads(Some(&offer())), None);
    assert!(screen_note(None, false).contains("Settings → Plugins"));
    assert!(screen_note(Some("cua-driver"), true).contains("Nothing can click or type"));
}
