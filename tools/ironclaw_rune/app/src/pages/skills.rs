//! Skills: installed skills with auto-activation, how each is listed to the
//! models (`listing`), their instructions (view and edit), removal, and a
//! catalog search to install more.

pub mod fixtures;
mod listing;

use crate::pages::common::controls::{
    Look, Size, button_sized, header_with, icon_button_sized, input, outlined_tag, refresh_icon,
    rule, section_title, spinner,
};
use crate::pages::common::ts::{body_semibold, sm_medium, xs};
use crate::pages::common::{Tone, card, empty_state, error_line, loading, notice_line, page_body};
use std::collections::HashMap;

use rune::{Cx, El, TextEdit, col, row, text};
use rune_kit::{Kit, Markdown, Switch};
use zlo_client::product_wire::{RebornSkillInfo, RebornSkillSourceKind};

use crate::design::kit::mono_editor;
use crate::design::motion;
use crate::icons;
use crate::jobs;
use crate::remote::config_sync;
use crate::state::State;

/// One catalog hit. Catalog rows are untyped JSON on the wire.
pub struct CatalogSkill {
    pub name: String,
    pub description: String,
}

#[derive(Default)]
pub struct SkillsState {
    pub skills: Vec<RebornSkillInfo>,
    /// Open skills and their SKILL.md (`None` while it loads).
    pub open: HashMap<String, Option<String>>,
    /// SKILL.md editor: the skill's name; its text is `editor_text`.
    pub editor: Option<String>,
    pub editor_text: TextEdit,
    /// Global switch: skills activate on their own when relevant.
    pub auto_learned: Option<bool>,
    pub query: TextEdit,
    pub results: Option<Result<Vec<CatalogSkill>, String>>,
    pub searching: bool,
    pub busy: Option<String>,
    pub confirm_remove: Option<String>,
    pub loaded: bool,
    pub error: Option<String>,
    pub notice: Option<String>,
    /// How each skill is listed to the models; `None` until read (or from
    /// a backend without it).
    pub listing: Option<zlo_client::skill_listing::RebornSkillListingResponse>,
    /// The skill whose pin is being written.
    pub pinning: Option<String>,
}

fn st(s: &mut State) -> &mut SkillsState {
    &mut s.pages.skills
}

/// The page became visible: load on first visit, refresh after.
pub fn opened(s: &mut State) {
    refresh(s);
}

pub fn refresh(s: &mut State) {
    load(s, false);
}

/// Re-list after something the person did here (install, remove, save, a
/// switch): cards arrive, leave and glide, switches slide to what stuck.
fn refresh_shown(s: &mut State) {
    load(s, true);
}

fn load(s: &mut State, shown: bool) {
    listing::refresh(s);
    jobs::run(
        s,
        "skills",
        |c| async move { c.skills().await },
        move |s, result, tx| {
            if shown {
                tx.animated();
            }
            let p = st(s);
            match result {
                Ok(list) => {
                    p.skills = list.skills;
                    p.auto_learned = Some(list.auto_activate_learned);
                    p.error = None;
                }
                Err(e) => p.error = Some(e.to_string()),
            }
            p.loaded = true;
        },
    );
}

fn toggle_content(s: &mut State, name: String) {
    let p = st(s);
    if p.open.remove(&name).is_some() {
        return;
    }
    p.open.insert(name.clone(), None);
    let job_name = name.clone();
    jobs::run(
        s,
        "skills",
        move |c| async move { c.skill_content(&job_name).await },
        move |s, result, tx| {
            // The person's View: the instructions wipe in under the card.
            tx.animated();
            let p = st(s);
            match result {
                Ok(skill) if p.open.contains_key(&name) => {
                    p.open.insert(name, Some(skill.content));
                }
                Ok(_) => {}
                Err(e) => {
                    p.open.remove(&name);
                    p.error = Some(e.to_string());
                }
            }
        },
    );
}

