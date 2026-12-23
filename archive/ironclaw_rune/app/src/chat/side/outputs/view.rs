//! Drawing the Outputs tab: the filter and order switch, the list's rows,
//! the open file's bar, and the split beside a wide pane's preview.

use chrono::{DateTime, Local, TimeZone, Utc};
use rune::{El, Icon, Key, KeyEvent, col, el, icon, row};
use rune_kit::{Kit, TextInput};

use super::super::drill::{self, Level};
use super::super::flash;
use super::super::preview::{self, Opened};
use super::super::ui::{self, sm, sm_med, xs};
use super::super::{SideState, Tone, side, side_mut, side_total};
use super::{
    Mode, Node, OutputsState, Row, SPLIT_MIN, TOP, ask_about, cards, close_preview, delta, entries,
    file_menu, neighbours, open_cursor, press, read_index, refresh, rows, sheet, show_message,
    step, toggle_pin, turn_of,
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

/// The widest a staged document's text sets beside the shelf.
const MEASURE: f32 = 720.;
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
    // Every file the shelf holds, wherever it sits.
    let fresh = o.fresh_total;
    let mut parts = vec![plural(o.total, "file", "files")];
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
    // What the stage's follow logic goes by, outside the view.
    o.pane_w.set(width);
    // Beside the list only once there is a list: an empty, loading or
    // failed workspace keeps the whole pane.
    let listed = o.children.get(TOP).is_some_and(|top| !top.is_empty());
    if width >= SPLIT_MIN && (listed || o.opened.is_some()) {
        // The shelf is a rail: the stage is what a wide pane is for.
        let list_w = (width * 0.32).clamp(264., 340.).round();
        let stage_w = width - list_w;
        // The stage: the file the person picked, else the shelf's lead,
        // which follows what the conversation makes.
        let staged = o
            .opened
            .as_ref()
            .map(|opened| (opened, false))
            .or(o.lead.as_ref().map(|lead| (lead, true)));
        let right = match staged {
            Some((opened, following)) => {
                let stage = Stage::Beside { following };
                ui::fill_col()
                    .key(format!("outputs-pane-{}", opened.path.display()))
                    .transition(motion::fade())
                    .child(toolbar(s, k, o, opened, stage, stage_w))
                    .child(stage_body(s, k, o, opened, stage, stage_w))
            }
            None => ui::fill_col()
                .key("outputs-pane-none")
                .transition(motion::fade())
                .child(ui::blank(
                    s,
                    &icons::FILE_TEXT,
                    "Nothing on stage",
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
                .child(toolbar(s, k, o, opened, Stage::Alone, width))
                .child(stage_body(s, k, o, opened, Stage::Alone, width)),
        ),
        None => drill::level("outputs", Level::List, listing(s, k, x, width)),
    }
}

/// Where the stage stands: in the list's place (a narrow pane), or beside
/// it, showing either the person's pick or the lead it follows.
#[derive(Clone, Copy, PartialEq)]
enum Stage {
    Alone,
    Beside { following: bool },
}

/// The scoped path of the file on stage: the pick's, or the lead's.
fn staged_path(o: &OutputsState, stage: Stage) -> Option<String> {
    match stage {
        Stage::Beside { following: true } => o.lead_at.as_ref().map(|(path, _)| path.clone()),
        _ => o.opened_path.clone(),
    }
}

/// The staged file's difference from what it held before the agent
/// rewrote it.
fn rewritten(o: &OutputsState, stage: Stage) -> Option<&super::Before> {
    o.befores.get(&staged_path(o, stage)?)
}

/// The stage under its bar: the file, or what changed in it.
fn stage_body(
    s: &State,
    k: &Kit,
    o: &OutputsState,
    opened: &Opened,
    stage: Stage,
    width: f32,
) -> El {
    if o.diffing
        && let Some(before) = rewritten(o, stage)
    {
        return changes(s, before, &preview_key(opened));
    }
    // A table file reads as a table.
    if let Some(sheet) = o
        .sheet
        .as_ref()
        .filter(|sheet| staged_path(o, stage).as_deref() == Some(sheet.path.as_str()))
    {
        let mut out = ui::fill_col()
            .key(format!("{}-sheet", preview_key(opened)))
            .child(sheet::view(s, k, sheet, width));
        if sheet.cut {
            out = out.child(el().w_full().px(12.).py(6.).child(ui::line(
                format!("Showing the first {} rows.", sheet.len()),
                xs(),
                s.palette.text_faint,
            )));
        }
        return out;
    }
    // A picture zooms and pans where it stands (pinch or ⌘-scroll about
    // the pointer, drag, the − + fit controls at its corner).
    if let preview::Preview::Image(pixels, aspect) = &opened.preview {
        let key = format!("{}-picture", preview_key(opened));
        // The stage's own room, as last laid out; a first frame fits the
        // picture to the pane's width.
        let size = rune::memo::layout(&key)
            .map(|r| [r[2], r[3]])
            .filter(|size| size[0] > 1. && size[1] > 1.)
            .unwrap_or([width, (width / aspect.max(0.05)).min(width * 1.5)]);
        // Its proportions are what the fit needs; the scale is nominal.
        let natural = [aspect.max(0.05) * 1200., 1200.];
        return ui::fill_col().key(key).child(
            rune_kit::Stage::new(
                |s: &mut State| &mut side_total(s).outputs.zoom,
                natural,
                el().pixels(pixels),
            )
            .labels("Zoom in", "Zoom out", "Fit", "Zoom")
            .build(&o.zoom, k, size),
        );
    }
    // A page's measure beside the shelf; the whole of a narrow pane.
    let measure = (stage != Stage::Alone).then_some(MEASURE);
    preview::measured(s, k, opened, &preview_key(opened), measure)
}

/// What changed in the staged file: added lines marked down their side,
/// removed ones dimmed and marked, long unchanged stretches folded.
fn changes(s: &State, before: &super::Before, key: &str) -> El {
    let p = &s.palette;
    let mut out = col().w_full().max_w(MEASURE).gap(1.);
    for (ix, line) in before.rows.iter().cloned().enumerate() {
        out = out.child(match line {
            delta::Row::Skipped(n) => row()
                .key(format!("skip-{ix}"))
                .w_full()
                .py(6.)
                .pl(12.)
                .child(ui::line(
                    if n == 1 {
                        "1 unchanged line".to_string()
                    } else {
                        format!("{n} unchanged lines")
                    },
                    ui::tiny(),
                    p.text_faint,
                )),
            delta::Row::Line(op, text) => {
                let (rule, ink) = match op {
                    delta::Op::Added => (p.success, p.text),
                    delta::Op::Removed => (p.danger, p.text_faint),
                    delta::Op::Same => (rune::Color::TRANSPARENT, p.text_muted),
                };
                row()
                    .key(format!("line-{ix}"))
                    .w_full()
                    .gap(10.)
                    .child(el().w(2.).self_stretch().radius(1.).fill(rule))
                    .child(col().grow(1.).min_w(0.).py(1.).child(ui::para(
                        // An empty line still takes a line's room.
                        if text.is_empty() {
                            " ".to_string()
                        } else {
                            text
                        },
                        sm(),
                        ink,
                    )))
            }
        });
    }
    ui::scroll(
        format!("{key}-changes"),
        el().w_full().padding(12.).child(out),
    )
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
                    let rows = rows(o);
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
    // The shelf (what was made, turn by turn) or the folders as they are.
    if query.is_empty() {
        bar = bar.child(kit::segmented(
            s,
            "outputs-mode",
            &["Shelf", "Folders"],
            match o.mode {
                Mode::Shelf => 0,
                Mode::Files => 1,
            },
            false,
            |s: &mut State, ix| {
                if let Some(x) = side_mut(s) {
                    x.outputs.mode = if ix == 0 { Mode::Shelf } else { Mode::Files };
                }
            },
        ));
    }

    let mut out = ui::fill_col().child(bar);
    if let Some(e) = &o.error {
        out = out.child(ui::error_line(s, e.clone()).key("outputs-error"));
    }
    if query.is_empty() && o.mode == Mode::Shelf {
        return out.child(
            ui::fill_col()
                .key("outputs-shelf-body")
                .transition(motion::fade())
                .child(cards::shelf(s, k, x, width)),
        );
    }
    let list = std::rc::Rc::new(rows(o));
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
            (
                Some(x),
                Some(Row {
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

/// How one entry's row is laid out.
pub(super) struct Shape<'a> {
    pub depth: usize,
    pub within: Option<&'a str>,
    /// The listing has folders, so every row keeps the chevron's column.
    pub has_dirs: bool,
    pub width: f32,
    /// The filter's Return opens this row.
    pub cursor: bool,
}

/// The glyph a file's extension earns.
pub(super) fn glyph(node: &Node, open: bool) -> &'static Icon {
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

pub(super) fn entry(s: &State, o: &OutputsState, node: &Node, shape: Shape<'_>) -> El {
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
        .hover_motion(motion::hover(), motion::hover())
        .press_scale(motion::press_card())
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
    // A file's row offers what its card does.
    if !node.dir {
        let path = node.path.clone();
        line = line.on_secondary_press(move |s: &mut State, at, tx| file_menu(s, &path, at, tx));
    }
    let node = node.clone();
    el().w_full()
        .h(ROW_H)
        .px(6.)
        .child(line.on_press(move |s: &mut State| press(s, &node)))
}

/// The staged file's bar. Over: the way back, its name (which drags out
/// as the file) with the prompt that made it, its size and age, and the
/// previous and next card. Under: ask about it, see what changed, pin it,
/// copy its path, open or reveal it.
fn toolbar(s: &State, k: &Kit, o: &OutputsState, opened: &Opened, stage: Stage, width: f32) -> El {
    let p = &s.palette;
    let following = stage == Stage::Beside { following: true };
    let scoped = staged_path(o, stage);
    let node = scoped.as_deref().and_then(|path| o.node(path));
    let mut facts = Vec::new();
    if following {
        facts.push("Latest".to_string());
    }
    if let Some(path) = scoped.as_deref()
        && !o.named.contains(path)
        && node.is_some()
    {
        facts.push("Working file".to_string());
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
    let local = opened.path.clone();
    let mut title = col()
        .key("outputs-staged-name")
        .grow(1.)
        .min_w(0.)
        .child(
            ui::line(opened.title.clone(), sm_med(), p.text)
                .help_when_truncated(opened.title.clone()),
        )
        // The name is the file: it drags out to Finder or another app.
        .drag_out(move |_: &State| {
            local
                .exists()
                .then(|| rune::DragItem::new().file(local.clone()))
        });
    // The prompt that made it, as the way back to that message.
    let made_by = scoped.as_deref().and_then(|path| turn_of(o, path));
    let has_turn = made_by.is_some();
    let mut under = row().w_full().gap(5.).items_center();
    if let Some((message, words)) = made_by {
        under = under.child(
            row()
                .key("outputs-staged-turn")
                .role("button")
                .label(format!("Go to “{words}”"))
                .help("Show the message that made this")
                .shrink()
                .min_w(0.)
                .gap(3.)
                .items_center()
                .cursor(rune::Cursor::Pointer)
                .hover_group()
                .child(icon(&icons::CORNER_LEFT_UP, 11.).color(p.text_faint))
                .child(
                    ui::line(words, xs(), p.text_muted)
                        .shrink()
                        .min_w(0.)
                        .group_color(p.text),
                )
                .on_press(move |s: &mut State| show_message(s, message.clone())),
        );
    }
    if !facts.is_empty() {
        under = under.child(row().shrink().min_w(0.).child(ui::line(
            if has_turn {
                format!("· {}", facts.join(" · "))
            } else {
                facts.join(" · ")
            },
            xs(),
            p.text_faint,
        )));
    }
    title = title.child(under);

    let mut bar = row().w_full().pl(8.).pr(6.).h(44.).gap(2.).items_center();
    bar = match stage {
        Stage::Alone => bar.child(
            ui::ibtn(&icons::ARROW_LEFT, "Back to the shelf")
                .on_press(close_preview)
                .build(k)
                .key("outputs-back"),
        ),
        Stage::Beside { following: false } => bar.child(
            ui::ibtn(&icons::CLOSE, "Back to the latest")
                .on_press(close_preview)
                .build(k)
                .key("outputs-back"),
        ),
        // Nothing to close: the stage follows the shelf.
        Stage::Beside { following: true } => bar.child(el().w(4.)),
    };
    bar = bar.child(el().w(4.)).child(title);
    // Only where there is a file to go to: a lone file has neither.
    let (before, after) = if following {
        (None, None)
    } else {
        neighbours(o)
    };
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

    let (open, reveal) = (opened.path.clone(), opened.path.clone());
    // Wraps under a narrow pane rather than running off its edge.
    let mut acts = row()
        .w_full()
        .pl(10.)
        .pr(6.)
        .pb(6.)
        .gap(2.)
        .items_center()
        .flex_wrap();
    if let Some(path) = scoped.clone() {
        let ask = path.clone();
        acts = acts.child(
            // A narrow pane keeps the word short.
            ui::outline(if width < 340. {
                "Ask"
            } else {
                "Ask about this"
            })
            .icon(&icons::CORNER_UP_RIGHT)
            // With a passage selected on the stage, the question is
            // about that passage.
            .on_press(move |s: &mut State, tx: &mut rune::Tx| {
                let passage = tx
                    .text_selection()
                    .map(|sel| sel.text().to_string())
                    .filter(|text| !text.trim().is_empty());
                ask_about(s, &ask, passage);
            })
            .build(k)
            .key("outputs-ask"),
        );
    }
    // The agent rewrote it while it was on stage: what changed.
    if let Some(before) = rewritten(o, stage) {
        let (added, removed) = (before.added, before.removed);
        acts = acts.child(el().w(4.)).child(
            row()
                .key("outputs-changes")
                .role("button")
                .label(format!("{added} lines added, {removed} removed"))
                .help(if o.diffing {
                    "Show the file"
                } else {
                    "Show what changed"
                })
                .h(24.)
                .px(8.)
                .gap(6.)
                .items_center()
                .radius(crate::design::CONTROL_RADIUS)
                .fill(if o.diffing {
                    p.active
                } else {
                    rune::Color::TRANSPARENT
                })
                .border(1., if o.diffing { p.border_strong } else { p.border })
                .hover(p.hover)
                .hover_motion(motion::hover(), motion::hover())
                .press_scale(motion::press())
                .cursor(rune::Cursor::Pointer)
                .child(row().child(ui::line(format!("+{added}"), ui::xs_med(), p.success)))
                .child(row().child(ui::line(format!("−{removed}"), ui::xs_med(), p.danger)))
                .on_press(|s: &mut State| {
                    if let Some(x) = side_mut(s) {
                        x.outputs.diffing = !x.outputs.diffing;
                    }
                }),
        );
    }
    acts = acts.child(ui::grow());
    if let Some(path) = scoped {
        let pinned = s
            .chat
            .as_ref()
            .and_then(|c| s.prefs.output_pins.get(&c.thread_id))
            .is_some_and(|pins| pins.contains(&path));
        let pin = path.clone();
        acts = acts.child(
            ui::ibtn(
                if pinned { &icons::PIN_OFF } else { &icons::PIN },
                if pinned {
                    "Unpin"
                } else {
                    "Pin to the top of the shelf"
                },
            )
            .on_press(move |s: &mut State| toggle_pin(s, pin.clone()))
            .build(k)
            .key("outputs-pin"),
        );
        let copied = flash::shows(s, "outputs-copy-path");
        let ink = kit::icon_ink(k, rune_kit::IconButtonVariant::GhostMuted);
        acts = acts.child(kit::glyph_button(
            k,
            "outputs-copy-path",
            rune_kit::IconButtonVariant::GhostMuted,
            if copied { "Copied" } else { "Copy its path" },
            kit::copy_glyph("glyph", copied, 16., ink),
            move |s: &mut State, tx| {
                tx.copy(path.clone());
                flash::flash(s, "outputs-copy-path", tx);
            },
        ));
    }
    acts = acts
        .child(
            ui::ibtn(&icons::EXTERNAL_LINK, "Open in its app")
                .on_press(move |_: &mut State| ui::open_path(&open, false))
                .build(k)
                .key("outputs-open"),
        )
        .child(
            ui::ibtn(
                &icons::FOLDER,
                zlo_client::mac_or!("Show in Finder", "Show in Files"),
            )
            .on_press(move |_: &mut State| ui::open_path(&reveal, true))
            .build(k)
            .key("outputs-reveal"),
        );
    col()
        .w_full()
        .child(bar)
        .child(acts)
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
        |s: &mut State, _| {
            // The person asks again: a lead that failed to load gets
            // another try.
            if let Some(x) = side_mut(s) {
                x.outputs.lead_failed = None;
            }
            refresh(s)
        },
    )]
}
