//! Settings → Plugins rendering; a plugin's own page and the consent sheet are
//! `plugin_view.rs`.

use crate::pages::common::controls::{
    Look, Size, button_sized, header_with, icon_button_sized, input, open_url, outlined_tag,
    refresh_icon, rule, section_title, spinner_line,
};
use crate::pages::common::ts::{body_semibold, sm, sm_medium, xs, xs_medium};
use crate::pages::common::{Tone, card, empty_state, error_line, loading, notice_line, page_body};
use rune::{Cx, El, TextStyle, col, el, row, text};
use rune_kit::Kit;
use zlo_client::plugins::PluginState;
use zlo_client::product_wire::{RebornExtensionCredentialSetup, RebornExtensionRegistryEntry};
use zlo_client::wire::InstalledExtension;

use super::drill::{self, Level};
use super::{MCP_AUTH, McpForm, Pairing, Setup};
use crate::design::{kit, motion};
use crate::icons;
use crate::jobs;
use crate::state::State;

pub fn page(s: &State, _cx: &mut Cx<State>, k: &Kit, layer: &mut Vec<El>) -> El {
    let p = &s.palette;
    let ext = &s.pages.extensions;
    super::plugin_view::consent_sheet(s, k, layer);
    if let Some(d) = &ext.detail {
        return drill::page(
            DRILL,
            Level::Detail,
            super::plugin_view::detail_page(s, k, d),
        );
    }
    let actions = vec![
        button_sized("MCP server", Look::Outline, Size::Small)
            .icon(&icons::PLUS)
            .on_press(|s: &mut State| super::toggle_mcp(s))
            .build(k)
            .key("add-mcp")
            .press_scale(motion::press()),
        loading(
            button_sized("Import bundle", Look::Outline, Size::Small)
                .help("Upload a tool bundle .zip (operator only)")
                .on_press(super::import_bundle),
            ext.importing,
        )
        .build(k)
        .key("import-bundle")
        .press_scale(motion::press()),
        refresh_icon()
            .on_press(|s: &mut State| super::refresh(s))
            .build(k)
            .key("refresh-extensions")
            .press_scale(motion::press()),
    ];
    let computer = render_computer(s, k);
    let computer_installed = ext.computer.installed();
    let mut installed: Vec<El> = Vec::new();
    let mut catalog: Vec<El> = Vec::new();
    if let Some(card) = computer {
        if computer_installed {
            installed.push(card);
        } else {
            catalog.push(card);
        }
    }
    installed.extend(
        ext.installed
            .iter()
            .enumerate()
            .map(|(ix, e)| render_installed(s, k, ix, e)),
    );
    catalog.extend(
        ext.catalog
            .iter()
            .filter(|e| !e.installed)
            .enumerate()
            .map(|(ix, e)| render_catalog(s, k, ix, e)),
    );
    let mut body = col().w_full().child(header_with(p, "Plugins", actions));
    if let Some(e) = &ext.error {
        body = body.child(error_line(p, e));
    }
    if let Some(n) = &ext.notice {
        body = body.child(notice_line(n, p.text_muted));
    }
    if let Some(f) = &ext.mcp {
        body = body.child(
            col()
                .key("mcp-drawer")
                .w_full()
                .pb(16.)
                .transition(motion::reveal())
                .child(render_mcp(s, k, f)),
        );
    }
    body = body.child(section_title(p, "Installed", 0.));
    if ext.loaded && installed.is_empty() {
        body = body.child(empty_state(p, "No plugins installed yet."));
    }
    body = body
        .child(col().w_full().gap(12.).children(installed))
        .child(section_title(p, "Available", 24.))
        .child(col().w_full().children(catalog));
    drill::page(DRILL, Level::List, page_body("extensions-page", body))
}

/// The Plugins list ↔ a plugin's page drill-down.
pub(super) const DRILL: &str = "plugins-drill";

