//! "Update everything" on the sidebar footer, after t3code's
//! `SidebarUpdateCapsule` and `UpdateEverythingDialog`.
//!
//! - When the plan ([`everything::plan_of`]) is more than This Mac's own ZLO
//!   update (another computer, or any coding-agent CLI), the footer's button
//!   offers "Update all": its press opens the dialog listing every computer,
//!   what it gets and what is skipped, and looks the newest CLI releases up
//!   again meanwhile.
//! - While a run goes, the button is the run's capsule ("2 of 3 updated",
//!   the slow computer, "Restart in 5s" with Later, "X failed" with Retry);
//!   resting on it lists every computer's step.
//! - When it ends, a toast says how it went (also after ZLO reopened on
//!   its own new build).

use std::time::Instant;

use rune::{Color, Cursor, El, ScrollSpec, Tx, col, el, row};
use rune_kit::{Dialog, HoverCard, Kit, Placement, Toast, ToastRegion};

use super::super::ui::{self, MEDIUM, SEMIBOLD, SM, XS, t, tw};
use crate::design::{self, Palette, kit};
use crate::icons;
use crate::remote::everything::{
    self, CapsuleAction, MachineStatus, Phase, Plan, PlanRow, Tone, ZloStep,
};
use crate::remote::updates;
use crate::state::{Page, State};

/// The footer button's key (the hover card anchors to `{PREVIEW}-trigger`).
const PREVIEW: &str = "update-preview";

/// The plan the footer offers, when it is more than This Mac's own update
/// and nothing else is under way.
pub fn offer(s: &State) -> Option<Plan> {
    if everything::running(s) || s.remote.everything.run.is_some() || s.remote.updates.busy() {
        return None;
    }
    let plan = everything::plan_of(s);
    (plan.has_updates() && plan.is_more_than_this_mac()).then_some(plan)
}

/// Open the dialog, and look the newest CLI releases up again for it, and
/// check again any computer whose ZLO answer is stale (its row says
/// "Checking…" until it answers).
pub fn open(s: &mut State) {
    s.workspace.update_preview.open = false;
    s.remote.everything.confirming = true;
    s.remote.everything.skipped_open = false;
    everything::read_all(s, true);
    updates::check_stale(s);
}

fn hover_wash(p: &Palette) -> Color {
    if p.light {
        Color::BLACK.alpha(0.08)
    } else {
        Color::WHITE.alpha(0.10)
    }
}

fn capsule_fill(p: &Palette, strong: bool) -> Color {
    match (p.light, strong) {
        (true, true) => Color::BLACK.alpha(0.09),
        (true, false) => Color::BLACK.alpha(0.05),
        (false, true) => Color::WHITE.alpha(0.12),
        (false, false) => Color::WHITE.alpha(0.06),
    }
}

/// The footer's "Update all": `plan` is [`offer`]'s.
pub fn offer_button(p: &Palette, plan: &Plan) -> El {
    let tip = match plan.summary(false) {
        Some(line) => format!("{line}. Click to review."),
        None => "Update everything. Click to review.".into(),
    };
    let mark = el()
        .size(16., 16.)
        .center()
        .child(kit::busy_glyph(
            "update-glyph",
            &icons::DOWNLOAD,
            false,
            16.,
            p.text,
        ))
        .child(
            el().key("update-dot")
                .transition(design::motion::glyph_pop())
                .pin(None, Some(-2.), Some(-2.), None)
                .size(6., 6.)
                .radius(3.)
                .fill(p.accent),
        );
    let line = "Update all";
    row()
        .key(format!("{PREVIEW}-trigger"))
        .role("button")
        .label(tip.clone())
        .help(tip)
        .h(design::SIDEBAR_CONTROL)
        .min_w(design::SIDEBAR_CONTROL)
        .radius(design::SIDEBAR_CONTROL / 2.)
        .center_y()
        .gap(8.)
        .cursor(Cursor::Pointer)
        .hover(hover_wash(p))
        .hover_motion(design::motion::hover(), design::motion::hover())
        .press_scale(design::motion::press())
        .on_press(|s: &mut State, tx: &mut Tx| {
            tx.animated();
            open(s);
        })
        .shrink()
        .min_w(0.)
        .px(10.)
        .fill(capsule_fill(p, true))
        .transition(rune::Transition::opacity())
        .child(mark)
        .child(
            ui::side_t(line, design::SIDEBAR_TITLE_SIZE, p.text.alpha(0.9))
                .key(format!("update-line-{line}"))
                .transition(design::motion::fade())
                .truncate()
                .shrink()
                .min_w(0.),
        )
}

