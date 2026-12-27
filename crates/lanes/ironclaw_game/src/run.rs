//! Starting what a launch needs: the game's own command, a browser nobody
//! sees, and the end of both.

use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;

use ironclaw_host_os::process::{GroupCommand, group_of, kill_group, terminate_group};
use ironclaw_host_os::program::on_path;
use ironclaw_host_os::shell::{Script, program as shell};
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncRead, AsyncReadExt, BufReader};
use tokio::process::Command;
use tokio::sync::Notify;

use crate::Inner;
use crate::error::GameError;

/// How long a program that was asked to end may take.
const ENDS_WITHIN: Duration = Duration::from_secs(3);
/// The longest line of a program's output that is kept; what follows is let go.
const MAX_LINE: usize = 16 * 1024;
/// What a command run to its end may print: 200 000 matches fit well.
const MAX_OUT: u64 = 256 * 1024 * 1024;
/// How much of its complaints is kept, from the end.
const MAX_ERR: usize = 64 * 1024;

/// A program ZLO started for a game. Dropping it ends the program and all it
/// started.
pub(crate) struct Running {
    pub(crate) label: String,
    /// The folder it was started for: the game's, or a variant's.
    pub(crate) dir: PathBuf,
    pub(crate) port: Option<u16>,
    /// The client it is, where the program is the game itself or its browser.
    pub(crate) client: Option<String>,
    group: Option<i32>,
    pub(crate) ended: Arc<Ended>,
}

#[derive(Default)]
pub(crate) struct Ended {
    pub(crate) bell: Notify,
    pub(crate) over: std::sync::atomic::AtomicBool,
}

impl Ended {
    pub(crate) fn is_over(&self) -> bool {
        self.over.load(std::sync::atomic::Ordering::SeqCst)
    }
}

/// Takes a browser's own profile folder away once the browser is gone. Its
/// helpers may hold files of it for a moment longer.
async fn clear(folder: PathBuf) {
    for _ in 0..10 {
        let gone = folder.clone();
        match tokio::task::spawn_blocking(move || std::fs::remove_dir_all(gone)).await {
            Ok(Err(error)) if error.kind() != std::io::ErrorKind::NotFound => {
                tracing::debug!(%error, "a browser's profile folder is still in use");
                tokio::time::sleep(Duration::from_millis(300)).await;
            }
            _ => return,
        }
    }
}