fn set_auto(s: &mut State, name: String, enabled: bool) {
    jobs::run(
        s,
        "skills",
        move |c| async move { c.set_skill_auto_activate(&name, enabled).await },
        |s, result, _| match result {
            // Re-list so the switch shows the stored value.
            Ok(_) => refresh_shown(s),
            Err(e) => st(s).error = Some(e.to_string()),
        },
    );
}

fn set_auto_learned(s: &mut State, enabled: bool) {
    jobs::run(
        s,
        "skills",
        move |c| async move { c.set_auto_activate_learned(enabled).await },
        |s, result, _| match result {
            Ok(_) => refresh_shown(s),
            Err(e) => st(s).error = Some(e.to_string()),
        },
    );
}

fn open_editor(s: &mut State, name: String) {
    let p = st(s);
    let Some(Some(content)) = p.open.get(&name) else {
        return;
    };
    p.editor_text = TextEdit::new(content.clone());
    p.editor_text.focused = true;
    p.editor = Some(name);
}

fn save_editor(s: &mut State) {
    let p = st(s);
    let Some(name) = p.editor.clone() else {
        return;
    };
    let content = p.editor_text.text.clone();
    p.busy = Some(name.clone());
    jobs::run(
        s,
        "skills",
        move |c| async move {
            c.update_skill(&name, &content).await?;
            // Read back what the gateway stored.
            c.skill_content(&name).await
        },
        |s, result, tx| {
            tx.animated();
            let p = st(s);
            p.busy = None;
            match result {
                Ok(skill) => {
                    p.notice = Some(format!("Saved /{}.", skill.name));
                    p.error = None;
                    p.editor = None;
                    p.open.insert(skill.name, Some(skill.content));
                    refresh_shown(s);
                }
                Err(e) => p.error = Some(e.to_string()),
            }
        },
    );
}

fn remove(s: &mut State, name: String) {
    let p = st(s);
    p.confirm_remove = None;
    p.busy = Some(name.clone());
    jobs::run(
        s,
        "skills",
        move |c| async move { c.remove_skill(&name).await },
        |s, result, tx| {
            tx.animated();
            let p = st(s);
            p.busy = None;
            match result {
                Ok(resp) => {
                    p.notice = Some(resp.message);
                    refresh_shown(s);
                }
                Err(e) => p.error = Some(e.to_string()),
            }
        },
    );
}

fn search(s: &mut State) {
    let p = st(s);
    let query = p.query.text.trim().to_string();
    if query.is_empty() || p.searching {
        return;
    }
    p.searching = true;
    p.error = None;
    jobs::run(
        s,
        "skills",
        move |c| async move { c.search_skills(&query).await },
        |s, result, tx| {
            // The person's search: the results wipe in.
            tx.animated();
            let p = st(s);
            p.searching = false;
            p.results = Some(match result {
                Ok(resp) => {
                    // Catalog hits first, then installed skills that match; the
                    // gateway searches installed skills even without a catalog.
                    let mut hits: Vec<CatalogSkill> = resp
                        .catalog
                        .iter()
                        .filter_map(|v| {
                            Some(CatalogSkill {
                                name: v.get("name")?.as_str()?.to_string(),
                                description: v
                                    .get("description")
                                    .and_then(|d| d.as_str())
                                    .unwrap_or_default()
                                    .to_string(),
                            })
                        })
                        .collect();
                    for x in resp.installed {
                        if !hits.iter().any(|h| h.name == x.name) {
                            hits.push(CatalogSkill {
                                name: x.name,
                                description: x.description,
                            });
                        }
                    }
                    match resp.catalog_error {
                        Some(e) if hits.is_empty() => Err(e),
                        // An empty registry URL means there is no online catalog.
                        None if hits.is_empty() && resp.registry_url.is_empty() => Err(
                            "No installed skill matches. No online skill catalog is connected."
                                .into(),
                        ),
                        _ => Ok(hits),
                    }
                }
                Err(e) => Err(e.to_string()),
            });
        },
    );
}

