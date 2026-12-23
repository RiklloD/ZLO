//! t3code's sidebar hover card: rest the pointer on a card and, after a
//! beat, a small card beside it lists what the row itself has no room for
//! (profile, computer, branch, folder, model), plus what applies only
//! sometimes (delegated from, imported, automation, an error or a limit).
//! Moving to another card while one is open switches at once; leaving both
//! the card and its details closes it after a short linger.

use std::time::Duration;

use rune::{El, col, row};
use rune_kit::{HoverCard, Kit, Placement};
use zlo_client::environments::THIS_MAC;
use zlo_client::inbox::{InboxEngine, InboxRow, InboxStatus};

use crate::design::Palette;
use crate::icons;
use crate::state::State;
use crate::workspace::inbox::merged::{self, Entry, RowId};
use crate::workspace::inbox::{title_of, wake_label};
use crate::workspace::ui::{self, XS, t};

use super::mark::{MARK_SIZE, imported_label, imported_logo, profile_mark};

/// How long the pointer rests on a card before its details open (t3code's
/// preview card waits about as long).
const OPEN_DELAY: Duration = Duration::from_millis(650);
/// How long the details stay after the pointer leaves card and details.
const LINGER: Duration = Duration::from_millis(160);

/// The details' width.
const WIDTH: f32 = 280.;
/// The window's narrowest width (`main.rs`'s `min_size`).
const MIN_WINDOW_WIDTH: f32 = 720.;

/// The card under the pointer and the open details.
#[derive(Debug, Default)]
pub(in crate::workspace) struct Hover {
    /// The card the pointer is over (its hover-only pin shows).
    pub row: Option<RowId>,
    /// The card whose details are open.
    pub open: Option<RowId>,
    /// The pointer is over the open details themselves.
    over_card: bool,
    /// Bumped by every enter and leave: a timer from before one is stale.
    generation: u64,
}

/// The details' key; the card wrapper is keyed `{key}-trigger`.
pub(in crate::workspace) fn details_key(id: &RowId) -> String {
    format!("row-details-{}", id.key())
}

/// The pointer entered or left card `id`.
pub(in crate::workspace) fn card_hover(s: &mut State, id: &RowId, inside: bool) {
    let hover = &mut s.workspace.inbox.hover;
    hover.generation += 1;
    let generation = hover.generation;
    if inside {
        hover.row = Some(id.clone());
        match &hover.open {
            Some(open) if open == id => {}
            // Gliding from one card to the next keeps the details up.
            Some(_) => hover.open = Some(id.clone()),
            None => {
                let id = id.clone();
                crate::jobs::after_if(s, OPEN_DELAY, move |s, _| {
                    let inbox = &mut s.workspace.inbox;
                    let hover = &mut inbox.hover;
                    if hover.generation != generation
                        || hover.row.as_ref() != Some(&id)
                        || inbox.snooze_menu.is_some()
                    {
                        return false;
                    }
                    hover.open = Some(id);
                    true
                });
            }
        }
        return;
    }
    if hover.row.as_ref() == Some(id) {
        hover.row = None;
    }
    close_later(s, generation);
}

/// The pointer entered or left the open details.
fn details_hover(s: &mut State, over: bool) {
    let hover = &mut s.workspace.inbox.hover;
    hover.over_card = over;
    hover.generation += 1;
    let generation = hover.generation;
    if !over {
        close_later(s, generation);
    }
}

fn close_later(s: &State, generation: u64) {
    crate::jobs::after_if(s, LINGER, move |s, _| {
        let hover = &mut s.workspace.inbox.hover;
        if hover.generation != generation
            || hover.over_card
            || hover.open.is_none()
            || (hover.row.is_some() && hover.row == hover.open)
        {
            return false;
        }
        hover.open = None;
        true
    });
}

/// Close the details now (a press, a menu opening).
pub(in crate::workspace) fn close(s: &mut State) {
    let hover = &mut s.workspace.inbox.hover;
    hover.open = None;
    hover.over_card = false;
    hover.generation += 1;
}