fn render_pairing(s: &State, k: &Kit, pr: &Pairing) -> El {
    let p = &s.palette;
    // Which step the drawer shows: a step change crossfades in place.
    let part = match &pr.status {
        None => "checking",
        Some(st) if st.connected => "connected",
        Some(st) if st.pending.is_some() => "pending",
        Some(_) => "idle",
    };
    let body = match &pr.status {
        None => spinner_line(p, k, "Checking connection"),
        Some(st) if st.connected => row()
            .w_full()
            .gap(8.)
            .center_y()
            .child(outlined_tag(p, Tone::Success, "Connected"))
            .child(el().grow(1.))
            .child(
                loading(
                    button_sized("Disconnect", Look::Outline, Size::Small)
                        .on_press(|s: &mut State| super::unpair(s)),
                    pr.busy,
                )
                .build(k)
                .key("unpair")
                .press_scale(motion::press()),
            ),
        Some(st) => match &st.pending {
            Some(code) => {
                let mut actions = row().gap(8.).center_y();
                if let Some(url) = code.deep_link.clone() {
                    actions = actions.child(
                        button_sized("Open in chat app", Look::Outline, Size::Small)
                            .icon(&icons::EXTERNAL_LINK)
                            .on_press(move |_: &mut State, tx: &mut rune::Tx| open_url(tx, &url))
                            .build(k)
                            .key("pair-link")
                            .press_scale(motion::press()),
                    );
                }
                actions = actions
                    .child(
                        loading(
                            button_sized("New code", Look::Ghost, Size::Small)
                                .on_press(|s: &mut State| super::mint_pairing(s)),
                            pr.busy,
                        )
                        .build(k)
                        .key("pair-new")
                        .press_scale(motion::press()),
                    )
                    .child(waiting(s, p.text_muted));
                col()
                    .w_full()
                    .gap(8.)
                    .child(
                        text("Send this code to the bot from your chat app:")
                            .font(sm())
                            .color(p.text)
                            .wrap(),
                    )
                    .child(
                        row()
                            .gap(12.)
                            .center_y()
                            .child(
                                text(code.code.clone())
                                    .font(TextStyle::new(20., 600.).mono())
                                    .color(p.text)
                                    .selectable(true),
                            )
                            .child(
                                text(format!("expires {}", jobs::when(code.expires_at)))
                                    .font(xs())
                                    .color(p.text_muted),
                            ),
                    )
                    .child(actions)
            }
            None => row()
                .gap(8.)
                .center_y()
                .child(text("Not connected.").font(sm()).color(p.text))
                .child(
                    loading(
                        button_sized("Get a pairing code", Look::Primary, Size::Small)
                            .on_press(|s: &mut State| super::mint_pairing(s)),
                        pr.busy,
                    )
                    .build(k)
                    .key("pair-mint")
                    .press_scale(motion::press()),
                ),
        },
    };
    col()
        .key("pairing")
        .transition(motion::reveal())
        .w_full()
        .gap(8.)
        .child(rule(p))
        .child(
            body.key(format!("pairing-{part}"))
                .transition(motion::fade()),
        )
}

/// "Waiting for the bot" while a pairing code is out: the line breathes on
/// the small loaders' 15 fps clock while it waits (still under Reduce
/// Motion and the battery saver), so it reads as live without new chrome.
fn waiting(s: &State, color: rune::Color) -> El {
    let line = text("Waiting for the bot")
        .key("pair-waiting")
        .font(xs())
        .color(color);
    if crate::design::look::saving(s) {
        line
    } else {
        line.cycle(kit::loops::breathe(1.6, 0., &kit::loops::BREATH_45))
    }
}

