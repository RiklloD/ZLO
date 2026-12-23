//! Settings → Providers (t3code's provider settings): the providers IronClaw
//! can run on, in two kinds. Accounts and API keys are IronClaw's own LLM
//! backends (ChatGPT plan sign-in, API keys, local servers); CLI agents are
//! coding-agent runtimes that run a thread in their own harness.
//!
//! Connected providers sit on top; "Add a provider" is a searchable grid.
//! Each connected provider (and each ready CLI agent) lists its models with
//! a switch: this is where the chat's model picker is trimmed, the picker
//! itself only reads the result. Removing a CLI agent takes it out of the
//! picker altogether.
//! "Background tasks" picks one model per background job (thread titles
//! today); it applies to every profile.
//!
//! The state and the gateway calls live here, the rendering in
//! `providers/view.rs`.

pub(crate) mod catalog;
mod cli;
pub mod fixtures;
#[cfg(test)]
pub(crate) mod motion_tests;
pub mod server;
mod view;

use std::collections::HashMap;
use std::time::Instant;

use rune::{Cx, El, TextEdit, Tx};
use rune_kit::Kit;
use zlo_client::operator_llm::{LlmConfigSnapshot, LlmProviderView, UserModelCatalog};
use zlo_client::orchestration::{PickerPrefs, RouteProvider};
use zlo_client::task_models::{BackgroundTask, TaskModelChoice, TaskModels};

use crate::jobs;
use crate::state::State;
use catalog::{Kind, display_name, kind_of};

const CODEX_ADAPTER: &str = "openai_codex";
/// Coding-agent CLIs a background task can run on, by runtime id: the
/// backend's `ironclaw_cli_providers::task_completion::CliTaskRuntime`.
const CLI_TASK_RUNTIMES: &[&str] = &["claude-cli", "codex"];
/// Device codes and browser sign-ins live up to 15 minutes; poll until then.
const CODEX_POLL_EVERY: std::time::Duration = std::time::Duration::from_secs(2);
const CODEX_POLL_FOR: std::time::Duration = std::time::Duration::from_secs(15 * 60);

/// Expanded model list for one provider.
pub enum Models {
    Loading,
    Loaded(Vec<String>),
    Failed(String),
}

/// A running ChatGPT sign-in: the code to type at `uri`.
pub struct CodexLogin {
    pub provider_id: String,
    pub code: String,
    pub uri: String,
}

#[derive(Clone, Copy, PartialEq, Eq, Default)]
pub enum Tab {
    #[default]
    Accounts,
    Cli,
}

pub struct ProvidersState {
    pub llm: Option<LlmConfigSnapshot>,
    pub models: HashMap<String, Models>,
    /// Models offered by the chat's quick switcher.
    pub catalog: Option<UserModelCatalog>,
    /// The orchestrator's catalog (every provider the model picker lists,
    /// CLI runtimes with their sign-in state); `None` until read.
    pub runtimes: Option<Vec<RouteProvider>>,
    /// The picker preferences read with the runtimes: the models each
    /// provider hides, and the CLI agents removed from ZLO.
    pub picker: Option<PickerPrefs>,
    /// Catalog providers whose model list is open.
    pub picker_open: std::collections::HashSet<String>,
    /// Bumped by every catalog read and picker edit: only the latest one's
    /// answer may replace `picker`.
    pub picker_seq: u64,
    pub catalog_thread: Option<String>,
    /// The quick switcher's "Add model" field is open.
    pub pin_open: bool,
    pub pin_input: TextEdit,
    /// The provider whose API-key field is open, and the field.
    pub key_editor: Option<String>,
    pub key_input: TextEdit,
    /// Connection test results by provider id (`None` while running).
    pub probes: HashMap<String, Option<(bool, String)>>,
    pub confirm_delete: Option<String>,
    /// The open address field of a server of the person's own.
    pub server: Option<server::Editor>,
    pub codex: Option<CodexLogin>,
    pub tab: Tab,
    pub search: TextEdit,
    /// The tile opened from "Add a provider".
    pub adding: Option<String>,
    /// Background-task models; `None` until read (or an older gateway).
    pub task_models: Option<TaskModels>,
    /// The background task whose model list is open.
    pub task_open: Option<BackgroundTask>,
    pub error: Option<String>,
    pub notice: Option<String>,
    /// The CLI row whose command the person copied last, and when: its
    /// copy glyph shows a check for `kit::COPIED_FOR`.
    pub copied: Option<(String, Instant)>,
}

