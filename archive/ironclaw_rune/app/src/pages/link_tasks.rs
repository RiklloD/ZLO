//! Under each agent link on the Computers page: what that computer runs for
//! this one (tasks under way, machines it keeps between sends) with their
//! state, machine and cost, and a button to stop or end each. Behaviour
//! lives in `remote::link_tasks`; this file only draws.

use rune::{El, col, row, text};
use rune_kit::Kit;

use super::common::controls::{input, press_button, styled};
use super::common::ts::{MONO_XS, sm};
use super::common::{Btn, Tone, tag};
use crate::remote::link_tasks::{self, cost_line, end_label};
use crate::state::State;

/// The rows for link `env`, indented under it; none when that computer
/// keeps no list or runs nothing for this one.
pub fn rows(s: &State, k: &Kit, env: &str) -> Vec<El> {
    let p = &s.palette;
    let t = &s.remote.link_tasks;
    let Some(list) = t.lists.get(env) else {
        return Vec::new();
    };
    let list = match list {
        Ok(list) => list,
        Err(e) => {
            return vec![
                styled(format!("Could not read what runs there: {e}"), MONO_XS, p.danger)
                    .wrap()
                    .key(format!("link-tasks-error-{env}"))
                    .ml(38.),
            ];
        }
    };
    let mut out = limits_row(s, k, env).into_iter().collect::<Vec<_>>();
    for item in &list.items {
        let tone = match (item.kind.as_str(), item.live) {
            (_, true) => Tone::Success,
            ("session", _) => Tone::Warning,
            _ => Tone::Secondary,
        };
        let state = if item.kind == "session" {
            "Kept"
        } else if item.live {
            "Running"
        } else {
            "Done"
        };
        let mut caption = vec![item.label.clone()];
        caption.extend(item.machine_label.clone().map(|m| match &item.machine_why {
            Some(why) => format!("{m} ({why})"),
            None => m,
        }));
        caption.extend(item.branch.clone());
        caption.extend(cost_line(item.cost_usd, item.usd_per_minute));
        let caption: Vec<String> = caption.into_iter().filter(|c| !c.is_empty()).collect();
        let ending = t
            .ending
            .as_ref()
            .is_some_and(|(e, id)| e == env && id == &item.task_id);
        let button = end_label(&item.kind, item.live).map(|title| {
            let (e, id) = (env.to_string(), item.task_id.clone());
            press_button(
                k,
                &format!("link-task-end-{}", item.task_id),
                title,
                Btn::Ghost,
                None,
                ending,
                move |s| link_tasks::end(s, e.clone(), id.clone()),
            )
        });
        let title = if item.title.is_empty() {
            item.task_id.clone()
        } else {
            item.title.clone()
        };
        out.push(
            row()
                .key(format!("link-task-{}", item.task_id))
                .w_full()
                .pl(38.)
                .gap(8.)
                .center_y()
                .child(
                    col()
                        .grow(1.)
                        .min_w(0.)
                        .gap(2.)
                        .child(
                            row()
                                .gap(6.)
                                .center_y()
                                .child(text(title).font(sm()).color(p.text).truncate().min_w(0.))
                                .child(tag(p, state, tone)),
                        )
                        .child(
                            styled(caption.join(" · "), MONO_XS, p.text_muted)
                                .truncate()
                                .min_w(0.),
                        ),
                )
                .children(button),
        );
    }
    if let Some(spent) = list.spent_usd.filter(|_| !list.items.is_empty()) {
        out.push(
            styled(format!("${spent:.2} spent there in the last 30 days"), MONO_XS, p.text_muted)
                .key(format!("link-tasks-spent-{env}"))
                .ml(38.),
        );
    }
    out
}

/// The link's limits, when the computer has any: the largest machine its tasks
/// may get (a press cycles it) and the spend cap (typed, saved with Save).
fn limits_row(s: &State, k: &Kit, env: &str) -> Option<El> {
    let p = &s.palette;
    let t = &s.remote.link_tasks;
    let limits = t.limits.get(env)?;
    let max_title = format!(
        "Largest machine: {}",
        limits
            .max_machine_label
            .clone()
            .or_else(|| limits.max_machine.clone())
            .unwrap_or_else(|| "any".into())
    );
    let (e1, e2, e3) = (env.to_string(), env.to_string(), env.to_string());
    let current = limits.max_machine.clone();
    let machines = limits.machines.clone();
    let cycle = press_button(
        k,
        &format!("link-max-{env}"),
        &max_title,
        Btn::Secondary,
        None,
        false,
        move |s| {
            let next = link_tasks::next_max(current.as_deref(), &machines);
            link_tasks::change_limits(
                s,
                e1.clone(),
                zlo_client::peer::PeerLinkLimitsChange {
                    max_machine: Some(next),
                    cap_usd: None,
                },
            );
        },
    )
    .help("The agent picks each task's size; a bigger ask runs on this one.");
    let cap_box = t.cap_inputs.get(env).map(|edit| {
        input(edit)
            .placeholder("no cap")
            .label("Spend cap ($ per 30 days)")
            .on_edit(move |s: &mut State| {
                s.remote
                    .link_tasks
                    .cap_inputs
                    .entry(e2.clone())
                    .or_insert_with(|| rune::TextEdit::new(""))
            })
            .build(k)
            .w(160.)
    });
    Some(
        row()
            .key(format!("link-limits-{env}"))
            .w_full()
            .pl(38.)
            .gap(8.)
            .center_y()
            .child(cycle)
            .child(styled("Spend cap $ / 30 days".to_string(), MONO_XS, p.text_muted))
            .children(cap_box)
            .child(press_button(
                k,
                &format!("link-cap-save-{env}"),
                "Save",
                Btn::Ghost,
                None,
                false,
                move |s| link_tasks::save_cap(s, e3.clone()),
            )),
    )
}