/// The computer a row runs on, as the card's bottom line and the details
/// name it: this Mac by its own name, a peer by the name it paired with.
pub(super) fn computer(s: &State, entry: &Entry<'_>) -> (&'static rune::Icon, String) {
    let this = entry.id.computer == THIS_MAC;
    let name = if this && !s.fixture {
        crate::system::this_computer_label()
    } else {
        entry.label.clone()
    };
    let glyph = if name.contains("MacBook") {
        &icons::LAPTOP
    } else if this {
        &icons::MONITOR
    } else {
        &icons::SERVER
    };
    (glyph, name)
}

/// What drives a row besides ZLO itself: its CLI or its provider, by name.
/// ZLO's own loop on a model says nothing the model does not.
fn driver(engine: &InboxEngine) -> Option<String> {
    let id = match engine.runtime_id.as_str() {
        crate::chat::model_picker::NATIVE => engine.provider.as_deref()?,
        runtime => runtime,
    };
    use crate::pages::providers::catalog;
    (!id.is_empty()).then(|| {
        let cli = catalog::known_cli(id).map(|cli| cli.name.to_string());
        cli.unwrap_or_else(|| catalog::display_name(id))
    })
}

/// The engine ids a row's own logo is looked up by: provider, then runtime.
pub(super) fn engine_ids(row: &InboxRow) -> Vec<&str> {
    row.engines
        .first()
        .map(|e| {
            [
                e.provider.as_deref(),
                Some(e.runtime_id.as_str()).filter(|id| *id != crate::chat::model_picker::NATIVE),
                e.model.as_deref(),
            ]
            .into_iter()
            .flatten()
            .filter(|id| !id.is_empty())
            .collect()
        })
        .unwrap_or_default()
}

/// The open details, built into the overlay layer beside their card.
pub(super) fn card(s: &State, k: &Kit, layer: &mut Vec<El>) {
    let Some(id) = s.workspace.inbox.hover.open.clone() else {
        return;
    };
    if s.workspace.inbox.snooze_menu.is_some() {
        return;
    }
    let Some(entry) = merged::entry_of(s, &id) else {
        return;
    };
    let lines = lines(s, &entry);
    if lines.is_empty() {
        return;
    }
    // Beside the card while the window's narrowest width still has room
    // right of the sidebar; under it (inside the sidebar) past that.
    let sidebar = s.workspace.sidebar.width();
    let (placement, width) = if sidebar + 8. + WIDTH + 8. <= MIN_WINDOW_WIDTH {
        (Placement::RightStart, WIDTH)
    } else {
        (Placement::BottomStart, WIDTH.min(sidebar - 24.))
    };
    let _ = HoverCard::new(details_key(&id))
        .open(true)
        .placement(placement)
        .gutter(8.)
        .width(width)
        .role("note")
        .label(format!("About {}", title_of(entry.row)))
        .on_hover(|s: &mut State, over| details_hover(s, over))
        .child(
            col()
                .key(format!("{}-body", details_key(&id)))
                .w_full()
                .gap(7.)
                .px(6.)
                .py(6.)
                .children(lines),
        )
        .build(k, layer);
}

/// One line: a 12 pt glyph or mark, then the text at three-quarter ink
/// (t3code's `text-foreground/75`).
fn line(p: &Palette, lead: El, text: String) -> El {
    line_in(lead, t(text, XS, p.text.alpha(0.75)))
}

/// Leads share the profile mark's width, so every text starts in line.
fn line_in(lead: El, body: El) -> El {
    row()
        .w_full()
        .gap(6.)
        .center_y()
        .min_w(0.)
        .child(rune::el().w(MARK_SIZE).center().child(lead))
        .child(rune::el().grow(1.).min_w(0.).child(body.truncate()))
}