/// Ends all of them and waits until they are gone: the backend stops next, and
/// nobody would be left to insist.
pub(crate) async fn end_all(running: Vec<Running>) {
    let over = |within: Duration| {
        let ended: Vec<Arc<Ended>> = running.iter().map(|r| Arc::clone(&r.ended)).collect();
        async move {
            let until = tokio::time::Instant::now() + within;
            while !ended.iter().all(|e| e.is_over()) && tokio::time::Instant::now() < until {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        }
    };
    for one in &running {
        one.ask_to_end();
    }
    over(ENDS_WITHIN).await;
    for one in running.iter().filter(|r| !r.ended.is_over()) {
        if let Some(group) = one.group
            && let Err(error) = kill_group(group)
        {
            tracing::debug!(%error, "a game's program could not be ended");
        }
    }
    over(Duration::from_millis(500)).await;
}

impl Running {
    fn ask_to_end(&self) {
        if let Some(group) = self.group
            && !self.ended.is_over()
            && let Err(error) = terminate_group(group)
        {
            tracing::debug!(%error, "a game's program did not take the request to end");
        }
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        let Some(group) = self.group else { return };
        if self.ended.is_over() {
            return;
        }
        self.ask_to_end();
        let ended = Arc::clone(&self.ended);
        let end = move || {
            if !ended.is_over()
                && let Err(error) = kill_group(group)
            {
                tracing::debug!(%error, "a game's program could not be ended");
            }
        };
        match tokio::runtime::Handle::try_current() {
            Ok(handle) => {
                handle.spawn(async move {
                    tokio::time::sleep(ENDS_WITHIN).await;
                    end();
                });
            }
            Err(_) => end(), // silent-ok: without a runtime there is nothing to wait with
        }
    }
}

/// What to start, and what it is told.
pub(crate) struct Start<'a> {
    pub(crate) label: &'a str,
    pub(crate) line: &'a str,
    pub(crate) dir: &'a Path,
    pub(crate) port: Option<u16>,
    /// The client it is, and the key of that very launch: a later launch may
    /// have a client of the same name.
    pub(crate) client: Option<(&'a str, &'a str)>,
    pub(crate) env: Vec<(&'static str, String)>,
}

/// Runs a command line of the game in its folder; what it prints goes into
/// the game's log.
pub(crate) fn command(
    inner: &Arc<Inner>,
    game: &str,
    start: Start<'_>,
) -> Result<Running, GameError> {
    let shell = shell().map_err(|e| GameError::io("a shell", e))?;
    let mut command = Command::new(shell);
    command.script(start.line).current_dir(start.dir);
    // Dev servers open a browser of their own otherwise.
    command.env("BROWSER", "none").env("FORCE_COLOR", "0");
    if let Some(port) = start.port {
        command.env("PORT", port.to_string());
    }
    for (name, value) in &start.env {
        command.env(name, value);
    }
    spawn(inner, game, command, &start, None)
}

fn spawn(
    inner: &Arc<Inner>,
    game: &str,
    mut command: Command,
    start: &Start<'_>,
    profile: Option<PathBuf>,
) -> Result<Running, GameError> {
    command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .lead_group();
    let mut child = command
        .spawn()
        .map_err(|e| GameError::io(format!("could not start {}", start.label), e))?;
    let group = group_of(&child);
    let ended = Arc::new(Ended::default());
    if let Some(out) = child.stdout.take() {
        tokio::spawn(read(Arc::clone(inner), game.to_string(), "out", out));
    }
    if let Some(err) = child.stderr.take() {
        tokio::spawn(read(Arc::clone(inner), game.to_string(), "err", err));
    }
    let (told, inner, game, label) = (
        Arc::clone(&ended),
        Arc::clone(inner),
        game.to_string(),
        start.label.to_string(),
    );
    let key = start.client.map(|(_, key)| key.to_string());
    tokio::spawn(async move {
        let how = match child.wait().await {
            Ok(status) => status
                .code()
                .map_or_else(|| "was ended".to_string(), |c| format!("ended with {c}")),
            Err(error) => format!("was lost: {error}"),
        };
        told.over.store(true, std::sync::atomic::Ordering::SeqCst);
        told.bell.notify_waiters();
        inner.with_session(&game, |session| {
            session.log("zlo", format!("{label} {how}"));
            if let Some(key) = &key
                && let Some(client) = session.clients.iter_mut().find(|c| c.key == *key)
            {
                client.end();
            }
        });
        inner.drop_keys(&game);
        inner.touch(&game);
        if let Some(folder) = profile {
            clear(folder).await;
        }
    });
    Ok(Running {
        label: start.label.to_string(),
        dir: start.dir.to_path_buf(),
        port: start.port,
        client: start.client.map(|(client, _)| client.to_string()),
        group,
        ended,
    })
}

async fn read(inner: Arc<Inner>, game: String, from: &'static str, stream: impl AsyncRead + Unpin) {
    let mut lines = BufReader::new(stream);
    let mut line = Vec::new();
    loop {
        line.clear();
        match one_line(&mut lines, &mut line).await {
            Ok(false) => return,
            Ok(true) => {}
            Err(error) => {
                tracing::debug!(%error, "a game's output could not be read on");
                return;
            }
        }
        let text = plain(&String::from_utf8_lossy(&line));
        if text.trim().is_empty() {
            continue;
        }
        inner.with_session(&game, |session| session.log(from, text));
        inner.moved(&game);
    }
}

/// The next line of `from`, of which `MAX_LINE` bytes are kept: a program may
/// print without ever ending a line. False at the end.
async fn one_line(
    from: &mut (impl AsyncBufRead + Unpin),
    line: &mut Vec<u8>,
) -> std::io::Result<bool> {
    let mut any = false;
    loop {
        let part = from.fill_buf().await?;
        if part.is_empty() {
            return Ok(any);
        }
        any = true;
        let end = part.iter().position(|b| *b == b'\n');
        let took = end.map_or(part.len(), |at| at + 1);
        let room = MAX_LINE.saturating_sub(line.len()).min(took);
        line.extend(part.iter().take(room));
        from.consume(took);
        if end.is_some() {
            return Ok(true);
        }
    }
}

/// A line without the colours a terminal would show.
fn plain(line: &str) -> String {
    let mut out = String::with_capacity(line.len());
    let mut chars = line.chars();
    while let Some(c) = chars.next() {
        if c == '\u{1b}' {
            // `ESC [ … letter`
            if chars.next() == Some('[') {
                for c in chars.by_ref() {
                    if c.is_ascii_alphabetic() {
                        break;
                    }
                }
            }
        } else if !c.is_control() || c == '\t' {
            out.push(c);
        }
    }
    out
}

/// A port nothing listens on now.
pub(crate) fn free_port() -> Result<u16, GameError> {
    let socket = std::net::TcpListener::bind(("127.0.0.1", 0))
        .and_then(|l| l.local_addr())
        .map_err(|e| GameError::io("a free port", e))?;
    Ok(socket.port())
}

/// Waits until something answers on `port`, or the program ended.
pub(crate) async fn answers(running: &Running, port: u16, within: Duration) -> bool {
    let ended = Arc::clone(&running.ended);
    let knock = async {
        loop {
            for host in ["127.0.0.1", "::1"] {
                if tokio::net::TcpStream::connect((host, port)).await.is_ok() {
                    return true;
                }
            }
            if ended.is_over() {
                return false;
            }
            tokio::time::sleep(Duration::from_millis(120)).await;
        }
    };
    tokio::time::timeout(within, knock).await.unwrap_or(false)
}

/// A browser on this computer that can run a page nobody sees.
enum Browser {
    Chromium(PathBuf),
    Firefox(PathBuf),
}

fn names_in(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|entry| entry.file_name().into_string().ok()) // silent-ok: no browser is called that
        .collect();
    names.sort();
    names
}

