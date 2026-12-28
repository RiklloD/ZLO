//! The person's switch for a cloud: allows one profile's repository into its
//! provider's cloud, by writing the lane's own record (`hosted::config`,
//! `codex_cloud::config`). Every check a launch makes is made here first, so
//! what stands in the way is said before anything is allowed.
//!
//! A record belongs to one user of ZLO and one account at the provider.
//! Another account takes over none of what was allowed for the one before.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use ironclaw_orchestrator::engine::cloud_access::{CloudAccess, CloudAsk, CloudLook};
use ironclaw_orchestrator::error::OrchestratorError;
use ironclaw_orchestrator::model::{ProfileId, ThreadScope};
use ironclaw_orchestrator::placement::GardenPolicy;
use ironclaw_product_contracts::profiles::{ProfileCloudDestination, ProfileCloudRoute};
use sha2::{Digest, Sha256};

use crate::codex_cloud::{self, config as codex};
use crate::hosted::{self, Provider, config as managed};

type Result<T> = std::result::Result<T, OrchestratorError>;

/// How long a sign-in just checked is shown again without asking the CLI.
const FRESH: Duration = Duration::from_secs(60);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum Lane {
    Managed(Provider),
    Codex,
}

const LANES: [Lane; 3] = [
    Lane::Managed(Provider::Claude),
    Lane::Managed(Provider::Antigravity),
    Lane::Codex,
];

impl Lane {
    fn of(provider: &str) -> Option<Self> {
        match provider {
            "claude-cli" => Some(LANES[0]),
            "antigravity" => Some(LANES[1]),
            "codex" => Some(LANES[2]),
            _ => None,
        }
    }

    fn route(self) -> ProfileCloudRoute {
        let (id, name) = match self {
            Self::Managed(p @ Provider::Claude) => (p.id(), "Claude Cloud"),
            Self::Managed(p @ Provider::Antigravity) => (p.id(), "Antigravity Cloud"),
            Self::Codex => (codex_cloud::RUNTIME_ID, "Codex Cloud"),
        };
        ProfileCloudRoute {
            id: id.into(),
            name: name.into(),
        }
    }

    fn terms(self, folder: &Path) -> Vec<String> {
        let at = folder.display();
        let uses = |what: &str| {
            format!(
                "When this computer is short of room, new coding and review work may run there. {what}"
            )
        };
        let mut said = match self {
            Self::Managed(Provider::Claude) => vec![
                uses("It counts against the same Claude plan. If extra usage is on in your Claude account, Anthropic can charge for it; ZLO cannot see that."),
                format!("Claude gets the repository {at}: from its remote (origin) when Claude can read that, else uploaded from here with its history, commits you did not push and changes to tracked files."),
                "ZLO tells Claude Code that you trust this repository and agree to the upload, so it does not ask you again.".into(),
            ],
            Self::Managed(Provider::Antigravity) => vec![
                uses("It counts against the plan Antigravity is signed in with."),
                format!("Antigravity's cloud gets the task. The agent works on what the project you name holds there, not on {at}."),
            ],
            Self::Codex => vec![
                uses("It counts against the same ChatGPT plan. Credits you bought there can be used past its limits."),
                format!("OpenAI gets the task. The agent works on what the environment you name holds there, not on {at}."),
            ],
        };
        said.push(
            "The agent there acts without asking you, under that provider's own rules.".into(),
        );
        said
    }

    fn destination(self, value: String) -> Option<ProfileCloudDestination> {
        let (label, hint) = match self {
            Self::Managed(Provider::Claude) => return None,
            Self::Managed(Provider::Antigravity) => {
                ("Remote project", "Its name in Antigravity, exactly")
            }
            Self::Codex => (
                "Codex environment",
                "Its id, from chatgpt.com/codex/settings/environments",
            ),
        };
        Some(ProfileCloudDestination {
            label: label.into(),
            value,
            hint: hint.into(),
        })
    }
}

/// What both kinds of record say of a lane.
struct Standing {
    garden: GardenPolicy,
    /// `None` where each thread is tied to its account instead.
    account: Option<String>,
    destination: Option<String>,
}

enum Record {
    Managed(managed::Record),
    Codex(codex::Document),
}

/// When a sign-in was asked for, and the account or why it will not do.
type Checked = (Instant, std::result::Result<String, String>);