/// The run's capsule, while there is a run (going, counting down, or
/// finished with failures to retry).
pub fn capsule_button(s: &State, p: &Palette) -> Option<El> {
    let run = s.remote.everything.run.as_ref()?;
    let c = everything::capsule(run, Instant::now());
    let ink = match c.tone {
        Tone::Failed => p.danger,
        Tone::Slow => p.warning,
        Tone::Default => p.text,
    };
    let (glyph, busy) = match (c.tone, &run.phase) {
        (Tone::Failed, _) => (&icons::CIRCLE_ALERT, false),
        (_, Phase::Finished) => (&icons::CIRCLE_CHECK, false),
        _ => (&icons::REFRESH_CW, true),
    };
    let line = match &c.slow {
        Some((step, took)) => format!("{} {step} · {took}", c.label),
        None => c.label.clone(),
    };
    let fill = match c.tone {
        Tone::Failed => p.danger.alpha(0.12),
        _ => capsule_fill(p, false),
    };
    let mut body = row()
        .key(format!("{PREVIEW}-trigger"))
        .role("button")
        .label(format!("{line}. Press for Settings → General"))
        .h(design::SIDEBAR_CONTROL)
        .shrink()
        .min_w(0.)
        .gap(8.)
        .center_y()
        .cursor(Cursor::Pointer)
        .on_press(|s: &mut State, _tx: &mut Tx| {
            s.workspace.update_preview.open = false;
            super::super::show(s, Page::Settings);
        })
        .on_hover_change(|s: &mut State, inside, _tx: &mut Tx| {
            super::update_button::hover(s, false, inside);
        });
    // With an action at the end the footer has no room for the glyph too.
    if c.action.is_none() {
        body = body.child(el().size(16., 16.).center().child(kit::spin_glyph(
            "update-glyph",
            glyph,
            busy,
            16.,
            ink,
        )));
    }
    // A size smaller beside an action, so "Restart in 5s" and "Later" both
    // fit the footer's free width.
    let size = if c.action.is_some() {
        SM
    } else {
        design::SIDEBAR_TITLE_SIZE
    };
    body = body.child(
        ui::side_t(line.clone(), size, ink.alpha(0.9))
            .key(format!("update-line-{line}"))
            .transition(design::motion::fade())
            .truncate()
            .shrink()
            .min_w(0.),
    );
    let mut capsule = row()
        .key("update-capsule")
        .h(design::SIDEBAR_CONTROL)
        .min_w(0.)
        .shrink()
        .radius(design::SIDEBAR_CONTROL / 2.)
        .pl(8.)
        .pr(2.)
        .gap(0.)
        .center_y()
        .fill(fill)
        .transition(rune::Transition::opacity())
        .child(body);
    if let Some(action) = c.action {
        capsule = capsule.child(action_chip(p, action));
        // A run holding This Mac's install over another computer's
        // failure can also restart it anyway.
        if matches!(run.phase, Phase::Held { .. }) {
            capsule = capsule.child(action_chip(p, CapsuleAction::RestartAnyway));
        }
        // A failed run can also be put away without retrying.
        if action == CapsuleAction::Retry {
            capsule = capsule.child(action_chip(p, CapsuleAction::Dismiss));
        }
    } else {
        capsule = capsule.pr(10.);
    }
    Some(capsule)
}