fn render_mcp(s: &State, k: &Kit, form: &McpForm) -> El {
    let p = &s.palette;
    let auth = MCP_AUTH.iter().enumerate().map(|(ix, label)| {
        let look = crate::pages::common::choice_look(ix == form.auth);
        button_sized(*label, look, Size::Small)
            .on_press(move |s: &mut State| {
                if let Some(f) = s.pages.extensions.mcp.as_mut() {
                    f.auth = ix;
                }
            })
            .build(k)
            .key(format!("mcp-auth-{ix}"))
            .press_scale(motion::press())
    });
    card(p)
        .key("mcp-form")
        .child(
            text("Custom MCP server")
                .font(body_semibold())
                .color(p.text),
        )
        .child(
            input(&form.name)
                .placeholder("Name, e.g. Linear")
                .on_edit(|s: &mut State| super::mcp_input(s, false))
                .build(k)
                .key("mcp-name")
                .press_scale(motion::press()),
        )
        .child(
            input(&form.endpoint)
                .placeholder("https://example.com/mcp")
                .on_edit(|s: &mut State| super::mcp_input(s, true))
                .on_submit(|s: &mut State, _| super::submit_mcp(s))
                .build(k)
                .key("mcp-endpoint")
                .press_scale(motion::press()),
        )
        .child(
            row()
                .gap(8.)
                .center_y()
                .child(text("Sign-in").font(xs_medium()).color(p.text))
                .children(auth),
        )
        .child(
            row()
                .gap(8.)
                .child(
                    loading(
                        button_sized("Add server", Look::Primary, Size::Small)
                            .on_press(|s: &mut State| super::submit_mcp(s)),
                        form.submitting,
                    )
                    .build(k)
                    .key("mcp-add")
                    .press_scale(motion::press()),
                )
                .child(
                    button_sized("Cancel", Look::Ghost, Size::Small)
                        .on_press(|s: &mut State| super::toggle_mcp(s))
                        .build(k)
                        .key("mcp-cancel")
                        .press_scale(motion::press()),
                ),
        )
}