/// A browser built on Chromium on the `PATH`. Its vendor's name stands before
/// the product's (`…-chrome-stable`), so the end of a name is what counts.
fn chromium_on(path: Option<&OsStr>) -> Option<PathBuf> {
    let names: Vec<String> = std::env::split_paths(path?)
        .flat_map(|dir| names_in(&dir))
        .collect();
    [
        "chrome-stable",
        "chrome",
        "chromium",
        "chromium-browser",
        "edge-stable",
        "edge",
        "brave-browser",
    ]
    .into_iter()
    .find_map(|product| {
        names
            .iter()
            .filter(|name| {
                name.strip_suffix(product)
                    .is_some_and(|vendor| vendor.is_empty() || vendor.ends_with('-'))
            })
            .find_map(|name| on_path(path, name))
    })
}

/// The same among the applications of a Mac: `<name>.app/Contents/MacOS/<name>`.
fn chromium_app(applications: &Path) -> Option<PathBuf> {
    let names = names_in(applications);
    ["Chrome", "Chromium", "Edge", "Brave Browser"]
        .into_iter()
        .find_map(|product| {
            names
                .iter()
                .filter_map(|name| name.strip_suffix(".app"))
                .filter(|name| name.ends_with(product))
                .map(|name| applications.join(format!("{name}.app/Contents/MacOS/{name}")))
                .find(|program| program.is_file())
        })
}

/// The same among Windows' programs: `<vendor>\<product>\Application\<exe>`.
fn chromium_program(root: &Path) -> Option<PathBuf> {
    let vendors = names_in(root);
    [
        ("Chrome", "chrome.exe"),
        ("Edge", "msedge.exe"),
        ("Brave-Browser", "brave.exe"),
    ]
    .into_iter()
    .find_map(|(product, exe)| {
        vendors
            .iter()
            .map(|vendor| {
                root.join(vendor)
                    .join(product)
                    .join("Application")
                    .join(exe)
            })
            .find(|program| program.is_file())
    })
}