/// Later / Retry / Dismiss, at the capsule's end.
fn action_chip(p: &Palette, action: CapsuleAction) -> El {
    let (word, glyph): (&str, Option<&'static rune::Icon>) = match action {
        CapsuleAction::Later => ("Later", None),
        CapsuleAction::Retry => ("Retry", None),
        CapsuleAction::RestartAnyway => ("Restart", None),
        CapsuleAction::Dismiss => ("", Some(&icons::CLOSE)),
    };
    let label = match action {
        CapsuleAction::Dismiss => "Dismiss".to_string(),
        CapsuleAction::RestartAnyway => {
            zlo_client::mac_or!("Restart this Mac anyway", "Restart this computer anyway")
                .to_string()
        }
        _ => word.to_string(),
    };
    let mut chip = row()
        .key(format!("update-capsule-{}", label.to_lowercase()))
        .role("button")
        .label(label.clone())
        .help(label)
        .h(design::SIDEBAR_CONTROL - 8.)
        .min_w(design::SIDEBAR_CONTROL - 8.)
        .radius((design::SIDEBAR_CONTROL - 8.) / 2.)
        .px(if word.is_empty() { 0. } else { 6. })
        .gap(4.)
        .center()
        .cursor(Cursor::Pointer)
        .hover(hover_wash(p))
        .press_scale(design::motion::press())
        .on_press(move |s: &mut State, tx: &mut Tx| {
            tx.animated();
            match action {
                CapsuleAction::Later => everything::later(s),
                CapsuleAction::Retry => everything::retry(s),
                CapsuleAction::RestartAnyway => everything::restart_anyway(s),
                CapsuleAction::Dismiss => everything::dismiss(s),
            }
        });
    if let Some(glyph) = glyph {
        chip = chip.child(ui::glyph(glyph, 12., p.text_muted));
    }
    if !word.is_empty() {
        chip = chip.child(tw(word, XS, MEDIUM, p.text));
    }
    chip
}

/// The card over the capsule: every computer's step.
pub fn run_card(s: &State, k: &Kit, layer: &mut Vec<El>) -> bool {
    let Some(run) = &s.remote.everything.run else {
        return false;
    };
    if !s.workspace.update_preview.open || s.remote.everything.confirming {
        return true;
    }
    let p = &s.palette;
    let now = Instant::now();
    let title = match &run.phase {
        Phase::Countdown { .. } => {
            "Every other computer is done. ZLO restarts on its new version next."
        }
        Phase::Installing => zlo_client::mac_or!(
            "Installing on This Mac. ZLO quits and reopens.",
            "Installing on this computer. ZLO quits and reopens."
        ),
        Phase::Held { .. } => zlo_client::mac_or!(
            "Another computer did not update. Retry it, or restart This Mac on its new version anyway.",
            "Another computer did not update. Retry it, or restart this computer on its new version anyway."
        ),
        Phase::Finished if run.failed().is_empty() => "Everything updated.",
        Phase::Finished => "Some updates did not go through.",
        Phase::Running => "Updating your computers and CLIs.",
    };
    let mut list = col().w_full().gap(10.);
    for m in &run.machines {
        let ink = match m.status {
            MachineStatus::Done => p.success,
            MachineStatus::Failed => p.danger,
            _ => p.text_muted,
        };
        let mut status = m.status.label().to_string();
        if m.status.active() {
            status = format!(
                "{status} · {}",
                everything::elapsed(now.saturating_duration_since(m.since))
            );
        }
        let mut what = Vec::new();
        if m.plan.zlo.is_some() {
            what.push(if m.zlo_updated {
                "ZLO updated".to_string()
            } else {
                "ZLO".to_string()
            });
        }
        if !m.plan.clis.is_empty() {
            what.push(format!(
                "{} of {} updated",
                m.clis_updated,
                everything::count(m.plan.clis.len(), "CLI")
            ));
        }
        let mut entry = col()
            .key(format!("update-run-{}", m.key))
            .w_full()
            .gap(2.)
            .child(
                row()
                    .w_full()
                    .gap(8.)
                    .center_y()
                    .child(ui::dot(ink, 6.))
                    .child(
                        tw(m.label.clone(), SM, MEDIUM, p.text)
                            .truncate()
                            .shrink()
                            .grow(1.),
                    )
                    .child(t(status, XS, ink)),
            );
        if !what.is_empty() {
            entry = entry.child(t(what.join(" · "), XS, p.text_muted).pl(14.));
        }
        for failure in &m.failures {
            entry = entry.child(t(failure.clone(), XS, p.danger).wrap().pl(14.));
        }
        list = list.child(entry);
    }
    let _ = HoverCard::new(PREVIEW)
        .open(true)
        .placement(Placement::TopStart)
        .gutter(8.)
        .width(360.)
        .role("dialog")
        .label("The update run")
        .on_hover(|s: &mut State, over| super::update_button::hover(s, true, over))
        .child(
            col()
                .key("update-run-body")
                .w_full()
                .max_h(440.)
                .min_h(0.)
                .py(8.)
                .px(4.)
                .gap(12.)
                .scroll(ScrollSpec {
                    stick_bottom: false,
                })
                .child(tw(title, SM, MEDIUM, p.text).wrap())
                .child(list),
        )
        .build(k, layer);
    true
}

