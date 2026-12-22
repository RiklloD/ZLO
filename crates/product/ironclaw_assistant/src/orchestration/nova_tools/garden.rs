//! Every computer's Mission Control as Nova sees it: this one and each linked
//! one that answers, asked at once and never waited for long.
//!
//! A linked computer that is slow shows as it last was, with its age; one
//! that does not answer, has no full link or runs an older ZLO is named, so
//! Nova can say its work is not in view. References carry the computer
//! (`3f2a9c1e@mac`), so a request goes where its project is without Nova
//! thinking about it.

use std::sync::Arc;
use std::time::Duration;

use ironclaw_host_api::ids::ThreadId;
use ironclaw_orchestrator::engine::Engine;
use ironclaw_orchestrator::error::OrchestratorError;
use ironclaw_orchestrator::model::{Millis, now_ms};
use ironclaw_product_contracts::environment_access::PeerLinkAccess;
use ironclaw_product_contracts::surface::ProductSurfaceCaller;
use serde::de::DeserializeOwned;
use serde_json::Value;

use super::NovaSurfaceHandle;
use super::desk::{Call, NovaOp, NovaState, projects};
use super::words::{names_thread, slug, thread_ref};

/// How long a linked computer may take before what is known of it is used.
const STATE_WAIT: Duration = Duration::from_millis(1_200);
/// How long a request that does something may take there.
const ACT_WAIT: Duration = Duration::from_secs(25);
/// How old a remembered state may be shown.
const KEPT_MS: Millis = 30 * 60 * 1000;
/// How old one may be for finding what a reference names: Nova's own turn
/// just read it.
const RECENT_MS: Millis = 30 * 1000;
/// How long a computer that left Nova waiting is not waited for again.
const SILENT_MS: Millis = 30 * 1000;

/// What is known of one computer now.
#[derive(Debug, Clone)]
pub(super) enum View {
    /// Read just now, or `Some(at)`: remembered from then, as it is slow.
    Seen(Box<NovaState>, Option<Millis>),
    /// Not in view, and why.
    Unseen(&'static str),
}

#[derive(Debug, Clone)]
pub(super) struct Computer {
    /// `None`: this one.
    pub environment_id: Option<String>,
    pub label: String,
    /// What follows `@` in a reference; empty here.
    pub at: String,
    pub view: View,
}

impl Computer {
    pub(super) fn state(&self) -> Option<&NovaState> {
        match &self.view {
            View::Seen(state, _) => Some(state),
            View::Unseen(_) => None,
        }
    }

    /// `3f2a9c1e`, or `3f2a9c1e@mac`.
    pub(super) fn reference(&self, thread_id: &str) -> String {
        let short = thread_ref(thread_id);
        if self.at.is_empty() {
            short
        } else {
            format!("{short}@{}", self.at)
        }
    }

    pub(super) fn is_here(&self) -> bool {
        self.environment_id.is_none()
    }

    fn is_called(&self, name: &str) -> bool {
        let wanted = slug(name);
        (self.is_here() && matches!(wanted.as_str(), "this" | "this-one" | "this-computer"))
            || slug(&self.label) == wanted
            || (!self.at.is_empty() && self.at == wanted)
            || self.environment_id.as_deref() == Some(name)
    }
}

/// What a request that could not be made or was refused says to Nova.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(in crate::orchestration) struct Refusal {
    pub code: String,
    pub message: String,
}

impl Refusal {
    pub(super) fn new(code: &str, message: impl Into<String>) -> Self {
        Self {
            code: code.to_string(),
            message: message.into(),
        }
    }
}

impl From<OrchestratorError> for Refusal {
    fn from(error: OrchestratorError) -> Self {
        if !error.is_correctable() {
            tracing::debug!(%error, "mission request failed");
        }
        let said = error.to_tool_json();
        Self::new(
            error.code(),
            said["message"].as_str().unwrap_or("It did not work."),
        )
    }
}

/// Mission Control everywhere, for one turn or call of Nova's thread.
pub(super) struct Garden<'a> {
    pub engine: &'a Arc<Engine>,
    pub handle: &'a NovaSurfaceHandle,
    pub thread: ThreadId,
    pub caller: ProductSurfaceCaller,
    pub unattended: bool,
}

