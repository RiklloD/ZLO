//! Cards for requests agents raise (a secret, a machine to link) and the
//! Computers page's "Cloud & agent-only links" section (agent links that
//! reach no saved computer; a saved computer's link is on its own card). Behaviour lives in
//! `remote::linked`; this file only draws.

use rune::{El, col, row, text};
use rune_kit::Kit;

use super::common::controls::{input, muted, press_button, styled};
use super::common::ts::{MONO_XS, sm, sm_medium, xs};
use super::common::{
    Btn, Tone, XS, block_fill, error_line, glyph, label, notice_line, rows_card, tag,
};
use super::flash;
use crate::design::motion;
use crate::remote::linked::{self, access_label, preference_label};
use crate::state::State;
use zlo_client::peer::{AgentRequestKind, AgentRequestView, SecretDelivery, SecretField};

/// Pending requests, those of `thread` only when given.
pub fn cards(s: &State, k: &Kit, thread: Option<&str>) -> Vec<El> {
    s.remote
        .linked
        .requests
        .iter()
        .filter(|r| thread.is_none_or(|t| r.thread_id == t))
        .map(|r| card(s, k, r, thread.is_none()))
        .collect()
}

/// Whether `thread` has a request waiting on the person: its transcript
/// ends with the cards.
pub fn waiting(s: &State, thread: &str) -> bool {
    s.remote
        .linked
        .requests
        .iter()
        .any(|r| r.thread_id == thread)
}

/// `from`: say which thread asked (the Computers page lists every thread's).
fn card(s: &State, k: &Kit, r: &AgentRequestView, from: bool) -> El {
    let p = &s.palette;
    let id = r.request_id.clone();
    let busy = s.remote.linked.answering.as_deref() == Some(id.as_str());
    // Keyed by request: one an agent raises lands at once (a poll); one the
    // person answers folds away and the rest glide up.
    let mut body = col()
        .key(format!("agent-request-{id}"))
        .motion(motion::row_resort())
        .transition(motion::reveal())
        .w_full()
        .padding(14.)
        .gap(8.)
        .radius(10.)
        .border(1., p.border)
        .fill(p.surface);
    let from_line = r
        .thread_title
        .clone()
        .map(|t| format!("From “{t}”"))
        .unwrap_or_else(|| "From an agent".into());
    match &r.kind {
        AgentRequestKind::Secret {
            label,
            reason,
            url,
            placeholder,
            delivery,
            fields,
        } => {
            body = body
                .padding(6.)
                .pt(12.)
                .gap(10.)
                .child(secret_header(s, label, *delivery));
            body = body.child(secret_panel(
                s,
                k,
                &id,
                busy,
                SecretAsk {
                    label,
                    reason,
                    url: url.as_deref(),
                    placeholder: placeholder.as_deref(),
                    fields,
                },
            ));
        }
        AgentRequestKind::EnvironmentLink {
            hint,
            environment_id,
            url,
            access,
        } => {
            let wanted = access.unwrap_or(s.remote.linked.access.0);
            let title = match hint {
                Some(h) => format!("Link “{h}” so agents here can work there"),
                None => "Link another computer so agents here can work there".into(),
            };
            body = body
                .child(
                    row()
                        .gap(8.)
                        .center_y()
                        .child(rune::icon(&crate::icons::NETWORK, 15.).color(p.text_muted))
                        .child(text(title).font(sm_medium()).color(p.text).wrap())
                        .child(tag(p, access_label(wanted), Tone::Secondary)),
                )
                .child(styled(
                    "Pick a linked computer, or enter the other computer's address and a link code made there (Settings → Computers → Make a link code, or `zlo pair --link operate`). Only paste a code for an address you trust: it is sent there.",
                    xs(),
                    p.text_muted,
                ).wrap());
            // Already-linked computers: one click.
            if let Some(Ok(links)) = &s.remote.linked.links {
                let mut picks = row().gap(6.).flex_wrap();
                for l in links.iter().filter(|l| !l.revoked) {
                    let (rid, env) = (id.clone(), l.environment_id.clone());
                    let preselected = environment_id.as_deref() == Some(l.environment_id.as_str())
                        || hint.as_deref().is_some_and(|h| {
                            l.label
                                .to_ascii_lowercase()
                                .contains(&h.to_ascii_lowercase())
                        });
                    picks = picks.child(press_button(
                        k,
                        &format!("link-pick-{id}-{}", l.environment_id),
                        &l.label,
                        if preselected {
                            Btn::Primary
                        } else {
                            Btn::Secondary
                        },
                        None,
                        busy,
                        move |s| linked::answer_with_link(s, rid.clone(), env.clone(), wanted),
                    ));
                }
                body = body.child(picks);
            }
            let (uid, cid, nid) = (id.clone(), id.clone(), id.clone());
            let url_edit = s.remote.linked.request_urls.get(&id);
            let code_edit = s.remote.linked.request_codes.get(&id);
            let url_placeholder = url
                .clone()
                .unwrap_or_else(|| "https://vps.tailnet.ts.net".into());
            body = body.child(
                row()
                    .w_full()
                    .gap(6.)
                    .center_y()
                    .child(
                        input(url_edit.unwrap_or(&EMPTY))
                            .placeholder(url_placeholder)
                            .label("Address")
                            .on_edit(move |s: &mut State| linked::request_url(s, &uid))
                            .build(k)
                            .key(format!("link-url-{id}"))
                            .grow(1.)
                            .min_w(0.),
                    )
                    .child(
                        input(code_edit.unwrap_or(&EMPTY))
                            .placeholder("7KQ2-M9XD-4TRA")
                            .label("Link code")
                            .on_edit(move |s: &mut State| linked::request_code(s, &cid))
                            .build(k)
                            .key(format!("link-code-{id}"))
                            .w(150.),
                    )
                    .child(press_button(
                        k,
                        &format!("link-new-{id}"),
                        "Link",
                        Btn::Primary,
                        None,
                        busy,
                        move |s| linked::answer_with_new_link(s, nid.clone()),
                    )),
            );
            let decline_id = id.clone();
            body = body.child(press_button(
                k,
                &format!("link-decline-{id}"),
                "Decline",
                Btn::Ghost,
                None,
                false,
                move |s| linked::decline(s, decline_id.clone()),
            ));
        }
    }
    if let Some(e) = s.remote.linked.request_errors.get(&id) {
        body = body.child(
            styled(e.clone(), xs(), p.danger)
                .wrap()
                .key("error")
                .transition(motion::reveal()),
        );
    }
    if from {
        body = body.child(styled(from_line, xs(), p.text_muted));
    }
    body
}