/// What a computer's ZLO gets, for the dialog's table; `checking` while
/// it is being checked again.
pub fn zlo_cell(step: Option<&ZloStep>, checking: bool) -> String {
    let Some(step) = step else {
        return if checking { "Checking…" } else { "—" }.into();
    };
    if checking {
        return format!("{} · checking…", zlo_cell(Some(step), false));
    }
    let p = step.pending();
    let what = if p.behind > 0 {
        updates::changes(p.behind)
    } else {
        updates::short(&p.to).to_string()
    };
    match step {
        ZloStep::Install(_) => format!("{what}, downloaded"),
        ZloStep::Download(_) | ZloStep::OneGo(_) => what,
    }
}

/// A computer's CLIs for the dialog's table, one line each.
pub fn cli_cells(row: &PlanRow) -> Vec<String> {
    row.clis
        .iter()
        .map(|cli| match (&cli.from, &cli.to) {
            (Some(from), Some(to)) => format!("{} {from} → {to}", cli.label),
            (None, Some(to)) => format!("{} → {to}", cli.label),
            _ => cli.label.clone(),
        })
        .collect()
}

/// The dialog's notes: what the run waits for and what it interrupts.
pub fn notes(plan: &Plan) -> Vec<String> {
    let mut out = Vec::new();
    // The threads on the CLIs being replaced, not every thread there.
    let waiting: usize = plan
        .updating()
        .flat_map(|r| r.clis.iter())
        .map(|cli| cli.running as usize)
        .sum();
    if plan.cli_count() > 0 {
        out.push(if waiting > 0 {
            format!(
                "A CLI is replaced only once the {} on it {} finished; new messages wait meanwhile.",
                everything::count(waiting, "running thread"),
                if waiting == 1 { "has" } else { "have" }
            )
        } else {
            "A CLI is replaced only once no thread is running on it; new messages wait meanwhile."
                .into()
        });
    }
    let interrupted: usize = plan
        .updating()
        .filter(|r| r.zlo.is_some())
        .map(|r| r.running)
        .sum();
    if interrupted > 0 {
        out.push(format!(
            "Restarting ZLO interrupts {} still going then.",
            everything::count(interrupted, "running thread")
        ));
    }
    if plan.restarts_this_mac() {
        out.push(
            zlo_client::mac_or!("This Mac goes last: after a 5-second countdown (Later keeps the download), ZLO quits and reopens on the new version.", "This computer goes last: after a 5-second countdown (Later keeps the download), ZLO quits and reopens on the new version.")
                .into(),
        );
    }
    out
}