impl Garden<'_> {
    /// Every computer as it is now, this one first.
    pub(super) async fn look(&self) -> Result<Vec<Computer>, Refusal> {
        self.look_at(0).await
    }

    /// Every computer, for finding what a reference names: a linked one as
    /// it was a moment ago will do.
    pub(super) async fn recall(&self) -> Result<Vec<Computer>, Refusal> {
        self.look_at(RECENT_MS).await
    }

    async fn look_at(&self, recent: Millis) -> Result<Vec<Computer>, Refusal> {
        let links = match self.engine.usable_links().await {
            Ok(links) => links,
            Err(error) => {
                tracing::debug!(%error, "linked computers unreadable");
                Vec::new() // silent-ok: this computer's work still shows
            }
        };
        let mut taken: Vec<String> = Vec::new();
        let named: Vec<_> = links
            .into_iter()
            .map(|link| {
                let base = slug(&link.label);
                let mut at = base.clone();
                let mut n = 2;
                while taken.contains(&at) {
                    at = format!("{base}-{n}");
                    n += 1;
                }
                taken.push(at.clone());
                (link, at)
            })
            .collect();
        let there = futures::future::join_all(named.into_iter().map(|(link, at)| async move {
            let view = if link.access == PeerLinkAccess::Full {
                self.look_there(&link.environment_id, recent).await
            } else {
                View::Unseen("the link to it does not have full access, so its work is not shown")
            };
            Computer {
                environment_id: Some(link.environment_id),
                label: link.label,
                at,
                view,
            }
        }));
        let (here, there, label) =
            tokio::join!(self.here(NovaOp::State), there, self.engine.local_label());
        let here = Computer {
            environment_id: None,
            label: label.unwrap_or_else(|| "this computer".to_string()),
            at: String::new(),
            view: View::Seen(Box::new(decode(here?)?), None),
        };
        Ok(std::iter::once(here).chain(there).collect())
    }

    async fn look_there(&self, environment_id: &str, recent: Millis) -> View {
        let known = self.handle.remembered(environment_id);
        let now = now_ms();
        if let Some((state, at)) = &known.state
            && now - at < recent
        {
            return View::Seen(state.clone(), None);
        }
        let silent = known.silent_at.is_some_and(|at| now - at < SILENT_MS)
            || self.engine.answered_lately(environment_id) == Some(false);
        let kept = || match known.state {
            Some((state, at)) if now - at <= KEPT_MS => View::Seen(state, Some(at)),
            _ => View::Unseen("not answering, so its work is not shown"),
        };
        // It just did not answer: do not wait on it again so soon.
        if silent {
            return kept();
        }
        // The read goes on past the wait and is remembered for the next turn.
        let (engine, memory) = (Arc::clone(self.engine), self.handle.memory());
        let (thread, environment) = (self.thread.clone(), environment_id.to_string());
        let unattended = self.unattended;
        let read = tokio::spawn(async move {
            let state = ask(&engine, &thread, &environment, unattended, NovaOp::State).await?;
            let state: Box<NovaState> = Box::new(decode(state)?);
            memory.keep(&environment, state.clone());
            Ok::<_, Refusal>(state)
        });
        match tokio::time::timeout(STATE_WAIT, read).await {
            Ok(Ok(Ok(state))) => View::Seen(state, None),
            Ok(Ok(Err(refusal))) => match refusal.code.as_str() {
                "too_old" => View::Unseen("its ZLO is older, so its work is not shown"),
                "peer_refused" => View::Unseen(
                    "the link to it does not have full access, so its work is not shown",
                ),
                _ => kept(),
            },
            Ok(Err(error)) => {
                tracing::debug!(%error, "reading a linked computer's map ended early");
                kept()
            }
            Err(_elapsed) => {
                self.handle.memory().was_silent(environment_id);
                kept()
            }
        }
    }

    async fn here(&self, op: NovaOp) -> Result<Value, Refusal> {
        Ok(Call::new(
            self.engine,
            self.handle,
            self.caller.clone(),
            self.unattended,
        )?
        .run(op)
        .await?)
    }

    /// Carry `op` out on `computer`.
    pub(super) async fn ask<T: DeserializeOwned>(
        &self,
        computer: &Computer,
        op: NovaOp,
    ) -> Result<T, Refusal> {
        let Some(environment_id) = &computer.environment_id else {
            return decode(self.here(op).await?);
        };
        let asked = ask(
            self.engine,
            &self.thread,
            environment_id,
            self.unattended,
            op,
        );
        match tokio::time::timeout(ACT_WAIT, asked).await {
            Ok(answer) => decode(answer.map_err(|r| about(&computer.label, r))?),
            Err(_elapsed) => Err(Refusal::new(
                "no_answer",
                format!(
                    "{} did not answer in time. It may or may not have done it: look again \
                     before you say either.",
                    computer.label
                ),
            )),
        }
    }

    /// The computer and reference `given` names. Accepts what the digest
    /// prints, a whole id, or a project's exact title.
    pub(super) fn find<'c>(
        &self,
        computers: &'c [Computer],
        given: &str,
    ) -> Result<(&'c Computer, String), Refusal> {
        let given = given.trim().trim_matches(['[', ']']).trim();
        let (id, at) = match given.rsplit_once('@') {
            Some((id, at)) if !id.contains(' ') => (id, Some(at)),
            _ => (given, None),
        };
        if let Some(at) = at {
            let computer = computers.iter().find(|c| c.is_called(at)).ok_or_else(|| {
                Refusal::new(
                    "unknown_computer",
                    format!("No linked computer is called {at}."),
                )
            })?;
            return Ok((computer, id.to_string()));
        }
        let on_map = |c: &&Computer| {
            c.state().is_some_and(|s| {
                projects(&s.map).any(|(_, p)| {
                    names_thread(id, &p.project_id)
                        || p.tasks.iter().any(|t| names_thread(id, &t.thread_id))
                })
            })
        };
        if let Some(computer) = computers.iter().find(on_map) {
            return Ok((computer, id.to_string()));
        }
        let mut titled = computers.iter().flat_map(|c| {
            let map = c.state().map(|s| &s.map);
            map.into_iter().flat_map(move |map| {
                projects(map)
                    .filter(|(_, p)| p.title.eq_ignore_ascii_case(given))
                    .map(move |(_, p)| (c, p.project_id.clone()))
            })
        });
        match (titled.next(), titled.next()) {
            (Some(one), None) => return Ok(one),
            (Some(_), Some(_)) => {
                return Err(Refusal::new(
                    "ambiguous",
                    format!("Two projects are called {given}; use the reference in brackets."),
                ));
            }
            _ => {}
        }
        // Put away, perhaps: this computer knows.
        let here = computers.first().ok_or_else(no_project)?;
        if id.contains(' ') {
            return Err(no_project());
        }
        Ok((here, id.to_string()))
    }

    /// The computer called `name`; without one, where `profile_id` is, this
    /// one first.
    pub(super) fn place<'c>(
        &self,
        computers: &'c [Computer],
        name: Option<&str>,
        profile: &str,
    ) -> Result<(&'c Computer, String), Refusal> {
        let has = |c: &Computer| {
            let state = c.state()?;
            state
                .map
                .profiles
                .iter()
                .find(|p| {
                    p.profile_id.eq_ignore_ascii_case(profile)
                        || p.display_name.eq_ignore_ascii_case(profile)
                })
                .map(|p| p.profile_id.clone())
        };
        if let Some(name) = name.filter(|n| !n.trim().is_empty()) {
            let computer = computers
                .iter()
                .find(|c| c.is_called(name))
                .ok_or_else(|| {
                    let known: Vec<&str> = computers.iter().map(|c| c.label.as_str()).collect();
                    Refusal::new(
                        "unknown_computer",
                        format!(
                            "No linked computer is called {name}. There are: {}.",
                            known.join(", ")
                        ),
                    )
                })?;
            if let View::Unseen(why) = &computer.view {
                return Err(Refusal::new(
                    "not_in_view",
                    format!("{}: {why}.", computer.label),
                ));
            }
            return match has(computer) {
                Some(id) => Ok((computer, id)),
                None => Err(Refusal::new(
                    "unknown_profile",
                    format!("{} has no profile {profile}.", computer.label),
                )),
            };
        }
        computers
            .iter()
            .find_map(|c| has(c).map(|id| (c, id)))
            .ok_or_else(|| {
                let mut known: Vec<&str> = computers
                    .iter()
                    .filter_map(Computer::state)
                    .flat_map(|s| s.map.profiles.iter().map(|p| p.profile_id.as_str()))
                    .collect();
                known.sort_unstable();
                known.dedup();
                Refusal::new(
                    "unknown_profile",
                    format!("No profile {profile}. Profile ids: {}.", known.join(", ")),
                )
            })
    }
}

