//! [`ExternalToolCatalog`] whose parked calls outlive the process: one
//! CAS-guarded document per parked run under `/turns/external-calls/`.
//!
//! The turn record keeps a run blocked on its client's answer across a
//! restart, so what it is blocked on has to be there too: without it a person
//! asked a question before an update would find a gate nobody can answer.
//!
//! A run's tool specs stay in memory until it makes a call, so a run that
//! never calls a client tool writes nothing. The document appears with the
//! run's first call, carries the specs a resumed run needs, and goes when the
//! last call is resolved.

use std::sync::Arc;

use async_trait::async_trait;
use ironclaw_filesystem::{
    CasApply, CasUpdateError, ContentType, Entry, RootFilesystem, ScopedFilesystem, cas_update,
};
use ironclaw_host_api::path::ScopedPath;
use ironclaw_host_api::resource::ResourceScope;

use super::{
    ExternalToolCatalog, ExternalToolCatalogError, ExternalToolSpec, InMemoryExternalToolCatalog,
    PendingExternalCall, RunCalls,
};
use crate::TurnRunId;

pub struct FilesystemExternalToolCatalog<F>
where
    F: RootFilesystem + ?Sized,
{
    /// The specs of runs registered (or resumed) in this process.
    offered: InMemoryExternalToolCatalog,
    filesystem: Arc<ScopedFilesystem<F>>,
    owner_scope: ResourceScope,
}

impl<F> std::fmt::Debug for FilesystemExternalToolCatalog<F>
where
    F: RootFilesystem + ?Sized,
{
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("FilesystemExternalToolCatalog")
            .field("owner_scope", &self.owner_scope)
            .finish_non_exhaustive()
    }
}

/// The catalog's error names no cause (it reaches API clients): the cause is
/// logged here.
fn unavailable(what: &'static str, error: impl std::fmt::Display) -> ExternalToolCatalogError {
    tracing::debug!(%error, "external call {what} failed");
    ExternalToolCatalogError::Unavailable
}

fn document(run_id: TurnRunId) -> Result<ScopedPath, ExternalToolCatalogError> {
    ScopedPath::new(format!("/turns/external-calls/{}.json", run_id.as_uuid()))
        .map_err(|error| unavailable("path", error))
}

fn decode(body: &[u8]) -> Result<RunCalls, ExternalToolCatalogError> {
    serde_json::from_slice(body).map_err(|error| unavailable("decoding", error))
}

fn encode(calls: &RunCalls) -> Result<Entry, ExternalToolCatalogError> {
    let body = serde_json::to_vec(calls).map_err(|error| unavailable("encoding", error))?;
    Ok(Entry::bytes(body).with_content_type(ContentType::json()))
}

/// Nothing is parked, answered or bound any more: only specs are left, and
/// the resumed run has those.
fn resolved(calls: &RunCalls) -> bool {
    calls.pending_calls.is_empty()
        && calls.outputs.is_empty()
        && calls.call_ids_by_input_ref.is_empty()
}

impl<F> FilesystemExternalToolCatalog<F>
where
    F: RootFilesystem + ?Sized + 'static,
{
    pub fn new(filesystem: Arc<ScopedFilesystem<F>>, owner_scope: ResourceScope) -> Self {
        Self {
            offered: InMemoryExternalToolCatalog::new(),
            filesystem,
            owner_scope,
        }
    }

    async fn parked(&self, run_id: TurnRunId) -> Result<RunCalls, ExternalToolCatalogError> {
        match self
            .filesystem
            .get(&self.owner_scope, &document(run_id)?)
            .await
        {
            Ok(Some(versioned)) => decode(&versioned.entry.body),
            Ok(None) => Ok(RunCalls::default()),
            Err(error) => Err(unavailable("read", error)),
        }
    }

    /// Change what the run is parked on. The document goes with the last of
    /// it, and is not made for a change that leaves nothing to keep.
    async fn change<T: Clone>(
        &self,
        run_id: TurnRunId,
        change: impl Fn(&mut RunCalls) -> Result<T, ExternalToolCatalogError>,
    ) -> Result<T, ExternalToolCatalogError> {
        let offered = self.offered.specs(run_id).await?;
        cas_update(
            &self.filesystem,
            &self.owner_scope,
            &document(run_id)?,
            decode,
            encode,
            |current: Option<RunCalls>| {
                let stored = current.is_some();
                let mut calls = current.unwrap_or_default();
                if calls.specs.is_empty() {
                    calls.specs.clone_from(&offered);
                }
                let applied = change(&mut calls).map(|outcome| match (resolved(&calls), stored) {
                    (false, _) => CasApply::new(calls, outcome),
                    (true, true) => CasApply::delete(calls, outcome),
                    (true, false) => CasApply::no_op(calls, outcome),
                });
                async move { applied }
            },
        )
        .await
        .map_err(|error| match error {
            CasUpdateError::Apply(error) => error,
            other => unavailable("write", other),
        })
    }
}

