//! Drawing the Outputs tab: the filter and order switch, the list's rows,
//! the open file's bar, and the split beside a wide pane's preview.

use chrono::{DateTime, Local, TimeZone, Utc};
use rune::{El, Icon, Key, KeyEvent, col, el, icon, row};
use rune_kit::{Kit, TextInput};

use super::super::drill::{self, Level};
use super::super::preview::{self, Opened};
use super::super::ui::{self, sm, sm_med, xs};
use super::super::{SideState, Tone, side, side_mut, side_total};
use super::{
    Node, OutputsState, Row, Sort, TOP, close_preview, entries, neighbours, open_cursor, press,
    read_index, refresh, rows, step, within,
};
use crate::design::kit::{self, Turn};
use crate::design::motion;
use crate::icons;
use crate::jobs;
use crate::state::State;

/// A list row's height: rows are fixed, so the list is virtual rows.
const ROW_H: f32 = 30.;
/// A folder level's indent.
const INDENT: f32 = 14.;
/// From this pane width the list stays beside the preview.
const SPLIT_MIN: f32 = 620.;
/// From this list width a file's size shows beside its age.
const SIZE_MIN: f32 = 330.;

/// The header's one line for the tab.
pub(in crate::chat::side) fn status(s: &State) -> (String, Tone) {
    let Some(o) = side(s).map(|x| &x.outputs) else {
        return ("Outputs".into(), Tone::Quiet);
    };
    let Some(top) = o.children.get(TOP).filter(|_| o.loaded) else {
        return ("Outputs".into(), Tone::Quiet);
    };
    if top.is_empty() {
        return ("No files yet".into(), Tone::Quiet);
    }
    let plural = |n: usize, one: &str, many: &str| match n {
        1 => format!("1 {one}"),
        n => format!("{n} {many}"),
    };
    let folders = top.iter().filter(|n| n.dir).count();
    let files = top.len() - folders;
    let fresh = o
        .children
        .values()
        .flatten()
        .filter(|n| !n.dir && o.fresh(n))
        .count();
    let mut parts = Vec::new();
    if files > 0 {
        parts.push(plural(files, "file", "files"));
    }
    if folders > 0 {
        parts.push(plural(folders, "folder", "folders"));
    }
    if fresh > 0 {
        parts.push(format!("{fresh} new"));
    }
    (parts.join(" · "), Tone::Quiet)
}

pub(in crate::chat::side) fn view(s: &State, k: &Kit, width: f32) -> El {
    let Some(x) = side(s) else {
        return ui::loading(k);
    };
    let o = &x.outputs;
    // Beside the list only once there is a list: an empty, loading or
    // failed workspace keeps the whole pane.
    let listed = o.children.get(TOP).is_some_and(|top| !top.is_empty());
    if width >= SPLIT_MIN && (listed || o.opened.is_some()) {
        let list_w = (width * 0.36).clamp(250., 340.).round();
        let right = match o.opened.as_ref() {
            Some(opened) => ui::fill_col()
                .key(format!("outputs-pane-{}", opened.path.display()))
                .transition(motion::fade())
                .child(toolbar(s, k, o, opened, true))
                .child(preview::body(s, k, opened, &preview_key(opened))),
            None => ui::fill_col()
                .key("outputs-pane-none")
                .transition(motion::fade())
                .child(ui::blank(
                    s,
                    &icons::FILE_TEXT,
                    "Nothing open",
                    "Pick a file to read it here.",
                    None,
                )),
        };
        return row()
            .w_full()
            .grow(1.)
            .min_h(0.)
            .child(
                col()
                    .w(list_w)
                    .h_full()
                    .child(listing(s, k, x, list_w))
                    .child(
                        el().pin(None, Some(0.), Some(0.), Some(0.))
                            .w(1.)
                            .fill(s.palette.border),
                    ),
            )
            .child(col().grow(1.).min_w(0.).h_full().child(right));
    }
    match o.opened.as_ref() {
        Some(opened) => drill::level(
            "outputs",
            Level::Detail,
            ui::fill_col()
                .child(toolbar(s, k, o, opened, false))
                .child(preview::body(s, k, opened, &preview_key(opened))),
        ),
        None => drill::level("outputs", Level::List, listing(s, k, x, width)),
    }
}

/// The preview's scroll key: one per file, so each file opens at its own
/// place instead of where the last one was left.
fn preview_key(opened: &Opened) -> String {
    format!("outputs-preview-{}", opened.path.display())
}