impl ProvidersState {
    /// Whether `id`'s copy button still shows its check.
    pub fn copied(&self, id: &str) -> bool {
        self.copied
            .as_ref()
            .is_some_and(|(c, at)| c == id && crate::design::kit::copied(Some(*at)))
    }
}

impl Default for ProvidersState {
    fn default() -> Self {
        Self {
            llm: None,
            models: HashMap::new(),
            catalog: None,
            runtimes: None,
            picker: None,
            picker_open: Default::default(),
            picker_seq: 0,
            catalog_thread: None,
            pin_open: false,
            pin_input: TextEdit::new(""),
            key_editor: None,
            key_input: TextEdit::new("").secure(),
            probes: HashMap::new(),
            confirm_delete: None,
            server: None,
            codex: None,
            tab: Tab::Accounts,
            search: TextEdit::new(""),
            adding: None,
            task_models: None,
            task_open: None,
            error: None,
            notice: None,
            copied: None,
        }
    }
}

fn st(s: &mut State) -> &mut ProvidersState {
    &mut s.pages.providers
}

/// The page became visible: load on first visit, refresh after.
pub fn opened(s: &mut State) {
    // The orchestrator catalog (CLI agents) is read through any thread.
    let catalog = s
        .workspace
        .inbox
        .list
        .rows
        .first()
        .map(|r| r.thread_id.clone());
    set_catalog_thread(s, catalog);
    refresh(s);
    // An agent installed anywhere while the page is open turns up here.
    crate::cli_install::watch(s, providers_open);
}

/// Run `runtime`'s installer in Terminal, the way out when it failed here
/// (one that asks a question needs a terminal to answer it).
fn install_in_terminal(s: &mut State, runtime: &'static str) {
    let Some(command) = catalog::KNOWN_CLIS
        .iter()
        .find(|k| k.runtime == runtime)
        .and_then(|k| k.install)
    else {
        return;
    };
    crate::cli_install::dismiss(s, runtime);
    if !crate::cli_install::backend_on_this_mac(s) {
        return;
    }
    jobs::blocking(
        s,
        move || crate::terminal::run(command),
        |s, result, tx| {
            tx.animated();
            if let Err(e) = result {
                fail(s, e);
            }
        },
    );
    // Terminal's install is noticed like any other made outside the app.
    crate::cli_install::watch(s, providers_open);
}

fn providers_open(s: &State) -> bool {
    s.page == crate::state::Page::Providers
}

pub fn set_catalog_thread(s: &mut State, thread: Option<String>) {
    if thread.is_some() {
        st(s).catalog_thread = thread;
    }
}

pub fn view(s: &State, cx: &mut Cx<State>, k: &Kit, layer: &mut Vec<El>) -> El {
    view::page(s, cx, k, layer)
}

