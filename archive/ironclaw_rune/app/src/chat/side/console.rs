//! Console: run a shell command in the project folder and watch its output. The
//! light stand-in for MonoCode's terminal tab: a login `zsh -lc` per command
//! with stdout and stderr streamed line by line, Stop to end it, ↑/↓ through
//! earlier commands. No PTY, so full-screen programs (vim, top) don't belong
//! here; everything that prints lines does.

use std::io::{BufRead, BufReader, Read};
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::time::Instant;

use rune::{El, Key, KeyEvent, ScrollSpec, TextEdit, Tx, col, el, row, text};
use rune_kit::{ButtonVariant, Kit, TextInput};

use super::ui::{self, MONO_XS, xs};
use super::{
    Tab, remote_repo, short_path, side, side_mut, side_of, side_total, tab_shown, thread_id,
};
use crate::icons;
use crate::jobs;
use crate::state::State;
use zlo_client::repo_calls::{ConsoleLineKind, ThreadConsoleAction, ThreadConsoleView};

/// Oldest lines go first past this.
const LINES_MAX: usize = 4000;
const OUT_KEY: &str = "console-out";

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Kind {
    Command,
    Out,
    Err,
    Info,
}

enum Msg {
    Line(Kind, String),
    Exit(Option<i32>),
}

struct Running {
    pid: u32,
    started: Instant,
}

#[derive(Default)]
pub(super) struct ConsoleState {
    input: TextEdit,
    pub(super) lines: Vec<(Kind, String)>,
    /// Lines ever dropped from the front (past [`LINES_MAX`], or cleared):
    /// `gone + ix` is a line's lasting number, its key.
    gone: u64,
    running: Option<Running>,
    history: Vec<String>,
    /// Position while stepping through `history` with the arrows.
    recall: Option<usize>,
    /// When the backend is on another computer: its console's state.
    remote: RemoteConsole,
}

/// The backend's console as last read: its cursor, whether its command
/// runs, and the folder it runs in.
#[derive(Default)]
pub(super) struct RemoteConsole {
    after: Option<u64>,
    running: bool,
    folder: Option<String>,
    /// A poll is out; another is not started.
    polling: bool,
}

/// How long between console reads while a remote command runs.
const POLL_EVERY: std::time::Duration = std::time::Duration::from_millis(400);

/// Drop terminal escape sequences (colors, cursor moves, titles).
fn strip_ansi(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        if c != '\u{1b}' {
            if c != '\r' {
                out.push(c);
            }
            continue;
        }
        match chars.next() {
            // CSI: parameters, then one final byte in @..~.
            Some('[') => {
                for c in chars.by_ref() {
                    if ('@'..='~').contains(&c) {
                        break;
                    }
                }
            }
            // OSC: up to BEL or ESC \.
            Some(']') => {
                while let Some(c) = chars.next() {
                    if c == '\u{7}' {
                        break;
                    }
                    if c == '\u{1b}' {
                        chars.next();
                        break;
                    }
                }
            }
            _ => {}
        }
    }
    out
}

fn pump(
    reader: impl Read + Send + 'static,
    kind: Kind,
    tx: mpsc::Sender<Msg>,
) -> std::thread::JoinHandle<()> {
    std::thread::spawn(move || {
        let mut reader = BufReader::new(reader);
        let mut buf = Vec::new();
        while reader
            .read_until(b'\n', &mut buf)
            .map(|n| n > 0)
            .unwrap_or(false)
        {
            let line = String::from_utf8_lossy(&buf);
            let line = strip_ansi(line.trim_end_matches('\n'));
            if tx.send(Msg::Line(kind, line)).is_err() {
                break;
            }
            buf.clear();
        }
    })
}

/// Start `command` under a login shell in its own process group, so Stop
/// ends whatever it spawned too.
fn spawn(command: &str, dir: &Path) -> Result<(u32, mpsc::Receiver<Msg>), String> {
    let mut child = Command::new(crate::system::script_shell().program)
        .arg("-lc")
        .arg(command)
        .current_dir(dir)
        .env("TERM", "dumb")
        .env("NO_COLOR", "1")
        .env("CLICOLOR", "0")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .process_group(0)
        .spawn()
        .map_err(|e| format!("Couldn't start the shell: {e}"))?;
    let pid = child.id();
    let (tx, rx) = mpsc::channel();
    let out = child.stdout.take().map(|s| pump(s, Kind::Out, tx.clone()));
    let err = child.stderr.take().map(|s| pump(s, Kind::Err, tx.clone()));
    std::thread::spawn(move || {
        for reader in [out, err].into_iter().flatten() {
            let _ = reader.join();
        }
        let code = child.wait().ok().and_then(|s| s.code());
        let _ = tx.send(Msg::Exit(code));
    });
    Ok((pid, rx))
}