/// The filter, the order switch and the list below them.
fn listing(s: &State, k: &Kit, x: &SideState, width: f32) -> El {
    let p = &s.palette;
    let o = &x.outputs;
    if !o.loaded {
        return match &o.error {
            Some(e) => failed(s, k, e),
            None => ui::loading(k),
        };
    }
    if o.children.get(TOP).is_none_or(Vec::is_empty) {
        return ui::blank(
            s,
            &icons::FILE_TEXT,
            "No files yet",
            "Reports, exports and anything else this conversation writes show up here, ready to open.",
            None,
        );
    }
    let query = o.needle();
    let list = std::rc::Rc::new(rows(o, Local::now()));

    let mut bar = row().w_full().px(8.).pt(2.).pb(6.).gap(6.).items_center();
    bar = bar.child(
        row().grow(1.).min_w(0.).child(
            TextInput::new(&o.filter)
                .width(None)
                .leading_icon(&icons::SEARCH)
                .placeholder("Filter files")
                .label("Filter files")
                .on_edit(|s: &mut State| &mut side_total(s).outputs.filter)
                .on_change(|s: &mut State, _| {
                    side_total(s).outputs.cursor = 0;
                    if side(s).is_some_and(|x| !x.outputs.needle().is_empty()) {
                        read_index(s);
                    }
                })
                .on_submit(|s: &mut State, _| open_cursor(s))
                .on_key(|s: &mut State, ev: &KeyEvent, tx| {
                    let o = &mut side_total(s).outputs;
                    let by: isize = match ev.key {
                        // `clear` keeps the field focused for the next search.
                        Key::Escape if !o.filter.text.is_empty() => {
                            o.filter.clear();
                            o.cursor = 0;
                            return true;
                        }
                        // The highlight only shows among a filter's matches.
                        Key::Down if !o.needle().is_empty() => 1,
                        Key::Up if !o.needle().is_empty() => -1,
                        _ => return false,
                    };
                    let rows = rows(o, Local::now());
                    let last = entries(&rows).count().saturating_sub(1);
                    o.cursor = o.cursor.saturating_add_signed(by).min(last);
                    if let Some(node) = entries(&rows).nth(o.cursor) {
                        tx.scroll_into_view(format!("output-{}", node.path));
                    }
                    true
                })
                .build(k)
                .key("outputs-filter"),
        ),
    );
    // Sizes and times come from the backend; without them there is one order.
    if o.dated() && query.is_empty() {
        bar = bar.child(kit::segmented(
            s,
            "outputs-sort",
            &["Recent", "Name"],
            match o.sort {
                Sort::Recent => 0,
                Sort::Name => 1,
            },
            false,
            |s: &mut State, ix| {
                if let Some(x) = side_mut(s) {
                    x.outputs.sort = if ix == 0 { Sort::Recent } else { Sort::Name };
                }
            },
        ));
    }

    let mut out = ui::fill_col().child(bar);
    if let Some(e) = &o.error {
        out = out.child(ui::error_line(s, e.clone()).key("outputs-error"));
    }
    if list.is_empty() {
        let note = if o.index_loading {
            "Searching…".to_string()
        } else {
            format!("Nothing matches “{}”.", o.filter.text.trim())
        };
        return out.child(ui::empty(s, note).key("outputs-no-match"));
    }
    let has_dirs = query.is_empty() && o.children.get(TOP).is_some_and(|t| t.iter().any(|n| n.dir));
    let filtering = !query.is_empty();
    let keys = list.clone();
    out = out.child(ui::virtual_scroll(
        "outputs-list",
        list.len(),
        ROW_H,
        move |_, i| keys.get(i).map(Row::key).unwrap_or_default(),
        move |s, i| match (side(s), list.get(i)) {
            (Some(_), Some(Row::Heading(label))) => heading(s, label, i == 0),
            (
                Some(x),
                Some(Row::Entry {
                    node,
                    depth,
                    within,
                }),
            ) => {
                // Matches are all entries, so a match's place is its row's.
                let nth = i;
                entry(
                    s,
                    &x.outputs,
                    node,
                    Shape {
                        depth: *depth,
                        within: within.as_deref(),
                        has_dirs,
                        width,
                        cursor: filtering && nth == x.outputs.cursor,
                    },
                )
            }
            _ => el(),
        },
    ));
    if filtering && o.index_partial {
        out = out.child(el().w_full().px(12.).py(6.).child(ui::line(
            "This workspace is large: some files may not be searched.",
            xs(),
            p.text_faint,
        )));
    }
    out
}

/// The first listing failed: the reason and a way to try again.
fn failed(s: &State, k: &Kit, error: &str) -> El {
    ui::blank(
        s,
        &icons::TRIANGLE_ALERT,
        "Couldn't read the files",
        error.to_string(),
        Some(
            ui::outline("Try again")
                .on_press(refresh)
                .build(k)
                .key("outputs-retry"),
        ),
    )
}

/// A day heading. The first one sits tight under the filter.
fn heading(s: &State, label: &str, first: bool) -> El {
    row()
        .w_full()
        .h(ROW_H)
        .px(16.)
        .pb(if first { 8. } else { 5. })
        .items_end()
        .child(ui::line(
            label.to_string(),
            ui::micro_semi(),
            s.palette.text_faint,
        ))
}

