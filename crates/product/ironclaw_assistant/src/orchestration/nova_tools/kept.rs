//! What each linked computer last showed. While it answers it is looked at
//! now and then ([`look_around`]), so when it goes to sleep, or this ZLO
//! starts while it is off, Nova still knows its work as it last was, and
//! which project words left for it are meant for. What the person said holds
//! ([`ironclaw_orchestrator::rules`]) is brought to the same on both.

use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, Mutex as StdMutex, PoisonError};
use std::time::Duration;

use ironclaw_host_api::ids::ThreadId;
use ironclaw_orchestrator::engine::Engine;
use ironclaw_orchestrator::error::OrchestratorError;
use ironclaw_orchestrator::model::{Millis, now_ms};
use ironclaw_orchestrator::rules::RuleRecord;
use ironclaw_product_contracts::environment_access::PeerLinkAccess;
use serde::de::DeserializeOwned;
use serde_json::Value;
use tokio::sync::OnceCell;

use super::desk::{Found, NovaOp, NovaState, ProjectView, holds, projects};
use super::garden::{Refusal, ask_there, read_state};
use super::words::names_thread;

/// Where the maps are kept over a restart (`Store::meta`): written when one
/// changed, as they are long.
const MAPS: &str = "mission_seen";
/// When each computer last answered, written at every look.
const TIMES: &str = "mission_seen_at";
/// How long one computer may take when nobody waits for it.
const LOOK_WAIT: Duration = Duration::from_secs(20);

#[derive(Clone, Default)]
pub(super) struct Memory {
    known: Arc<StdMutex<HashMap<String, Remembered>>>,
    /// What the last run of ZLO kept has been read.
    read: Arc<OnceCell<()>>,
    /// The maps as they are on disk.
    written: Arc<StdMutex<String>>,
}

#[derive(Clone, Default)]
pub(super) struct Remembered {
    pub state: Option<(Box<NovaState>, Millis)>,
    /// When it last left Nova waiting.
    pub silent_at: Option<Millis>,
}

impl Memory {
    fn change(&self, environment_id: &str, change: impl FnOnce(&mut Remembered)) {
        let mut map = self.known.lock().unwrap_or_else(PoisonError::into_inner);
        change(map.entry(environment_id.to_string()).or_default());
    }

    pub(super) fn keep(&self, environment_id: &str, mut state: Box<NovaState>) {
        // Both live reads and background refreshes come here. Only a
        // fresh observation can say whether a computer has room.
        state.capacity = None;
        self.change(environment_id, |known| {
            *known = Remembered {
                state: Some((state, now_ms())),
                silent_at: None,
            };
        });
    }

    pub(super) fn was_silent(&self, environment_id: &str) {
        self.change(environment_id, |known| known.silent_at = Some(now_ms()));
    }

    pub(super) async fn of(&self, engine: &Engine, environment_id: &str) -> Remembered {
        self.read
            .get_or_init(|| async { self.load(engine).await })
            .await;
        let map = self.known.lock().unwrap_or_else(PoisonError::into_inner);
        map.get(environment_id).cloned().unwrap_or_default()
    }

    async fn load(&self, engine: &Engine) {
        let maps: HashMap<String, Box<NovaState>> = read_kept(engine, MAPS).await;
        let times: HashMap<String, Millis> = read_kept(engine, TIMES).await;
        for (environment_id, state) in maps {
            if let Some(at) = times.get(&environment_id) {
                self.change(&environment_id, |known| {
                    known.state.get_or_insert((state, *at));
                });
            }
        }
    }

    /// Keep what is known of `linked`, and forget every other computer.
    async fn save(&self, engine: &Engine, linked: &[String]) {
        let (maps, times) = {
            let mut map = self.known.lock().unwrap_or_else(PoisonError::into_inner);
            map.retain(|id, _| linked.contains(id));
            let kept = map
                .iter()
                .filter_map(|(id, known)| Some((id, known.state.as_ref()?)));
            // Sorted, so the same maps read the same.
            let maps: BTreeMap<&String, &NovaState> = kept
                .clone()
                .map(|(id, (state, _))| (id, &**state))
                .collect();
            let times: BTreeMap<&String, Millis> = kept.map(|(id, (_, at))| (id, *at)).collect();
            (serde_json::to_string(&maps), serde_json::to_string(&times))
        };
        let (maps, times) = match (maps, times) {
            (Ok(maps), Ok(times)) => (maps, times),
            (Err(error), _) | (_, Err(error)) => {
                tracing::debug!(%error, "what linked computers show did not encode");
                return;
            }
        };
        let changed = *self.written.lock().unwrap_or_else(PoisonError::into_inner) != maps;
        let mut wrote = Ok(());
        if changed {
            wrote = engine.store().set_meta(MAPS, &maps).await;
        }
        if wrote.is_ok() {
            *self.written.lock().unwrap_or_else(PoisonError::into_inner) = maps;
            wrote = engine.store().set_meta(TIMES, &times).await;
        }
        if let Err(error) = wrote {
            tracing::debug!(%error, "what linked computers show was not kept");
        }
    }
}

/// What is kept under `key`; nothing when it is not there, or an older ZLO's
/// that the next look replaces.
async fn read_kept<T: DeserializeOwned + Default>(engine: &Engine, key: &str) -> T {
    match engine.store().meta(key).await {
        Ok(Some(raw)) => serde_json::from_str(&raw).unwrap_or_else(|error| {
            tracing::debug!(%error, key, "what linked computers last showed is not understood");
            T::default()
        }),
        Ok(None) => T::default(),
        Err(error) => {
            tracing::debug!(%error, key, "what linked computers last showed is unreadable");
            T::default()
        }
    }
}