impl ConsoleState {
    /// Empty the log; later lines keep numbering on.
    fn clear_lines(&mut self) {
        self.gone += self.lines.len() as u64;
        self.lines.clear();
    }
}

impl ConsoleState {
    /// Every line this console has shown, dropped ones included: it grows
    /// whenever a line lands.
    fn seen(&self) -> u64 {
        self.gone + self.lines.len() as u64
    }

    /// Whether command output (not the console's own info lines, such as
    /// "Done in 1.2 s") landed after [`Self::seen`] was `seen`.
    fn output_since(&self, seen: u64) -> bool {
        let new = (self.seen().saturating_sub(seen) as usize).min(self.lines.len());
        self.lines[self.lines.len() - new..]
            .iter()
            .any(|(kind, _)| *kind != Kind::Info)
    }
}

fn push(state: &mut ConsoleState, kind: Kind, text: String) {
    state.lines.push((kind, text));
    if state.lines.len() > LINES_MAX {
        let drop = state.lines.len() - LINES_MAX;
        state.lines.drain(..drop);
        state.gone += drop as u64;
    }
}

fn run(s: &mut State, tx: &mut Tx) {
    // This Mac's shell is not the backend's when it runs elsewhere: the
    // command runs in the thread's folder on that computer.
    if remote_repo::remote(s) {
        return remote_run(s, tx);
    }
    let Some(thread) = thread_id(s) else { return };
    let Some(x) = side_mut(s) else { return };
    let command = x.console.input.text.trim().to_string();
    if command.is_empty() || x.console.running.is_some() {
        return;
    }
    if command == "clear" {
        x.console.clear_lines();
        x.console.input.clear();
        return;
    }
    let Some(dir) = x.folder.clone() else { return };
    x.console.input.clear();
    let state = &mut x.console;
    state.history.retain(|h| *h != command);
    state.history.push(command.clone());
    state.recall = None;
    push(state, Kind::Command, command.clone());
    match spawn(&command, &dir) {
        Err(e) => push(state, Kind::Err, e),
        Ok((pid, rx)) => {
            state.running = Some(Running {
                pid,
                started: Instant::now(),
            });
            forward(s, thread, rx);
        }
    }
    tx.scroll_to_bottom(OUT_KEY);
}

/// Hand the command's output to the UI thread in batches.
fn forward(s: &State, thread: String, rx: mpsc::Receiver<Msg>) {
    let handle = s.rt.handle.clone();
    std::thread::spawn(move || {
        while let Ok(first) = rx.recv() {
            let mut batch = vec![first];
            batch.extend(rx.try_iter());
            let thread = thread.clone();
            handle.update(move |s, tx| land(s, &thread, batch, tx));
        }
    });
}

/// Land a batch of a local command's output on `thread`'s console. A
/// stream commit lands instantly; only a batch that is the command's end
/// alone, on the console showing, turns Stop back into Run with motion
/// ([`exit_motion`]).
fn land(s: &mut State, thread: &str, batch: Vec<Msg>, tx: &mut Tx) {
    let lines = batch.iter().any(|m| matches!(m, Msg::Line(..)));
    let ended = batch.iter().any(|m| matches!(m, Msg::Exit(_)));
    let animate = ended && exit_motion(s, thread, lines);
    let Some(x) = side_of(s, thread) else { return };
    let state = &mut x.console;
    for msg in batch {
        match msg {
            Msg::Line(kind, text) => push(state, kind, text),
            Msg::Exit(code) => {
                let secs = state
                    .running
                    .take()
                    .map(|r| r.started.elapsed().as_secs_f32())
                    .unwrap_or_default();
                let text = match code {
                    Some(0) => format!("Done in {secs:.1} s"),
                    Some(c) => format!("Exited with {c} after {secs:.1} s"),
                    None => "Stopped".into(),
                };
                push(state, Kind::Info, text);
            }
        }
    }
    if animate {
        tx.animated();
    }
    tx.scroll_to_bottom(OUT_KEY);
}