/// How one entry's row is laid out.
struct Shape<'a> {
    depth: usize,
    within: Option<&'a str>,
    /// The listing has folders, so every row keeps the chevron's column.
    has_dirs: bool,
    width: f32,
    /// The filter's Return opens this row.
    cursor: bool,
}

/// The glyph a file's extension earns.
fn glyph(node: &Node, open: bool) -> &'static Icon {
    if node.dir {
        return if open {
            &icons::FOLDER_OPEN
        } else {
            &icons::FOLDER
        };
    }
    let ext = node
        .name
        .rsplit_once('.')
        .map(|(_, e)| e.to_ascii_lowercase())
        .unwrap_or_default();
    match ext.as_str() {
        e if preview::is_image(e) => &icons::IMAGE,
        "md" | "markdown" | "txt" | "pdf" | "doc" | "docx" | "rtf" | "pages" | "odt" => {
            &icons::FILE_TEXT
        }
        "html" | "htm" => &icons::GLOBE,
        "csv" | "tsv" | "xls" | "xlsx" | "numbers" | "ods" | "parquet" => &icons::LAYOUT_GRID,
        "mp3" | "wav" | "m4a" | "ogg" | "flac" | "aac" => &icons::AUDIO_LINES,
        "mp4" | "mov" | "webm" | "mkv" | "avi" | "m4v" => &icons::PLAY,
        "ppt" | "pptx" | "key" | "odp" => &icons::LAYOUT_DASHBOARD,
        "rs" | "py" | "js" | "mjs" | "ts" | "tsx" | "jsx" | "sh" | "bash" | "zsh" | "go" | "rb"
        | "java" | "kt" | "swift" | "c" | "h" | "cc" | "cpp" | "cs" | "php" | "sql" | "lua"
        | "json" | "jsonc" | "toml" | "yaml" | "yml" | "xml" | "css" | "scss" | "tex" => {
            &icons::FILE_CODE
        }
        _ => &icons::FILE,
    }
}

/// "now", "5m", "3h", "2d", then a date.
pub(super) fn age(at: i64, now: DateTime<Local>) -> String {
    let secs = (now.timestamp_millis() - at) / 1000;
    match secs {
        s if s < 60 => "now".into(),
        s if s < 3600 => format!("{}m", s / 60),
        s if s < 86_400 => format!("{}h", s / 3600),
        s if s < 7 * 86_400 => format!("{}d", s / 86_400),
        _ => Local
            .timestamp_millis_opt(at)
            .single()
            .map(|t| t.format("%-d %b").to_string())
            .unwrap_or_default(),
    }
}

fn entry(s: &State, o: &OutputsState, node: &Node, shape: Shape<'_>) -> El {
    let p = &s.palette;
    let open = node.dir && o.expanded.contains(&node.path);
    let showing = o.opened_path.as_deref() == Some(node.path.as_str());
    // The name keeps its extension when it has to shorten.
    let (stem, ext) = match node.name.rsplit_once('.') {
        Some((stem, ext)) if !node.dir && !stem.is_empty() && ext.len() <= 8 => {
            (stem.to_string(), format!(".{ext}"))
        }
        _ => (node.name.clone(), String::new()),
    };
    let ink = if showing || node.dir {
        p.text
    } else {
        p.text.alpha(0.92)
    };
    let mut line = row()
        .key(format!("output-{}", node.path))
        .role("button")
        .label(node.name.clone())
        .focusable(true)
        .focus_ring(2., -2., crate::design::kit(p).c.border_focus)
        .w_full()
        .h(ROW_H - 2.)
        .pl(8. + shape.depth as f32 * INDENT)
        .pr(10.)
        .gap(8.)
        .items_center()
        .radius(crate::design::ROW_RADIUS)
        .fill(if showing {
            p.active
        } else if shape.cursor {
            p.hover
        } else {
            rune::Color::TRANSPARENT
        })
        .hover(if showing { p.active } else { p.hover })
        .press(p.hover)
        .hover_motion(motion::HOVER, motion::HOVER)
        .press_scale(motion::PRESS_CARD)
        .cursor(rune::Cursor::Pointer);
    if shape.has_dirs {
        line = line.child(if node.dir {
            kit::chevron("chevron", open, Turn::Disclose, 11., p.text_faint)
        } else {
            el().w(11.)
        });
    }
    line = line
        .child(icon(glyph(node, open), 14.).color(if node.dir {
            p.text_muted
        } else {
            p.text_faint
        }))
        .child(
            row()
                .grow(1.)
                .min_w(0.)
                .items_center()
                .child(
                    ui::line(stem, sm(), ink)
                        .shrink()
                        .min_w(0.)
                        .help_when_truncated(node.name.clone()),
                )
                .child(ui::line(ext, sm(), p.text_muted)),
        );
    if node.dir {
        line = line.expanded(open);
    }
    if let Some(dir) = shape.within {
        line = line.child(
            ui::line(dir.to_string(), xs(), p.text_faint)
                .shrink()
                .min_w(0.)
                .max_w(shape.width * 0.4),
        );
    }
    if o.fresh(node) {
        line = line.child(ui::dot(p.accent, 5.).help("Changed in the latest turn"));
    }
    if shape.within.is_none() {
        if let Some(size) = node.size.filter(|_| !node.dir && shape.width >= SIZE_MIN) {
            line = line.child(row().w(62.).justify_end().child(ui::line(
                zlo_client::attachments::format_bytes(size),
                xs(),
                p.text_faint,
            )));
        }
        if let Some(at) = node.modified {
            line = line.child(row().min_w(26.).justify_end().child(
                ui::line(age(at, Local::now()), xs(), p.text_faint).help(jobs::when(
                    Utc.timestamp_millis_opt(at).single().unwrap_or_default(),
                )),
            ));
        }
    }
    let node = node.clone();
    el().w_full()
        .h(ROW_H)
        .px(6.)
        .child(line.on_press(move |s: &mut State| press(s, &node)))
}