/// What a secret card asks for.
struct SecretAsk<'a> {
    label: &'a str,
    reason: &'a str,
    url: Option<&'a str>,
    placeholder: Option<&'a str>,
    fields: &'a [SecretField],
}

/// Where an answered secret goes, said in the card's corner.
pub fn delivery_note(delivery: SecretDelivery) -> &'static str {
    match delivery {
        SecretDelivery::File => "Private file, 24 hours",
        SecretDelivery::SecretRef => "Used once, never shown",
    }
}

/// t3code's secret header: a key, the label, and where the value goes.
fn secret_header(s: &State, label: &str, delivery: SecretDelivery) -> El {
    let p = &s.palette;
    row()
        .w_full()
        .px(8.)
        .gap(10.)
        .center_y()
        .child(rune::icon(&crate::icons::KEY_ROUND, 16.).color(p.warning))
        .child(
            text(label.to_string())
                .font(sm_medium())
                .color(p.text)
                .truncate()
                .min_w(0.)
                .grow(1.),
        )
        .child(
            row()
                .gap(5.)
                .center_y()
                .child(rune::icon(&crate::icons::SHIELD_CHECK, 13.).color(p.text_muted))
                .child(styled(delivery_note(delivery), xs(), p.text_muted)),
        )
}

/// The inset panel: why, the setup page's host as a link, then the
/// field(s) with Save securely and Decline.
fn secret_panel(s: &State, k: &Kit, id: &str, busy: bool, ask: SecretAsk<'_>) -> El {
    let p = &s.palette;
    let mut panel = col()
        .w_full()
        .padding(10.)
        .gap(10.)
        .radius(8.)
        .fill(p.surface_raised);
    panel = panel.child(styled(ask.reason.to_string(), sm(), p.text_muted).wrap());
    if let Some(url) = ask.url {
        let target = url.to_string();
        panel = panel.child(
            row()
                .key(format!("secret-url-{id}"))
                .role("link")
                .label(format!("Open {}", link_host(url)))
                .gap(3.)
                .center_y()
                .cursor(rune::Cursor::Pointer)
                .press_scale(motion::press())
                .on_press(move |_: &mut State, tx: &mut rune::Tx| {
                    super::common::controls::open_url(tx, &target)
                })
                .child(styled(link_host(url), sm(), p.text))
                .child(rune::icon(&crate::icons::ARROW_UP_RIGHT, 13.).color(p.text_muted)),
        );
    }
    let save_id = id.to_string();
    let mut save = super::common::loading(
        super::common::button("Save securely", Btn::Secondary)
            .shortcut("\u{21b5}")
            .show_shortcut(),
        busy,
    );
    if !busy {
        save = save.on_press(move |s: &mut State| linked::save_secret(s, save_id.clone()));
    }
    let save = super::common::pressable(save.build(k)).key(format!("secret-save-{id}"));
    let decline_id = id.to_string();
    let decline = press_button(
        k,
        &format!("secret-decline-{id}"),
        "Decline",
        Btn::Ghost,
        None,
        false,
        move |s| linked::decline(s, decline_id.clone()),
    );
    if ask.fields.is_empty() {
        let field = secret_field(s, k, id, None, ask.label, ask.placeholder, true);
        panel = panel.child(
            row()
                .w_full()
                .gap(8.)
                .center_y()
                .child(field.grow(1.).min_w(0.))
                .child(save)
                .child(decline),
        );
    } else {
        for f in ask.fields {
            panel = panel.child(secret_field(
                s,
                k,
                id,
                Some(&f.name),
                &f.label,
                f.placeholder.as_deref(),
                f.secret,
            ));
        }
        panel = panel.child(
            row()
                .w_full()
                .gap(8.)
                .center_y()
                .justify_end()
                .child(save)
                .child(decline),
        );
    }
    panel
}

