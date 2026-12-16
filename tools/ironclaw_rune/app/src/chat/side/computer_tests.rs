use rune::{Env, Runtime};
use zlo_client::environments::THIS_MAC;
use zlo_client::peer::EnvironmentResources;

use super::*;
use crate::chat::side::fixtures;
use crate::chat::side::{Tab, agents};
use crate::pages::computers::fixtures::{MINI, STUDIO};
use crate::state::State;

fn runtime(s: State) -> Runtime<State> {
    let mut rt = Runtime::new(s, crate::view, (1100., 860.), Env::new(true, 1.));
    settle(&mut rt);
    rt
}

fn settle(rt: &mut Runtime<State>) {
    for _ in 0..60 {
        rt.frame(1. / 60.);
    }
}

fn press(rt: &mut Runtime<State>, key: &str) {
    let (r, _) = rt
        .presented(key)
        .unwrap_or_else(|| panic!("{key} is not on screen"));
    let (x, y) = (r[0] + r[2] / 2., r[1] + r[3] / 2.);
    rt.pointer_move(x, y);
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
    settle(rt);
}

fn reading() -> EnvironmentResources {
    EnvironmentResources {
        cpu_count: 8,
        load_1m: 2.,
        memory_total_bytes: 16 * 1024 * 1024 * 1024,
        memory_available_bytes: 4 * 1024 * 1024 * 1024,
        cpu_usage: Some(0.5),
        disk_total_bytes: 500_000_000_000,
        disk_available_bytes: 200_000_000_000,
        ..EnvironmentResources::default()
    }
}

#[test]
fn an_older_backend_without_a_cpu_share_falls_back_to_its_load() {
    let old = EnvironmentResources {
        cpu_usage: None,
        disk_total_bytes: 0,
        disk_available_bytes: 0,
        ..reading()
    };
    assert_eq!(cpu_share(&old), 0.25);
    assert_eq!(disk_share(&old), None, "no disk row, not an empty one");
    assert_eq!(disk_pressure(&old), Pressure::Calm);
    assert_eq!(cpu_share(&reading()), 0.5);
}

#[test]
fn each_resource_is_pressed_on_its_own_terms() {
    assert_eq!(cpu_pressure(0.5), Pressure::Calm);
    assert_eq!(cpu_pressure(0.85), Pressure::High);
    assert_eq!(cpu_pressure(0.97), Pressure::Critical);
    assert_eq!(memory_share(&reading()), Some(0.75));
    assert_eq!(memory_pressure(0.9), Pressure::High);
    // 96% of a 4 TB disk still leaves 160 GB: not an alarm.
    let roomy = EnvironmentResources {
        disk_total_bytes: 4_000_000_000_000,
        disk_available_bytes: 160_000_000_000,
        ..reading()
    };
    assert_eq!(disk_pressure(&roomy), Pressure::Calm);
    // 4 GB left is, whatever the disk's size.
    let full = EnvironmentResources {
        disk_available_bytes: 4_000_000_000,
        ..roomy
    };
    assert_eq!(disk_pressure(&full), Pressure::Critical);
    assert_eq!(temperature_pressure(70.), Pressure::Calm);
    assert_eq!(temperature_pressure(88.), Pressure::High);
    assert_eq!(temperature_pressure(97.), Pressure::Critical);
}

#[test]
fn a_hot_cpu_is_named_and_a_computer_without_a_sensor_has_no_temp_row() {
    let mut s = crate::chat::fixtures::test_state();
    fixtures::computer_solo(&mut s);
    let hot = EnvironmentResources {
        cpu_usage: Some(0.2),
        cpu_temperature_c: Some(96.),
        ..reading()
    };
    land(&mut s, THIS_MAC, Ok(hot));
    let load = &s.workspace.computer.loads[THIS_MAC];
    assert_eq!(load.temp.back(), Some(&96.));
    assert_eq!(
        status(&s).1,
        super::super::Tone::Bad,
        "heat alone raises the alarm"
    );
    // The sensor stops answering: the strip goes, not freezes.
    land(&mut s, THIS_MAC, Ok(reading()));
    assert!(s.workspace.computer.loads[THIS_MAC].temp.is_empty());
    // An older backend, or a computer with no sensor: no row, no strip.
    let mut s = crate::chat::fixtures::test_state();
    fixtures::computer_solo(&mut s);
    super::fixture(&mut s, THIS_MAC, reading(), &[0.5], &[]);
    let rt = runtime(s);
    assert!(rt.presented("computer-cpu-this-mac").is_some());
    assert!(rt.presented("computer-temp-this-mac").is_none());
    assert!(rt.presented("computer-temp-strip-this-mac").is_none());
}

#[test]
fn amounts_read_as_macos_counts_them() {
    const GIB: f64 = 1024. * 1024. * 1024.;
    assert_eq!(amount(16 * 1024 * 1024 * 1024, GIB), "16.0 GB");
    assert_eq!(amount(929_000_000_000, 1e9), "929 GB");
    assert_eq!(amount(2_000_000_000_000, 1e9), "2.00 TB");
    assert_eq!(amount(512_000_000, 1e9), "512 MB");
}

