//! The form's "Allow reading the screen (computer use)" opt-in: off by
//! default, disabled with a pointer to Plugins while no engine is attached
//! and on a webhook automation, and when turned on it declares the attached
//! engine's reading tools — nothing else — on the save. A save that did not
//! touch it sends nothing, so a stored declaration is never re-pointed at
//! another engine.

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
    let spec = ScheduleSpec::Interval {
        every_ms: 3_600_000,
    };
    let write = form.write(spec, Some(&offer()));
    assert_eq!(write.computer_use_reads, Some(offer().reads));

    // A webhook automation: the switch is off and disabled, and a form
    // still turned on (switched to webhook after) is not saved.
    rt.update(|s, _| {
        let form = s.pages.automations.form.as_mut().unwrap();
        form.kind = Kind::Webhook;
        form.read_screen = false;
    });
    settle(&mut rt);
    click(&mut rt, "screen-toggle");
    settle(&mut rt);
    assert!(!read_screen(&rt), "disabled on a webhook automation");
    rt.update(|s, _| {
        s.pages.automations.form.as_mut().unwrap().read_screen = true;
        save_form(s);
    });
    let form = rt.state.pages.automations.form.as_ref().unwrap();
    assert!(!form.saving, "not saved");
    assert_eq!(form.errors.save.as_deref(), Some(WEBHOOK_NO_SCREEN));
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
    // Untouched: the stored list is left as it is, whatever is attached.
    assert_eq!(form.computer_use_reads(None), None);
    assert_eq!(form.computer_use_reads(Some(&offer())), None);
    assert_eq!(form.stale_engine(Some(&offer())), None, "same engine");

    // Another engine is attached now: the form says so, and an untouched
    // save does not re-point the declaration at it.
    let other = ComputerUseReads {
        engine: "open-computer-use".into(),
        reads: vec!["computer_use.open-computer-use.get_app_state".into()],
    };
    assert_eq!(
        form.stale_engine(Some(&other)).as_deref(),
        Some("cua-driver")
    );
    assert_eq!(form.computer_use_reads(Some(&other)), None);
    assert!(stale_note("cua-driver", Some("open-computer-use")).contains("off and on again"));
    // Switched off and on again: the attached engine's reads, no warning.
    form.read_screen = false;
    form.read_screen_touched = true;
    assert_eq!(
        form.computer_use_reads(Some(&other)),
        Some(Vec::new()),
        "off: cleared"
    );
    form.read_screen = true;
    assert_eq!(form.stale_engine(Some(&other)), None);
    assert_eq!(
        form.computer_use_reads(Some(&other)),
        Some(other.reads.clone())
    );
    // A schedule that never declared reads sends nothing (an older backend
    // without the field still takes the save).
    assert_eq!(Form::new(None).computer_use_reads(Some(&offer())), None);
    assert!(screen_note(None, false).contains("Settings → Plugins"));
    assert!(screen_note(Some("cua-driver"), true).contains("Nothing can click or type"));
}