fn browser() -> Option<Browser> {
    let path = std::env::var_os("PATH");
    let named = |name: &str| on_path(path.as_deref(), name);
    if let Some(given) = std::env::var_os("ZLO_GAME_BROWSER").map(PathBuf::from)
        && given.is_file()
    {
        let fox = given.to_string_lossy().to_lowercase().contains("firefox");
        return Some(if fox {
            Browser::Firefox(given)
        } else {
            Browser::Chromium(given)
        });
    }
    let installed = if cfg!(target_os = "macos") {
        chromium_app(Path::new("/Applications"))
    } else if cfg!(windows) {
        ["ProgramFiles", "ProgramFiles(x86)", "LOCALAPPDATA"]
            .into_iter()
            .filter_map(std::env::var_os)
            .find_map(|root| chromium_program(Path::new(&root)))
    } else {
        None
    };
    if let Some(found) = chromium_on(path.as_deref()).or(installed) {
        return Some(Browser::Chromium(found));
    }
    let fox = PathBuf::from("/Applications/Firefox.app/Contents/MacOS/firefox");
    named("firefox")
        .or_else(|| fox.is_file().then_some(fox))
        .map(Browser::Firefox)
}

/// Opens `url` in a browser without a window, with a profile of its own: it
/// has none of the person's logins.
pub(crate) fn unseen(
    inner: &Arc<Inner>,
    game: &str,
    client: (&str, &str),
    url: &str,
    dir: &Path,
    size: (u32, u32),
) -> Result<Running, GameError> {
    let Some(browser) = browser() else {
        return Err(GameError::new(
            "no_browser",
            "This computer has no Chrome, Chromium, Edge, Brave or Firefox to run the game in \
             without a window. Install one, or play it in a window.",
        ));
    };
    let folder = inner
        .home
        .join("browsers")
        .join(uuid::Uuid::new_v4().simple().to_string());
    std::fs::create_dir_all(&folder).map_err(|e| GameError::io(folder.display(), e))?;
    let (w, h) = size;
    let command = match &browser {
        Browser::Chromium(program) => {
            let mut command = Command::new(program);
            command.args([
                "--headless=new",
                "--no-first-run",
                "--no-default-browser-check",
                "--disable-extensions",
                "--disable-sync",
                "--disable-background-timer-throttling",
                "--disable-renderer-backgrounding",
                "--autoplay-policy=no-user-gesture-required",
                "--enable-unsafe-swiftshader",
            ]);
            command
                .arg(format!("--user-data-dir={}", folder.display()))
                .arg(format!("--window-size={w},{h}"))
                .arg(url);
            command
        }
        Browser::Firefox(program) => {
            let prefs = "user_pref(\"media.autoplay.default\", 0);\n\
                         user_pref(\"datareporting.policy.dataSubmissionEnabled\", false);\n\
                         user_pref(\"browser.shell.checkDefaultBrowser\", false);\n\
                         user_pref(\"dom.min_background_timeout_value\", 4);\n\
                         user_pref(\"app.update.enabled\", false);\n";
            std::fs::write(folder.join("user.js"), prefs)
                .map_err(|e| GameError::io(folder.display(), e))?;
            let mut command = Command::new(program);
            command
                .args(["--headless", "--no-remote", "--profile"])
                .arg(&folder)
                .arg(format!("--width={w}"))
                .arg(format!("--height={h}"))
                .arg(url);
            command
        }
    };
    let start = Start {
        label: "the browser",
        line: "",
        dir,
        port: None,
        client: Some(client),
        env: Vec::new(),
    };
    spawn(inner, game, command, &start, Some(folder))
}

