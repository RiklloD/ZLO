//! What each linked computer last showed. While it answers it is looked at
//! now and then ([`look_around`]), so when it goes to sleep, or this ZLO
//! starts while it is off, Nova still knows its work as it last was, and
//! which project words left for it are meant for.

use std::collections::HashMap;
use std::sync::{Arc, Mutex as StdMutex, PoisonError};
use std::time::Duration;

use ironclaw_host_api::ids::ThreadId;
use ironclaw_orchestrator::engine::Engine;
use ironclaw_orchestrator::model::{Millis, now_ms};
use ironclaw_product_contracts::environment_access::PeerLinkAccess;
use serde::{Deserialize, Serialize};
use tokio::sync::OnceCell;

use super::desk::{Found, NovaState, ProjectView, holds, projects};
use super::garden::read_state;
use super::words::names_thread;

/// Where it is kept over a restart (`Store::meta`).
const KEY: &str = "mission_seen";
/// How long one computer may take when nobody waits for it.
const LOOK_WAIT: Duration = Duration::from_secs(20);

#[derive(Clone, Default)]
pub(super) struct Memory {
    known: Arc<StdMutex<HashMap<String, Remembered>>>,
    /// What the last run of ZLO kept has been read.
    read: Arc<OnceCell<()>>,
}

#[derive(Clone, Default)]
pub(super) struct Remembered {
    pub state: Option<(Box<NovaState>, Millis)>,
    /// When it last left Nova waiting.
    pub silent_at: Option<Millis>,
}

#[derive(Serialize, Deserialize)]
struct Page {
    at: Millis,
    state: Box<NovaState>,
}

impl Memory {
    fn change(&self, environment_id: &str, change: impl FnOnce(&mut Remembered)) {
        let mut map = self.known.lock().unwrap_or_else(PoisonError::into_inner);
        change(map.entry(environment_id.to_string()).or_default());
    }

    pub(super) fn keep(&self, environment_id: &str, state: Box<NovaState>) {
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
        let raw = match engine.store().meta(KEY).await {
            Ok(raw) => raw.unwrap_or_default(),
            Err(error) => {
                tracing::debug!(%error, "what linked computers last showed is unreadable");
                return;
            }
        };
        if raw.is_empty() {
            return;
        }
        match serde_json::from_str::<HashMap<String, Page>>(&raw) {
            Ok(pages) => {
                for (environment_id, page) in pages {
                    self.change(&environment_id, |known| {
                        known.state.get_or_insert((page.state, page.at));
                    });
                }
            }
            // An older ZLO's: the next look replaces it.
            Err(error) => tracing::debug!(%error, "kept maps not understood"),
        }
    }

    /// Keep what is known of `linked`, and forget every other computer.
    async fn save(&self, engine: &Engine, linked: &[String]) {
        let pages: HashMap<String, Page> = {
            let mut map = self.known.lock().unwrap_or_else(PoisonError::into_inner);
            map.retain(|id, _| linked.contains(id));
            map.iter()
                .filter_map(|(id, known)| {
                    let (state, at) = known.state.clone()?;
                    Some((id.clone(), Page { at, state }))
                })
                .collect()
        };
        let kept = match serde_json::to_string(&pages) {
            Ok(raw) => engine.store().set_meta(KEY, &raw).await,
            Err(error) => Err(error.into()),
        };
        if let Err(error) = kept {
            tracing::debug!(%error, "what linked computers show was not kept");
        }
    }
}

/// Look at every linked computer that lets Nova see its work, and keep it.
pub(super) async fn look_around(engine: &Arc<Engine>, memory: &Memory) {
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
                Ok(Ok(state)) => {
                    memory.keep(id, state);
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
        project: Some(project.clone()),
        thread_id: found.thread_id,
        profile_id: found.profile_id,
        ..ProjectView::default()
    })
}