/// One input: masked (with the eye to show it) unless `masked` is false.
/// Enter saves the card.
fn secret_field(
    s: &State,
    k: &Kit,
    id: &str,
    field: Option<&str>,
    label: &str,
    placeholder: Option<&str>,
    masked: bool,
) -> El {
    let p = &s.palette;
    let key = linked::input_key(id, field);
    let edit = s
        .remote
        .linked
        .secret_inputs
        .get(&key)
        .unwrap_or(if masked { &EMPTY_SECRET } else { &EMPTY });
    let shown = s.remote.linked.revealed.contains(&key);
    let (edit_key, submit_id) = (key.clone(), id.to_string());
    let mut input =
        input(edit)
            .placeholder(placeholder.map(str::to_string).unwrap_or_else(|| {
                "Value, or a 1Password reference (op://vault/item/field)".into()
            }))
            .label(label.to_string())
            .on_edit(move |s: &mut State| linked::secret_input(s, &edit_key, masked))
            .on_submit(move |s: &mut State, _: &mut rune::Tx| {
                linked::save_secret(s, submit_id.clone())
            });
    if masked {
        let toggle_key = key.clone();
        input = input.revealed(shown).trailing(
            super::common::controls::icon_button_sized(
                if shown {
                    &crate::icons::EYE_OFF
                } else {
                    &crate::icons::EYE
                },
                if shown { "Hide" } else { "Show" },
                super::common::controls::Size::XSmall,
            )
            .on_press(move |s: &mut State| linked::toggle_reveal(s, &toggle_key))
            .build(k)
            .key("reveal")
            .press_scale(motion::press()),
        );
    }
    let mut out = input.build(k).key(format!("secret-input-{key}"));
    if field.is_some() {
        out = col()
            .w_full()
            .gap(4.)
            .child(styled(label.to_string(), xs(), p.text_muted))
            .child(out.w_full());
    }
    out
}

/// `https://accounts.google.com/o/oauth2?x` → `accounts.google.com`.
pub fn link_host(url: &str) -> String {
    let rest = url.split_once("://").map_or(url, |(_, rest)| rest);
    let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
    let host = authority.rsplit('@').next().unwrap_or_default();
    let host = match host.strip_prefix('[') {
        Some(v6) => v6.split(']').next().unwrap_or_default(),
        None => host.split(':').next().unwrap_or_default(),
    };
    if host.is_empty() {
        url.to_string()
    } else {
        host.to_string()
    }
}

static EMPTY: std::sync::LazyLock<rune::TextEdit> =
    std::sync::LazyLock::new(|| rune::TextEdit::new(""));
static EMPTY_SECRET: std::sync::LazyLock<rune::TextEdit> =
    std::sync::LazyLock::new(|| rune::TextEdit::new("").secure());

/// Settings → Computers: the heading over [`linked_section`].
pub(crate) const LINKS_HEADING: &str = "Cloud & agent-only links";