/// Runs a command to its end and answers what it printed.
pub(crate) async fn to_the_end(
    line: &str,
    dir: &Path,
    within: Duration,
) -> Result<Finished, GameError> {
    let shell = shell().map_err(|e| GameError::io("a shell", e))?;
    let mut command = Command::new(shell);
    command
        .script(line)
        .current_dir(dir)
        .env("FORCE_COLOR", "0")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .lead_group();
    let mut child = command
        .spawn()
        .map_err(|e| GameError::io("could not start the command", e))?;
    let end = {
        let group = group_of(&child);
        move || {
            if let Some(group) = group
                && let Err(error) = kill_group(group)
            {
                tracing::debug!(%error, "a command could not be ended");
            }
        }
    };
    let (stdout, stderr) = (child.stdout.take(), child.stderr.take());
    let out = async {
        let mut all = Vec::new();
        if let Some(from) = stdout {
            from.take(MAX_OUT + 1).read_to_end(&mut all).await?;
        }
        if all.len() as u64 > MAX_OUT {
            // Nobody reads on, so it would wait for ever.
            end();
        }
        Ok::<_, std::io::Error>(all)
    };
    let work = async { tokio::try_join!(out, tail_of(stderr), child.wait()) };
    match tokio::time::timeout(within, work).await {
        Ok(Ok((out, _, _))) if out.len() as u64 > MAX_OUT => Err(GameError::new(
            "too_much",
            format!(
                "The command printed more than {} MB.",
                MAX_OUT / 1024 / 1024
            ),
        )),
        Ok(Ok((out, err, status))) => Ok(Finished {
            code: status.code().unwrap_or(-1),
            out: String::from_utf8_lossy(&out).into_owned(),
            err: String::from_utf8_lossy(&err).into_owned(),
        }),
        Ok(Err(error)) => {
            end();
            Err(GameError::io("the command", error))
        }
        Err(_) => {
            end();
            Err(GameError::new(
                "timed_out",
                format!("The command took longer than {} s.", within.as_secs()),
            ))
        }
    }
}

/// The last of what a stream says, read to its end.
async fn tail_of(from: Option<impl AsyncRead + Unpin>) -> std::io::Result<Vec<u8>> {
    let mut kept: Vec<u8> = Vec::new();
    let Some(mut from) = from else {
        return Ok(kept);
    };
    let mut part = vec![0; 8 * 1024];
    loop {
        let n = from.read(&mut part).await?;
        if n == 0 {
            kept.drain(..kept.len().saturating_sub(MAX_ERR));
            return Ok(kept);
        }
        kept.extend(part.iter().take(n));
        if kept.len() > 2 * MAX_ERR {
            kept.drain(..kept.len() - MAX_ERR);
        }
    }
}

pub(crate) struct Finished {
    pub(crate) code: i32,
    pub(crate) out: String,
    pub(crate) err: String,
}

impl Finished {
    /// The last lines of what went wrong.
    pub(crate) fn tail(&self) -> String {
        let text = if self.err.trim().is_empty() {
            &self.out
        } else {
            &self.err
        };
        let lines: Vec<&str> = text.lines().collect();
        lines[lines.len().saturating_sub(12)..].join("\n")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_browser_is_found_whoever_made_it() {
        let dir = tempfile::tempdir().unwrap();
        let put = |name: &str| {
            let file = dir.path().join(name);
            std::fs::create_dir_all(file.parent().unwrap()).unwrap();
            std::fs::write(&file, "").unwrap();
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o755)).unwrap();
            }
            file
        };
        #[cfg(unix)]
        {
            let edge = put("bin/acme-edge-stable");
            put("bin/lib-knowledge");
            let bin = dir.path().join("bin");
            assert_eq!(chromium_on(Some(bin.as_os_str())), Some(edge));
            let chrome = put("bin/other-chrome");
            assert_eq!(chromium_on(Some(bin.as_os_str())), Some(chrome));
        }
        let mac = put("Applications/Acme Chrome.app/Contents/MacOS/Acme Chrome");
        assert_eq!(chromium_app(&dir.path().join("Applications")), Some(mac));
        let windows = put("Programs/Acme/Edge/Application/msedge.exe");
        assert_eq!(
            chromium_program(&dir.path().join("Programs")),
            Some(windows)
        );
        assert_eq!(chromium_program(&dir.path().join("Nothing")), None);
    }

    #[tokio::test]
    async fn a_line_without_an_end_is_cut_and_the_next_one_is_whole() {
        let long = format!("{}\nnext\nlast", "x".repeat(3 * MAX_LINE));
        let mut from = BufReader::new(long.as_bytes());
        let mut lines = Vec::new();
        let mut line = Vec::new();
        while one_line(&mut from, &mut line).await.unwrap() {
            lines.push(std::mem::take(&mut line));
        }
        assert_eq!(lines[0].len(), MAX_LINE);
        assert_eq!(lines[1..], [b"next\n".to_vec(), b"last".to_vec()]);
    }

    #[test]
    fn a_line_of_a_log_has_no_colours() {
        assert_eq!(plain("\u{1b}[32mready\u{1b}[0m in 3 ms\n"), "ready in 3 ms");
    }
}