pub fn refresh(s: &mut State) {
    jobs::run(
        s,
        "providers",
        |c| async move { c.llm_config().await },
        |s, result, _| match result {
            Ok(llm) => st(s).llm = Some(llm),
            Err(e) => st(s).error = Some(e.to_string()),
        },
    );
    jobs::run(
        s,
        "providers",
        |c| async move { c.model_catalog().await },
        // silent-ok: an older gateway without the route just has no switcher.
        |s, result, _| st(s).catalog = result.ok(),
    );
    jobs::run(
        s,
        "providers",
        |c| async move { c.task_models().await },
        // silent-ok: an older gateway has no task models; the section hides.
        |s, result, _| st(s).task_models = result.ok(),
    );
    st(s).picker_seq += 1;
    let seq = st(s).picker_seq;
    jobs::run(
        s,
        "providers",
        |c| async move { c.providers().await },
        move |s, result, _| {
            // silent-ok: without the catalog the CLI tab says it cannot tell.
            let catalog = result.ok();
            let p = st(s);
            if p.picker_seq != seq {
                // An edit since owns the preferences; keep its copy.
                if let Some(c) = catalog {
                    p.runtimes = Some(c.providers);
                }
                return;
            }
            p.picker = catalog.as_ref().map(|c| c.picker.clone());
            p.runtimes = catalog.map(|c| c.providers);
        },
    );
}

/// Save one picker change: applied here at once, then onto the gateway's
/// current preferences (re-read first, so a chat's picker starring a model
/// meanwhile is kept). `edit` must give the same result applied twice.
fn edit_picker(s: &mut State, edit: impl Fn(&mut PickerPrefs) + Send + 'static) {
    let p = st(s);
    let (Some(thread), Some(prefs)) = (p.catalog_thread.clone(), p.picker.as_mut()) else {
        fail(
            s,
            "Start one thread first, then choose the picker's models here.",
        );
        return;
    };
    edit(prefs);
    p.picker_seq += 1;
    let seq = p.picker_seq;
    jobs::run(
        s,
        "providers",
        move |c| async move { c.edit_model_picker(&thread, edit).await },
        move |s, result, _| match result {
            Ok(prefs) => {
                // A later edit or read owns the preferences; this is older.
                if st(s).picker_seq == seq {
                    st(s).picker = Some(prefs);
                }
            }
            Err(e) => {
                fail(s, e);
                refresh(s);
            }
        },
    );
}

/// Show or hide one model in the chat's model picker.
fn set_model_shown(s: &mut State, provider: String, model: String, shown: bool) {
    edit_picker(s, move |prefs| {
        prefs.set_model_hidden(&provider, &model, !shown)
    });
}

/// Show or hide every model of `provider` in the picker at once.
fn set_all_shown(s: &mut State, provider: String, models: Vec<String>, shown: bool) {
    edit_picker(s, move |prefs| {
        for model in &models {
            prefs.set_model_hidden(&provider, model, !shown);
        }
    });
}

fn toggle_picker_list(s: &mut State, provider: String) {
    let open = &mut st(s).picker_open;
    if !open.remove(&provider) {
        open.insert(provider);
    }
}

fn fail(s: &mut State, e: impl ToString) {
    st(s).error = Some(e.to_string());
}

/// What does a background task.
#[derive(Clone, Debug, PartialEq)]
pub(super) enum TaskPick {
    Off,
    /// The model that names threads.
    SameAsTitles,
    Model(TaskModelChoice),
}

/// Who does `task` as things are set.
pub(super) fn task_pick(models: &TaskModels, task: BackgroundTask) -> TaskPick {
    let own = match task {
        BackgroundTask::ThreadTitles => models.thread_titles.clone(),
        BackgroundTask::Outcomes if models.outcomes_off => None,
        BackgroundTask::Outcomes => models.outcomes.clone(),
    };
    match own {
        Some(choice) => TaskPick::Model(choice),
        None if models.get(task).is_some() => TaskPick::SameAsTitles,
        None => TaskPick::Off,
    }
}