/// The open file's bar: back (or close, beside the list), its name with
/// size and age, the previous and next file, then Open and Reveal.
fn toolbar(s: &State, k: &Kit, o: &OutputsState, opened: &Opened, beside: bool) -> El {
    let p = &s.palette;
    let node = o.opened_path.as_deref().and_then(|path| o.node(path));
    let mut facts = Vec::new();
    if let Some(dir) = o.opened_path.as_deref().and_then(within) {
        facts.push(dir);
    }
    if let Some(size) = node.and_then(|n| n.size) {
        facts.push(zlo_client::attachments::format_bytes(size));
    }
    if let Some(at) = node
        .and_then(|n| n.modified)
        .and_then(|ms| Utc.timestamp_millis_opt(ms).single())
    {
        facts.push(jobs::ago(at));
    }
    let mut title = col().grow(1.).min_w(0.).child(
        ui::line(opened.title.clone(), sm_med(), p.text).help_when_truncated(opened.title.clone()),
    );
    if !facts.is_empty() {
        title = title.child(ui::line(facts.join(" · "), xs(), p.text_faint));
    }
    let (open, reveal) = (opened.path.clone(), opened.path.clone());
    let mut bar = row().w_full().px(8.).h(44.).gap(2.).items_center().child(
        if beside {
            ui::ibtn(&icons::CLOSE, "Close")
        } else {
            ui::ibtn(&icons::ARROW_LEFT, "Back to the files")
        }
        .on_press(close_preview)
        .build(k)
        .key("outputs-back"),
    );
    bar = bar.child(el().w(4.)).child(title);
    // Only where there is a file to go to: a lone file has neither.
    let (before, after) = neighbours(o);
    if before.is_some() || after.is_some() {
        for (to, glyph, tip, key) in [
            (before, &icons::CHEVRON_UP, "Previous file", "outputs-prev"),
            (after, &icons::CHEVRON_DOWN, "Next file", "outputs-next"),
        ] {
            let by = if key == "outputs-prev" { -1 } else { 1 };
            bar = bar.child(
                ui::ibtn(glyph, tip)
                    .disabled(to.is_none())
                    .on_press(move |s: &mut State| step(s, by))
                    .build(k)
                    .key(key),
            );
        }
    }
    bar = bar
        .child(
            ui::ibtn(&icons::EXTERNAL_LINK, "Open in its app")
                .on_press(move |_: &mut State| ui::open_path(&open, false))
                .build(k)
                .key("outputs-open"),
        )
        .child(
            ui::ibtn(&icons::FOLDER, "Show in Finder")
                .on_press(move |_: &mut State| ui::open_path(&reveal, true))
                .build(k)
                .key("outputs-reveal"),
        );
    col()
        .w_full()
        .child(bar)
        .child(el().w_full().h(1.).fill(p.border))
}

/// The Outputs tab's refresh button, for the dock's title row.
pub(in crate::chat::side) fn actions(s: &State, k: &Kit) -> Vec<El> {
    let Some(o) = side(s).map(|x| &x.outputs) else {
        return Vec::new();
    };
    let variant = rune_kit::IconButtonVariant::GhostMuted;
    let ink = kit::icon_ink(k, variant);
    vec![kit::glyph_button(
        k,
        "outputs-refresh",
        variant,
        "Refresh outputs",
        kit::busy_glyph(
            "outputs-refresh-glyph",
            &icons::REFRESH_CW,
            o.refreshing,
            16.,
            ink,
        ),
        |s: &mut State, _| refresh(s),
    )]
}