/// "Update this Mac, 2 computers and 3 CLIs?": every computer, what it
/// gets, what is skipped and why. Only "Update" starts it.
pub fn confirm(s: &State, k: &Kit, layer: &mut Vec<El>) {
    if !s.remote.everything.confirming {
        return;
    }
    let p = &s.palette;
    let plan = everything::plan_of(s);
    let refreshing = &s.remote.updates.refreshing;
    let checking = s.remote.updates.checking || !refreshing.is_empty();
    let (title, description) = match plan.summary(false) {
        Some(line) => (
            format!("{line}?"),
            zlo_client::mac_or!(
                "Each computer updates at once; This Mac last.",
                "Each computer updates at once; this computer last."
            )
            .to_string(),
        ),
        None if checking => ("Checking for updates…".to_string(), String::new()),
        None => (
            "Everything is up to date".to_string(),
            "Every computer runs the newest ZLO and CLIs it can update.".to_string(),
        ),
    };
    let mut body = col().w_full().gap(12.).px(16.).pb(16.);
    let updating: Vec<&PlanRow> = plan.updating().collect();
    // Computers being checked again that have nothing to update yet: a row
    // each, so the wait for them shows.
    let pending: Vec<everything::Member> = everything::members(s)
        .into_iter()
        .filter(|m| refreshing.contains(&m.key) && !updating.iter().any(|r| r.key == m.key))
        .collect();
    if !updating.is_empty() || !pending.is_empty() {
        let head = |s: &str, w: Option<f32>| {
            let cell = t(s.to_string(), XS, p.text_faint);
            match w {
                Some(w) => cell.w(w),
                None => cell.grow(1.).shrink().min_w(0.),
            }
        };
        let mut table = col().key("update-all-table").w_full().gap(8.).child(
            row()
                .w_full()
                .gap(12.)
                .child(head("Computer", Some(110.)))
                .child(head("ZLO", Some(120.)))
                .child(head("CLIs", None)),
        );
        for r in &updating {
            let mut clis = col().grow(1.).shrink().min_w(0.).gap(2.);
            let cells = cli_cells(r);
            if cells.is_empty() {
                clis = clis.child(t("—", XS, p.text_muted));
            }
            for cell in cells {
                clis = clis.child(t(cell, XS, p.text).wrap());
            }
            let mut name = col()
                .w(110.)
                .gap(2.)
                .child(tw(r.label.clone(), SM, MEDIUM, p.text).truncate());
            if r.running > 0 {
                name = name.child(t(format!("{} running", r.running), XS, p.warning));
            }
            table = table.child(
                row()
                    .key(format!("update-all-{}", r.key))
                    .w_full()
                    .gap(12.)
                    .items_start()
                    .child(name)
                    .child(
                        t(
                            zlo_cell(r.zlo.as_ref(), refreshing.contains(&r.key)),
                            XS,
                            p.text,
                        )
                        .w(120.)
                        .wrap(),
                    )
                    .child(clis),
            );
        }
        for m in &pending {
            table = table.child(
                row()
                    .key(format!("update-all-{}", m.key))
                    .w_full()
                    .gap(12.)
                    .items_start()
                    .child(
                        col()
                            .w(110.)
                            .child(tw(m.label.clone(), SM, MEDIUM, p.text).truncate()),
                    )
                    .child(t(zlo_cell(None, true), XS, p.text_muted).w(120.))
                    .child(t("—", XS, p.text_muted).grow(1.).shrink().min_w(0.)),
            );
        }
        body = body.child(table);
    }
    let skipped: Vec<_> = plan.skipped().collect();
    if !skipped.is_empty() {
        let open = s.remote.everything.skipped_open;
        let toggle = row()
            .key("update-all-skipped-toggle")
            .role("button")
            .label(format!("{} not updated", skipped.len()))
            .gap(6.)
            .center_y()
            .cursor(Cursor::Pointer)
            .on_press(|s: &mut State, tx: &mut Tx| {
                tx.animated();
                s.remote.everything.skipped_open = !s.remote.everything.skipped_open;
            })
            .child(ui::glyph(
                if open {
                    &icons::CHEVRON_DOWN
                } else {
                    &icons::CHEVRON_RIGHT
                },
                12.,
                p.text_muted,
            ))
            .child(tw(
                format!("{} not updated", everything::count(skipped.len(), "thing")),
                XS,
                SEMIBOLD,
                p.text_muted,
            ));
        let mut section = col().w_full().gap(6.).child(toggle);
        if open {
            for (ix, (r, why)) in skipped.iter().enumerate() {
                section = section.child(
                    t(format!("{}: {why}", r.label), XS, p.text_muted)
                        .key(format!("update-all-skip-{ix}"))
                        .wrap()
                        .pl(18.),
                );
            }
        }
        body = body.child(section);
    }
    for note in notes(&plan) {
        body = body.child(t(note, XS, p.text_muted).wrap().w_full());
    }
    if checking && plan.has_updates() {
        body = body.child(t("Still checking for newer versions…", XS, p.text_faint));
    }
    let mut buttons = row().w_full().gap(8.).justify_end().child(
        rune_kit::Button::new(if plan.has_updates() {
            "Cancel"
        } else {
            "Close"
        })
        .on_press(|s: &mut State| s.remote.everything.confirming = false)
        .build(k),
    );
    if plan.has_updates() {
        let busy = s.remote.updates.busy() || everything::running(s) || checking;
        let label = if checking { "Checking…" } else { "Update" };
        let icon = if plan.restarts_this_mac() {
            &icons::REFRESH_CW
        } else {
            &icons::DOWNLOAD
        };
        buttons = buttons.child(
            rune_kit::Button::new(label)
                .variant(rune_kit::ButtonVariant::Contrast)
                .icon(icon)
                .disabled(busy)
                .on_press(|s: &mut State| {
                    s.remote.everything.confirming = false;
                    // The plan as it is now: what the dialog shows.
                    let rows = everything::plan_of(s).rows;
                    everything::start(s, rows);
                })
                .build(k),
        );
    }
    body = body.child(buttons);
    let mut dialog = Dialog::new("confirm-update-all", title)
        .open(true)
        .fit()
        .width(560.)
        .child(body)
        .on_close(|s: &mut State| s.remote.everything.confirming = false);
    if !description.is_empty() {
        dialog = dialog.description(description);
    }
    dialog.build(k, layer);
}