/// Whether a command's end on `thread` may swap Stop for Run with motion,
/// though no input caused the commit: only on the console on screen, and
/// only when no output lands with it (`tx.animated()` covers the whole
/// commit, so output lines, their layout and the scroll would move too).
fn exit_motion(s: &State, thread: &str, lines_landed: bool) -> bool {
    !lines_landed && thread_id(s).as_deref() == Some(thread) && tab_shown(s, Tab::Console)
}

fn stop(s: &mut State) {
    if remote_repo::remote(s) {
        return remote_control(s, ThreadConsoleAction::Cancel {});
    }
    if let Some(run) = side(s).and_then(|x| x.console.running.as_ref()) {
        // The negative pid names the whole process group.
        let _ = Command::new("/bin/kill")
            .args(["-TERM", "--", &format!("-{}", run.pid)])
            .status();
    }
}

/// ↑ and ↓ walk the command history into the input.
fn recall(s: &mut State, up: bool) -> bool {
    let Some(x) = side_mut(s) else { return false };
    let state = &mut x.console;
    if state.history.is_empty() {
        return false;
    }
    let last = state.history.len() - 1;
    let next = match (state.recall, up) {
        (None, true) => Some(last),
        (None, false) => return false,
        (Some(i), true) => Some(i.saturating_sub(1)),
        (Some(i), false) if i >= last => None,
        (Some(i), false) => Some(i + 1),
    };
    state.recall = next;
    let text = next
        .and_then(|i| state.history.get(i).cloned())
        .unwrap_or_default();
    state.input.replace_text(text);
    true
}

pub(super) fn is_running(s: &State) -> bool {
    let Some(x) = side(s) else { return false };
    x.console.running.is_some() || (remote_repo::remote(s) && x.console.remote.running)
}

fn run_preset(s: &mut State, command: &str, tx: &mut Tx) {
    if let Some(x) = side_mut(s) {
        x.console.input.replace_text(command);
    }
    run(s, tx);
}