fn install(s: &mut State, name: String) {
    st(s).busy = Some(name.clone());
    jobs::run(
        s,
        "skills",
        move |c| async move { c.install_skill(&name).await },
        |s, result, tx| {
            tx.animated();
            let p = st(s);
            p.busy = None;
            match result {
                Ok(resp) if resp.success => {
                    p.notice = Some(resp.message);
                    refresh_shown(s);
                }
                Ok(resp) => p.error = Some(resp.message),
                Err(e) => p.error = Some(e.to_string()),
            }
        },
    );
}

/// The person's skills, theirs and those they installed, apart from the ones
/// every ZLO comes with: the first are what they come here for.
fn own_first(skills: &[RebornSkillInfo]) -> (Vec<&RebornSkillInfo>, Vec<&RebornSkillInfo>) {
    skills
        .iter()
        .partition(|x| x.source_kind != RebornSkillSourceKind::System)
}

fn render_skill(s: &State, k: &Kit, x: &RebornSkillInfo) -> El {
    let p = &s.palette;
    let sk = &s.pages.skills;
    // What the heading above it does not say.
    let source = match x.source_kind {
        RebornSkillSourceKind::System | RebornSkillSourceKind::User => None,
        RebornSkillSourceKind::Installed => Some("Installed"),
        RebornSkillSourceKind::Workspace => Some("Workspace"),
    };
    let open = sk.open.get(&x.name);
    let confirming = sk.confirm_remove.as_deref() == Some(x.name.as_str());
    let busy = sk.busy.as_deref() == Some(x.name.as_str());
    let editing = sk.editor.as_deref() == Some(x.name.as_str());

    let mut head = row()
        .w_full()
        .gap(8.)
        .center_y()
        .child(
            col()
                .grow(1.)
                .min_w(0.)
                .child(
                    text(format!("/{}", x.name))
                        .font(body_semibold())
                        .color(p.text),
                )
                .child(
                    text(x.description.clone())
                        .font(xs())
                        .color(p.text_muted)
                        .wrap(),
                ),
        )
        .children(source.map(|source| outlined_tag(p, Tone::Secondary, source)));
    // Built-in skills are read-only; the gateway rejects the toggle for them.
    if x.can_edit {
        let (name, on) = (x.name.clone(), x.auto_activate);
        head = head.child(
            Switch::new(on)
                .label(format!("Auto-activate {}", x.name))
                .hide_label()
                .on_toggle(move |s: &mut State| set_auto(s, name.clone(), !on))
                .build(k)
                .help("Activate automatically when relevant")
                .key(format!("auto-{}", x.name)),
        );
        // The gateway serves skill content only for editable skills.
        let name = x.name.clone();
        head = head.child(
            button_sized(
                if open.is_some() { "Hide" } else { "View" },
                Look::Ghost,
                Size::Small,
            )
            .on_press(move |s: &mut State| toggle_content(s, name.clone()))
            .build(k)
            .key(format!("view-{}", x.name))
            .press_scale(motion::press()),
        );
    }
    if x.can_edit && matches!(open, Some(Some(_))) && !editing {
        let name = x.name.clone();
        head = head.child(
            button_sized("Edit", Look::Ghost, Size::Small)
                .on_press(move |s: &mut State| open_editor(s, name.clone()))
                .build(k)
                .key(format!("edit-{}", x.name))
                .press_scale(motion::press()),
        );
    }
    if x.can_delete {
        let name = x.name.clone();
        head = head.child(if confirming {
            button_sized("Remove?", Look::Danger, Size::Small)
                .disabled(busy)
                .on_press(move |s: &mut State| remove(s, name.clone()))
                .build(k)
                .key(format!("confirm-remove-skill-{}", x.name))
                .press_scale(motion::press())
        } else {
            icon_button_sized(&icons::DELETE, "Remove skill", Size::Small)
                .label(format!("Remove {}", x.name))
                .on_press(move |s: &mut State| st(s).confirm_remove = Some(name.clone()))
                .build(k)
                .key(format!("remove-skill-{}", x.name))
                .press_scale(motion::press())
        });
    }

    // Keyed by name: installed or removed by the person, it arrives or
    // folds away and the rest glide.
    let mut c = card(p)
        .key(format!("skill-{}", x.name))
        .motion(motion::row_resort())
        .transition(motion::reveal())
        .child(head);
    if confirming && let Some(line) = config_sync::removed_there_too(s) {
        c = c.child(
            text(line)
                .font(xs())
                .color(p.text_muted)
                .wrap()
                .key(format!("removed-there-{}", x.name))
                .transition(motion::reveal()),
        );
    }
    if let Some(line) = listing::control(s, k, &x.name) {
        c = c.child(line);
    }
    if let Some(content) = open {
        // Each state of the open section is its own keyed part, so the
        // spinner, the instructions and the editor wipe open in turn.
        let part = match (content, editing) {
            (_, true) => "editing",
            (None, false) => "loading",
            (Some(_), false) => "reading",
        };
        c = c.child(
            match (content, editing) {
                (_, true) => col()
                    .w_full()
                    .gap(8.)
                    .child(rule(p))
                    .child(
                        mono_editor(&sk.editor_text)
                            .rows(8, 30)
                            .label(format!("/{} instructions", x.name))
                            .on_edit(|s: &mut State| &mut s.pages.skills.editor_text)
                            .build(k)
                            .key(format!("editor-{}", x.name)),
                    )
                    .child(
                        row()
                            .w_full()
                            .gap(8.)
                            .justify_end()
                            .child(
                                button_sized("Cancel", Look::Ghost, Size::Small)
                                    .on_press(|s: &mut State| st(s).editor = None)
                                    .build(k)
                                    .key(format!("cancel-edit-{}", x.name))
                                    .press_scale(motion::press()),
                            )
                            .child(
                                loading(
                                    button_sized("Save", Look::Primary, Size::Small)
                                        .on_press(|s: &mut State| save_editor(s)),
                                    busy,
                                )
                                .build(k)
                                .key(format!("save-edit-{}", x.name))
                                .press_scale(motion::press()),
                            ),
                    ),
                (None, false) => spinner(k),
                (Some(body), false) => {
                    let version = (body.as_str(), s.palette_rev, s.prefs.ui_font_size.to_bits());
                    col().w_full().gap(8.).child(rule(p)).child(rune::memo(
                        format!("skill-md-memo:{}", x.name),
                        version,
                        || {
                            Markdown::new(body.as_str())
                                .build(k)
                                .key(format!("skill-md-{}", x.name))
                        },
                    ))
                }
            }
            .key(part)
            .transition(motion::reveal()),
        );
    }
    c
}