fn render_setup(s: &State, k: &Kit, e: &InstalledExtension, setup: &Setup) -> El {
    let p = &s.palette;
    let Some(view) = setup.view.as_ref() else {
        return spinner_line(p, k, "Loading setup")
            .key("setup-loading")
            .transition(motion::fade());
    };
    let needs_browser = view
        .secrets
        .iter()
        .any(|x| !x.provided && !matches!(x.setup, RebornExtensionCredentialSetup::ManualToken));
    // What to get and where: the setup's own answer, else the plugin's.
    let onboarding = view.onboarding.as_ref().or(e.onboarding.as_ref());
    let instructions = onboarding
        .and_then(|o| {
            o.credential_instructions
                .clone()
                .or(o.credential_next_step.clone())
        })
        .or(view.message.clone());
    let setup_url = onboarding.and_then(|o| o.setup_url.clone());

    // (prompt, optional, provided, placeholder), in input order.
    let prompts: Vec<(String, bool, bool, String)> = view
        .secrets
        .iter()
        .filter(|x| matches!(x.setup, RebornExtensionCredentialSetup::ManualToken))
        .map(|x| {
            let placeholder = if x.provided {
                "Saved. Paste a new value to replace it."
            } else {
                "Paste it here"
            };
            (
                // "github credential" is an id's word for it.
                match x.prompt.strip_suffix(" credential") {
                    Some(vendor) if vendor.eq_ignore_ascii_case(&e.display_name) => {
                        format!("{} token", e.display_name)
                    }
                    Some(vendor) => format!("{vendor} token"),
                    None => x.prompt.clone(),
                },
                x.optional,
                x.provided,
                placeholder.to_string(),
            )
        })
        .chain(view.fields.iter().map(|f| {
            (
                f.prompt.clone(),
                f.optional,
                false,
                f.placeholder.clone().unwrap_or_default(),
            )
        }))
        .collect();
    let rows = setup.inputs.iter().zip(prompts).enumerate().map(
        |(i, ((_, secret, edit), (prompt, optional, provided, placeholder)))| {
            let mut label = row()
                .gap(8.)
                .center_y()
                .child(text(prompt.clone()).font(xs_medium()).color(p.text));
            if optional {
                label = label.child(text("optional").font(xs()).color(p.text_muted));
            }
            if provided {
                label = label.child(outlined_tag(p, Tone::Success, "Saved"));
            }
            let field = input(edit)
                .placeholder(placeholder)
                .label(prompt)
                .on_edit(move |s: &mut State| super::setup_input(s, i));
            let field = if *secret { field.secure() } else { field };
            col()
                .w_full()
                .gap(4.)
                .child(label)
                .child(field.build(k).key(format!("setup-input-{i}")))
        },
    );

    let browser = super::browser_url(s);
    let mut buttons = row().gap(8.);
    if !setup.inputs.is_empty() {
        buttons = buttons.child(
            loading(
                button_sized("Save", Look::Primary, Size::Small)
                    .on_press(|s: &mut State| super::submit_setup(s)),
                setup.submitting,
            )
            .build(k)
            .key("submit-setup")
            .press_scale(motion::press()),
        );
    }
    if needs_browser {
        buttons = buttons.child(
            button_sized("Sign in via browser", Look::Outline, Size::Small)
                .icon(&icons::EXTERNAL_LINK)
                .on_press(move |_: &mut State, tx: &mut rune::Tx| open_url(tx, &browser))
                .build(k)
                .key("setup-in-browser")
                .press_scale(motion::press()),
        );
    }
    if let Some(url) = setup_url {
        buttons = buttons.child(
            button_sized("Where to get it", Look::Ghost, Size::Small)
                .icon(&icons::EXTERNAL_LINK)
                .on_press(move |_: &mut State, tx: &mut rune::Tx| open_url(tx, &url))
                .build(k)
                .key("setup-url")
                .press_scale(motion::press()),
        );
    }
    let mut c = col()
        .key("setup-form")
        .transition(motion::fade())
        .w_full()
        .gap(12.)
        .child(rule(p));
    if let Some(t) = instructions {
        c = c.child(text(t).font(sm()).color(p.text).wrap());
    }
    c.children(rows).child(buttons)
}