/// Pick (or turn off) one background task's model. The other task's choice
/// is sent back as it is: the route replaces the whole record. A CLI pick
/// stays open: its effort is picked next.
fn set_task_model(s: &mut State, task: BackgroundTask, pick: TaskPick) {
    let off = pick == TaskPick::Off;
    let choice = match pick {
        TaskPick::Model(choice) => Some(choice),
        TaskPick::Off | TaskPick::SameAsTitles => None,
    };
    let cli = choice
        .as_ref()
        .is_some_and(|c| CLI_TASK_RUNTIMES.contains(&c.provider_id.as_str()));
    let mut models = st(s).task_models.clone().unwrap_or_default();
    match task {
        BackgroundTask::ThreadTitles => models.thread_titles = choice,
        BackgroundTask::Outcomes => {
            models.outcomes = choice;
            models.outcomes_off = off;
        }
    }
    st(s).task_open = cli.then_some(task);
    jobs::run(
        s,
        "providers",
        move |c| async move { c.set_task_models(&models).await },
        |s, result, tx| {
            // The reply to the person's own press: let it move.
            tx.animated();
            match result {
                Ok(saved) => st(s).task_models = Some(saved),
                Err(e) => fail(s, e),
            }
        },
    );
}

/// A provider a task can run on, and its models.
pub(super) struct TaskChoice {
    pub provider: String,
    pub name: String,
    pub models: Vec<String>,
    /// A coding-agent CLI's catalog row: its models' efforts.
    pub cli: Option<RouteProvider>,
}

impl TaskChoice {
    /// The efforts `model` takes on this CLI; none on an API provider.
    pub fn efforts(&self, model: &str) -> &[String] {
        self.cli.as_ref().map_or(&[], |r| {
            r.model_efforts.get(model).unwrap_or(&r.efforts).as_slice()
        })
    }
}

/// Providers a task can run on, with their models: the routable providers
/// of the orchestrator catalog and the signed-in coding-agent CLIs, or the
/// connected providers with their default model when no thread exists to
/// read the catalog.
fn task_choices(p: &ProvidersState) -> Vec<TaskChoice> {
    let active = p
        .llm
        .as_ref()
        .and_then(|l| l.active.as_ref())
        .map(|a| a.provider_id.clone());
    let mut out: Vec<TaskChoice> = Vec::new();
    for r in p.runtimes.iter().flatten() {
        let mut cli = None;
        // The "ironclaw" row is IronClaw's loop on the active provider.
        let id = if r.provider == "ironclaw" {
            match &active {
                Some(a) => a.clone(),
                None => continue,
            }
        } else if r.runtime == "ironclaw" {
            r.provider.clone()
        } else if CLI_TASK_RUNTIMES.contains(&r.runtime.as_str()) && r.authenticated {
            cli = Some(r.clone());
            r.runtime.clone()
        } else {
            continue;
        };
        if r.models.is_empty() || out.iter().any(|c| c.provider == id) {
            continue;
        }
        out.push(TaskChoice {
            name: display_name(&id),
            provider: id,
            models: r.models.clone(),
            cli,
        });
    }
    if out.is_empty()
        && let Some(llm) = &p.llm
    {
        for (_, provider) in connected(llm) {
            let model = provider
                .active_model
                .clone()
                .unwrap_or_else(|| provider.default_model.clone());
            out.push(TaskChoice {
                provider: provider.id.clone(),
                name: display_name(&provider.id),
                models: vec![model],
                cli: None,
            });
        }
    }
    out
}

fn set_active(s: &mut State, provider: String, model: Option<String>) {
    st(s).notice = None;
    // With a quick-switch list saved, the gateway runs chats on that list's
    // default (or the person's pick), not the active model. Keep a model
    // pick honest: make the chosen model the default and clear the pick.
    let switcher = st(s)
        .catalog
        .as_ref()
        .filter(|c| c.selection_enabled)
        .map(|c| c.models.clone());
    jobs::run(
        s,
        "providers",
        move |c| async move {
            let llm = c.set_active_llm(&provider, model.clone()).await?;
            let same_provider = llm
                .active
                .as_ref()
                .is_some_and(|a| a.provider_id == provider);
            if let (Some(mut allowed), Some(model), true) = (switcher, model, same_provider) {
                if !allowed.contains(&model) {
                    allowed.push(model.clone());
                }
                c.set_model_policy(model, allowed).await?;
                c.set_model_preference(None).await?;
            }
            Ok(llm)
        },
        |s, result, tx| {
            // The reply to the person's own press: let it move.
            tx.animated();
            match result {
                Ok(llm) => {
                    let active = llm.active.as_ref().map(|a| {
                        format!(
                            "Now using {}{}",
                            a.provider_id,
                            a.model
                                .as_deref()
                                .map(|m| format!(" / {m}"))
                                .unwrap_or_default()
                        )
                    });
                    let p = st(s);
                    p.llm = Some(llm);
                    p.error = None;
                    p.notice = active;
                    refresh(s);
                }
                Err(e) => fail(s, e),
            }
        },
    );
}