/// How the last run ended.
pub fn outcome_toast(s: &State, k: &Kit, layer: &mut Vec<El>) {
    let Some(outcome) = &s.remote.everything.outcome else {
        return;
    };
    let title = if outcome.failed() {
        "Update finished with problems"
    } else {
        "Update finished"
    };
    let mut lines = vec![format!("{}.", outcome.title())];
    lines.extend(outcome.failures.iter().cloned());
    let description = lines.join("\n");
    let icon = if outcome.failed() {
        &icons::CIRCLE_ALERT
    } else {
        &icons::CIRCLE_CHECK
    };
    let toast = Toast::new("update-all-outcome", title)
        .description(description)
        .icon(k, icon)
        .closable()
        .on_close(|s: &mut State| s.remote.everything.outcome = None)
        .build(k);
    layer.push(ToastRegion::new().toast(toast).build(k));
}

#[cfg(test)]
mod tests {
    use zlo_client::cli_updates::CliAgentId;
    use zlo_client::environments::THIS_MAC;

    use super::*;
    use crate::remote::everything::PlannedCli;
    use crate::remote::updates::Pending;

    fn pending(behind: u32) -> Pending {
        Pending {
            behind,
            from: Some("a".repeat(40)),
            to: "b".repeat(40),
            subjects: Vec::new(),
        }
    }

    fn cli(label: &str) -> PlannedCli {
        PlannedCli {
            id: CliAgentId::try_from("codex".to_string()).expect("id"),
            label: label.into(),
            from: Some("0.1.0".into()),
            to: Some("0.2.0".into()),
            running: 0,
        }
    }

    fn row(key: &str, zlo: Option<ZloStep>, clis: Vec<PlannedCli>, running: usize) -> PlanRow {
        PlanRow {
            key: key.into(),
            label: key.into(),
            zlo,
            clis,
            skipped: Vec::new(),
            running,
        }
    }

    #[test]
    fn the_table_says_what_each_computer_gets() {
        assert_eq!(zlo_cell(None, false), "—");
        assert_eq!(
            zlo_cell(Some(&ZloStep::Download(pending(3))), false),
            "3 changes"
        );
        assert_eq!(
            zlo_cell(Some(&ZloStep::Install(pending(1))), false),
            "1 change, downloaded"
        );
        assert_eq!(
            zlo_cell(Some(&ZloStep::OneGo(pending(0))), false),
            "bbbbbbb"
        );
        // Being checked again as the dialog opens.
        assert_eq!(zlo_cell(None, true), "Checking…");
        assert_eq!(
            zlo_cell(Some(&ZloStep::Download(pending(3))), true),
            "3 changes · checking…"
        );
        assert_eq!(
            cli_cells(&row("studio", None, vec![cli("Codex")], 0)),
            vec!["Codex 0.1.0 → 0.2.0"]
        );
    }

    #[test]
    fn the_notes_name_what_waits_and_what_restarts() {
        // Two threads run on Studio, one of them on Codex: the CLI waits
        // for its own one only.
        let mut codex = cli("Codex");
        codex.running = 1;
        let plan = Plan {
            rows: vec![
                row(
                    "studio",
                    Some(ZloStep::Download(pending(1))),
                    vec![codex],
                    2,
                ),
                row(THIS_MAC, Some(ZloStep::Install(pending(1))), Vec::new(), 1),
            ],
        };
        let said = notes(&plan);
        assert_eq!(said.len(), 3, "{said:?}");
        assert!(
            said[0].contains("the 1 running thread on it has finished"),
            "{}",
            said[0]
        );
        assert!(said[1].contains("interrupts 3 running threads"));
        assert!(said[2].starts_with(zlo_client::mac_or!(
            "This Mac goes last",
            "This computer goes last"
        )));

        let clis_only = Plan {
            rows: vec![row(THIS_MAC, None, vec![cli("Codex")], 0)],
        };
        assert_eq!(
            notes(&clis_only),
            vec![
                "A CLI is replaced only once no thread is running on it; new messages wait meanwhile."
            ]
        );
    }
}