pub(super) fn view(s: &State, k: &Kit) -> El {
    let p = &s.palette;
    let Some(x) = side(s) else {
        return ui::loading(k);
    };
    let state = &x.console;
    let remote = remote_repo::remote(s);
    let folder = if remote {
        let on = crate::remote::computer_label(s);
        match state.remote.folder.as_deref() {
            Some(f) => format!("{} on {on}", short_path(std::path::Path::new(f))),
            None => format!("the conversation's folder on {on}"),
        }
    } else {
        x.folder.as_deref().map(short_path).unwrap_or_default()
    };
    let running = state.running.is_some() || (remote && state.remote.running);
    let mut lines = col().w_full().px(12.).py(8.);
    if state.lines.is_empty() {
        let subtitle = if remote {
            format!("Commands run in {folder}.")
        } else {
            format!("Commands run in {folder} with your login shell.")
        };
        let presets = ["git status", "git log --oneline -5", "ls -la"];
        let mut chips = row().w_full().flex_wrap().gap(6.);
        for (ix, cmd) in presets.into_iter().enumerate() {
            chips = chips.child(
                row()
                    .key(format!("console-preset-{ix}"))
                    .role("button")
                    .label(format!("Run {cmd}"))
                    .h(26.)
                    .px(9.)
                    .gap(5.)
                    .items_center()
                    .radius(crate::design::CONTROL_RADIUS)
                    .fill(p.surface_raised.alpha(if p.light { 0.85 } else { 0.7 }))
                    .border(1., p.border)
                    .hover(p.hover)
                    .cursor(rune::Cursor::Pointer)
                    .child(ui::line("$", MONO_XS, p.accent))
                    .child(ui::line(cmd, MONO_XS, p.text))
                    .on_press(move |s: &mut State, tx: &mut rune::Tx| run_preset(s, cmd, tx)),
            );
        }
        lines = lines.child(
            col().w_full().gap(10.).child(ui::empty_card(
                s,
                &icons::SQUARE_TERMINAL,
                "Ready to run commands",
                subtitle,
                Some(
                    col()
                        .w_full()
                        .gap(6.)
                        .child(ui::section_label(s, "Quick commands"))
                        .child(chips),
                ),
            )),
        );
    }
    for (ix, (kind, line)) in state.lines.iter().enumerate() {
        let (content, color, top) = match kind {
            Kind::Command => (format!("$ {line}"), p.accent, 4.),
            Kind::Out => (line.clone(), p.text, 0.),
            Kind::Err => (line.clone(), p.danger.alpha(0.9), 0.),
            Kind::Info => (line.clone(), p.text_faint, 0.),
        };
        lines = lines.child(
            text(content)
                .font(MONO_XS)
                .color(color)
                .wrap()
                .wrap_anywhere()
                .min_h(16.)
                .mt(top)
                .key(format!("console-line-{}", state.gone + ix as u64)),
        );
    }
    let out = col()
        .key(OUT_KEY)
        .w_full()
        .grow(1.)
        .min_h(0.)
        .scroll(ScrollSpec { stick_bottom: true })
        .child(lines);
    let action = if running {
        ui::btn("Stop")
            .icon(&icons::SQUARE)
            .variant(ButtonVariant::Danger)
            .on_press(stop)
            .build(k)
            .key("console-stop")
    } else {
        ui::ibtn(&icons::PLAY, "Run")
            .on_press(run)
            .build(k)
            .key("console-run")
    };
    let input = row()
        .w_full()
        .px(8.)
        .py(8.)
        .gap(4.)
        .items_center()
        .child(ui::line("$", xs(), p.accent))
        .child(
            row().grow(1.).min_w(0.).child(
                TextInput::new(&state.input)
                    .width(None)
                    .placeholder("Run a command…")
                    .label("Command")
                    .on_edit(|s: &mut State| &mut side_total(s).console.input)
                    .on_submit(run)
                    .on_key(|s: &mut State, ev: &KeyEvent, _| match ev.key {
                        Key::Up => recall(s, true),
                        Key::Down => recall(s, false),
                        _ => false,
                    })
                    .build(k)
                    .key("console-input"),
            ),
        )
        // One slot for Run and Stop: its width springs between the two, so
        // the field beside it eases instead of jumping as a command starts
        // or ends, and the buttons crossfade inside it.
        .child(
            row()
                .key("console-action")
                .items_center()
                .justify_end()
                .motion(crate::design::styles::Style::of(&s.prefs).slide)
                .child(action),
        )
        .child(
            ui::ibtn(&icons::DELETE, "Clear")
                .label("Clear output")
                .on_press(|s: &mut State| {
                    if let Some(x) = side_mut(s) {
                        x.console.clear_lines();
                    }
                })
                .build(k)
                .key("console-clear"),
        );
    ui::fill_col()
        .child(out)
        .child(el().w_full().h(1.).fill(p.border))
        .child(input)
}

/// The tab opened: read the backend's console (its running command and
/// kept output) when the backend is on another computer.
pub(super) fn load(s: &mut State) {
    if remote_repo::remote(s) {
        poll(s, false);
    }
}

fn remote_run(s: &mut State, tx: &mut Tx) {
    let Some(thread) = thread_id(s) else { return };
    let Some(x) = side_mut(s) else { return };
    if !remote_repo::offered(x, Tab::Console) {
        return;
    }
    let command = x.console.input.text.trim().to_string();
    if command.is_empty() || x.console.remote.running {
        return;
    }
    x.console.input.clear();
    if command == "clear" {
        x.console.clear_lines();
        return;
    }
    let state = &mut x.console;
    state.history.retain(|h| *h != command);
    state.history.push(command.clone());
    state.recall = None;
    state.remote.running = true;
    let asked = thread.clone();
    let action = ThreadConsoleAction::Start { command };
    jobs::run(
        s,
        "console",
        move |c| async move { c.thread_console_control(&asked, &action).await },
        move |s, result, _| {
            landed(s, &thread, result);
            poll(s, true);
        },
    );
    tx.scroll_to_bottom(OUT_KEY);
}

fn remote_control(s: &mut State, action: ThreadConsoleAction) {
    let Some(thread) = thread_id(s) else { return };
    let asked = thread.clone();
    jobs::run(
        s,
        "console",
        move |c| async move { c.thread_console_control(&asked, &action).await },
        move |s, result, _| {
            // A stop lands before the command has ended: read on until it has.
            if landed(s, &thread, result) {
                poll(s, true);
            }
        },
    );
}

