//! Under each agent link on the Computers page: what that computer runs for
//! this one (tasks under way, machines it keeps between sends) with their
//! state, machine and cost, and a button to stop or end each. Behaviour
//! lives in `remote::link_tasks`; this file only draws.

use rune::{El, col, row, text};
use rune_kit::Kit;

use super::common::controls::{press_button, styled};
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
    let mut out = Vec::new();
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
        caption.extend(item.machine_label.clone());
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