/// Add or remove a model from the quick switcher. The default stays the
/// active model when it is pinned, else the first pinned one.
fn toggle_pin(s: &mut State, model: String, active: Option<String>) {
    let mut allowed = st(s)
        .catalog
        .as_ref()
        .map(|c| c.models.clone())
        .unwrap_or_default();
    if let Some(i) = allowed.iter().position(|m| *m == model) {
        allowed.remove(i);
    } else {
        allowed.push(model);
    }
    let Some(default) = active
        .filter(|a| allowed.contains(a))
        .or_else(|| allowed.first().cloned())
    else {
        fail(s, "Keep at least one model in the quick switcher.");
        return;
    };
    jobs::run(
        s,
        "providers",
        move |c| async move { c.set_model_policy(default, allowed).await },
        |s, result, tx| {
            // The reply to the person's own press: let it move.
            tx.animated();
            match result {
                Ok(catalog) => {
                    let p = st(s);
                    p.catalog = Some(catalog);
                    p.error = None;
                }
                Err(e) => fail(s, e),
            }
        },
    );
}

/// The quick switcher's "Add" button: pin the typed model id.
fn add_pin(s: &mut State) {
    let input = &mut st(s).pin_input;
    let model = input.text.trim().to_string();
    if model.is_empty() {
        return;
    }
    input.clear();
    let active = st(s)
        .llm
        .as_ref()
        .and_then(|l| l.active.as_ref())
        .and_then(|a| a.model.clone());
    toggle_pin(s, model, active);
}

fn toggle_models(s: &mut State, provider: LlmProviderView) {
    if st(s).models.remove(&provider.id).is_some() {
        return;
    }
    let id = provider.id.clone();
    st(s).models.insert(id.clone(), Models::Loading);
    jobs::run(
        s,
        "providers",
        move |c| async move { c.list_models(&provider).await },
        move |s, result, tx| {
            // The reply to the person's own press: let it move.
            tx.animated();

            let models = match result {
                Ok(r) if r.ok => Models::Loaded(r.models),
                Ok(r) => Models::Failed(r.message),
                Err(e) => Models::Failed(e.to_string()),
            };
            // Only fill the list if it is still open.
            if let Some(slot) = st(s).models.get_mut(&id) {
                *slot = models;
            }
        },
    );
}

fn test_connection(s: &mut State, provider: LlmProviderView) {
    let id = provider.id.clone();
    st(s).probes.insert(id.clone(), None);
    jobs::run(
        s,
        "providers",
        move |c| async move { c.test_llm_connection(&provider).await },
        move |s, result, tx| {
            // The reply to the person's own press: let it move.
            tx.animated();

            let outcome = match result {
                Ok(r) => (r.ok, r.message),
                Err(e) => (false, e.to_string()),
            };
            st(s).probes.insert(id, Some(outcome));
        },
    );
}

fn delete_provider(s: &mut State, id: String) {
    st(s).confirm_delete = None;
    jobs::run(
        s,
        "providers",
        move |c| async move { c.delete_llm_provider(&id).await.map(|l| (id, l)) },
        |s, result, tx| {
            // The reply to the person's own press: let it move.
            tx.animated();
            match result {
                Ok((id, llm)) => {
                    let p = st(s);
                    p.llm = Some(llm);
                    p.error = None;
                    p.notice = Some(format!("Removed {} and its stored key.", display_name(&id)));
                }
                Err(e) => fail(s, e),
            }
        },
    );
}