/// Read the lines after the cursor; while the command runs, again after
/// [`POLL_EVERY`] (`wait` delays this read too).
fn poll(s: &mut State, wait: bool) {
    let Some(thread) = thread_id(s) else { return };
    let Some(x) = side_mut(s) else { return };
    if x.console.remote.polling || !remote_repo::offered(x, Tab::Console) {
        return;
    }
    x.console.remote.polling = true;
    let after = x.console.remote.after;
    let asked = thread.clone();
    jobs::run(
        s,
        "console",
        move |c| async move {
            if wait {
                tokio::time::sleep(POLL_EVERY).await;
            }
            c.thread_console(&asked, after).await
        },
        move |s, result, tx| {
            let (was, seen) = side_of(s, &thread).map_or((false, 0), |x| {
                x.console.remote.polling = false;
                (x.console.remote.running, x.console.seen())
            });
            let more = landed(s, &thread, result);
            // As a local command's end: Run and Stop swap with motion, on
            // the console showing and when no output lands with it.
            let (swapped, lines) = side_of(s, &thread).map_or((false, false), |x| {
                (
                    x.console.remote.running != was,
                    x.console.output_since(seen),
                )
            });
            if swapped && exit_motion(s, &thread, lines) {
                tx.animated();
            }
            tx.scroll_to_bottom(OUT_KEY);
            if more {
                poll(s, true);
            }
        },
    );
}

/// Land the backend's console view: its new lines, its state. Returns
/// whether its command still runs (so polling goes on). An older backend,
/// or one with no host shell, switches the tab back to its "not available"
/// line.
fn landed(
    s: &mut State,
    thread: &str,
    result: Result<ThreadConsoleView, zlo_client::ClientError>,
) -> bool {
    let Some(x) = side_of(s, thread) else {
        return false;
    };
    let view = match result {
        Ok(view) if !view.available => {
            let off = zlo_client::ClientError::Refused {
                code: "console_unavailable".into(),
                message: String::new(),
            };
            remote_repo::note(x, true, Err(&off));
            x.console.remote.running = false;
            return false;
        }
        Ok(view) => view,
        Err(e) => {
            x.console.remote.running = false;
            if !remote_repo::note(x, true, Err(&e)) {
                push(&mut x.console, Kind::Err, e.to_string());
            }
            return false;
        }
    };
    remote_repo::note(x, true, Ok(()));
    let state = &mut x.console;
    // Only lines after the cursor: a reply that overlaps an earlier one
    // never repeats a line.
    let seen = state.remote.after.unwrap_or(0);
    if view.dropped > 0 {
        push(
            state,
            Kind::Info,
            format!("… {} earlier lines were dropped", view.dropped),
        );
    }
    for line in view.lines.into_iter().filter(|l| l.seq > seen) {
        let kind = match line.kind {
            ConsoleLineKind::Command => Kind::Command,
            ConsoleLineKind::Out => Kind::Out,
            ConsoleLineKind::Err => Kind::Err,
            ConsoleLineKind::Info => Kind::Info,
        };
        push(state, kind, strip_ansi(&line.text));
    }
    state.remote.after = Some(view.next.max(seen));
    state.remote.running = view.running;
    state.remote.folder = view.folder;
    view.running
}

#[cfg(test)]
mod tests {
    use super::*;
    use zlo_client::repo_calls::ConsoleLine;

    /// A line's key is its lasting number (`gone + ix`): dropping old lines
    /// from the front or clearing the log never hands a line another's key.
    #[test]
    fn console_line_numbers_survive_the_front_dropping() {
        let mut st = ConsoleState::default();
        for i in 0..LINES_MAX + 3 {
            push(&mut st, Kind::Out, i.to_string());
        }
        assert_eq!(st.gone, 3);
        assert_eq!(
            st.lines[0].1,
            (st.gone).to_string(),
            "line 3 keeps number 3"
        );
        st.clear_lines();
        push(&mut st, Kind::Out, "next".into());
        assert_eq!(st.gone, LINES_MAX as u64 + 3, "numbering carries on");
    }

    /// The open chat `t1` with its console running a command, on `tab`.
    fn running_on(tab: Tab) -> State {
        let mut s = crate::chat::fixtures::test_state();
        s.chat = Some(crate::chat::ChatState::new("t1".into()));
        s.prefs.work_open = true;
        s.prefs.work_tab = tab.id().into();
        if let Some(x) = side_mut(&mut s) {
            x.console.running = Some(Running {
                pid: 0,
                started: Instant::now(),
            });
        }
        s
    }