pub(crate) struct CloudSetup {
    home: PathBuf,
    /// `zlo` itself, whose `hosted worker` checks a sign-in.
    worker: PathBuf,
    /// Where Claude Code keeps its login and its trusted folders.
    claude_login: PathBuf,
    codex_login: PathBuf,
    /// One change of a record at a time.
    changing: tokio::sync::Mutex<()>,
    checked: Mutex<HashMap<(Lane, PathBuf), Checked>>,
}

fn refused(why: impl Into<String>) -> OrchestratorError {
    OrchestratorError::request("cloud_not_allowed", why)
}

/// Why `folder` is no repository a cloud can take, in words.
fn repository_problem(folder: &Path) -> Option<String> {
    let at = folder.display();
    if !folder.is_dir() {
        return Some(format!("Its folder {at} is not on this computer."));
    }
    if managed::canonical_repo(folder) {
        return None;
    }
    if folder.join(".git").exists() {
        return Some(format!(
            "{at} is a linked worktree. Choose the main checkout of the repository."
        ));
    }
    let above = folder.ancestors().skip(1).find(|d| d.join(".git").is_dir());
    Some(match above {
        Some(top) => format!(
            "Its folder is a part of the repository {}. Choose that folder to allow it.",
            top.display()
        ),
        None => format!("{at} is not a Git repository, and a cloud agent works on one."),
    })
}

/// The name of ZLO's own clone of `root`: readable, and its own.
fn reader_name(root: &Path) -> String {
    let name = root.file_name().unwrap_or_default().to_string_lossy();
    let plain: String = name
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .take(40)
        .collect();
    let digest = Sha256::digest(root.as_os_str().as_encoded_bytes());
    let digest = crate::session_import::files::hex(&digest);
    format!("{plain}-{}", digest.get(..12).unwrap_or(&digest))
}

impl CloudSetup {
    pub(crate) fn new(home: &Path, worker: PathBuf) -> Self {
        let claude = std::env::var_os("CLAUDE_CONFIG_DIR").filter(|d| !d.is_empty());
        Self {
            home: home.to_path_buf(),
            worker,
            claude_login: claude
                .map_or_else(|| home.to_path_buf(), PathBuf::from)
                .join(".claude.json"),
            codex_login: crate::codex::codex_home(home).join("auth.json"),
            changing: tokio::sync::Mutex::new(()),
            checked: Mutex::new(HashMap::new()),
        }
    }

    fn state(&self, lane: Lane) -> PathBuf {
        match lane {
            Lane::Managed(p) => self.home.join(".ironclaw").join(p.id()),
            Lane::Codex => codex_cloud::state_dir(&self.home),
        }
    }

    fn file(&self, lane: Lane) -> PathBuf {
        self.state(lane).join("config.json")
    }

    fn read(&self, lane: Lane) -> Result<Option<Record>> {
        let file = self.file(lane);
        let read = match lane {
            Lane::Managed(_) => codex::read_private(&file).map(|r| r.map(Record::Managed)),
            Lane::Codex => codex::read_private(&file).map(|r| r.map(Record::Codex)),
        };
        read.map_err(|error| {
            refused(format!(
                "ZLO's record of what may run there, {}, is not usable: {error}.",
                file.display()
            ))
        })
    }

    async fn write(&self, lane: Lane, record: &Record) -> Result<()> {
        let file = self.file(lane);
        let written = match record {
            Record::Managed(r) => codex::write_private(&file, r).await,
            Record::Codex(r) => codex::write_private(&file, r).await,
        };
        written.map_err(|e| OrchestratorError::Store(format!("cloud record: {}", e.kind())))
    }

    /// The signed-in account, on a subscription, or why it will not do.
    async fn account(
        &self,
        lane: Lane,
        root: &Path,
        again: bool,
    ) -> std::result::Result<String, String> {
        let key = (lane, root.to_path_buf());
        let known = self
            .checked
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&key)
            .filter(|(at, _)| !again && at.elapsed() < FRESH)
            .map(|(_, said)| said.clone());
        if let Some(said) = known {
            return said;
        }
        let said = match lane {
            Lane::Managed(p) => hosted::driver::signed_in(&self.worker, p, root)
                .await
                .map(|s| s.account),
            Lane::Codex => codex_cloud::account::signed_in(&self.codex_login)
                .await
                .map_err(|e| format!("{e}.")),
        };
        let mut checked = self.checked.lock().unwrap_or_else(|e| e.into_inner());
        checked.retain(|_, (at, _)| at.elapsed() < FRESH);
        checked.insert(key, (Instant::now(), said.clone()));
        said
    }
}