fn lines(s: &State, entry: &Entry<'_>) -> Vec<El> {
    let p = &s.palette;
    let row_data = entry.row;
    let muted = |glyph| ui::glyph(glyph, 12., p.text_muted);
    let mut out = Vec::new();

    let name = entry.profile_name();
    let mark = profile_mark(s, &entry.id.computer, &row_data.profile_id, &name);
    out.push(line(p, mark, name));
    if let (Some(id), Some(label)) = (imported_logo(row_data), imported_label(row_data)) {
        let logo = crate::design::brands::provider_logo(s, &[id], 12.);
        out.push(line(p, logo, label));
    }
    let (glyph, computer) = computer(s, entry);
    out.push(line(p, muted(glyph), computer));
    let profile = entry.profile();
    let branch = row_data
        .worktree_branch
        .clone()
        .or_else(|| profile.and_then(|p| p.git_branch.clone()));
    if let Some(branch) = branch {
        let label = if row_data.worktree_branch.is_some() {
            format!("{branch} · worktree")
        } else {
            branch
        };
        out.push(line(p, muted(&icons::GIT_BRANCH), label));
    }
    if let Some(folder) = profile.and_then(|p| p.folder.as_deref()) {
        out.push(line(p, muted(&icons::FOLDER), {
            let path = crate::chat::side::short_path(std::path::Path::new(folder));
            // A worktree thread works elsewhere; this is its profile's folder.
            if row_data.worktree_branch.is_some() {
                format!("{path} · profile folder")
            } else {
                path
            }
        }));
    }
    if let Some(engine) = row_data.engines.first() {
        let ids = engine_ids(row_data);
        let model = engine
            .model
            .as_deref()
            .map(crate::chat::model_picker::pretty_model);
        let label = [model, driver(engine)].into_iter().flatten();
        let label = label.collect::<Vec<_>>().join(" · ");
        if !label.is_empty() {
            out.push(line(
                p,
                crate::design::brands::provider_logo(s, &ids, 12.).opacity(0.75),
                label,
            ));
        }
    }
    if let Some(parent) = &row_data.parent_thread_id {
        let title = parent_title(s, entry, parent);
        out.push(line(
            p,
            muted(&icons::CORNER_LEFT_UP),
            match title {
                Some(t) => format!("Delegated from {t}"),
                None => "Delegated from another thread".into(),
            },
        ));
    }
    if row_data.automation {
        out.push(line(
            p,
            muted(&icons::CALENDAR_CLOCK),
            "Started by an automation".into(),
        ));
    }
    let status = entry.shown_status(&s.workspace.inbox);
    let alert = match status {
        Some(InboxStatus::Failed) => Some(("Error occurred".to_string(), p.danger)),
        Some(InboxStatus::Limited) => Some((
            row_data.limit_reset_at.map_or_else(
                || "Usage limit reached".to_string(),
                |at| format!("Usage limit reached · resets {}", wake_label(at)),
            ),
            p.warning,
        )),
        Some(InboxStatus::Interrupted) => {
            Some(("Interrupted · Continue finishes it".to_string(), p.warning))
        }
        _ => None,
    };
    if let Some((text, tone)) = alert {
        out.push(rune::el().w_full().h(1.).fill(p.border.alpha(0.6)));
        out.push(line_in(
            ui::glyph(&icons::CIRCLE_ALERT, 12., tone),
            t(text, XS, tone),
        ));
    }
    out
}

/// The parent's title, when its row is listed on the same computer.
fn parent_title(s: &State, entry: &Entry<'_>, parent: &str) -> Option<String> {
    let id = RowId::new(entry.id.computer.clone(), parent);
    merged::find_row(s, &id).map(|r| title_of(r).to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_drives_a_thread_is_named_as_the_person_knows_it() {
        let row = |engine: serde_json::Value| -> InboxRow {
            serde_json::from_value(serde_json::json!({
                "thread_id": "t", "profile_id": "p", "state": "inbox",
                "last_activity_at": 0, "engines": [engine],
            }))
            .expect("row")
        };
        let cli = row(serde_json::json!({ "runtime_id": "claude-cli", "model": "opus" }));
        assert_eq!(driver(&cli.engines[0]).as_deref(), Some("Claude Code"));
        assert_eq!(engine_ids(&cli), ["claude-cli", "opus"]);
        // ZLO's own loop is not a thing to name, nor its letter to draw.
        let own = row(serde_json::json!({ "runtime_id": "ironclaw", "model": "qwen3" }));
        assert_eq!(driver(&own.engines[0]), None);
        assert_eq!(engine_ids(&own), ["qwen3"]);
        let routed = row(serde_json::json!({
            "runtime_id": "ironclaw", "provider": "openrouter", "model": "qwen3"
        }));
        assert_eq!(driver(&routed.engines[0]).as_deref(), Some("OpenRouter"));
    }
}