    fn landed_with_motion(s: &mut State, batch: Vec<Msg>) -> bool {
        let mut tx = Tx::default();
        land(s, "t1", batch, &mut tx);
        crate::workspace::asked_motion(&tx)
    }

    /// Output streams in instantly; only the end alone, on the console on
    /// screen, swaps Stop for Run with motion.
    #[test]
    fn only_a_shown_consoles_bare_exit_lands_with_motion() {
        let mut s = running_on(Tab::Console);
        assert!(!landed_with_motion(
            &mut s,
            vec![Msg::Line(Kind::Out, "building".into())]
        ));
        assert!(
            !landed_with_motion(
                &mut s,
                vec![Msg::Line(Kind::Out, "done".into()), Msg::Exit(Some(0))]
            ),
            "output and the end together: the output must not move"
        );
        assert!(!is_running(&s));

        let mut s = running_on(Tab::Console);
        assert!(landed_with_motion(&mut s, vec![Msg::Exit(Some(0))]));

        let mut s = running_on(Tab::Changes);
        assert!(
            !landed_with_motion(&mut s, vec![Msg::Exit(Some(0))]),
            "a console out of sight lands instantly"
        );
        assert!(!is_running(&s));
    }

    fn remote_state() -> State {
        let mut s = crate::chat::fixtures::test_state();
        s.chat = Some(crate::chat::ChatState::new("t1".into()));
        s.onboarding.computer =
            crate::onboarding::gateway::Computer::remote("env-studio", "Studio");
        s
    }

    fn view(lines: &[(u64, ConsoleLineKind, &str)], running: bool) -> ThreadConsoleView {
        ThreadConsoleView {
            available: true,
            folder: Some("/srv/app".into()),
            running,
            command: Some("ls".into()),
            exit_code: None,
            lines: lines
                .iter()
                .map(|(seq, kind, text)| ConsoleLine {
                    seq: *seq,
                    kind: *kind,
                    text: (*text).into(),
                })
                .collect(),
            next: lines.last().map_or(0, |l| l.0),
            dropped: 0,
        }
    }

    /// The backend's lines land once each, in order, and polling stops
    /// with the command.
    #[test]
    fn remote_console_lines_land_once_and_polling_follows_the_command() {
        let mut s = remote_state();
        let first = view(
            &[
                (1, ConsoleLineKind::Command, "ls"),
                (2, ConsoleLineKind::Out, "a"),
            ],
            true,
        );
        assert!(landed(&mut s, "t1", Ok(first)));
        // An overlapping reply repeats nothing.
        let again = view(
            &[
                (2, ConsoleLineKind::Out, "a"),
                (3, ConsoleLineKind::Info, "Exited with code 1."),
            ],
            false,
        );
        assert!(!landed(&mut s, "t1", Ok(again)));
        let x = side(&s).unwrap();
        let texts: Vec<_> = x.console.lines.iter().map(|(_, t)| t.as_str()).collect();
        assert_eq!(texts, vec!["ls", "a", "Exited with code 1."]);
        assert_eq!(x.console.remote.after, Some(3));
        assert!(!x.console.remote.running);
    }

    /// A backend without a host shell (or an older one) puts the tab back
    /// to its "not available on Studio" line; this Mac's shell never runs.
    #[test]
    fn an_unavailable_remote_console_falls_back_to_the_line() {
        let mut s = remote_state();
        let mut off = view(&[], false);
        off.available = false;
        assert!(!landed(&mut s, "t1", Ok(off)));
        assert!(!remote_repo::offered(side(&s).unwrap(), Tab::Console));

        let mut s = remote_state();
        let old = zlo_client::ClientError::Api {
            status: 404,
            message: "x".into(),
            body: Box::default(),
        };
        assert!(!landed(&mut s, "t1", Err(old)));
        let x = side(&s).unwrap();
        assert!(!remote_repo::offered(x, Tab::Console));
        assert!(x.console.lines.is_empty());
        assert!(x.console.running.is_none(), "no local process was started");
    }

    #[test]
    fn escape_sequences_are_dropped() {
        assert_eq!(strip_ansi("\u{1b}[1;31merror\u{1b}[0m: x\r"), "error: x");
        assert_eq!(strip_ansi("\u{1b}]0;title\u{7}ok"), "ok");
    }
}