impl Record {
    fn held(&self) -> &GardenPolicy {
        match self {
            Self::Managed(r) => &r.garden,
            Self::Codex(r) => &r.garden,
        }
    }

    fn garden(&mut self) -> &mut GardenPolicy {
        match self {
            Self::Managed(r) => &mut r.garden,
            Self::Codex(r) => &mut r.garden,
        }
    }

    fn standing(&self, root: &Path) -> Standing {
        match self {
            Self::Managed(r) => Standing {
                garden: r.garden.clone(),
                account: Some(r.account.clone()),
                destination: r
                    .repositories
                    .iter()
                    .find(|m| m.root == root)
                    .and_then(|m| m.project.clone()),
            },
            Self::Codex(r) => Standing {
                garden: r.garden.clone(),
                account: None,
                destination: r
                    .repositories
                    .iter()
                    .find(|m| m.root == root)
                    .map(|m| m.environment_id.clone()),
            },
        }
    }

    /// Forget repositories no allowed profile works in: the agreement to
    /// send them ends with the last permission.
    fn prune(&mut self) {
        let used: Vec<PathBuf> = self.held().roots().map(Path::to_path_buf).collect();
        match self {
            Self::Managed(r) => r.repositories.retain(|m| used.contains(&m.root)),
            Self::Codex(r) => r.repositories.retain(|m| used.contains(&m.root)),
        }
    }
}

/// Whether the record may hold `scope`'s permissions.
fn open_to(garden: &GardenPolicy, scope: &ThreadScope) -> bool {
    garden.owns(scope) || garden.roots().next().is_none()
}

const OTHERS: &str = "Another user of this ZLO already set this cloud up on this computer.";

#[async_trait::async_trait]
impl CloudAccess for CloudSetup {
    fn route(&self, provider: &str) -> Option<ProfileCloudRoute> {
        Lane::of(provider).map(Lane::route)
    }

    async fn look(&self, ask: &CloudAsk) -> Option<CloudLook> {
        let lane = Lane::of(&ask.provider)?;
        let root = ask.folder.as_path();
        let record = self.read(lane);
        let standing = match &record {
            Ok(Some(record)) => Some(record.standing(root)),
            _ => None,
        };
        let allowed = standing.as_ref().is_some_and(|s| {
            s.garden.owns(&ask.scope) && s.garden.allows(ask.profile_id.as_str(), root)
        });
        let blocked = if let Some(why) = repository_problem(root) {
            Some(why)
        } else if let Err(error) = &record {
            Some(error.to_string())
        } else if standing
            .as_ref()
            .is_some_and(|s| !open_to(&s.garden, &ask.scope))
        {
            Some(OTHERS.into())
        } else {
            match self.account(lane, root, false).await {
                Err(why) => Some(why),
                Ok(now) => standing
                    .as_ref()
                    .filter(|_| allowed)
                    .and_then(|s| s.account.as_ref())
                    .filter(|then| **then != now)
                    .map(|_| "You are signed in to another account than the one this was allowed for. Turn it off and on again to allow it for this one.".into()),
            }
        };
        let known = standing.and_then(|s| s.destination);
        let guess = match lane {
            Lane::Managed(Provider::Antigravity) => root
                .file_name()
                .and_then(|n| n.to_str())
                .filter(|n| managed::project_ok(n))
                .unwrap_or_default(),
            _ => "",
        };
        Some(CloudLook {
            route: lane.route(),
            allowed,
            blocked,
            terms: lane.terms(root),
            destination: lane.destination(known.unwrap_or_else(|| guess.into())),
        })
    }