#[test]
fn a_gap_between_readings_starts_the_strip_over() {
    let mut s = crate::chat::fixtures::test_state();
    fixtures::computer_solo(&mut s);
    land(&mut s, THIS_MAC, Ok(reading()));
    let load = &s.workspace.computer.loads[THIS_MAC];
    assert_eq!(load.cpu.len(), STRIP, "the strip never outgrows its span");
    assert_eq!(load.cpu.back(), Some(&0.5));
    // The tab was hidden for a while: the old bars are not "the last two minutes".
    s.workspace
        .computer
        .loads
        .get_mut(THIS_MAC)
        .expect("load")
        .at = Instant::now().checked_sub(Duration::from_secs(30));
    land(&mut s, THIS_MAC, Ok(reading()));
    assert_eq!(s.workspace.computer.loads[THIS_MAC].cpu.len(), 1);
}

#[test]
fn a_failed_read_keeps_the_last_reading_and_frees_the_next_read() {
    let mut s = crate::chat::fixtures::test_state();
    fixtures::computer_solo(&mut s);
    s.workspace
        .computer
        .loads
        .get_mut(THIS_MAC)
        .expect("load")
        .asked = Some(Instant::now());
    land(
        &mut s,
        THIS_MAC,
        Err(ClientError::Config("unreachable".into())),
    );
    let load = &s.workspace.computer.loads[THIS_MAC];
    assert!(load.failed && load.asked.is_none());
    assert!(load.now().is_some(), "the last reading still shows");
}

#[test]
fn the_tab_draws_a_card_a_computer_and_meters_for_the_ones_that_answer() {
    let mut s = crate::chat::fixtures::test_state();
    fixtures::computer(&mut s);
    assert_eq!(
        status(&s),
        (
            format!("{} · CPU 84%", crate::system::this_computer_label()),
            super::super::Tone::Warn
        )
    );
    let rt = runtime(s);
    for key in [
        "computer-card-this-mac".to_string(),
        "computer-cpu-this-mac".to_string(),
        "computer-memory-this-mac".to_string(),
        "computer-disk-this-mac".to_string(),
        "computer-strip-this-mac".to_string(),
        "computer-temp-this-mac".to_string(),
        "computer-temp-strip-this-mac".to_string(),
        "machine-fact-version-this-mac".to_string(),
        format!("computer-cpu-{STUDIO}"),
        format!("computer-step-{STUDIO}"),
        format!("computer-card-{MINI}"),
    ] {
        assert!(rt.presented(&key).is_some(), "{key} is drawn");
    }
    assert!(
        rt.presented(&format!("computer-cpu-{MINI}")).is_none(),
        "an asleep computer has no load to show"
    );
}

#[test]
fn a_cards_agents_row_opens_the_agents_tab_on_every_computer() {
    let mut s = crate::chat::fixtures::test_state();
    fixtures::computer(&mut s);
    s.workspace.agents.scope = None;
    let mut rt = runtime(s);
    press(&mut rt, "computer-agents-this-mac");
    rt.update(|s, _| {
        assert_eq!(super::super::dock_tab(s, Dock::Side), Tab::Agents);
        assert!(agents::everywhere(s));
    });
    assert!(
        rt.presented("machines-origin").is_some(),
        "the line map shows"
    );
}

#[test]
fn the_machines_tab_a_person_left_open_comes_back_as_computer() {
    let mut s = crate::chat::fixtures::test_state();
    fixtures::computer_solo(&mut s);
    s.prefs.side_tab = "machines".into();
    assert_eq!(super::super::dock_tab(&s, Dock::Side), Tab::Computer);
}

#[test]
fn a_computer_that_went_away_shows_no_load() {
    let mut s = crate::chat::fixtures::test_state();
    fixtures::computer(&mut s);
    // Mac mini is asleep; a reading from before it slept is still in hand.
    super::fixture(&mut s, MINI, reading(), &[0.5], &[50.]);
    let rt = runtime(s);
    assert!(rt.presented(&format!("computer-card-{MINI}")).is_some());
    assert!(rt.presented(&format!("computer-cpu-{MINI}")).is_none());
}

#[test]
fn a_small_disk_is_not_called_full_at_half_used() {
    let vps = EnvironmentResources {
        disk_total_bytes: 20_000_000_000,
        disk_available_bytes: 14_000_000_000,
        ..reading()
    };
    assert_eq!(disk_pressure(&vps), Pressure::Calm);
    const GIB: f64 = 1024. * 1024. * 1024.;
    assert_eq!(amount(1010 * 1024 * 1024 * 1024, GIB), "1010 GB");
}

#[test]
fn a_computer_switch_frees_reads_whose_answers_will_not_land() {
    let mut s = crate::chat::fixtures::test_state();
    fixtures::computer(&mut s);
    for load in s.workspace.computer.loads.values_mut() {
        load.asked = Some(Instant::now());
    }
    s.workspace.computer.reset_for_switch();
    assert!(
        s.workspace
            .computer
            .loads
            .values()
            .all(|l| l.asked.is_none())
    );
}

#[test]
fn adding_a_computer_is_offered_under_the_cards() {
    let mut s = crate::chat::fixtures::test_state();
    fixtures::computer_solo(&mut s);
    let mut rt = runtime(s);
    assert!(rt.presented("machines-add").is_some());
    press(&mut rt, "machines-add");
    rt.update(|s, _| assert_eq!(s.page, Page::Computers));
}
