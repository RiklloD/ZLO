//! Wiring for several machines working together: the receiving side of peer
//! links, agent requests (secrets, machines to link), and where answered
//! secrets are kept. Behavior lives in `ironclaw_orchestrator::peer`,
//! `ironclaw_orchestrator::agent_requests` and
//! `ironclaw_orchestrator::operator_vault`; the HTTP peer client in
//! `ironclaw_webui`. This module only assembles them, plus the one adapter
//! from the `ironclaw_secrets` 1Password resolver to the contracts port
//! (orchestrator may not name the secrets substrate).

use std::path::PathBuf;
use std::sync::Arc;

use async_trait::async_trait;
use ironclaw_orchestrator::model::ThreadScope as OrchestratorScope;
use ironclaw_orchestrator::operator_vault::OperatorSecretVault;
use ironclaw_orchestrator::peer::PeerReceiver;
use ironclaw_product_contracts::environment_access::EnvironmentAccessService;
use ironclaw_product_contracts::operator_secrets::OperatorSecretValueStore;
use ironclaw_product_contracts::peer::{
    AgentRequestService, OutsideAgentTools, PeerLinkRecords, PeerLinkService, PeerToolHandler,
    SecretReferenceReader,
};
use ironclaw_product_contracts::self_update::SelfUpdateService;
use ironclaw_secrets::reference::{OnePasswordReferenceResolver, SecretReferenceResolver};
use secrecy::SecretString;

use crate::runtime::RebornRuntime;

/// What the transport serves once multi-machine work is installed.
#[derive(Clone, Default)]
pub struct MultiMachineParts {
    /// Runs linked environments' tool calls here (`None` without an engine).
    pub receiver: Option<Arc<dyn PeerToolHandler>>,
    /// Secret and link requests agents raised (`None` without an engine).
    pub requests: Option<Arc<dyn AgentRequestService>>,
    /// What outside agents on `POST /api/mcp` may use: the receiver's
    /// fenced tools below Full access, every orchestrator and bridge tool
    /// at Full (`None` without an engine).
    pub outside: Option<Arc<dyn OutsideAgentTools>>,
}

/// [`SecretReferenceReader`] over the 1Password resolver.
struct OnePasswordReader(OnePasswordReferenceResolver);

#[async_trait]
impl SecretReferenceReader for OnePasswordReader {
    fn is_reference(&self, raw: &str) -> bool {
        self.0.is_reference(raw)
    }

    async fn read(&self, reference: &str) -> Result<SecretString, String> {
        self.0.resolve(reference).await
    }
}

impl RebornRuntime {
    /// The peer links this installation holds (records only; tokens live in
    /// the operator secret store).
    pub fn peer_link_records(&self) -> Arc<dyn PeerLinkRecords> {
        Arc::new(self.environment_access_store())
    }

    /// The encrypted operator secret store (system scope).
    pub fn operator_secret_values(&self) -> Arc<dyn OperatorSecretValueStore> {
        crate::RuntimeOperatorSecretValueStore::shared(self.secret_store())
    }

    /// What only the host can do to itself, for Nova's tools: this
    /// installation's updates and its name.
    pub fn install_host_controls(
        &self,
        updates: Arc<dyn SelfUpdateService>,
        access: Arc<dyn EnvironmentAccessService>,
    ) {
        self.nova_surface.controls_host(updates, access);
    }

    /// Install multi-machine work: `links` reaches the other environments,
    /// `secret_files` is the owner-only folder for `delivery: file` secrets.
    /// Without an orchestrator engine (libSQL off) nothing is installed.
    pub fn install_multi_machine(
        &self,
        links: Arc<dyn PeerLinkService>,
        secret_files: PathBuf,
    ) -> MultiMachineParts {
        let Some(engine) = self.orchestrator.as_ref() else {
            return MultiMachineParts::default();
        };
        engine.set_peer_links(links);
        engine.set_secret_vault(Arc::new(OperatorSecretVault::new(
            self.operator_secret_values(),
            Some(Arc::new(OnePasswordReader(
                OnePasswordReferenceResolver::default(),
            ))),
            secret_files,
        )));
        let scope = OrchestratorScope {
            tenant_id: self.thread_scope.tenant_id.clone(),
            user_id: self.actor_user_id.clone(),
            agent_id: Some(self.thread_scope.agent_id.clone()),
            project_id: self.thread_scope.project_id.clone(),
        };
        let receiver: Arc<dyn PeerToolHandler> =
            Arc::new(PeerReceiver::new(Arc::clone(engine), scope.clone()));
        // Without a CLI bridge an outside agent still gets the orchestrator
        // tools; an empty bridge lists no host tools.
        let bridge = self.cli_bridge.clone().unwrap_or_else(|| {
            ironclaw_cli_providers::bridge::CliBridge::new(
                ironclaw_cli_providers::bridge::DEFAULT_APPROVAL_TIMEOUT,
            )
        });
        let outside = ironclaw_cli_providers::outside_agent::OutsideAgentHost::new(
            Arc::clone(engine),
            bridge,
            Arc::clone(&receiver),
            scope,
        );
        MultiMachineParts {
            receiver: Some(receiver),
            requests: Some(Arc::clone(engine) as Arc<dyn AgentRequestService>),
            outside: Some(Arc::new(outside)),
        }
    }
}