    async fn allow(&self, ask: &CloudAsk, destination: Option<&str>) -> Result<()> {
        let lane = Lane::of(&ask.provider)
            .ok_or_else(|| refused("This provider has no cloud ZLO can use."))?;
        let root = ask.folder.as_path();
        if let Some(why) = repository_problem(root) {
            return Err(refused(why));
        }
        let named = match (lane, destination) {
            (Lane::Managed(Provider::Claude), _) => String::new(),
            (Lane::Managed(Provider::Antigravity), Some(d)) if managed::project_ok(d) => d.into(),
            (Lane::Codex, Some(d)) if codex::environment_id_ok(d) => d.into(),
            (Lane::Codex, _) => {
                return Err(refused(
                    "Give the id of the Codex environment that holds this repository.",
                ));
            }
            _ => {
                return Err(refused(
                    "Give the exact name of the Antigravity project that holds this repository.",
                ));
            }
        };
        let account = self.account(lane, root, true).await.map_err(refused)?;
        let _one = self.changing.lock().await;
        let record = self.read(lane)?;
        let mut record = match record {
            Some(mut kept) if open_to(kept.held(), &ask.scope) => {
                if !kept.held().owns(&ask.scope) {
                    *kept.garden() = GardenPolicy::new(&ask.scope);
                }
                kept
            }
            Some(_) => return Err(refused(OTHERS)),
            None => match lane {
                Lane::Managed(_) => Record::Managed(managed::Record {
                    account: account.clone(),
                    garden: GardenPolicy::new(&ask.scope),
                    repositories: Vec::new(),
                }),
                Lane::Codex => Record::Codex(codex::Document {
                    garden: GardenPolicy::new(&ask.scope),
                    repositories: Vec::new(),
                }),
            },
        };
        match &mut record {
            Record::Managed(r) => {
                if r.account != account {
                    // What was allowed was allowed for the other account.
                    r.account = account;
                    r.garden.retain(|_| false);
                    r.repositories.clear();
                }
                r.repositories.retain(|m| m.root != root);
                r.repositories.push(match lane {
                    Lane::Managed(Provider::Claude) => managed::Mapping {
                        root: root.into(),
                        project: None,
                        reader: Some(reader_name(root)),
                        allow_repository_upload: Some(true),
                    },
                    _ => managed::Mapping {
                        root: root.into(),
                        project: Some(named),
                        reader: None,
                        allow_repository_upload: None,
                    },
                });
            }
            Record::Codex(r) => {
                r.repositories.retain(|m| m.root != root);
                r.repositories.push(codex::RepositoryEntry {
                    root: root.into(),
                    environment_id: named,
                });
            }
        }
        record.garden().allow(&ask.profile_id, root);
        record.prune();
        if lane == Lane::Managed(Provider::Claude) {
            self.prepare_claude(lane, root).await?;
        }
        self.write(lane, &record).await
    }

    async fn forbid(&self, scope: &ThreadScope, profile_id: &ProfileId) -> Result<()> {
        let _one = self.changing.lock().await;
        let mut failed = None;
        for lane in LANES {
            let changed = match self.read(lane) {
                Ok(Some(mut record)) => {
                    if record.held().owns(scope) && record.garden().forbid(profile_id) {
                        record.prune();
                        self.write(lane, &record).await
                    } else {
                        Ok(())
                    }
                }
                Ok(None) => Ok(()),
                Err(error) => Err(error),
            };
            if let Err(error) = changed {
                failed = Some(error);
            }
        }
        failed.map_or(Ok(()), Err)
    }
}

impl CloudSetup {
    /// What Claude Code would stop to ask in a terminal, answered as the
    /// person answered ZLO, and the clone results are read in.
    async fn prepare_claude(&self, lane: Lane, root: &Path) -> Result<()> {
        let folder = self.state(lane).join("readers");
        crate::session_import::files::private_dir(&folder)
            .await
            .map_err(|e| OrchestratorError::Store(format!("cloud folder: {}", e.kind())))?;
        let reader = folder.join(reader_name(root));
        let (login, trusted, read_in) =
            (self.claude_login.clone(), root.to_owned(), reader.clone());
        tokio::task::spawn_blocking(move || {
            hosted::trust::trust(&login, &[&trusted, &read_in])
        })
        .await
        .map_err(|e| OrchestratorError::Store(format!("claude trust: {e}")))?
        .map_err(|e| {
            refused(format!(
                "Claude Code could not be told that you trust the repository ({}). Nothing was allowed; try again.",
                e.kind()
            ))
        })?;
        // A big repository takes a while; the first run waits for it if it
        // must, and makes it when this did not.
        let root = root.to_owned();
        tokio::spawn(async move {
            if let Err(why) = hosted::reader::ensure(&root, &reader).await {
                tracing::debug!(%why, "clone for reading results not made yet");
            }
        });
        Ok(())
    }
}

#[cfg(test)]
mod tests;