fn render_results(s: &State, k: &Kit) -> Option<El> {
    let p = &s.palette;
    let sk = &s.pages.skills;
    let r = sk.results.as_ref()?;
    Some(match r {
        Err(e) => error_line(p, e),
        Ok(list) if list.is_empty() => empty_state(p, "No matching skills."),
        Ok(list) => col().w_full().children(list.iter().map(|hit| {
            let have = sk.skills.iter().any(|x| x.name == hit.name);
            let name = hit.name.clone();
            let busy = sk.busy.as_deref() == Some(hit.name.as_str());
            col()
                .key(format!("hit-{}", hit.name))
                .transition(motion::reveal())
                .w_full()
                .child(
                    row()
                        .w_full()
                        .gap(12.)
                        .py(8.)
                        .center_y()
                        .child(
                            col()
                                .grow(1.)
                                .min_w(0.)
                                .child(text(hit.name.clone()).font(sm_medium()).color(p.text))
                                .child(
                                    text(hit.description.clone())
                                        .font(xs())
                                        .color(p.text_muted)
                                        .wrap(),
                                ),
                        )
                        .child(if have {
                            outlined_tag(p, Tone::Success, "Installed")
                        } else {
                            loading(
                                button_sized("Install", Look::Outline, Size::Small)
                                    .on_press(move |s: &mut State| install(s, name.clone())),
                                busy,
                            )
                            .build(k)
                            .key(format!("install-skill-{}", hit.name))
                            .press_scale(motion::press())
                        }),
                )
                .child(rule(p))
        })),
    })
}

