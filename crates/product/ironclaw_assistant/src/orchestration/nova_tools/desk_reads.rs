//! What Nova reads of one computer ([`super::desk`]): its state, one project,
//! and a search over all its work. A private profile gives up nothing here.

use std::collections::HashSet;

use ironclaw_host_api::ids::ThreadId;
use ironclaw_orchestrator::error::OrchestratorError;
use ironclaw_orchestrator::inbox::InboxThread;
use ironclaw_product_contracts::mission::*;
use ironclaw_product_contracts::profiles::MAX_ABOUT_CHARS;
use serde_json::json;

use super::desk::{
    Call, Found, NovaState, OwnBranch, ProjectView, Result, Search, SearchPage, SearchRow,
    Unmerged, holds, profile_of, projects, request,
};
use super::words::{file_names, names_thread, purpose_from_soul};
use crate::orchestration::made::handed_over;

/// Most rows one search answers.
const SEARCH_ROWS: usize = 25;
/// Ledger pages one search reads (200 rows each).
const SEARCH_PAGES: usize = 10;
/// Take every word of a private profile out of `map`, and its decisions.
fn strip_private(map: &mut MissionMap) {
    let private = private_profiles(map);
    if came_from_private(map) {
        map.looked_at = None;
    }
    for profile in map.profiles.iter_mut().filter(|p| p.private_to_nova) {
        profile.standing = None;
        profile.dates.clear();
        profile.holds.clear();
        profile.section = None;
        profile.folder = None;
        profile.git_branch = None;
        for project in profile
            .projects
            .iter_mut()
            .chain(profile.parked_projects.iter_mut())
        {
            project.title = "[private]".into();
            project.goal = None;
            project.outcome = None;
            project.earlier.clear();
            project.earlier_more = 0;
            project.next.clear();
            project.decided.clear();
            project.made.clear();
            project.changed = None;
            project.live_verb = None;
            project.plan = None;
            project.pulse = None;
            project.worktree_branch = None;
            project.tasks.clear();
        }
    }
    map.attention.retain(|a| !private.contains(&a.profile_id));
}

/// Whether the person came from a private profile, or from work in one.
fn came_from_private(map: &MissionMap) -> bool {
    let Some(LookedAt { place, .. }) = &map.looked_at else {
        return false;
    };
    let profile = place.profile_id.as_deref();
    let within = |id: &str| projects(map).any(|(f, p)| f.private_to_nova && holds(p, id));
    let named = |f: &&MapProfile| f.private_to_nova && Some(f.profile_id.as_str()) == profile;
    map.profiles.iter().any(|f| named(&f)) || place.thread_id.as_deref().is_some_and(within)
}

fn private_profiles(map: &MissionMap) -> HashSet<String> {
    map.profiles
        .iter()
        .filter(|p| p.private_to_nova)
        .map(|p| p.profile_id.clone())
        .collect()
}

