//! Browser: an address, and the page itself where the window can hold one;
//! elsewhere pages open in the person's own browser. With no page open it
//! offers what is likely wanted: what is being served on this computer, the
//! links of recent work, and what was opened before.
//!
//! The page belongs to Mission Control, not to a chat: it stays while
//! sheets come and go. It is drawn by the system over the window
//! (`native_view`), which asks here what to show ([`native_wanted`]).

use std::collections::HashSet;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use rune::{Cursor, El, TextEdit, Tx, col, el, row, text};
use zlo_client::transcript::Row;

use super::parts::{self, APART, GAP, GUTTER, HANG};
use super::{Place, on};
use crate::chat::side::browser::{address, extract_urls, open_externally, short_url_parts};
use crate::chat::side::details::servers;
use crate::icons;
use crate::mission::{optics, pane};
use crate::native_view::{self, PageChange, Slot, Source, WebCommand, WebState};
use crate::state::State;

/// The links listed, and the pages remembered.
const LINKS: usize = 8;
const RECENT: usize = 5;
/// A page is laid over the column once the column stands still.
const SETTLE: Duration = Duration::from_millis(380);

/// A dev server on this computer.
#[derive(Clone, Debug, PartialEq)]
pub struct Server {
    pub port: u16,
    /// The folder it runs in, by name.
    pub folder: String,
}

#[derive(Default)]
pub struct Browser {
    pub input: TextEdit,
    /// The page that is open, as it was asked for.
    pub page: Option<String>,
    /// How it stood when the bar was last drawn.
    shown: Option<WebState>,
    /// What was opened, newest first.
    pub recent: Vec<String>,
    /// What is served here; `None` until it was looked for.
    pub servers: Option<Vec<Server>>,
}

/// Look for what is served on this computer.
pub fn load(s: &mut State) {
    let Some(home) = dirs::home_dir() else { return };
    crate::jobs::blocking(
        s,
        move || servers::dev_servers(&home),
        |s, found, _| {
            let found = found.unwrap_or_else(|e| {
                tracing::debug!(error = %e, "dev servers not listed");
                Vec::new()
            });
            let named = |folder: PathBuf| {
                let name = folder.file_name().map(|n| n.to_string_lossy().into_owned());
                name.unwrap_or_default()
            };
            s.mission.desk.browser.servers = Some(
                found
                    .into_iter()
                    .map(|(server, folder)| Server {
                        port: server.port,
                        folder: named(folder),
                    })
                    .collect(),
            );
        },
    );
}

/// Open `url`: here where the window can hold a page, else outside.
fn go(s: &mut State, url: String, tx: &mut Tx) {
    tx.animated();
    let browser = &mut s.mission.desk.browser;
    browser.recent.retain(|u| u != &url);
    browser.recent.insert(0, url.clone());
    browser.recent.truncate(RECENT);
    browser.input.focused = false;
    #[cfg(test)]
    s.mission
        .desk
        .asked
        .push((String::new(), format!("open {url}")));
    if !native_view::available() {
        s.mission.desk.browser.input.replace_text("");
        open_externally(&url, tx);
        return;
    }
    let browser = &mut s.mission.desk.browser;
    browser.input.replace_text(url.clone());
    browser.page = Some(url.clone());
    native_view::load(Slot::Browser, &Source::Url(url));
}

/// Open a page in the person's own browser, and keep it among the ones
/// opened before.
pub fn open_page(s: &mut State, url: String, tx: &mut Tx) {
    let browser = &mut s.mission.desk.browser;
    browser.recent.retain(|u| u != &url);
    browser.recent.insert(0, url.clone());
    browser.recent.truncate(RECENT);
    #[cfg(test)]
    s.mission
        .desk
        .asked
        .push((String::new(), format!("open {url}")));
    open_externally(&url, tx);
}

fn close(s: &mut State, tx: &mut Tx) {
    tx.animated();
    native_view::close(Slot::Browser);
    let browser = &mut s.mission.desk.browser;
    browser.page = None;
    browser.shown = None;
    browser.input.replace_text("");
}

/// The page the window should hold now.
pub fn native_wanted(s: &State) -> Option<Source> {
    let still = s
        .mission
        .desk
        .since
        .is_some_and(|at| at.elapsed() >= SETTLE);
    let url = s.mission.desk.browser.page.as_ref()?;
    (still && on(s, Place::Browser)).then(|| Source::Url(url.clone()))
}

/// When [`native_wanted`] changes with nothing else changing.
pub fn native_settles_at(s: &State) -> Option<Instant> {
    let at = s.mission.desk.since? + SETTLE;
    (on(s, Place::Browser) && s.mission.desk.browser.page.is_some() && at > Instant::now())
        .then_some(at)
}