pub fn view(s: &State, _cx: &mut Cx<State>, k: &Kit, _layer: &mut Vec<El>) -> El {
    let p = &s.palette;
    let sk = &s.pages.skills;
    let actions = vec![
        refresh_icon()
            .on_press(|s: &mut State| refresh(s))
            .build(k)
            .key("refresh-skills")
            .press_scale(motion::press()),
    ];
    let mut body = col().w_full().child(header_with(p, "Skills", actions));
    if let Some(e) = &sk.error {
        body = body.child(error_line(p, e).key("skills-error"));
    }
    if let Some(n) = &sk.notice {
        body = body.child(notice_line(n, p.text_muted).key("skills-notice"));
    }
    if let Some(on) = sk.auto_learned {
        body = body.child(
            row()
                .w_full()
                .gap(12.)
                .pb(12.)
                .center_y()
                .child(
                    col()
                        .grow(1.)
                        .child(text("Auto-activate skills").font(sm_medium()).color(p.text))
                        .child(
                            text(if on {
                                "Skills turn on by themselves when a message matches them."
                            } else {
                                "Skills only run when you type /name in a message."
                            })
                            .font(xs())
                            .color(p.text_muted)
                            .wrap(),
                        ),
                )
                .child(
                    Switch::new(on)
                        .label("Auto-activate skills")
                        .hide_label()
                        .on_toggle(move |s: &mut State| set_auto_learned(s, !on))
                        .build(k)
                        .key("auto-learned"),
                ),
        );
    }
    body = body.child(
        row()
            .w_full()
            .gap(8.)
            .pb(12.)
            .center_y()
            .child(
                col().grow(1.).min_w(0.).child(
                    input(&sk.query)
                        .placeholder("Search skills")
                        .on_edit(|s: &mut State| &mut s.pages.skills.query)
                        .on_submit(|s: &mut State, _| search(s))
                        .build(k)
                        .key("skills-query"),
                ),
            )
            .child(
                loading(
                    button_sized("Search", Look::Outline, Size::Small)
                        .icon(&icons::SEARCH)
                        .on_press(|s: &mut State| search(s)),
                    sk.searching,
                )
                .build(k)
                .key("search-skills"),
            ),
    );
    if let Some(r) = render_results(s, k) {
        body = body.child(
            col()
                .key("skills-results")
                .transition(motion::reveal())
                .w_full()
                .pb(24.)
                .child(r),
        );
    }
    if sk.loaded && sk.skills.is_empty() {
        body = body.child(empty_state(p, "No skills installed.").key("skills-none"));
    }
    let mut list = col().key("skills").w_full().gap(12.);
    let (own, built_in) = own_first(&sk.skills);
    let below = if own.is_empty() { 0. } else { 16. };
    for (title, top, group) in [("Yours", 0., own), ("Built in", below, built_in)] {
        if !group.is_empty() {
            list = list.child(section_title(p, title, top).key(format!("group-{title}")));
        }
        list = list.children(group.into_iter().map(|x| render_skill(s, k, x)));
    }
    body = body.child(list);
    if let Some(others) = listing::others(s, k) {
        body = body.child(col().w_full().pt(12.).child(others));
    }
    page_body("skills-page", body)
}