fn render_installed(s: &State, k: &Kit, ix: usize, e: &InstalledExtension) -> El {
    let p = &s.palette;
    let ext = &s.pages.extensions;
    let id = e.package_ref.id.as_str().to_string();
    let busy = ext.busy.as_deref() == Some(id.as_str());
    let confirming = ext.confirm_remove.as_deref() == Some(id.as_str());
    let setup = ext.setup.as_ref().filter(|x| x.id == id);
    let pairing = ext.pairing.as_ref().filter(|x| x.id == id);
    let state = e.installation_state;
    let channel = e.is_channel() && state == PluginState::Active;
    // Consent comes before setup: nothing of it runs until it is allowed.
    let held = matches!(state, PluginState::ConsentRequired | PluginState::Tampered);
    let state_tag = super::plugin_view::state_tag(p, state);
    let remove_button = if confirming {
        let id = id.clone();
        button_sized("Remove?", Look::Danger, Size::Small)
            .disabled(busy)
            .on_press(move |s: &mut State| super::remove(s, id.clone()))
            .build(k)
            .key(format!("confirm-remove-{ix}"))
            .press_scale(motion::press())
    } else {
        let id = id.clone();
        icon_button_sized(&icons::DELETE, "Remove", Size::Small)
            .disabled(busy)
            .on_press(move |s: &mut State| s.pages.extensions.confirm_remove = Some(id.clone()))
            .build(k)
            .key(format!("remove-{ix}"))
            .press_scale(motion::press())
    };
    let mut head = row()
        .w_full()
        .gap(8.)
        .center_y()
        .child(
            col()
                .grow(1.)
                .min_w(0.)
                .child(
                    text(e.display_name.clone())
                        .font(body_semibold())
                        .color(p.text),
                )
                .child(
                    text(e.description.clone())
                        .font(xs())
                        .color(p.text_muted)
                        .truncate(),
                ),
        )
        .child(state_tag);
    if channel {
        let pair_id = id.clone();
        head = head.child(
            button_sized(
                if pairing.is_some() {
                    "Close"
                } else {
                    "Connect"
                },
                Look::Outline,
                Size::Small,
            )
            .disabled(busy)
            .on_press(move |s: &mut State| super::toggle_pairing(s, pair_id.clone()))
            .build(k)
            .key(format!("pair-{ix}"))
            .press_scale(motion::press()),
        );
    }
    let setup_id = id.clone();
    if !held {
        head = head.child(
            button_sized(
                if setup.is_some() { "Close" } else { "Set up" },
                Look::Outline,
                Size::Small,
            )
            .disabled(busy)
            .on_press(move |s: &mut State| super::open_setup(s, setup_id.clone()))
            .build(k)
            .key(format!("setup-{ix}"))
            .press_scale(motion::press()),
        );
    }
    let open_id = id.clone();
    head = head
        .child(
            icon_button_sized(&icons::CHEVRON_RIGHT, "Plugin settings", Size::Small)
                .disabled(busy)
                .on_press(move |s: &mut State| super::plugin::open_detail(s, open_id.clone()))
                .build(k)
                .key(format!("open-{ix}"))
                .press_scale(motion::press()),
        )
        .child(remove_button);
    // Keyed by id: a plugin arriving or leaving after the person's own
    // install or remove wipes in or out, and the cards below glide.
    let mut c = card(p)
        .key(format!("ext-{id}"))
        .motion(motion::row_resort())
        .transition(motion::reveal())
        .child(head)
        .child(
            text(format!(
                "{}{}{}",
                if e.runtime == "mcp" {
                    "MCP server · "
                } else {
                    ""
                },
                crate::remote::everything::count(e.tools.len(), "tool"),
                e.version
                    .as_deref()
                    .map(|v| format!(" · v{v}"))
                    .unwrap_or_default()
            ))
            .font(xs())
            .color(p.text_muted),
        );
    if let Some(note) = super::plugin_view::held_note(s, k, ix, e) {
        c = c.child(note);
    }
    if let Some(err) = &e.activation_error {
        c = c.child(error_line(p, err).key("activation-error"));
    }
    if let Some(x) = setup {
        // The drawer wipes open under the head; inside it the spinner
        // gives way to the form in place.
        c = c.child(
            col()
                .key("setup")
                .w_full()
                .transition(motion::reveal())
                .child(render_setup(s, k, e, x)),
        );
    }
    if let Some(x) = pairing {
        c = c.child(render_pairing(s, k, x));
    }
    c
}

fn render_catalog(s: &State, k: &Kit, ix: usize, entry: &RebornExtensionRegistryEntry) -> El {
    let p = &s.palette;
    let busy = s.pages.extensions.busy.as_deref() == Some(entry.package_ref.id.as_str());
    let e = entry.clone();
    col()
        .key(format!("catalog-{}", entry.package_ref.id.as_str()))
        .motion(motion::row_resort())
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
                        .child(
                            text(entry.display_name.clone())
                                .font(sm_medium())
                                .color(p.text),
                        )
                        .child(
                            text(entry.description.clone())
                                .font(xs())
                                .color(p.text_muted)
                                .wrap(),
                        ),
                )
                // How the others run is ZLO's business, not the person's.
                .children(
                    (entry.runtime == "mcp")
                        .then(|| outlined_tag(p, Tone::Secondary, "MCP server")),
                )
                .child(
                    loading(
                        button_sized("Install", Look::Outline, Size::Small)
                            .on_press(move |s: &mut State| super::install(s, &e)),
                        busy,
                    )
                    .build(k)
                    .key(format!("install-{ix}"))
                    .press_scale(motion::press()),
                ),
        )
        .child(rule(p))
}