impl Call<'_> {
    pub(super) async fn state(&self) -> Result<NovaState> {
        let (map, profiles, resources) = tokio::join!(
            self.raw_map(),
            async { self.engine.store().profiles(&self.owner()).await },
            // Best effort: the first reading takes a fifth of a second.
            tokio::time::timeout(
                std::time::Duration::from_millis(400),
                self.engine.local_resources()
            ),
        );
        let mut map = map?;
        let unmerged = self.unmerged(&map).await;
        strip_private(&mut map);
        let rules = self.engine.store().all_rules(&self.owner()).await?;
        let purposes = profiles?
            .into_iter()
            .filter_map(|p| {
                let settings = p.settings;
                let purpose = settings.about.or_else(|| {
                    // A private profile gives no word of its own.
                    (!settings.private_to_nova)
                        .then(|| purpose_from_soul(&settings.soul, MAX_ABOUT_CHARS))
                        .flatten()
                })?;
                Some((p.profile_id.to_string(), purpose))
            })
            .collect();
        Ok(NovaState {
            unmerged,
            map,
            purposes,
            capacity: match &resources {
                Ok(r) => self.engine.garden_capacity(&self.scope, r).await?,
                Err(_) => None,
            },
            load: resources
                .ok() // silent-ok: the load is left out when it is slow to read
                .and_then(|r| r.cpu_usage)
                .map(|share| (share * 100.0).round().clamp(0.0, 100.0) as u8),
            rules,
        })
    }

    /// The branch `id` works on in a worktree of its own.
    async fn own_branch(&self, id: &ThreadId) -> Option<OwnBranch> {
        let read = async {
            let thread = self.engine.owned_thread(id, &self.scope).await?;
            let view = self.engine.worktree_status(&thread).await?;
            let unmerged = self.engine.unmerged_projects().await?;
            Ok::<_, OrchestratorError>(OwnBranch {
                name: view["branch"].as_str().unwrap_or_default().to_string(),
                unmerged: unmerged.iter().any(|(of, _)| of == id),
                uncommitted: view["dirtyCount"].as_u64().unwrap_or(0),
            })
        };
        match read.await {
            Ok(branch) => Some(branch),
            Err(error) => {
                if error.code() != "no_worktree" {
                    tracing::debug!(%error, "a project's branch not read");
                }
                None
            }
        }
    }

    /// What is over and not in main yet, of the profiles Nova sees; also
    /// what was put away.
    async fn unmerged(&self, map: &MissionMap) -> Option<Vec<Unmerged>> {
        let read = async {
            let open = self.engine.unmerged_projects().await?;
            if open.is_empty() {
                return Ok(Vec::new());
            }
            let store = self.engine.store();
            let threads = store.inbox_threads(&self.owner()).await?;
            let records = store.inbox_records(&self.owner()).await?;
            let private = private_profiles(map);
            let mut out = Vec::new();
            for (id, branch) in open {
                let Some(thread) = threads.iter().find(|t| t.thread_id == id) else {
                    continue;
                };
                let profile_id = profile_of(&threads, &id);
                if private.contains(&profile_id)
                    || thread.facts.running
                    || thread.facts.live_children
                {
                    continue;
                }
                let named = records.get(id.as_str()).and_then(|r| r.title.clone());
                out.push(Unmerged {
                    thread_id: id.to_string(),
                    profile_id,
                    title: named.or_else(|| thread.title.clone()).unwrap_or_default(),
                    branch: branch.to_string(),
                });
            }
            Ok::<_, OrchestratorError>(out)
        };
        // Beside her message: git answers at once, or it is left out.
        match tokio::time::timeout(std::time::Duration::from_secs(2), read).await {
            Ok(Ok(open)) => Some(open),
            Ok(Err(error)) => {
                tracing::debug!(%error, "unmerged branches not read");
                None
            }
            Err(_) => None,
        }
    }

    /// The thread `given` names among the person's own, with all of them.
    pub(super) async fn resolve(&self, given: &str) -> Result<(ThreadId, Vec<InboxThread>)> {
        let threads = self.engine.store().inbox_threads(&self.owner()).await?;
        let mut hits = threads
            .iter()
            .filter(|t| names_thread(given, t.thread_id.as_str()))
            .map(|t| t.thread_id.clone());
        let Some(id) = hits.next() else {
            return Err(OrchestratorError::not_found(
                "project_not_found",
                format!("No project here has the reference {given}."),
            ));
        };
        if hits.next().is_some() {
            return Err(request(
                "ambiguous_reference",
                format!("More than one project starts with {given}; find it with mission_read."),
            ));
        }
        drop(hits);
        if self
            .engine
            .owned_thread(&id, &self.scope)
            .await?
            .host_tools_only()
        {
            return Err(request("your_own_thread", "That is this conversation."));
        }
        Ok((id, threads))
    }

    pub(super) async fn locate(&self, given: &str) -> Result<Found> {
        let (id, threads) = self.resolve(given).await?;
        let side_chat = match self.engine.store().thread(&id).await? {
            Some(thread) => Some(!self.engine.is_hosted(&thread)?),
            None => Some(true),
        };
        let map = self.raw_map().await?;
        if let Some((profile, project)) = projects(&map).find(|(_, p)| holds(p, id.as_str())) {
            return Ok(Found {
                thread_id: id.to_string(),
                profile_id: profile.profile_id.clone(),
                project_id: project.project_id.clone(),
                put_away: false,
                side_chat,
            });
        }
        Ok(Found {
            profile_id: profile_of(&threads, &id),
            project_id: id.to_string(),
            thread_id: id.to_string(),
            put_away: true,
            side_chat,
        })
    }

    pub(super) async fn is_private(&self, profile_id: &str) -> Result<bool> {
        let id = ironclaw_orchestrator::model::ProfileId::new(profile_id)?;
        let profile = self
            .engine
            .store()
            .profile(&self.owner(), &id, true)
            .await?;
        Ok(profile.is_some_and(|p| p.settings.private_to_nova))
    }

    pub(super) async fn project(&self, given: &str) -> Result<ProjectView> {
        let (id, threads) = self.resolve(given).await?;
        let mut map = self.raw_map().await?;
        let profile_id = profile_of(&threads, &id);
        if self.is_private(&profile_id).await? {
            return Err(request(
                "private_profile",
                "That profile is private: its work is not shown to you.",
            ));
        }
        let waits = map
            .attention
            .iter()
            .filter(|a| a.thread_id == id.as_str() || a.root_thread_id == id.as_str())
            .cloned()
            .collect();
        strip_private(&mut map);
        let project = projects(&map)
            .find(|(_, p)| holds(p, id.as_str()))
            .map(|(_, p)| p.clone());
        let answer: MissionReadAnswerResponse = serde_json::from_value(
            self.invoke(
                "Reading its answer",
                MISSION_READ_ANSWER_COMMAND_ID,
                json!({"thread_id": id.as_str(), "for_nova": true}),
            )
            .await?,
        )?;
        let records = self.engine.store().inbox_records(&self.owner()).await?;
        let record = records.get(id.as_str());
        let facts = threads.iter().find(|t| t.thread_id == id).map(|t| &t.facts);
        let title = project
            .as_ref()
            .filter(|p| p.project_id == id.as_str())
            .map(|p| p.title.clone())
            .or_else(|| {
                let task = project.as_ref()?.tasks.iter();
                task.clone()
                    .find(|t| t.thread_id == id.as_str())
                    .map(|t| t.title.clone())
            })
            .or_else(|| record.and_then(|r| r.title.clone()))
            .unwrap_or(answer.title);
        let latest = self.engine.store().latest_outcome(&id).await?;
        let branch = self.own_branch(&id).await;
        Ok(ProjectView {
            thread_id: id.to_string(),
            profile_id,
            title,
            goal: self.engine.store().goal(&id).await?.map(|g| g.objective),
            waits,
            put_away_at: record
                .filter(|_| project.is_none())
                .and_then(|r| r.settled_at),
            last_opened_at: record.and_then(|r| r.visited_at),
            last_active_at: facts.map_or(0, |f| f.last_activity_at),
            project,
            outcome: answer.outcome,
            changed: latest.as_ref().and_then(|o| o.changed),
            branch,
            made: latest.and_then(|o| o.made).unwrap_or_default(),
            answer: answer.answer,
            truncated: answer.truncated,
        })
    }

    pub(super) async fn search(&self, search: Search) -> Result<SearchPage> {
        let map = self.raw_map().await?;
        let private = private_profiles(&map);
        let records = self.engine.store().inbox_records(&self.owner()).await?;
        let opened = |id: &str| records.get(id).and_then(|r| r.visited_at);
        let threads = self.engine.store().inbox_threads(&self.owner()).await?;
        let unrun: HashSet<&str> = threads
            .iter()
            .filter(|t| !t.facts.running && t.facts.last_ended_at.is_none())
            .map(|t| t.thread_id.as_str())
            .collect();
        let mut all: Vec<(SearchRow, String)> = projects(&map)
            .map(|(profile, p)| {
                let tasks = p.tasks.iter().map(|t| t.title.as_str());
                let hay = [p.goal.as_ref().map_or("", |g| g.objective.as_str())]
                    .into_iter()
                    .chain(tasks)
                    .collect::<Vec<_>>()
                    .join(" ");
                let row = SearchRow {
                    thread_id: p.project_id.clone(),
                    profile_id: profile.profile_id.clone(),
                    title: p.title.clone(),
                    outcome: p.outcome.clone(),
                    made: handed_over(p).map_or_else(Vec::new, |(_, made)| made.to_vec()),
                    put_away_at: None,
                    last_opened_at: opened(&p.project_id),
                    last_active_at: p.last_activity_at,
                    never_ran: unrun.contains(p.project_id.as_str()),
                };
                (row, hay)
            })
            .collect();
        let mut cursor: Option<String> = None;
        for _ in 0..SEARCH_PAGES {
            let mut input = json!({"limit": 200});
            if let Some(profile) = &search.profile_id {
                input["profile_id"] = json!(profile);
            }
            if let Some(cursor) = cursor.take() {
                input["cursor"] = json!(cursor);
            }
            let page: MissionLedgerPage = self.query(MISSION_LEDGER_VIEW_ID, input).await?;
            all.extend(page.rows.into_iter().map(|r| {
                let row = SearchRow {
                    last_opened_at: opened(&r.thread_id),
                    never_ran: unrun.contains(r.thread_id.as_str()),
                    thread_id: r.thread_id,
                    profile_id: r.profile_id,
                    title: r.title,
                    outcome: r.outcome,
                    made: r.made,
                    put_away_at: Some(r.settled_at),
                    last_active_at: r.last_activity_at,
                };
                (row, r.goal_objective.unwrap_or_default())
            }));
            cursor = page.next_cursor;
            if cursor.is_none() {
                break;
            }
        }
        all.retain(|(row, _)| {
            !private.contains(&row.profile_id)
                && search
                    .profile_id
                    .as_ref()
                    .is_none_or(|p| *p == row.profile_id)
                && search.since.is_none_or(|since| row.last_active_at >= since)
        });
        let words: Vec<String> = search
            .query
            .iter()
            .flat_map(|q| q.split_whitespace())
            .map(str::to_lowercase)
            .collect();
        // A project still on the map can also stand in the ledger while a
        // decision holds it: the map's row, first, is the one kept.
        let mut seen = HashSet::new();
        all.retain(|(row, _)| seen.insert(row.thread_id.clone()));
        let mut ranked: Vec<(usize, SearchRow)> = all
            .into_iter()
            .filter_map(|(row, more)| {
                let hay = format!(
                    "{} {more} {} {}",
                    row.title,
                    row.outcome.as_deref().unwrap_or_default(),
                    file_names(&row.made)
                )
                .to_lowercase();
                let hits = words.iter().filter(|w| hay.contains(w.as_str())).count();
                (words.is_empty() || hits > 0).then_some((hits, row))
            })
            .collect();
        let whole = ranked.iter().any(|(hits, _)| *hits == words.len());
        if whole {
            ranked.retain(|(hits, _)| *hits == words.len());
        }
        ranked.sort_by_key(|(hits, row)| {
            (
                std::cmp::Reverse(*hits),
                std::cmp::Reverse(row.last_active_at),
            )
        });
        Ok(SearchPage {
            total: ranked.len(),
            loose: !whole && !ranked.is_empty(),
            rows: ranked
                .into_iter()
                .take(SEARCH_ROWS)
                .map(|(_, r)| r)
                .collect(),
        })
    }
}