#[async_trait]
impl<F> ExternalToolCatalog for FilesystemExternalToolCatalog<F>
where
    F: RootFilesystem + ?Sized + 'static,
{
    async fn register(
        &self,
        run_id: TurnRunId,
        specs: Vec<ExternalToolSpec>,
    ) -> Result<(), ExternalToolCatalogError> {
        self.offered.register(run_id, specs).await
    }

    async fn specs(
        &self,
        run_id: TurnRunId,
    ) -> Result<Vec<ExternalToolSpec>, ExternalToolCatalogError> {
        let offered = self.offered.specs(run_id).await?;
        if !offered.is_empty() {
            return Ok(offered);
        }
        // Parked before this process started: its tools are its own again,
        // also after the call that kept them is resolved.
        let specs = self.parked(run_id).await?.specs;
        if !specs.is_empty() {
            self.offered.register(run_id, specs.clone()).await?;
        }
        Ok(specs)
    }

    async fn bind_call(
        &self,
        run_id: TurnRunId,
        input_ref: String,
        call_id: String,
    ) -> Result<(), ExternalToolCatalogError> {
        self.change(run_id, |calls| {
            calls
                .call_ids_by_input_ref
                .insert(input_ref.clone(), call_id.clone());
            Ok(())
        })
        .await
    }

    async fn call_id_for_input_ref(
        &self,
        run_id: TurnRunId,
        input_ref: &str,
    ) -> Result<Option<String>, ExternalToolCatalogError> {
        let mut calls = self.parked(run_id).await?;
        Ok(calls.call_ids_by_input_ref.remove(input_ref))
    }

    async fn submit_output(
        &self,
        run_id: TurnRunId,
        call_id: String,
        output: serde_json::Value,
    ) -> Result<(), ExternalToolCatalogError> {
        self.change(run_id, |calls| {
            calls.outputs.insert(call_id.clone(), output.clone());
            Ok(())
        })
        .await
    }

    async fn submit_output_for_pending_call(
        &self,
        run_id: TurnRunId,
        call_id: String,
        output: serde_json::Value,
    ) -> Result<(), ExternalToolCatalogError> {
        self.change(run_id, |calls| {
            calls.submit_for_pending(call_id.clone(), output.clone())
        })
        .await
    }

    async fn output(
        &self,
        run_id: TurnRunId,
        call_id: &str,
    ) -> Result<Option<serde_json::Value>, ExternalToolCatalogError> {
        Ok(self.parked(run_id).await?.outputs.remove(call_id))
    }

    async fn take_output(
        &self,
        run_id: TurnRunId,
        call_id: &str,
    ) -> Result<Option<serde_json::Value>, ExternalToolCatalogError> {
        self.change(run_id, |calls| Ok(calls.outputs.remove(call_id)))
            .await
    }

    async fn complete_call_for_input_ref(
        &self,
        run_id: TurnRunId,
        input_ref: &str,
    ) -> Result<(), ExternalToolCatalogError> {
        self.change(run_id, |calls| {
            calls.complete(input_ref);
            Ok(())
        })
        .await
    }

    async fn record_pending_call(
        &self,
        run_id: TurnRunId,
        call: PendingExternalCall,
    ) -> Result<(), ExternalToolCatalogError> {
        self.change(run_id, |calls| {
            calls.record(call.clone());
            Ok(())
        })
        .await
    }

    async fn pending_calls(
        &self,
        run_id: TurnRunId,
    ) -> Result<Vec<PendingExternalCall>, ExternalToolCatalogError> {
        Ok(self.parked(run_id).await?.pending_calls)
    }

    async fn clear_pending_call(
        &self,
        run_id: TurnRunId,
        call_id: &str,
    ) -> Result<(), ExternalToolCatalogError> {
        self.change(run_id, |calls| {
            calls.clear_pending(call_id);
            Ok(())
        })
        .await
    }

    async fn clear(&self, run_id: TurnRunId) -> Result<(), ExternalToolCatalogError> {
        self.offered.clear(run_id).await?;
        self.change(run_id, |calls| {
            *calls = RunCalls::default();
            Ok(())
        })
        .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ironclaw_filesystem::InMemoryBackend;
    use ironclaw_host_api::ids::{AgentId, TenantId, ThreadId};
    use ironclaw_host_api::mount::{MountGrant, MountPermissions, MountView};
    use ironclaw_host_api::path::{MountAlias, VirtualPath};
    use serde_json::json;

    fn catalog(backend: &Arc<InMemoryBackend>) -> FilesystemExternalToolCatalog<InMemoryBackend> {
        let mounts = MountView::new(vec![MountGrant::new(
            MountAlias::new("/turns").unwrap(),
            VirtualPath::new("/turns").unwrap(),
            MountPermissions::read_write_list_delete(),
        )])
        .unwrap();
        let scope = crate::TurnScope::new(
            TenantId::new("tenant").unwrap(),
            Some(AgentId::new("agent").unwrap()),
            None,
            ThreadId::new("thread").unwrap(),
        )
        .to_resource_scope();
        let filesystem = ScopedFilesystem::with_fixed_view(Arc::clone(backend), mounts);
        FilesystemExternalToolCatalog::new(Arc::new(filesystem), scope)
    }

    async fn stored(catalog: &FilesystemExternalToolCatalog<InMemoryBackend>) -> usize {
        let dir = ScopedPath::new("/turns/external-calls").unwrap();
        match catalog
            .filesystem
            .list_dir(&catalog.owner_scope, &dir)
            .await
        {
            Ok(entries) => entries.len(),
            Err(ironclaw_filesystem::FilesystemError::NotFound { .. }) => 0,
            Err(error) => panic!("listing failed: {error}"),
        }
    }

    /// The person is asked, the app is updated, and they answer.
    #[tokio::test]
    async fn a_parked_call_is_answered_after_a_restart() {
        let backend = Arc::new(InMemoryBackend::new());
        let run = TurnRunId::new();
        let before = catalog(&backend);
        let spec = ExternalToolSpec::new("lookup", "Look it up", json!({"type": "object"}));
        before.register(run, vec![spec.unwrap()]).await.unwrap();
        assert_eq!(stored(&before).await, 0, "offering tools writes nothing");
        let call = PendingExternalCall::new("call-1", "ask_user", json!({"questions": []}));
        before
            .bind_call(run, "input-1".into(), "call-1".into())
            .await
            .unwrap();
        before.record_pending_call(run, call.clone()).await.unwrap();
        drop(before);

        let after = catalog(&backend);
        assert_eq!(after.pending_calls(run).await.unwrap(), vec![call]);
        let names = |specs: Vec<ExternalToolSpec>| {
            specs
                .iter()
                .map(|s| s.name().to_string())
                .collect::<Vec<_>>()
        };
        assert_eq!(names(after.specs(run).await.unwrap()), ["lookup"]);
        after
            .submit_output_for_pending_call(run, "call-1".into(), json!("blue"))
            .await
            .unwrap();
        assert_eq!(
            after
                .submit_output_for_pending_call(run, "call-1".into(), json!("red"))
                .await,
            Err(ExternalToolCatalogError::OutputAlreadySubmitted)
        );
        drop(after);

        // And again, between the answer and the run picking it up.
        let resumed = catalog(&backend);
        resumed.specs(run).await.unwrap();
        let output = resumed.output_for_input_ref(run, "input-1").await;
        assert_eq!(output.unwrap(), Some(json!("blue")));
        resumed
            .complete_call_for_input_ref(run, "input-1")
            .await
            .unwrap();
        assert!(resumed.pending_calls(run).await.unwrap().is_empty());
        assert_eq!(stored(&resumed).await, 0, "a resolved call leaves nothing");
        assert_eq!(
            names(resumed.specs(run).await.unwrap()),
            ["lookup"],
            "the run goes on with its tools"
        );
    }

    #[tokio::test]
    async fn an_answer_to_nothing_is_refused_and_leaves_nothing() {
        let backend = Arc::new(InMemoryBackend::new());
        let catalog = catalog(&backend);
        let run = TurnRunId::new();
        let refused = catalog
            .submit_output_for_pending_call(run, "call-1".into(), json!("late"))
            .await;
        assert_eq!(refused, Err(ExternalToolCatalogError::CallNotPending));
        let call = PendingExternalCall::new("call-1", "ask_user", json!({}));
        catalog.record_pending_call(run, call).await.unwrap();
        assert_eq!(stored(&catalog).await, 1);
        catalog.clear(run).await.unwrap();
        assert_eq!(stored(&catalog).await, 0);
    }
}
