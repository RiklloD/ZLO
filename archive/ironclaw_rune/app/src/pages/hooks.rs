//! Hooks: the hooks a run would install: name, where it comes from (which fixes
//! its trust class), the hook points it attaches to, and whether it is live.
//! Read-only — the framework switch is boot configuration and per-hook
//! enablement has no backend yet.

use crate::design::motion;
use crate::pages::common::controls::{header_with, outlined_tag, refresh_icon, spinner};
use crate::pages::common::ts::{sm, sm_medium, xs};
use crate::pages::common::{Tone, empty_state, error_line, page_body, rows_card};
use rune::{Cx, El, col, row, text};
use rune_kit::Kit;
use zlo_client::hooks_catalog::{HookCatalog, HookCatalogEntry, HookSource, HookTrustClassView};

use crate::jobs;
use crate::state::{Conn, Page, State};

#[derive(Default)]
pub struct HooksState {
    pub catalog: Option<HookCatalog>,
    pub error: Option<String>,
}

fn source_label(source: HookSource) -> &'static str {
    match source {
        HookSource::Builtin => "Built-in",
        HookSource::Extension => "Extension",
        HookSource::Skill => "Skill",
        HookSource::User => "User",
    }
}

fn trust_label(trust: HookTrustClassView) -> &'static str {
    match trust {
        HookTrustClassView::Builtin => "part of ZLO",
        HookTrustClassView::Trusted => "trusted",
        HookTrustClassView::Installed => "restricted",
        HookTrustClassView::SelfAuthored => "only watches",
    }
}

/// When it runs: `after_turn` → "after each turn".
fn moments(points: &[String]) -> String {
    points
        .iter()
        .map(|point| {
            let words = point.replace(['_', '.'], " ").replace("capability", "tool");
            match words.split_once(' ') {
                Some((when @ ("before" | "after"), what)) => format!("{when} each {what}"),
                _ => words,
            }
        })
        .collect::<Vec<_>>()
        .join(", ")
}

/// Whether hooks run at all, and where that is set: ZLO's backend reads it
/// as it starts, so this page only tells.
fn switches(on: bool, others: bool) -> &'static str {
    match (on, others) {
        (false, _) => {
            "Hooks from plugins and skills are off. To turn them on, start ZLO's backend with \
             HOOKS_ENABLED=true and HOOKS_THIRD_PARTY_ENABLED=true."
        }
        (true, false) => {
            "Trusted hooks run. To run those of plugins too, start ZLO's backend with \
             HOOKS_THIRD_PARTY_ENABLED=true."
        }
        (true, true) => "Hooks run, those of plugins too.",
    }
}

/// The page became visible: load on first visit, refresh after.
pub fn opened(s: &mut State) {
    refresh(s);
}

pub fn refresh(s: &mut State) {
    jobs::run(
        s,
        "hooks",
        |c| async move { c.hooks_catalog().await },
        |s, result, _| {
            let h = &mut s.pages.hooks;
            match result {
                Ok(catalog) => {
                    h.catalog = Some(catalog);
                    h.error = None;
                }
                Err(e) => h.error = Some(e.to_string()),
            }
        },
    );
}

fn render_hook(s: &State, k: &Kit, hook: &HookCatalogEntry) -> El {
    let p = &s.palette;
    let _ = k;
    // ZLO's own say once that they are its own; another's says whose it is.
    let mut meta = match hook.trust_class {
        HookTrustClassView::Builtin => vec!["Part of ZLO".to_string()],
        trust => vec![source_label(hook.source).into(), trust_label(trust).into()],
    };
    if hook.source != HookSource::Builtin {
        meta.extend(hook.owner.clone());
    }
    if !hook.points.is_empty() {
        meta.push(format!("runs {}", moments(&hook.points)));
    }
    let meta = meta.join(" · ");
    let mut info = col()
        .grow(1.)
        .min_w(0.)
        .child(text(hook.name.clone()).font(sm_medium()).color(p.text))
        .child(text(meta).font(xs()).color(p.text_muted).wrap());
    if let Some(note) = &hook.note {
        info = info.child(text(note.clone()).font(xs()).color(p.text_muted).wrap());
    }
    row()
        .key(format!("hook-{}", hook.id))
        .w_full()
        .gap(16.)
        .px(16.)
        .py(12.)
        .items_start()
        .child(info.gap(1.))
        .child(if hook.enabled {
            outlined_tag(p, Tone::Success, "On")
        } else {
            outlined_tag(p, Tone::Secondary, "Off")
        })
}

pub fn view(s: &State, _cx: &mut Cx<State>, k: &Kit, _layer: &mut Vec<El>) -> El {
    let p = &s.palette;
    let h = &s.pages.hooks;
    let actions = vec![
        refresh_icon()
            .on_press(|s: &mut State| refresh(s))
            .build(k)
            .key("refresh-hooks")
            .press_scale(motion::press()),
    ];
    // The spinner gives way to the catalog with a fade.
    let content = match &h.catalog {
        None => spinner(k).key("hooks-loading").transition(motion::fade()),
        Some(catalog) => {
            let mut c = col().w_full().child(
                text(switches(
                    catalog.framework_enabled,
                    catalog.third_party_enabled,
                ))
                .font(sm())
                .color(p.text_muted)
                .wrap()
                .pb(12.),
            );
            if catalog.hooks.is_empty() {
                c = c.child(empty_state(p, "No hooks are installed."));
            }
            let c = c.key("hooks-catalog").transition(motion::fade());
            if catalog.hooks.is_empty() {
                c
            } else {
                c.child(rows_card(
                    p,
                    catalog.hooks.iter().map(|hook| render_hook(s, k, hook)),
                ))
            }
        }
    };
    let mut body = col().w_full().child(header_with(p, "Hooks", actions));
    if let Some(e) = &h.error {
        body = body.child(error_line(p, e).key("hooks-error"));
    }
    page_body("hooks-page", body.child(content))
}

/// `--scene hooks`: the framework on, three hooks, one off.
pub fn fixture_hooks(s: &mut State) {
    s.fixture = true;
    s.conn = Conn::Ready;
    s.page = Page::Hooks;
    let entry =
        |id: &str, name: &str, source, trust, points: &[&str], enabled, note: Option<&str>| {
            HookCatalogEntry {
                id: id.into(),
                name: name.into(),
                source,
                trust_class: trust,
                owner: (source == HookSource::Extension).then(|| "github".to_string()),
                points: points.iter().map(|x| x.to_string()).collect(),
                enabled,
                note: note.map(Into::into),
            }
        };
    s.pages.hooks.catalog = Some(HookCatalog {
        framework_enabled: true,
        third_party_enabled: false,
        toggle_supported: false,
        hooks: vec![
            entry(
                "memory.curation.after_turn",
                "Memory curation",
                HookSource::Builtin,
                HookTrustClassView::Builtin,
                &["after_turn"],
                true,
                Some("Keeps the memory index in step with what the agent learned."),
            ),
            entry(
                "github.pr_guard",
                "PR guard",
                HookSource::Extension,
                HookTrustClassView::Installed,
                &["before_capability"],
                false,
                Some("Off: third-party hooks are disabled (HOOKS_THIRD_PARTY_ENABLED)."),
            ),
            entry(
                "user.audit_log",
                "Audit log",
                HookSource::User,
                HookTrustClassView::SelfAuthored,
                &[],
                true,
                None,
            ),
        ],
    });
}
