//! The person's profiles as Nova makes and deletes them on one computer
//! ([`super::desk`]), through the operations of the Profiles page.
//!
//! What the person did not say about a new one is taken from the profiles
//! they have ([`usual`]). What says whose a profile is (its words, folder and
//! own memory) is never taken from another, nor is a cloud permission, which
//! no agent gives.

use std::sync::Arc;

use ironclaw_orchestrator::engine::Engine;
use ironclaw_orchestrator::error::OrchestratorError;
use ironclaw_orchestrator::model::{ProfileId, ThreadScope};
use ironclaw_orchestrator::profiles::{ProfileRecord, profile_not_found};
use ironclaw_product_contracts::profiles::{
    DEFAULT_PROFILE_ID, MAX_ABOUT_CHARS, NOVA_PROFILE_ID, PROFILE_CREATE_COMMAND_ID,
    PROFILE_DELETE_COMMAND_ID, PROFILE_UPDATE_COMMAND_ID, ProfileRequest, ProfileSettings,
    ProfileWriteRequest,
};

use super::desk::{Call, Closed, Moved, NewArea, Opened, Result, request};
use super::desk_changes::busy;
use super::words::line;

fn one_line(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// A profile's id from its name: "Spring Fête 2027" is `spring-f-te-2027`.
fn slug(name: &str) -> String {
    let plain = |c: char| {
        let c = c.to_ascii_lowercase();
        if c.is_ascii_alphanumeric() { c } else { '-' }
    };
    let spaced: String = name.chars().map(plain).collect();
    let words: Vec<&str> = spaced.split('-').filter(|w| !w.is_empty()).collect();
    let id: String = words.join("-").chars().take(48).collect();
    let id = id.trim_end_matches('-');
    if id.is_empty() {
        "area".to_string()
    } else {
        id.to_string()
    }
}

/// A folder the person named, when it is there: `~` is their home.
fn existing_folder(raw: &str) -> Result<String> {
    let path = match (raw.strip_prefix("~/"), std::env::home_dir()) {
        (Some(rest), Some(home)) => home.join(rest),
        _ => std::path::PathBuf::from(raw),
    };
    if path.is_absolute() && path.is_dir() {
        return Ok(path.to_string_lossy().into_owned());
    }
    Err(request(
        "no_folder",
        format!(
            "There is no folder {raw} on this computer. Leave it out, or ask for the right one."
        ),
    ))
}

/// The value most of `values` have; of several as common, the first.
fn most_common<T: PartialEq>(values: impl Iterator<Item = T>) -> Option<T> {
    let mut counts: Vec<(T, usize)> = Vec::new();
    for value in values {
        match counts.iter_mut().find(|(known, _)| *known == value) {
            Some((_, n)) => *n += 1,
            None => counts.push((value, 1)),
        }
    }
    let most = counts.iter().map(|(_, n)| *n).max()?;
    let first = counts.into_iter().find(|(_, n)| *n == most);
    first.map(|(value, _)| value)
}

/// How the person sets up their profiles: each setting as most of `known`
/// have it, the one used last deciding a tie (`known` comes in that order).
/// Those of `section` go before the rest when it has any. What most leave
/// unset is as in the default profile, which itself is only counted when
/// there is no other.
fn usual(known: &[ProfileRecord], section: Option<&str>) -> ProfileSettings {
    let default = known.iter().find(|p| p.is_default());
    let default = default.map(|p| p.settings.clone()).unwrap_or_default();
    let made: Vec<&ProfileSettings> = known
        .iter()
        .filter(|p| !p.is_default())
        .map(|p| &p.settings)
        .collect();
    let beside: Vec<&ProfileSettings> = made
        .iter()
        .filter(|s| section.is_some() && s.section.as_deref() == section)
        .copied()
        .collect();
    let peers = if beside.is_empty() { made } else { beside };
    let route = most_common(
        peers
            .iter()
            .map(|s| (&s.default_provider, &s.default_model)),
    );
    let (default_provider, default_model) = match route {
        Some((provider, model)) if provider.is_some() || model.is_some() => {
            (provider.clone(), model.clone())
        }
        _ => (default.default_provider, default.default_model),
    };
    ProfileSettings {
        default_provider,
        default_model,
        approval_mode: most_common(peers.iter().map(|s| s.approval_mode))
            .flatten()
            .or(default.approval_mode),
        allowed_capabilities: most_common(peers.iter().map(|s| &s.allowed_capabilities))
            .cloned()
            .flatten()
            .or(default.allowed_capabilities),
        enabled_mcp_servers: most_common(peers.iter().map(|s| &s.enabled_mcp_servers))
            .cloned()
            .flatten()
            .or(default.enabled_mcp_servers),
        hidden_skills: most_common(peers.iter().map(|s| &s.hidden_skills))
            .filter(|hidden| !hidden.is_empty())
            .cloned()
            .unwrap_or(default.hidden_skills),
        ..ProfileSettings::default()
    }
}

/// `like`, an id or a name, among `known`.
fn named<'p>(known: &'p [ProfileRecord], like: &str) -> Result<&'p ProfileRecord> {
    let by_id = known.iter().find(|p| p.profile_id.as_str() == like);
    by_id
        .or_else(|| {
            let mut called = known
                .iter()
                .filter(|p| p.settings.display_name.to_lowercase() == like.to_lowercase());
            called.next().filter(|_| called.next().is_none())
        })
        .ok_or_else(|| {
            let ids: Vec<&str> = known.iter().map(|p| p.profile_id.as_str()).collect();
            request(
                "unknown_profile",
                format!(
                    "No one profile here is {like}, to set it up like. Ids: {}.",
                    ids.join(", ")
                ),
            )
        })
}

