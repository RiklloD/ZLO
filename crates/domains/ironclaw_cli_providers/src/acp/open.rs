//! Opening the thread's session: the handshake, the stored session or a new
//! one, and how it asks, its model and its thinking level.

use std::time::Duration;

use ironclaw_orchestrator::runtime::TurnOutcome;
use serde_json::{Value, json};

use super::failure::{self, Exit, Kind, Stage};
use super::host::Host;
use super::turn::Turn;
use super::wire::{self, Change, Session};
use super::{CONFIG_TIMEOUT, agents::AcpAgent};
use crate::antigravity::context::McpToken;
use crate::antigravity::{RECAP_MESSAGES, media, recap_text, store};
use crate::journal;
use crate::rpc::RpcError;

/// Picking up a sign-in the agent already has.
const LOGIN_TIMEOUT: Duration = Duration::from_secs(30);
/// Agents fill in their model list and their commands just after they
/// answer: how long something missing from it is waited for.
pub(super) const LATE_LIST: Duration = Duration::from_secs(2);

/// The `initialize` request: no file system and no terminal; questions only
/// when somebody can answer them.
pub(super) fn initialize_params(asks: bool) -> Value {
    let mut params = store::initialize_params();
    if asks {
        params["clientCapabilities"]["elicitation"] = json!({"form": {}});
    }
    params
}

/// How the agent takes up a session it has: `resume` replays nothing.
pub(super) fn resume_method(init: &Value) -> Option<&'static str> {
    let caps = &init["agentCapabilities"];
    if caps["sessionCapabilities"]["resume"].is_object() {
        Some("session/resume")
    } else if caps["loadSession"].as_bool() == Some(true) {
        Some("session/load")
    } else {
        None
    }
}

/// An open session, ready for its prompt.
pub(super) struct Opened {
    pub(super) id: String,
    pub(super) session: Session,
    pub(super) media: media::PromptMedia,
    pub(super) model: Option<String>,
    pub(super) recap: Option<String>,
    /// The session is new: its id is saved once the agent took the prompt.
    pub(super) fresh: bool,
    /// The agent took ZLO's MCP server.
    pub(super) tools: bool,
}

pub(super) enum Blocked {
    /// The agent went away over the stored session: a new process starts a
    /// new one.
    Lost,
    Failed(TurnOutcome),
}

impl From<TurnOutcome> for Blocked {
    fn from(outcome: TurnOutcome) -> Self {
        Self::Failed(outcome)
    }
}

/// `method`, a session request. An agent that wants its stored sign-in
/// picked up first gets that; one that takes no MCP servers opens without.
pub(super) async fn enter(
    host: &mut Host,
    session: &mut Session,
    (agent, init): (&AcpAgent, &Value),
    (method, base): (&str, &Value),
    servers: &mut Vec<Value>,
) -> Result<Value, RpcError> {
    let offers = |id: &str| {
        let methods = init["authMethods"].as_array();
        methods.is_some_and(|all| all.iter().any(|m| m["id"].as_str() == Some(id)))
    };
    let mut login = agent.stored_login.filter(|id| offers(id));
    loop {
        let mut params = base.clone();
        params["mcpServers"] = json!(servers);
        let answer = host
            .ask(session, method, params, store::SESSION_TIMEOUT)
            .await;
        let Err(error) = &answer else {
            return answer;
        };
        if failure::kind(error) == Some(Kind::SignIn)
            && let Some(id) = login.take()
        {
            let params = json!({"methodId": id});
            match host
                .ask(session, "authenticate", params, LOGIN_TIMEOUT)
                .await
            {
                Ok(_) => continue,
                Err(login) => {
                    tracing::debug!(error = %login.label(), "acp: no stored sign-in");
                    return answer;
                }
            }
        }
        if servers.is_empty() || !failure::refuses_mcp(error) {
            return answer;
        }
        tracing::debug!(agent = agent.id, "acp: the agent takes no MCP servers");
        servers.clear();
    }
}

impl Turn {
    /// Why the turn cannot go on.
    pub(super) async fn failed(
        &self,
        host: &mut Host,
        stage: Stage,
        error: &RpcError,
    ) -> TurnOutcome {
        let exit = match error {
            RpcError::Remote { .. } => Exit::default(),
            RpcError::Timeout | RpcError::Closed => host.exit().await,
        };
        failure::outcome(&self.config.agent, stage, error, &exit)
    }