/// Remove a CLI agent from ZLO (`removed`), or bring it back. The binary
/// stays installed; a removed agent is gone from the model picker and from
/// what agents may delegate or switch to (the backend refuses it), with no
/// way back but "Add back" here.
fn set_cli_removed(s: &mut State, provider: String, removed: bool) {
    edit_picker(s, move |prefs| {
        prefs.set_provider_hidden(&provider, removed)
    });
}

/// Copy a CLI row's shell command; its glyph shows a check, then reverts
/// on one timer (no standing loop), popping back as it popped in.
fn copy_command(s: &mut State, tx: &mut Tx, id: String, cmd: &'static str) {
    tx.copy(cmd);
    let at = Instant::now();
    st(s).copied = Some((id.clone(), at));
    jobs::after(s, crate::design::kit::glyphs::COPIED_FOR, move |s, tx| {
        // A later copy owns the check now.
        if st(s)
            .copied
            .as_ref()
            .is_some_and(|(c, t)| *c == id && *t == at)
        {
            st(s).copied = None;
            // The person's own confirmation going back, not a poll.
            tx.animated();
        }
    });
}

/// Show the device code, open the sign-in page, then wait for the gateway
/// to make Codex active.
pub(crate) fn start_codex(s: &mut State, provider_id: String) {
    st(s).notice = None;
    jobs::run(
        s,
        "providers",
        |c| async move { c.start_codex_login().await },
        move |s, result, tx| {
            // The reply to the person's own press: the device code wipes in.
            tx.animated();
            match result {
                Ok(start) => {
                    crate::pages::common::controls::open_url(tx, &start.verification_uri);
                    let p = st(s);
                    p.codex = Some(CodexLogin {
                        provider_id: provider_id.clone(),
                        code: start.user_code,
                        uri: start.verification_uri,
                    });
                    p.error = None;
                    wait_for_codex(s, provider_id);
                }
                Err(e) => fail(s, e),
            }
        },
    );
}

fn wait_for_codex(s: &mut State, provider_id: String) {
    let target = provider_id.clone();
    jobs::run(
        s,
        "providers",
        move |c| async move {
            let deadline = tokio::time::Instant::now() + CODEX_POLL_FOR;
            while tokio::time::Instant::now() < deadline {
                tokio::time::sleep(CODEX_POLL_EVERY).await;
                let llm = c.llm_config().await?;
                if llm.active.as_ref().is_some_and(|a| a.provider_id == target) {
                    return Ok(Some(llm));
                }
            }
            Ok(None)
        },
        move |s, result, tx| {
            // The reply to the person's own press: let it move.
            tx.animated();

            // Cancelled or replaced while waiting: drop the result.
            if st(s).codex.as_ref().map(|l| &l.provider_id) != Some(&provider_id) {
                return;
            }
            st(s).codex = None;
            match result {
                Ok(Some(llm)) => {
                    let p = st(s);
                    p.llm = Some(llm);
                    p.notice = Some(
                        "Signed in with ChatGPT. Your plan is now the active provider.".into(),
                    );
                    refresh(s);
                }
                Ok(None) => fail(s, "The sign-in expired. Start again."),
                Err(e) => fail(s, e),
            }
        },
    );
}

fn open_key_editor(s: &mut State, id: String) {
    let p = st(s);
    p.key_input.clear();
    p.key_input.focused = true;
    p.key_editor = Some(id);
}

fn open_pin_input(s: &mut State) {
    let p = st(s);
    p.pin_input.clear();
    p.pin_input.focused = true;
    p.pin_open = true;
}

fn save_key(s: &mut State, provider: LlmProviderView) {
    if st(s).key_editor.is_none() {
        return;
    }
    let input = &mut st(s).key_input;
    let key = input.text.trim().to_string();
    if key.is_empty() {
        return;
    }
    // Drop the plaintext from the input right away; the request owns it now.
    input.clear();
    jobs::run(
        s,
        "providers",
        move |c| async move { c.set_provider_key(&provider, &key).await },
        |s, result, tx| {
            // The reply to the person's own press: let it move.
            tx.animated();
            match result {
                Ok(llm) => {
                    let p = st(s);
                    p.llm = Some(llm);
                    p.key_editor = None;
                    p.error = None;
                    p.notice = Some("API key saved to the encrypted secret store.".into());
                }
                Err(e) => fail(s, e),
            }
        },
    );
}