/// The Computer Use plugins: the engines the backend offers, one of which is
/// installed on its machine from its git repository's release. A card under
/// Installed, a row under Available; `None` while the backend has not
/// answered (or the person is not its operator).
fn render_computer(s: &State, k: &Kit) -> Option<El> {
    use super::computer;
    use zlo_client::computer_use::{ComputerUsePluginAction, ComputerUsePluginState};
    let p = &s.palette;
    let plugin = &s.pages.extensions.computer;
    let status = plugin.status.as_ref()?;
    if status.state == ComputerUsePluginState::Unsupported {
        return None;
    }
    let running = plugin.running();
    let busy = running.is_some() || plugin.restarting;
    let title = text("Computer Use").font(if plugin.installed() {
        body_semibold()
    } else {
        sm_medium()
    });
    let mut info = col().grow(1.).min_w(0.).child(title.color(p.text)).child(
        text(computer::summary(status))
            .font(xs())
            .color(p.text_muted)
            .wrap(),
    );
    // What the desktop still needs (Linux: no session, or GNOME Shell's
    // helper missing or not loaded yet).
    if let Some(guidance) = computer::guidance(s) {
        info = info.child(
            text(guidance)
                .font(xs())
                .color(p.text)
                .wrap()
                .key("computer-use-guidance"),
        );
    }
    let mut head = row().w_full().gap(8.).center_y().child(info).child(
        outlined_tag(
            p,
            Tone::Secondary,
            computer::target_line(status, &crate::remote::computer_label(s)),
        )
        .key("computer-use-target"),
    );
    match status.state {
        ComputerUsePluginState::NotInstalled if !status.engines.is_empty() => {
            head = head.child(outlined_tag(p, Tone::Secondary, "plugin"));
        }
        // A backend from before engine choice: one engine, one button.
        ComputerUsePluginState::NotInstalled => {
            head = head.child(outlined_tag(p, Tone::Secondary, "plugin"));
            head = head.child(
                loading(
                    button_sized("Install", Look::Outline, Size::Small)
                        .help("Download the computer-use engine from its git repository")
                        .disabled(busy)
                        .on_press(|s: &mut State| computer::install(s, None)),
                    running == Some(ComputerUsePluginAction::Install),
                )
                .build(k)
                .key("computer-install")
                .press_scale(motion::press()),
            );
        }
        ComputerUsePluginState::Installed => {
            let tag = if status.restart_needed {
                outlined_tag(p, Tone::Warning, "Restart needed")
            } else if status.active {
                outlined_tag(p, Tone::Success, "Active")
            } else {
                outlined_tag(p, Tone::Secondary, "Disabled")
            };
            head = head.child(tag);
            let remove = if plugin.confirm_remove {
                loading(
                    button_sized("Remove?", Look::Danger, Size::Small)
                        .disabled(busy)
                        .on_press(|s: &mut State| computer::remove(s)),
                    running == Some(ComputerUsePluginAction::Remove),
                )
                .build(k)
                .key("computer-confirm-remove")
                .press_scale(motion::press())
            } else {
                icon_button_sized(&icons::DELETE, "Remove", Size::Small)
                    .disabled(busy)
                    .on_press(|s: &mut State| computer::ask_remove(s))
                    .build(k)
                    .key("computer-remove")
                    .press_scale(motion::press())
            };
            head = head.child(remove);
        }
        ComputerUsePluginState::BuiltIn | ComputerUsePluginState::Unsupported => {
            head = head.child(outlined_tag(p, Tone::Success, "Built in"));
        }
    }
    let mut body = col().w_full().gap(8.).child(head);
    let choosing = matches!(
        status.state,
        ComputerUsePluginState::NotInstalled | ComputerUsePluginState::Installed
    ) && !status.turned_off;
    if choosing {
        for offer in &status.engines {
            body = body.child(render_engine_offer(s, k, status, offer, busy));
        }
    }
    if status.restart_needed {
        if computer::can_restart_here(s) {
            body = body.child(
                row().gap(8.).center_y().child(
                    loading(
                        button_sized("Restart ZLO backend", Look::Primary, Size::Small)
                            .help("Running threads stop")
                            .disabled(busy)
                            .on_press(|s: &mut State| computer::restart(s)),
                        plugin.restarting,
                    )
                    .build(k)
                    .key("computer-restart")
                    .press_scale(motion::press()),
                ),
            );
        } else {
            body = body.child(
                text(format!(
                    "Restart ZLO on {} to finish.",
                    crate::cli_install::backend_host(s)
                ))
                .font(xs())
                .color(p.text_muted),
            );
        }
    }
    if status.engines.is_empty() || plugin.installed() {
        body = body.child(
            text(format!("{} · {}", status.source, status.release))
                .font(xs())
                .color(p.text_muted)
                .truncate(),
        );
    }
    if running.is_none()
        && let Some(e) = plugin.failure()
    {
        body = body.child(error_line(p, e).key("computer-error"));
    }
    Some(if plugin.installed() {
        card(p)
            .key("ext-computer-use")
            .motion(motion::row_resort())
            .transition(motion::reveal())
            .child(body)
    } else {
        col()
            .key("catalog-computer-use")
            .motion(motion::row_resort())
            .transition(motion::reveal())
            .w_full()
            .child(col().w_full().py(8.).child(body))
            .child(rule(p))
    })
}