    /// `initialize`, then the thread's session or (`anew`, or when it is
    /// gone) a new one with a recap, and its settings.
    pub(super) async fn open(&self, host: &mut Host, anew: bool) -> Result<Opened, Blocked> {
        let mut session = Session::default();
        let params = initialize_params(self.bridge.is_some());
        let init = match host
            .ask(&mut session, "initialize", params, store::INIT_TIMEOUT)
            .await
        {
            Ok(init) => init,
            Err(error) => return Err(self.failed(host, Stage::Opening, &error).await.into()),
        };
        let agent = &self.config.agent;
        if self.closed() && agent.closing.too_old(&init) {
            return Err(failure::ended(format!(
                "This {} cannot be held to ZLO's own tools yet: update it, or choose another model",
                agent.name
            ))
            .into());
        }
        let http = init["agentCapabilities"]["mcpCapabilities"]["http"].as_bool() == Some(true);
        let own = self.mcp.iter().filter(|_| http);
        let mut servers: Vec<Value> = own.map(McpToken::server).collect();
        let base = json!({"cwd": self.work_dir});

        let stored = store::read_session_id(&self.config.session_file(&self.key))
            .await
            .filter(|id| !self.closed() || !agent.closing.binds_session() || self.knows(id));
        let mut found = None;
        if let (Some(method), Some(id)) = (resume_method(&init).filter(|_| !anew), stored) {
            let mut params = base.clone();
            params["sessionId"] = json!(id);
            let setup = (method, &params);
            match enter(host, &mut session, (agent, &init), setup, &mut servers).await {
                Ok(setup) => found = Some((id, setup)),
                Err(RpcError::Closed | RpcError::Timeout) if !self.stopped() => {
                    return Err(Blocked::Lost);
                }
                // The session is fine; the agent cannot work right now.
                Err(error) if failure::kind(&error).is_some_and(|k| k != Kind::McpServer) => {
                    return Err(self.failed(host, Stage::Opening, &error).await.into());
                }
                // Start over with a recap rather than leave the thread stuck.
                Err(error) => tracing::debug!(error = %error.label(), "acp: resume failed"),
            }
        }
        let fresh = found.is_none();
        let mut recap = None;
        let (id, setup) = match found {
            Some(found) => found,
            None => {
                let setup = ("session/new", &base);
                let setup =
                    match enter(host, &mut session, (agent, &init), setup, &mut servers).await {
                        Ok(setup) => setup,
                        Err(error) => {
                            return Err(self.failed(host, Stage::Opening, &error).await.into());
                        }
                    };
                let Some(id) = setup["sessionId"].as_str().map(str::to_string) else {
                    return Err(failure::ended(format!("{} opened no session", agent.name)).into());
                };
                let history = journal::read(&self.config.transcript(&self.key), RECAP_MESSAGES)
                    .await
                    .unwrap_or_default(); // silent-ok: a missing recap only costs the agent context
                recap = (!history.is_empty()).then(|| recap_text(&history));
                (id, setup)
            }
        };
        session.setup = setup;
        if let Ok(mut open) = self.session.lock() {
            *open = Some((host.client.clone(), id.clone()));
        }
        self.settle(host, &mut session, &id).await?;
        // What the agent sent after its answers, a late replay included.
        while let Ok(message) = host.inbound.try_recv() {
            session.read(&host.client, message);
        }
        Ok(Opened {
            media: media::PromptMedia::of(&init),
            model: wire::current_model(&session.setup).or_else(|| self.model.clone()),
            id,
            session,
            recap,
            fresh,
            tools: !servers.is_empty(),
        })
    }

    /// Set how the session asks, then its model, then its thinking level
    /// (which is the model's).
    async fn settle(
        &self,
        host: &mut Host,
        session: &mut Session,
        id: &str,
    ) -> Result<(), TurnOutcome> {
        let agent = &self.config.agent;
        if let Some(ask) = agent.ask {
            let change = wire::change_to_ask(&session.setup, ask).map_err(|()| {
                failure::ended(format!(
                    "{} cannot be set to ask before it acts, so ZLO did not run it; update the CLI",
                    agent.name
                ))
            })?;
            if let Err(error) = apply(host, session, id, change).await {
                return Err(self.failed(host, Stage::Opening, &error).await);
            }
        }
        if let Some(model) = self.model.as_deref().filter(|m| *m != "default") {
            let listed = |s: &Session| wire::models(&s.setup).iter().any(|m| m == model);
            if !wire::models(&session.setup).is_empty() {
                host.hear(session, LATE_LIST, listed).await;
            }
            if let Some(change) = wire::change_model(&session.setup, model) {
                let refused = || {
                    failure::ended(format!(
                        "{}: model {model} is not available for this account",
                        agent.name
                    ))
                };
                if !listed(session) {
                    return Err(refused());
                }
                match apply(host, session, id, change).await {
                    Ok(()) => {}
                    Err(error @ RpcError::Remote { .. }) if failure::kind(&error).is_none() => {
                        return Err(refused());
                    }
                    Err(error) => return Err(self.failed(host, Stage::Opening, &error).await),
                }
                // The older list is not reported back.
                if session.setup["configOptions"].is_null() {
                    session.setup["models"]["currentModelId"] = json!(model);
                }
            }
        }
        if let Some(model) = wire::current_model(&session.setup)
            && let Ok(mut levels) = self.levels.lock()
        {
            levels.insert(model, wire::efforts(&session.setup));
        }
        if let Some(effort) = self.effort.as_deref()
            && let Some(change) = wire::change_effort(&session.setup, effort)
            && let Err(error) = apply(host, session, id, change).await
        {
            return Err(self.failed(host, Stage::Opening, &error).await);
        }
        Ok(())
    }
}

async fn apply(
    host: &mut Host,
    session: &mut Session,
    id: &str,
    mut change: Change,
) -> Result<(), RpcError> {
    change.params["sessionId"] = json!(id);
    let answer = host
        .ask(session, change.method, change.params, CONFIG_TIMEOUT)
        .await?;
    if answer["configOptions"].is_array() {
        session.setup["configOptions"] = answer["configOptions"].clone();
    }
    Ok(())
}