/// The page went somewhere by itself: the address follows it.
pub fn poll(s: &mut State, tx: &mut Tx) -> bool {
    if s.page != crate::state::Page::Mission || s.mission.desk.browser.page.is_none() {
        return false;
    }
    match native_view::take_page_change(Instant::now()) {
        PageChange::None => return false,
        PageChange::After(wait) => {
            tx.wake_after(wait);
            return false;
        }
        PageChange::Read => {}
    }
    let state = native_view::web_state();
    let browser = &mut s.mission.desk.browser;
    let url = state.as_ref().map(|w| w.url.as_str()).unwrap_or_default();
    if !url.is_empty() && !browser.input.focused && browser.input.text != url {
        browser.input.replace_text(url.to_string());
    }
    let changed = browser.shown != state;
    browser.shown = state;
    changed
}

/// A link of recent work.
#[derive(Clone, Debug, PartialEq)]
pub struct Link {
    pub url: String,
    /// The work it came from.
    pub from: String,
    at: i64,
}

/// The links agents left in what they found, on every computer, and those of
/// the open thread; the newest first, each once.
pub fn links(s: &State) -> Vec<Link> {
    let mut all: Vec<Link> = Vec::new();
    let mut take = |said: &str, from: &str, at: i64| {
        // A result is cut where it is long: a link cut with it goes nowhere.
        for url in extract_urls(said) {
            if !url.contains('…') {
                all.push(Link {
                    url,
                    from: from.into(),
                    at,
                });
            }
        }
    };
    for profile in &s.mission.store.map.profiles {
        for project in &profile.projects {
            if let Some(said) = &project.outcome {
                take(said, &project.title, project.last_activity_at);
            }
            for task in &project.tasks {
                if let Some(said) = &task.outcome {
                    take(said, &task.title, task.last_activity_at);
                }
            }
        }
    }
    if let (Some(chat), Some(sheet)) = (&s.chat, &s.mission.sheet) {
        for row in chat.rows.iter().rev().take(40) {
            if let Row::Assistant { text, .. } = row.as_ref() {
                take(text, &sheet.title, s.mission.now_ms());
            }
        }
    }
    all.sort_by_key(|l| std::cmp::Reverse(l.at));
    let mut seen = HashSet::new();
    all.retain(|l| seen.insert(l.url.clone()));
    all.truncate(LINKS);
    all
}

/// One page to open: its site, where on it, and where the link came from.
fn way(s: &State, key: String, url: String, under: Option<String>) -> El {
    let p = &s.palette;
    let (host, path) = short_url_parts(&url);
    let first = row()
        .w_full()
        .child(
            el().max_w(196.)
                .child(text(host).font(optics::name()).color(p.text).truncate()),
        )
        .child(
            el().shrink().min_w(0.).child(
                text(path)
                    .font(optics::line().lh(19.))
                    .color(p.text_faint)
                    .truncate(),
            ),
        );
    let mut said = col().grow(1.).min_w(0.).gap(1.).child(first);
    if let Some(under) = under {
        said = said.child(parts::under(vec![(under, p.text_muted)]));
    }
    parts::pressed(s, key, format!("Open {url}"))
        .py(6.)
        .help(url.clone())
        .on_press(move |s: &mut State, tx: &mut Tx| go(s, url.clone(), tx))
        .child(said)
}

fn group(s: &State, title: &str, ways: Vec<El>) -> El {
    col()
        .key(format!("mc-browser-{title}"))
        .w_full()
        .gap(3.)
        .role("group")
        .label(title.to_string())
        .child(parts::heading(title.to_string(), s.palette.text_faint))
        .child(parts::rows(ways))
}

fn offers(s: &State) -> El {
    let browser = &s.mission.desk.browser;
    let links = links(s);
    let servers = browser.servers.as_deref().unwrap_or_default();
    let mut list = col().w_full().gap(APART);
    if links.is_empty() && servers.is_empty() && browser.recent.is_empty() {
        return list.child(parts::note(
            s,
            "Type an address above. Links your agents find, and what they serve on this computer, show up here.",
        ));
    }
    if !servers.is_empty() {
        let ways = servers.iter().map(|x| {
            let url = format!("http://localhost:{}", x.port);
            let folder = (!x.folder.is_empty()).then(|| x.folder.clone());
            way(s, format!("mc-web-served-{}", x.port), url, folder)
        });
        list = list.child(group(s, "Running on this computer", ways.collect()));
    }
    if !links.is_empty() {
        let ways = links.into_iter().enumerate().map(|(i, x)| {
            let key = format!("mc-web-link-{i}");
            way(s, key, x.url, Some(x.from))
        });
        list = list.child(group(s, "From recent work", ways.collect()));
    }
    if !browser.recent.is_empty() {
        let ways = browser.recent.iter().enumerate().map(|(i, url)| {
            let key = format!("mc-web-again-{i}");
            way(s, key, url.clone(), None)
        });
        list = list.child(group(s, "Opened before", ways.collect()));
    }
    list
}