/// Connected providers (active or with a stored key), the active one first.
fn connected(llm: &LlmConfigSnapshot) -> Vec<(usize, &LlmProviderView)> {
    let mut rows: Vec<_> = llm
        .providers
        .iter()
        .enumerate()
        .filter(|(_, p)| p.active || p.api_key_set)
        .collect();
    rows.sort_by_key(|(_, p)| !p.active);
    rows
}

fn open_tile(s: &mut State, provider: &LlmProviderView, tx: &mut rune::Tx) {
    let p = st(s);
    p.server = None;
    if p.adding.as_deref() == Some(provider.id.as_str()) {
        p.adding = None;
        p.key_editor = None;
    } else {
        p.adding = Some(provider.id.clone());
        p.key_editor = None;
        // Its first step is open right away: a server's address, an API
        // key. The card stands over all the tiles, so a tile further down
        // brings it into view.
        match kind_of(&provider.id) {
            Kind::Local => server::open(s, provider.clone()),
            Kind::ApiKey if provider.accepts_api_key => {
                open_key_editor(s, provider.id.clone());
            }
            Kind::ApiKey | Kind::Account => {}
        }
        tx.scroll_into_view(format!("provider-{}", provider.id));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn route(runtime: &str, authenticated: bool) -> RouteProvider {
        RouteProvider {
            provider: runtime.into(),
            name: runtime.into(),
            runtime: runtime.into(),
            authenticated,
            models: vec!["claude-sonnet-5-5".into(), "claude-haiku-5-5".into()],
            efforts: vec!["low".into(), "high".into()],
            model_efforts: [("claude-haiku-5-5".to_string(), Vec::new())].into(),
            ..Default::default()
        }
    }

    /// Results had a switch of their own that stood on "Off" without a word:
    /// they go by the model of the titles until the person says otherwise.
    #[test]
    fn results_are_told_by_the_model_of_the_titles_until_one_is_chosen() {
        let haiku = TaskModelChoice {
            provider_id: "claude-cli".into(),
            model: "claude-haiku-5-5".into(),
            effort: None,
        };
        let pick = |models: &TaskModels| task_pick(models, BackgroundTask::Outcomes);
        let mut models = TaskModels::default();
        assert_eq!(pick(&models), TaskPick::Off);
        models.thread_titles = Some(haiku.clone());
        assert_eq!(pick(&models), TaskPick::SameAsTitles);
        models.outcomes = Some(haiku.clone());
        assert_eq!(pick(&models), TaskPick::Model(haiku));
        models.outcomes_off = true;
        assert_eq!(pick(&models), TaskPick::Off);
        models.thread_titles = None;
        assert_eq!(
            task_pick(&models, BackgroundTask::ThreadTitles),
            TaskPick::Off
        );
    }

    #[test]
    fn signed_in_coding_agent_clis_can_name_threads_with_an_effort() {
        let p = ProvidersState {
            runtimes: Some(vec![
                route("claude-cli", true),
                route("codex", false),
                route("antigravity", true),
            ]),
            ..ProvidersState::default()
        };
        let choices = task_choices(&p);
        // Signed out, or a CLI with no one-shot mode: not offered.
        assert_eq!(
            choices
                .iter()
                .map(|c| c.provider.as_str())
                .collect::<Vec<_>>(),
            ["claude-cli"]
        );
        let claude = &choices[0];
        assert_eq!(claude.name, "Claude CLI");
        assert_eq!(claude.efforts("claude-sonnet-5-5"), ["low", "high"]);
        assert!(claude.efforts("claude-haiku-5-5").is_empty());
    }
}