/// A map without what changes by the second, which is no news.
fn settled(mut state: Box<NovaState>) -> Box<NovaState> {
    state.map.revision = 0;
    state.load = None;
    state
}

/// Give a linked computer what was said here and it does not have. It cannot
/// read it here itself: only the computer Nova runs on looks at others.
async fn hand_rules(engine: &Engine, environment_id: &str, theirs: &[RuleRecord]) {
    let handed = async {
        let mut ours = Vec::new();
        for owner in engine.store().profile_owners().await? {
            ours.extend(engine.store().all_rules(&owner).await?);
        }
        ours.retain(|rule| !theirs.contains(rule));
        if ours.is_empty() {
            return Ok(());
        }
        let thread = ThreadId::new("mission-control").map_err(OrchestratorError::from)?;
        let op = NovaOp::Rules { rules: ours };
        ask_there::<Value>(engine, &thread, environment_id, op).await?;
        Ok::<_, Refusal>(())
    };
    if let Err(refusal) = handed.await {
        tracing::debug!(why = %refusal.message, "words that hold were not handed over");
    }
}

/// Look at every linked computer that lets Nova see its work, and keep it:
/// where she runs, and nowhere else.
pub(super) async fn look_around(engine: &Arc<Engine>, memory: &Memory) {
    match engine.devices().await {
        Ok(devices) if devices.as_ref().is_none_or(|d| d.nova_lives_here()) => {}
        Ok(_) => return,
        Err(error) => {
            tracing::debug!(%error, "whether Nova runs here is not known");
            return;
        }
    }
    let links = match engine.usable_links().await {
        Ok(links) => links,
        Err(error) => {
            tracing::debug!(%error, "linked computers unreadable");
            return;
        }
    };
    let Ok(thread) = ThreadId::new("mission-control") else {
        return;
    };
    let seen = links
        .iter()
        .filter(|link| link.access == PeerLinkAccess::Full)
        .map(|link| async {
            let id = &link.environment_id;
            // What was kept before stays under what is read now.
            memory.of(engine, id).await;
            let read = read_state(engine, &thread, id, true);
            match tokio::time::timeout(LOOK_WAIT, read).await {
                Ok(Ok(mut state)) => {
                    let rules = std::mem::take(&mut state.rules);
                    let keeps_roles = state.map.devices.is_some();
                    if let Err(error) = engine.store().merge_rules(rules.clone()).await {
                        tracing::debug!(%error, "words of a linked computer not taken in");
                    }
                    // An older ZLO comes and reads them itself.
                    if keeps_roles {
                        hand_rules(engine, id, &rules).await;
                    }
                    memory.keep(id, settled(state));
                    true
                }
                Ok(Err(_)) | Err(_) => false,
            }
        });
    let answered = futures::future::join_all(seen).await;
    // With nobody answering there is nothing new to write, except that a
    // computer is linked no more.
    let ids: Vec<String> = links.into_iter().map(|link| link.environment_id).collect();
    if answered.contains(&true) || memory.knows_others(&ids) {
        memory.save(engine, &ids).await;
    }
}

impl Memory {
    fn knows_others(&self, linked: &[String]) -> bool {
        let map = self.known.lock().unwrap_or_else(PoisonError::into_inner);
        map.keys().any(|id| !linked.contains(id))
    }
}

/// The thread `given` names among what `state` shows.
pub(super) fn found(state: &NovaState, given: &str) -> Option<Found> {
    projects(&state.map).find_map(|(profile, project)| {
        let threads = std::iter::once(project.project_id.as_str())
            .chain(project.tasks.iter().map(|t| t.thread_id.as_str()));
        let thread_id = threads.into_iter().find(|id| names_thread(given, id))?;
        Some(Found {
            thread_id: thread_id.to_string(),
            profile_id: profile.profile_id.clone(),
            project_id: project.project_id.clone(),
            put_away: false,
            side_chat: None,
        })
    })
}

/// What is known of the project `given` names while its computer is away.
pub(super) fn project(state: &NovaState, given: &str) -> Option<ProjectView> {
    let found = found(state, given)?;
    let (_, project) = projects(&state.map).find(|(_, p)| holds(p, &found.thread_id))?;
    let task = project
        .tasks
        .iter()
        .find(|t| t.thread_id == found.thread_id);
    let waits = state.map.attention.iter();
    Some(ProjectView {
        title: task.map_or(&project.title, |t| &t.title).clone(),
        goal: project.goal.as_ref().map(|g| g.objective.clone()),
        waits: waits
            .filter(|a| a.thread_id == found.thread_id || a.root_thread_id == found.thread_id)
            .cloned()
            .collect(),
        last_opened_at: project.visited_at,
        last_active_at: task.map_or(project.last_activity_at, |t| t.last_activity_at),
        outcome: match task {
            Some(task) => task.outcome.clone(),
            None => project.outcome.clone(),
        },
        made: match task {
            Some(task) => task.made.clone(),
            None => project.made.clone(),
        },
        changed: match task {
            Some(task) => task.changed,
            None => project.changed,
        },
        project: Some(project.clone()),
        thread_id: found.thread_id,
        profile_id: found.profile_id,
        ..ProjectView::default()
    })
}