fn no_project() -> Refusal {
    Refusal::new(
        "project_not_found",
        "No project is called that. Use the reference in brackets, or find it with mission_read \
         what=search.",
    )
}

fn decode<T: DeserializeOwned>(value: Value) -> Result<T, Refusal> {
    serde_json::from_value(value).map_err(|error| {
        tracing::debug!(%error, "a computer's mission answer did not read");
        Refusal::new("unreadable", "Its answer could not be read.")
    })
}

/// `refusal` with the computer it is about, when it does not say.
fn about(label: &str, mut refusal: Refusal) -> Refusal {
    if refusal.code == "too_old" {
        refusal.message = format!("{label} runs an older ZLO that cannot do this yet; update it.");
    } else if !refusal.message.contains(label) {
        refusal.message = format!("On {label}: {}", refusal.message);
    }
    refusal
}

/// One request to a linked computer, its refusals told apart.
async fn ask(
    engine: &Engine,
    thread: &ThreadId,
    environment_id: &str,
    unattended: bool,
    op: NovaOp,
) -> Result<Value, Refusal> {
    let input = serde_json::to_value(op).map_err(|error| {
        tracing::debug!(%error, "mission request did not encode");
        Refusal::new("unreadable", "The request could not be sent.")
    })?;
    let mut answer = engine
        .ask_mission(thread, environment_id, unattended, input)
        .await?;
    if answer["ok"] == Value::Bool(false) {
        let message = answer["message"].as_str().unwrap_or("refused").to_string();
        let code = answer["error"].as_str().unwrap_or("refused");
        // A ZLO from before this request answers that no such tool runs
        // through a link.
        let too_old = code == "unknown_request" || message.contains("cannot run through a link");
        return Err(Refusal::new(
            if too_old { "too_old" } else { code },
            message,
        ));
    }
    if let Some(map) = answer.as_object_mut() {
        map.remove("ok");
    }
    Ok(answer)
}
