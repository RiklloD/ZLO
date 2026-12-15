//! Antigravity's sign-in inside ZLO (t3code `AntigravityDriver.codeLogin`):
//! Sign in runs `agy acp --login` on ZLO's own Antigravity profile, shows
//! the Google link it prints (agy opens it itself on macOS; elsewhere the
//! app opens it), and feeds the code the Antigravity page shows back to
//! agy's stdin. Once agy exits cleanly the backend is asked again and the
//! card turns Ready, with no restart and no terminal. Setup's "Connect your
//! agents" and Settings → Providers → CLI agents share it.
//!
//! Only for a backend on this computer: another computer's agy signs in
//! there (setup shows the command to run on it).

use std::io::{BufRead, BufReader, Write as _};
use std::path::{Path, PathBuf};
use std::process::{ChildStdin, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use rune::{El, TextEdit, col, el, row, text};
use rune_kit::Kit;

use crate::design::motion;
use crate::jobs;
use crate::pages::common::controls::{Look, Size, button_sized, input, open_url};
use crate::pages::common::ts::xs;
use crate::state::State;

/// How long a sign-in may wait for the code (t3code `AUTH_TIMEOUT_MS`).
#[cfg(not(test))]
const SIGN_IN_TIMEOUT: Duration = Duration::from_secs(5 * 60);
#[cfg(test)]
const SIGN_IN_TIMEOUT: Duration = Duration::from_secs(5);
/// Longest code or pasted page URL taken.
const MAX_RESPONSE: usize = 4096;
/// Longest agy line quoted in a failure.
const LINE_CHARS: usize = 200;
/// After a sign-in, the backend's sign-in status is cached this long
/// (`ironclaw_cli_providers` `STATUS_TTL`, 5 s): look again past it.
const STATUS_SETTLE: Duration = Duration::from_secs(6);

/// The profile (`--gemini-dir`) the backend runs Antigravity with:
/// `ironclaw_cli_providers::antigravity::profile_dir`, which this app does
/// not link. Hermes's when it signed one in, else ZLO's own.
fn profile_dir(home: &Path) -> PathBuf {
    let hermes = home.join(".hermes/plugin-data/t3code/antigravity/profile");
    if hermes.is_dir() {
        hermes
    } else {
        home.join(".ironclaw/antigravity/profile")
    }
}

/// `agy acp --login` on `profile`, with the environment the backend's
/// agent gets where it decides where the sign-in lands
/// (`ironclaw_cli_providers` `launch::agent_command`): the same profile,
/// and off macOS the same `SSH_CONNECTION`, so the sign-in is the
/// profile's file the backend reads. agy prints the link, opens it where it
/// can, and reads the code from stdin.
fn command(agy: &Path, profile: &Path, path: &str) -> Command {
    let mut cmd = Command::new(agy);
    cmd.arg("acp")
        .arg("--gemini-dir")
        .arg(profile)
        .arg("--app-data-dir")
        .arg("antigravity-acp")
        .arg("--disable-telemetry")
        .arg("--login")
        .env("PATH", path)
        .env("GEMINI_HOME", profile)
        .env("AGY_ACP_FORCE_FILE_STORAGE", "1")
        .env("AGY_CLI_DISABLE_AUTO_UPDATE", "true");
    if !cfg!(target_os = "macos") {
        // agy then prints the link only; the app opens it.
        cmd.env_remove("DISPLAY").env_remove("WAYLAND_DISPLAY");
        if std::env::var_os("SSH_CONNECTION").is_none_or(|v| v.is_empty()) {
            cmd.env("SSH_CONNECTION", "127.0.0.1 0 127.0.0.1 0");
        }
    }
    cmd
}

/// The Google sign-in link in one line of agy's output.
fn sign_in_url(line: &str) -> Option<&str> {
    let line = line.trim();
    (line.starts_with("https://accounts.google.com/") && !line.contains(char::is_whitespace))
        .then_some(line)
}

/// What agy reads after its link (t3code `antigravityLoginResponse`): the
/// code, or the page's full URL, as one line. `None` for an empty or
/// multi-word paste.
fn login_response(pasted: &str) -> Option<&str> {
    let value = pasted.trim();
    (!value.is_empty() && value.len() <= MAX_RESPONSE && !value.contains(char::is_whitespace))
        .then_some(value)
}

/// What the login process says.
#[derive(Debug, PartialEq, Eq)]
enum Event {
    Url(String),
    /// It exited: cleanly, or why not.
    Done(Result<(), String>),
}

/// A started login: its stdin, for the code, and its process group.
struct Process {
    stdin: ChildStdin,
    pgid: u32,
}

/// Start `cmd` in its own process group; a thread reads its output and
/// reports the link and the exit to `on`.
fn spawn(mut cmd: Command, on: impl Fn(Event) + Send + 'static) -> std::io::Result<Process> {
    use std::os::unix::process::CommandExt as _;
    let mut child = cmd
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .process_group(0)
        .spawn()?;
    let pgid = child.id();
    let (Some(stdin), Some(stdout), Some(stderr)) =
        (child.stdin.take(), child.stdout.take(), child.stderr.take())
    else {
        return Err(std::io::Error::other("agy's pipes were not opened"));
    };
    // The last line agy said, for a failure.
    let last = Arc::new(Mutex::new(String::new()));
    let keep = |last: &Arc<Mutex<String>>, line: &str| {
        let line = line.trim();
        if !line.is_empty()
            && let Ok(mut l) = last.lock()
        {
            *l = line.chars().take(LINE_CHARS).collect();
        }
    };
    let err_last = Arc::clone(&last);
    let errors = std::thread::spawn(move || {
        for line in BufReader::new(stderr).lines().map_while(Result::ok) {
            keep(&err_last, &line);
        }
    });
    std::thread::spawn(move || {
        let mut sent = false;
        for line in BufReader::new(stdout).lines().map_while(Result::ok) {
            match sign_in_url(&line) {
                Some(url) if !sent => {
                    sent = true;
                    on(Event::Url(url.to_string()));
                }
                Some(_) => {}
                None => keep(&last, &line),
            }
        }
        // silent-ok: a stderr reader that panicked only loses the last line.
        let _ = errors.join();
        let done = match child.wait() {
            Ok(status) if status.success() => Ok(()),
            Ok(status) => {
                let said = last.lock().map(|l| l.clone()).unwrap_or_default();
                tracing::debug!(?status, said, "agy sign-in failed");
                Err(if said.is_empty() {
                    "Antigravity could not finish Google sign-in. Start sign-in again.".into()
                } else {
                    format!("Antigravity could not finish Google sign-in: {said}")
                })
            }
            Err(e) => Err(format!("Antigravity sign-in stopped unexpectedly: {e}")),
        };
        on(Event::Done(done));
    });
    Ok(Process { stdin, pgid })
}

/// Hand agy the pasted code.
fn submit_to(stdin: &mut ChildStdin, pasted: &str) -> Result<(), String> {
    let response = login_response(pasted)
        .ok_or("Paste the code from the Antigravity page, or that page's full URL.")?;
    stdin
        .write_all(format!("{response}\n").as_bytes())
        .and_then(|()| stdin.flush())
        .map_err(|e| format!("Could not hand Antigravity the code: {e}"))
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Phase {
    Starting,
    /// agy printed the link and waits for the code.
    Waiting(String),
    /// The code went to agy; it is finishing the sign-in.
    Verifying,
    Failed(String),
}

pub struct Login {
    pub phase: Phase,
    pub code: TextEdit,
    /// Why the last paste was refused.
    pub hint: Option<String>,
    process: Option<Process>,
    generation: u64,
}

#[derive(Default)]
pub struct AgyLogin {
    pub current: Option<Login>,
    generation: u64,
    /// The field an edit lands in after the panel closed under it.
    scratch: TextEdit,
}

impl AgyLogin {
    fn current_mut(&mut self, generation: u64) -> Option<&mut Login> {
        self.current.as_mut().filter(|l| l.generation == generation)
    }
}

/// Whether Sign in may run here: the backend is this computer's.
pub fn available(s: &State) -> bool {
    crate::cli_install::backend_on_this_mac(s)
}

/// Start a sign-in (a running one is kept).
pub fn start(s: &mut State) {
    if s.agy_login
        .current
        .as_ref()
        .is_some_and(|l| !matches!(l.phase, Phase::Failed(_)))
    {
        return;
    }
    stop_process(s);
    s.agy_login.generation += 1;
    let generation = s.agy_login.generation;
    let mut code = TextEdit::new("");
    code.focused = true;
    s.agy_login.current = Some(Login {
        phase: Phase::Starting,
        code,
        hint: None,
        process: None,
        generation,
    });
    if s.fixture {
        return;
    }
    let path = with_install_dirs(&crate::system::search_path());
    let Some(agy) = crate::system::find_on_path("agy", &path) else {
        fail(
            s,
            generation,
            "agy is not installed on this computer. Install it first.".into(),
        );
        return;
    };
    let Some(home) = dirs::home_dir() else {
        fail(s, generation, "Could not find your home folder.".into());
        return;
    };
    let profile = profile_dir(&home);
    if let Err(e) = private_dir(&profile) {
        fail(
            s,
            generation,
            format!("Could not prepare Antigravity's profile: {e}"),
        );
        return;
    }
    let ui = jobs::ui_queue(s);
    let spawned = spawn(command(&agy, &profile, &path), move |event| {
        ui.deliver(move |s, tx| {
            tx.animated();
            landed(s, generation, event, tx);
            true
        });
    });
    match spawned {
        Ok(process) => {
            crate::cli_install::track_group(process.pgid);
            if let Some(l) = s.agy_login.current_mut(generation) {
                l.process = Some(process);
            }
        }
        Err(e) => fail(
            s,
            generation,
            format!("Could not start Antigravity sign-in: {e}"),
        ),
    }
    jobs::after(s, SIGN_IN_TIMEOUT, move |s, _| {
        if s.agy_login
            .current_mut(generation)
            .is_some_and(|l| l.process.is_some())
        {
            stop_process(s);
            fail(
                s,
                generation,
                "Google sign-in expired. Start sign-in again.".into(),
            );
        }
    });
}

/// The login PATH plus where installers put agy, so an agy installed this
/// session (the login PATH is read once) is found like the backend finds it.
fn with_install_dirs(path: &str) -> String {
    let mut parts: Vec<String> = vec![path.to_string()];
    if let Some(home) = dirs::home_dir() {
        parts.push(home.join(".local/bin").to_string_lossy().into_owned());
    }
    parts.extend(
        [
            "/opt/homebrew/bin",
            "/home/linuxbrew/.linuxbrew/bin",
            "/usr/local/bin",
        ]
        .map(String::from),
    );
    parts.join(":")
}

/// The profile folder, private like the backend makes it.
fn private_dir(dir: &Path) -> std::io::Result<()> {
    use std::os::unix::fs::DirBuilderExt as _;
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(dir)
}

fn fail(s: &mut State, generation: u64, why: String) {
    if let Some(l) = s.agy_login.current_mut(generation) {
        l.phase = Phase::Failed(why);
        l.process = None;
    }
}

fn landed(s: &mut State, generation: u64, event: Event, tx: &mut rune::Tx) {
    let Some(l) = s.agy_login.current_mut(generation) else {
        return;
    };
    match event {
        Event::Url(url) => {
            if l.phase == Phase::Starting {
                // agy opens it itself on macOS.
                if !cfg!(target_os = "macos") {
                    open_url(tx, &url);
                }
                l.phase = Phase::Waiting(url);
            }
        }
        Event::Done(Ok(())) => {
            if let Some(process) = l.process.take() {
                crate::cli_install::untrack_group(process.pgid);
            }
            s.agy_login.current = None;
            signed_in(s);
        }
        Event::Done(Err(why)) => {
            // The timeout already said why; agy's exit from its SIGTERM
            // must not replace that.
            if !matches!(l.phase, Phase::Failed(_)) {
                l.phase = Phase::Failed(why);
            }
            if let Some(process) = l.process.take() {
                crate::cli_install::untrack_group(process.pgid);
            }
        }
    }
}

/// The backend looks again: setup's watch and Settings' list, now and
/// once its cached sign-in status has expired.
fn signed_in(s: &mut State) {
    crate::onboarding::agents::sign_in_finished(s, crate::onboarding::agents::Driver::Antigravity);
    crate::pages::providers::refresh(s);
    jobs::after(s, STATUS_SETTLE, |s, _| crate::pages::providers::refresh(s));
}

/// Send the pasted code.
pub fn submit(s: &mut State) {
    let Some(l) = s.agy_login.current.as_mut() else {
        return;
    };
    let (Phase::Waiting(_), Some(process)) = (&l.phase, l.process.as_mut()) else {
        return;
    };
    match submit_to(&mut process.stdin, &l.code.text) {
        Ok(()) => {
            l.code.clear();
            l.hint = None;
            l.phase = Phase::Verifying;
        }
        Err(why) => l.hint = Some(why),
    }
}

/// Stop the sign-in and close its panel.
pub fn cancel(s: &mut State) {
    stop_process(s);
    s.agy_login.current = None;
}

fn stop_process(s: &mut State) {
    if let Some(process) = s.agy_login.current.as_mut().and_then(|l| l.process.take()) {
        crate::cli_install::signal_group(process.pgid, "-TERM");
        crate::cli_install::untrack_group(process.pgid);
    }
}

/// The sign-in's panel, while one runs or failed.
pub fn panel(s: &State, k: &Kit) -> Option<El> {
    let p = &s.palette;
    let l = s.agy_login.current.as_ref()?;
    let small = |label: &'static str, look: Look| button_sized(label, look, Size::Small);
    let cancel_button = || {
        small("Cancel", Look::Ghost)
            .on_press(cancel)
            .build(k)
            .key("agy-login-cancel")
            .press_scale(motion::press())
    };
    let caption = |t: String| {
        text(t)
            .font(xs())
            .color(p.text_muted)
            .wrap()
            .grow(1.)
            .min_w(0.)
    };
    let breathing = |t: &'static str| {
        caption(t.into()).cycle(crate::design::kit::loops::breathe(
            1.6,
            0.,
            &crate::design::kit::loops::BREATH_55,
        ))
    };
    let line = |left: El, right: El| row().w_full().gap(8.).center_y().child(left).child(right);
    let mut c = col()
        .key("agy-login")
        .w_full()
        .pt(8.)
        .gap(8.)
        .transition(motion::reveal());
    c = match &l.phase {
        Phase::Starting => c.child(line(breathing("Starting Google sign-in…"), cancel_button())),
        Phase::Verifying => c.child(line(breathing("Finishing sign-in…"), cancel_button())),
        Phase::Failed(why) => c.child(line(
            caption(why.clone()),
            row()
                .gap(4.)
                .child(
                    small("Retry", Look::Outline)
                        .on_press(start)
                        .build(k)
                        .key("agy-login-retry")
                        .press_scale(motion::press()),
                )
                .child(
                    small("Close", Look::Ghost)
                        .on_press(cancel)
                        .build(k)
                        .key("agy-login-close")
                        .press_scale(motion::press()),
                ),
        )),
        Phase::Waiting(url) => {
            let url = url.clone();
            let mut c = c
                .child(line(
                    caption(
                        "Sign in with Google in your browser, then paste the code the Antigravity page shows."
                            .into(),
                    ),
                    row()
                        .gap(4.)
                        .child(
                            small("Open sign-in page", Look::Outline)
                                .on_press(move |_: &mut State, tx: &mut rune::Tx| {
                                    open_url(tx, &url)
                                })
                                .build(k)
                                .key("agy-login-open")
                                .press_scale(motion::press()),
                        )
                        .child(cancel_button()),
                ))
                .child(
                    row()
                        .w_full()
                        .gap(8.)
                        .center_y()
                        .child(
                            el().grow(1.).min_w(0.).child(
                                input(&l.code)
                                    .placeholder("Paste the code")
                                    .label("Code from the Antigravity page")
                                    .on_edit(|s: &mut State| match s.agy_login.current.as_mut() {
                                        Some(l) => &mut l.code,
                                        None => &mut s.agy_login.scratch,
                                    })
                                    .on_submit(|s: &mut State, _: &mut rune::Tx| submit(s))
                                    .build(k)
                                    .key("agy-login-code"),
                            ),
                        )
                        .child(
                            small("Sign in", Look::Primary)
                                .on_press(submit)
                                .build(k)
                                .key("agy-login-submit")
                                .press_scale(motion::press()),
                        ),
                );
            if let Some(hint) = &l.hint {
                c = c.child(caption(hint.clone()).key("agy-login-hint"));
            }
            c
        }
    };
    Some(c)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;

    /// A stand-in `agy`: records its arguments and environment, prints the
    /// link the way agy 1.5.31 does, reads one line, and signs in only on
    /// the right code.
    fn fake_agy(dir: &Path) -> PathBuf {
        let agy = dir.join("agy");
        let log = dir.join("log");
        std::fs::write(
            &agy,
            format!(
                "#!/bin/sh\n\
                 printf 'args %s\\n' \"$*\" > '{log}'\n\
                 printf 'home %s\\n' \"$GEMINI_HOME\" >> '{log}'\n\
                 printf 'ssh %s\\n' \"$SSH_CONNECTION\" >> '{log}'\n\
                 printf 'display %s\\n' \"$DISPLAY\" >> '{log}'\n\
                 echo 'Open this link in a browser to log in with Google:'\n\
                 echo\n\
                 echo '  https://accounts.google.com/o/oauth2/auth?client_id=x&redirect_uri=https%3A%2F%2Fantigravity.google%2Foauth-callback&response_type=code&state=s'\n\
                 echo\n\
                 echo 'Then paste the authorization code, or the full URL of the page you land on, and press Enter:'\n\
                 read code\n\
                 printf 'code %s\\n' \"$code\" >> '{log}'\n\
                 [ \"$code\" = good-code ] && exit 0\n\
                 echo 'Error: invalid_grant' >&2\n\
                 exit 1\n",
                log = log.display()
            ),
        )
        .unwrap();
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&agy, std::fs::Permissions::from_mode(0o755)).unwrap();
        agy
    }

    fn run(dir: &Path, code: &str) -> (Vec<Event>, String) {
        let agy = fake_agy(dir);
        let profile = dir.join("profile");
        let (tx, rx) = mpsc::channel();
        let path = std::env::var("PATH").unwrap_or_default();
        let mut process = spawn(command(&agy, &profile, &path), move |e| {
            tx.send(e).unwrap();
        })
        .unwrap();
        let first = rx.recv_timeout(Duration::from_secs(10)).unwrap();
        submit_to(&mut process.stdin, code).unwrap();
        let done = rx.recv_timeout(Duration::from_secs(10)).unwrap();
        let log = std::fs::read_to_string(dir.join("log")).unwrap();
        (vec![first, done], log)
    }

    #[test]
    fn the_code_goes_to_agy_and_its_clean_exit_is_the_sign_in() {
        let dir = tempfile::tempdir().unwrap();
        let (events, log) = run(dir.path(), "  good-code \n");
        assert_eq!(
            events,
            vec![
                Event::Url(
                    "https://accounts.google.com/o/oauth2/auth?client_id=x&redirect_uri=https%3A%2F%2Fantigravity.google%2Foauth-callback&response_type=code&state=s".into()
                ),
                Event::Done(Ok(())),
            ]
        );
        let profile = dir.path().join("profile");
        assert!(
            log.contains(&format!(
                "args acp --gemini-dir {} --app-data-dir antigravity-acp --disable-telemetry --login\n",
                profile.display()
            )),
            "{log}"
        );
        assert!(
            log.contains(&format!("home {}\n", profile.display())),
            "{log}"
        );
        assert!(log.contains("code good-code\n"), "trimmed, one line: {log}");
        // Off macOS agy keeps the sign-in in the profile and only prints
        // the link; on macOS it uses the keychain and opens the link.
        if cfg!(target_os = "macos") {
            assert!(!log.contains("ssh 127.0.0.1 0 127.0.0.1 0"), "{log}");
        } else {
            assert!(log.contains("display \n"), "{log}");
            assert!(!log.contains("ssh \n"), "{log}");
        }
    }

    #[test]
    fn a_refused_code_fails_with_what_agy_said() {
        let dir = tempfile::tempdir().unwrap();
        let (events, _) = run(dir.path(), "bad-code");
        assert_eq!(
            events[1],
            Event::Done(Err(
                "Antigravity could not finish Google sign-in: Error: invalid_grant".into()
            ))
        );
    }

    #[test]
    fn only_one_line_reaches_agy() {
        assert_eq!(login_response(" abc/DEF_1-2.x~ \n"), Some("abc/DEF_1-2.x~"));
        assert_eq!(
            login_response("https://antigravity.google/oauth-callback?code=c&state=s"),
            Some("https://antigravity.google/oauth-callback?code=c&state=s")
        );
        assert_eq!(login_response("   "), None);
        assert_eq!(login_response("two\nlines"), None);
        assert_eq!(login_response(&"x".repeat(MAX_RESPONSE + 1)), None);
        assert_eq!(
            sign_in_url("  https://accounts.google.com/o?a=1 "),
            Some("https://accounts.google.com/o?a=1")
        );
        assert_eq!(sign_in_url("Open this link in a browser"), None);
        assert_eq!(
            sign_in_url("https://evil.example/https://accounts.google.com/"),
            None
        );
    }
}