/// Leaves out an engine this computer no longer has, which would refuse the
/// whole profile: nobody asked for it by name.
async fn drop_gone_engine(
    engine: &Arc<Engine>,
    scope: &ThreadScope,
    id: &ProfileId,
    settings: &mut ProfileSettings,
) -> Result<()> {
    match engine.check_profile_defaults(id, settings, scope).await {
        Err(error) if error.is_correctable() => {
            tracing::debug!(%error, "the usual engine is not here; a new profile goes without");
            settings.default_provider = None;
            settings.default_model = None;
            Ok(())
        }
        checked => checked,
    }
}

impl Call<'_> {
    /// A new profile, set up as the person said and for the rest as their
    /// others are.
    pub(super) async fn open(&self, area: NewArea) -> Result<Opened> {
        let (name, about) = (one_line(&area.name), one_line(&area.about));
        if name.is_empty() || about.is_empty() {
            return Err(OrchestratorError::invalid(
                "a new profile needs a name and what it is for",
            ));
        }
        let given = |value: &Option<String>| {
            let value = one_line(value.as_deref().unwrap_or_default());
            (!value.is_empty()).then_some(value)
        };
        let folder = area.folder.as_deref().map(str::trim);
        let folder = folder.filter(|f| !f.is_empty()).map(existing_folder);
        let known = self.engine.store().profiles(&self.owner()).await?;
        let called =
            |p: &&ProfileRecord| p.settings.display_name.to_lowercase() == name.to_lowercase();
        if let Some(there) = known.iter().find(called) {
            return Err(request(
                "exists",
                format!(
                    "There is a profile called {name} already: start it there ({}).",
                    there.profile_id
                ),
            ));
        }
        // As the others spell it, or it would be a section of its own.
        let section = given(&area.section).map(|said| {
            let mut sections = known.iter().filter_map(|p| p.settings.section.clone());
            sections
                .find(|s| s.to_lowercase() == said.to_lowercase())
                .unwrap_or(said)
        });
        let (from, section) = match given(&area.like) {
            Some(like) => {
                let like = &named(&known, &like)?.settings;
                (like.clone(), section.or_else(|| like.section.clone()))
            }
            None => (usual(&known, section.as_deref()), section),
        };
        let about: String = about.chars().take(MAX_ABOUT_CHARS).collect();
        let mut settings = ProfileSettings {
            display_name: name.clone(),
            section,
            about: Some(about.trim_end().to_string()),
            soul: area.soul.unwrap_or_default().trim().to_string(),
            working_folder: folder.transpose()?,
            default_provider: from.default_provider,
            default_model: from.default_model,
            approval_mode: area.access.or(from.approval_mode),
            allowed_capabilities: from.allowed_capabilities,
            enabled_mcp_servers: from.enabled_mcp_servers,
            hidden_skills: from.hidden_skills,
            ..ProfileSettings::default()
        };
        let profile_id = self.free_id(&name).await?;
        match given(&area.model) {
            Some(said) => {
                let (provider, model) = self.engine.named_model(&self.scope, &said).await?;
                settings.default_provider = Some(provider);
                settings.default_model = model;
            }
            None => {
                let id = ProfileId::new(&profile_id)?;
                drop_gone_engine(self.engine, &self.scope, &id, &mut settings).await?;
            }
        }
        let opened = Opened {
            profile_id: profile_id.clone(),
            provider: settings.default_provider.clone(),
            model: settings.default_model.clone(),
            access: settings.approval_mode,
            section: settings.section.clone(),
        };
        let write = ProfileWriteRequest {
            profile_id,
            settings,
            fresh: true,
        };
        self.invoke("Opening it", PROFILE_CREATE_COMMAND_ID, &write)
            .await?;
        Ok(opened)
    }

    /// An id no profile has or had: the files of a removed one stay its own.
    async fn free_id(&self, name: &str) -> Result<String> {
        let base = slug(name);
        let mut id = base.clone();
        for n in 2.. {
            let taken = ProfileId::new(&id)?;
            let store = self.engine.store();
            if store.profile(&self.owner(), &taken, true).await?.is_none() {
                break;
            }
            id = format!("{base}-{n}");
        }
        Ok(id)
    }

    /// Puts a profile's planet in the Games view or the main garden. Nothing
    /// but that one setting changes, so work that runs there goes on.
    pub(super) async fn move_profile(&self, profile_id: &str, to_games: bool) -> Result<Moved> {
        let id = ProfileId::new(profile_id)?;
        let store = self.engine.store();
        let record = store.profile(&self.owner(), &id, false).await?;
        let mut settings = record.ok_or_else(|| profile_not_found(&id))?.settings;
        let moved = Moved {
            name: settings.display_name.clone(),
            changed: settings.in_games != to_games,
        };
        if moved.changed {
            settings.in_games = to_games;
            let write = ProfileWriteRequest {
                profile_id: profile_id.to_string(),
                settings,
                fresh: false,
            };
            self.invoke("Moving it", PROFILE_UPDATE_COMMAND_ID, &write)
                .await?;
        }
        Ok(moved)
    }

    /// Deletes a profile, as the Profiles page archives it: its projects and
    /// files are kept. Its routines are paused first, for they would go on
    /// where nobody sees them.
    pub(super) async fn close(&self, profile_id: &str) -> Result<Closed> {
        if [DEFAULT_PROFILE_ID, NOVA_PROFILE_ID].contains(&profile_id) {
            return Err(request(
                "profile_protected",
                "That one is part of ZLO and cannot be deleted.",
            ));
        }
        let id = ProfileId::new(profile_id)?;
        let store = self.engine.store();
        let record = store.profile(&self.owner(), &id, false).await?;
        let record = record.ok_or_else(|| profile_not_found(&id))?;
        let map = self.raw_map().await?;
        let there = map.profiles.iter().find(|p| p.profile_id == profile_id);
        let busy: Vec<String> = there
            .into_iter()
            .flat_map(|p| p.projects.iter().chain(&p.parked_projects))
            .filter(|p| busy(&map, p))
            .map(|p| line(&p.title, 60))
            .collect();
        if !busy.is_empty() {
            let what = if record.settings.private_to_nova {
                "work of it".to_string()
            } else {
                busy.join("; ")
            };
            return Err(request(
                "still_working",
                format!(
                    "Not deleted: {what} still runs or waits for the person. Ask whether to stop \
                     that first."
                ),
            ));
        }
        let paused = self.pause_routines_of(profile_id).await?;
        let gone = ProfileRequest {
            profile_id: profile_id.to_string(),
        };
        self.invoke("Deleting it", PROFILE_DELETE_COMMAND_ID, gone)
            .await?;
        Ok(Closed {
            name: record.settings.display_name,
            paused,
        })
    }
}