/// The address line; with a page open, its way to load it again.
fn field(s: &State) -> El {
    let p = &s.palette;
    let browser = &s.mission.desk.browser;
    let at_rest = browser.page.is_some() && !browser.input.focused;
    let resting = at_rest.then_some(browser.input.text.as_str());
    let mut line = row()
        .key("mc-web-field")
        .w_full()
        .h(38.)
        .pl(12.)
        .pr(5.)
        .gap(9.)
        .center_y()
        .radius(12.)
        .fill(optics::wash(p))
        .cursor(Cursor::Text)
        .on_press(|s: &mut State| s.mission.desk.browser.input.focused = true)
        .child(rune::icon(&icons::GLOBE, 15.).color(p.text_faint))
        .child(if let Some(url) = resting {
            // At rest it reads as where the page is, not as text to edit.
            let (host, path) = short_url_parts(url);
            row()
                .grow(1.)
                .min_w(0.)
                .child(text(host).font(optics::name()).color(p.text))
                .child(
                    el().shrink().min_w(0.).child(
                        text(path)
                            .font(optics::line().lh(19.))
                            .color(p.text_faint)
                            .truncate(),
                    ),
                )
        } else {
            el().grow(1.).min_w(0.).child(
                crate::workspace::ui::plain_area(&browser.input, 14., "Search or type a page", p)
                    .single_line()
                    .key("mc-web-address")
                    .label("Address")
                    .on_edit(rune::edit_access(|s: &mut State| {
                        &mut s.mission.desk.browser.input
                    }))
                    .on_submit(|s: &mut State, tx: &mut Tx| {
                        let typed = s.mission.desk.browser.input.text.trim().to_string();
                        if let Some(url) = address(&typed) {
                            go(s, url, tx);
                        }
                    }),
            )
        });
    if browser.page.is_some() {
        let loading = browser.shown.as_ref().is_some_and(|w| w.loading);
        line = line.child(if loading {
            pane::sign_button(s, "mc-web-stop", &icons::CLOSE, "Stop")
                .on_press(|_: &mut State| native_view::web(WebCommand::Stop))
        } else {
            pane::sign_button(s, "mc-web-reload", &icons::REFRESH_CW, "Load it again")
                .on_press(|_: &mut State| native_view::web(WebCommand::Reload))
        });
    }
    el().w_full().px(GUTTER - HANG + 1.).pt(14.).child(line)
}

/// Under the address, with a page open: back, on, its title, out of here,
/// and gone.
fn bar(s: &State, url: &str) -> El {
    let p = &s.palette;
    let state = s.mission.desk.browser.shown.clone().unwrap_or_default();
    let step = |key: &str, glyph, label: &str, on: bool, go: WebCommand| {
        let button = pane::sign_button(s, key, glyph, label);
        if on {
            button.on_press(move |_: &mut State| native_view::web(go))
        } else {
            button.opacity(0.35).inert()
        }
    };
    let title = state.title.clone();
    let out = if state.url.is_empty() {
        url.to_string()
    } else {
        state.url.clone()
    };
    row()
        .key("mc-web-bar")
        .w_full()
        .px(GUTTER - HANG)
        .py(6.)
        .gap(2.)
        .center_y()
        .child(step(
            "mc-web-back",
            &icons::ARROW_LEFT,
            "Back",
            state.back,
            WebCommand::Back,
        ))
        .child(step(
            "mc-web-on",
            &icons::ARROW_RIGHT,
            "Forward",
            state.forward,
            WebCommand::Forward,
        ))
        .child(
            el().grow(1.).min_w(0.).px(GAP - 5.).child(
                text(title)
                    .font(optics::line())
                    .color(p.text_muted)
                    .truncate(),
            ),
        )
        .child(
            pane::sign_button(
                s,
                "mc-web-out",
                &icons::ARROW_UP_RIGHT,
                "Open in your own browser",
            )
            .on_press(move |_: &mut State, tx: &mut Tx| open_externally(&out, tx)),
        )
        .child(
            pane::sign_button(s, "mc-web-close", &icons::CLOSE, "Close the page").on_press(close),
        )
}

pub fn view(s: &State) -> El {
    let page = col()
        .key("mc-browser")
        .w_full()
        .h_full()
        .min_h(0.)
        .child(field(s));
    match &s.mission.desk.browser.page {
        Some(url) => page
            .child(bar(s, url))
            .child(native_view::surface(Slot::Browser)),
        None => page.child(parts::scroll("mc-browser-scroll", offers(s))),
    }
}