/// One engine on offer: its name and line, and what the person can do with
/// it here (it is in use, Install / Switch, Update, or not for this computer).
fn render_engine_offer(
    s: &State,
    k: &Kit,
    status: &zlo_client::computer_use::ComputerUsePluginStatus,
    offer: &zlo_client::computer_use::ComputerUseEngineOffer,
    busy: bool,
) -> El {
    use super::computer;
    use zlo_client::computer_use::ComputerUsePluginAction;
    let p = &s.palette;
    let plugin = &s.pages.extensions.computer;
    let in_use = status.engine.as_deref() == Some(offer.engine.as_str());
    let name = match (&offer.version, in_use) {
        (Some(version), true) => format!("{} {version}", offer.name),
        _ => offer.name.clone(),
    };
    let info = col()
        .grow(1.)
        .min_w(0.)
        .child(text(name).font(sm_medium()).color(p.text))
        .child(
            text(offer.summary.clone())
                .font(xs())
                .color(p.text_muted)
                .wrap(),
        );
    let mut line = row().w_full().gap(8.).center_y().child(info);
    let installing = plugin.running() == Some(ComputerUsePluginAction::Install)
        && plugin.running_engine() == Some(offer.engine.as_str());
    let action = |label: &'static str, help: String| {
        let engine = offer.engine.clone();
        loading(
            button_sized(label, Look::Outline, Size::Small)
                .help(help)
                .disabled(busy)
                .on_press(move |s: &mut State| computer::install(s, Some(engine.clone()))),
            installing,
        )
        .build(k)
        .key(format!("computer-engine-{}", offer.engine))
        .press_scale(motion::press())
    };
    line = if in_use && offer.update_available {
        // The release may be one the engine's repository published after
        // this ZLO was built: the backend looks when Plugins opens.
        line.child(action(
            "Update",
            format!("Install {}, this engine's newest release", offer.release),
        ))
    } else if in_use {
        line.child(outlined_tag(p, Tone::Success, "In use"))
    } else if !offer.available {
        line.child(text("Not for this computer").font(xs()).color(p.text_muted))
    } else if status.engine.is_some() {
        line.child(action(
            "Switch",
            "Install this engine instead of the one in use".to_string(),
        ))
    } else {
        line.child(action(
            "Install",
            "Download this engine from its git repository".to_string(),
        ))
    };
    line.key(format!("computer-offer-{}", offer.engine))
}