/// Whether the agent link to `env` belongs to a saved computer, whose
/// card's Agents rows show its access, state and Balance: it is left out
/// of this section.
pub(crate) fn shown_on_computer_card(s: &State, env: &str) -> bool {
    crate::remote::saved(s)
        .iter()
        .any(|e| e.environment_id == env)
}

/// The links this section lists: every one that is no saved computer's.
pub(crate) fn listed_links(s: &State) -> Vec<&zlo_client::peer::PeerLinkSummary> {
    match &s.remote.linked.links {
        Some(Ok(links)) => links
            .iter()
            .filter(|l| !shown_on_computer_card(s, &l.environment_id))
            .collect(),
        _ => Vec::new(),
    }
}

pub fn linked_section(s: &State, k: &Kit) -> El {
    let p = &s.palette;
    let l = &s.remote.linked;
    let mut card = col().w_full().padding(16.).gap(10.);
    if let Some(e) = &l.error {
        card = card.child(error_line(p, e).key("linked-error"));
    }
    if let Some(n) = &l.notice {
        card = card.child(notice_line(n, p.success).key("linked-notice"));
    }
    match &l.links {
        None => {
            card = card.child(muted(
                p,
                if l.loading {
                    "Loading…"
                } else {
                    "Not loaded."
                },
            ))
        }
        Some(Err(e)) => card = card.child(styled(e.clone(), xs(), p.danger).wrap()),
        Some(Ok(_)) if listed_links(s).is_empty() => {
            card = card.child(muted(
                p,
                "No cloud or agent-only links. A computer above is linked on its own card.",
            ));
        }
        Some(Ok(_)) => {
            for link in listed_links(s) {
                let env = link.environment_id.clone();
                let pref = link.preference;
                let access_tone =
                    if link.access == zlo_client::environment_access::PeerLinkAccess::Full {
                        Tone::Warning
                    } else {
                        Tone::Secondary
                    };
                let cloud = crate::pages::computers::is_cloud_link(&link.urls);
                let mut caption = format!("until {}", link.expires_at.format("%Y-%m-%d"));
                if let Some(url) = link.urls.first() {
                    caption.push_str(&format!(
                        " · {}",
                        url.strip_prefix("https://").unwrap_or(url)
                    ));
                }
                let confirming = l.confirm_forget.as_deref() == Some(env.as_str());
                let (e1, e2, e3) = (env.clone(), env.clone(), env.clone());
                let forget = if confirming {
                    press_button(
                        k,
                        &format!("forget-confirm-{env}"),
                        "Forget here",
                        Btn::Danger,
                        None,
                        false,
                        move |s| linked::forget(s, e1.clone()),
                    )
                } else {
                    press_button(
                        k,
                        &format!("forget-{env}"),
                        "Forget",
                        Btn::Ghost,
                        None,
                        false,
                        move |s| linked::ask_forget(s, e2.clone()),
                    )
                };
                card = card.child(
                    row()
                        .key(format!("link-{env}"))
                        .motion(motion::row_resort())
                        .w_full()
                        .gap(10.)
                        .center_y()
                        .child(
                            row()
                                .w(28.)
                                .h(28.)
                                .center()
                                .radius(8.)
                                .fill(block_fill(p))
                                .child(glyph(
                                    if cloud {
                                        &crate::icons::CLOUD
                                    } else {
                                        &crate::icons::BOT
                                    },
                                    14.,
                                    p.text_muted,
                                )),
                        )
                        .child(
                            col()
                                .grow(1.)
                                .min_w(0.)
                                .gap(2.)
                                .child(
                                    row()
                                        .gap(6.)
                                        .center_y()
                                        .child(
                                            text(link.label.clone())
                                                .font(sm_medium())
                                                .color(p.text),
                                        )
                                        .child(tag(p, access_label(link.access), access_tone))
                                        .children(
                                            link.revoked.then(|| tag(p, "Revoked", Tone::Danger)),
                                        ),
                                )
                                .child(styled(caption, MONO_XS, p.text_muted).truncate().min_w(0.))
                                .children(
                                    linked::expiry_note(link, chrono::Utc::now())
                                        .map(|note| styled(note, xs(), p.warning).wrap()),
                                ),
                        )
                        .child(press_button(
                            k,
                            &format!("pref-{env}"),
                            &format!("Balance: {}", preference_label(pref)),
                            Btn::Secondary,
                            None,
                            false,
                            move |s| linked::cycle_preference(s, e3.clone(), pref),
                        ))
                        .child(forget),
                );
                card = card.children(super::link_tasks::rows(s, k, &env));
            }
        }
    }
    // Disclosure row: Link another computer by code
    let form_open = s.remote.page.linked_form_open || l.link_code.is_some();
    let mut link_zone = col().key("link-computer-disclosure").w_full();
    link_zone = link_zone.child(
        row()
            .key("link-computer-toggle")
            .w_full()
            .h(44.)
            .px(16.)
            .gap(8.)
            .center_y()
            .on_press(|s: &mut State| {
                s.remote.page.linked_form_open = !s.remote.page.linked_form_open;
            })
            .child(glyph(
                if form_open {
                    &crate::icons::CHEVRON_DOWN
                } else {
                    &crate::icons::CHEVRON_RIGHT
                },
                14.,
                p.text_muted,
            ))
            .child(label(
                "Link another computer by code",
                XS,
                500.,
                p.text_muted,
            )),
    );
    if form_open {
        let mut form = col()
            .key("link-computer-form")
            .transition(motion::reveal())
            .w_full()
            .px(16.)
            .pb(16.)
            .gap(10.)
            .child(
                row()
                    .w_full()
                    .gap(8.)
                    .center_y()
                    .child(
                        input(&l.url_input)
                            .placeholder("https://vps.tailnet.ts.net")
                            .label("Its address")
                            .on_edit(|s: &mut State| &mut s.remote.linked.url_input)
                            .build(k)
                            .key("link-url")
                            .grow(1.)
                            .min_w(0.),
                    )
                    .child(
                        input(&l.code_input)
                            .placeholder("Link code")
                            .label("Link code")
                            .on_edit(|s: &mut State| &mut s.remote.linked.code_input)
                            .on_submit(|s: &mut State, _: &mut rune::Tx| linked::link(s))
                            .build(k)
                            .key("link-code")
                            .w(150.),
                    )
                    .child(press_button(
                        k,
                        "access-pick",
                        access_label(l.access.0),
                        Btn::Secondary,
                        None,
                        false,
                        linked::cycle_access,
                    ))
                    .child(press_button(
                        k,
                        "link-submit",
                        "Link",
                        Btn::Secondary,
                        None,
                        l.linking,
                        linked::link,
                    )),
            )
            .child(
                row()
                    .w_full()
                    .gap(10.)
                    .center_y()
                    .child(
                        muted(
                            p,
                            "Let another computer's agents work here: make a one-time link code with the access picked above.",
                        )
                        .grow(1.),
                    )
                    .child(press_button(
                        k,
                        "make-link-code",
                        "Make a link code",
                        Btn::Secondary,
                        None,
                        l.issuing,
                        linked::issue_link_code,
                    )),
            );
        if let Some(code) = &l.link_code {
            let shown = code.code.clone();
            let copied = flash::shows(s, "copy-link-code");
            form = form.child(
                row()
                    .key("link-code-shown")
                    .transition(motion::reveal())
                    .gap(12.)
                    .center_y()
                    .child(
                        text(code.code.clone())
                            .font(rune::TextStyle::new(20., 600.).mono())
                            .color(p.text)
                            .selectable(true),
                    )
                    .child(styled(
                        format!(
                            "{} · expires {}",
                            access_label(code.access),
                            crate::jobs::when(code.expires_at)
                        ),
                        xs(),
                        p.text_muted,
                    ))
                    .child(
                        super::common::button(if copied { "Copied" } else { "Copy" }, Btn::Ghost)
                            .icon(if copied {
                                &crate::icons::CHECK
                            } else {
                                &crate::icons::COPY
                            })
                            .rolling("copy-link-code-label")
                            .on_press(move |s: &mut State, tx: &mut rune::Tx| {
                                tx.copy(shown.clone());
                                flash::flash(s, "copy-link-code", tx);
                            })
                            .build(k)
                            .key("copy-link-code")
                            .press_scale(motion::press()),
                    ),
            );
        }
        link_zone = link_zone.child(form);
    }
    let mut out = col()
        .w_full()
        .gap(8.)
        .child(rows_card(p, [card, link_zone]));
    let pending = cards(s, k, None);
    if !pending.is_empty() {
        out = out
            .child(styled("Waiting for you", xs(), p.text_muted))
            .children(pending);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links_show_only_their_host() {
        assert_eq!(
            link_host("https://accounts.google.com/o/oauth2/auth?x=1"),
            "accounts.google.com"
        );
        assert_eq!(
            link_host("http://user:pw@example.com:8080/a"),
            "example.com"
        );
        assert_eq!(link_host("https://[::1]:3000/"), "::1");
        assert_eq!(link_host("not a url"), "not a url");
    }
}
