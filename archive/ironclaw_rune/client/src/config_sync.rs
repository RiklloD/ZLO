//! Configuration sync between two of the person's computers, carried by
//! this client over the connections the app already holds, so neither
//! backend gets a credential that can read the other.
//!
//! Both computers are written: the app on each computer carries between
//! its own backend and the others, and either may be running a pass at the
//! same moment. Each backend keeps when every item last changed, and every
//! domain settles a difference the same way on both sides (the later
//! change wins), so a pass is idempotent and two carriers do not fight.
//!
//! The pass itself ([`sync_once`]) is
//! `ironclaw_product_contracts::config_sync_engine`, the same one a backend
//! runs to its peers: this module gives it the app's two connections as
//! ends. Unchanged domains cost two small reads and nothing else.
//!
//! The backend decides what a domain holds and how it merges
//! (`ironclaw_assistant::config_sync`). A backend that predates the routes
//! answers 404 ([`SyncOutcome::Unsupported`]).

use std::collections::BTreeSet;
use std::sync::atomic::AtomicBool;

use async_trait::async_trait;
pub use ironclaw_product_contracts::config_sync::{ConfigSyncDomain, SyncPrimary};
use ironclaw_product_contracts::config_sync_engine::{
    PassError, PassOptions, SyncEnd, primary_request, sync_pair,
};
pub use ironclaw_product_contracts::config_sync_engine::{
    Side, SyncManifest as Manifest, SyncMemo, SyncReport, differing,
};
use serde_json::Value;

use crate::api::{Client, V2};
use crate::error::ClientError;

/// How one pass ended.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SyncOutcome {
    /// Nothing had to move.
    UpToDate,
    /// What the passes over the differing domains did.
    Applied(SyncReport),
    /// That backend is older than configuration sync.
    Unsupported(Side),
}

fn manifest_path(fresh: bool) -> String {
    let query = if fresh { "?fresh=true" } else { "" };
    format!("{V2}/operator/config-sync/manifest{query}")
}

impl Client {
    /// `fresh`: the backend reads every domain again instead of answering
    /// from a recent index (an older backend ignores it).
    pub async fn config_sync_manifest(&self, fresh: bool) -> Result<Manifest, ClientError> {
        Manifest::parse(self.get(&manifest_path(fresh)).await?)
            .map_err(|e| ClientError::Decode(e.to_string()))
    }

    /// Name the main computer on this backend (`here`: its own environment
    /// id, from its manifest). Kept when chosen later than the one it
    /// holds; the next passes hand it to every other computer.
    pub async fn config_sync_choose_main(
        &self,
        here: &str,
        primary: &SyncPrimary,
    ) -> Result<(), ClientError> {
        let reply: Value = self
            .post(
                &format!("{V2}/operator/config-sync/apply"),
                &primary_request(here, primary),
            )
            .await?;
        if reply.get("outcome").and_then(Value::as_str) == Some("rejected") {
            let reason = reply.get("reason").and_then(Value::as_str).unwrap_or("");
            return Err(ClientError::Config(format!(
                "the main computer was not changed: {reason}"
            )));
        }
        Ok(())
    }
}

/// One backend, over the connection the app holds to it.
struct ClientEnd<'a>(&'a Client);

#[async_trait]
impl SyncEnd for ClientEnd<'_> {
    type Error = ClientError;

    async fn manifest(&self, fresh: bool) -> Result<Value, ClientError> {
        self.0.get(&manifest_path(fresh)).await
    }
    async fn export(&self, request: &Value) -> Result<Value, ClientError> {
        self.0
            .post(&format!("{V2}/operator/config-sync/export"), request)
            .await
    }
    async fn apply(&self, request: &Value) -> Result<Value, ClientError> {
        self.0
            .post(&format!("{V2}/operator/config-sync/apply"), request)
            .await
    }
}

/// A pass's end, as the app reads it. `kept`: the memo the pass was given,
/// handed back when a backend turned out to predate the routes.
fn ended(
    pass: Result<(Option<SyncReport>, SyncMemo), PassError<ClientError>>,
    kept: SyncMemo,
) -> Result<(SyncOutcome, SyncMemo), ClientError> {
    match pass {
        Ok((None, memo)) => Ok((SyncOutcome::UpToDate, memo)),
        Ok((Some(report), memo)) => Ok((SyncOutcome::Applied(report), memo)),
        Err(PassError::Manifest(side, e)) if e.is_not_found() => {
            Ok((SyncOutcome::Unsupported(side), kept))
        }
        Err(e) => Err(e.into_end(ClientError::Config)),
    }
}

/// One pass between `source` (the app's own backend) and `target`, both
/// ways. Returns the memo to pass next time. `stop`: set to make the pass
/// send nothing further (its computer's sync was switched off, or its
/// connection went). `fresh`: both manifests are read afresh (a pass asked
/// for by hand never sees a stale "Up to date").
pub async fn sync_once(
    source: &Client,
    target: &Client,
    excluded: &BTreeSet<ConfigSyncDomain>,
    memo: SyncMemo,
    stop: &AtomicBool,
    fresh: bool,
) -> Result<(SyncOutcome, SyncMemo), ClientError> {
    let options = PassOptions {
        excluded: Some(excluded),
        stop: Some(stop),
        fresh,
    };
    let pass = sync_pair(
        &ClientEnd(source),
        &ClientEnd(target),
        memo.clone(),
        options,
    )
    .await;
    ended(pass, memo)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn not_found() -> ClientError {
        ClientError::Api {
            status: 404,
            message: "not found".into(),
            body: Box::default(),
        }
    }

    #[test]
    fn a_backend_without_the_routes_is_unsupported_and_the_memo_is_kept() {
        let kept = SyncMemo::from([(ConfigSyncDomain::Config, ("a".into(), "b".into()))]);
        for side in [Side::Source, Side::Target] {
            let pass = Err(PassError::Manifest(side, not_found()));
            assert_eq!(
                ended(pass, kept.clone()).expect("unsupported"),
                (SyncOutcome::Unsupported(side), kept.clone())
            );
        }
        // A 404 after the manifests were read is a failure, not an old build.
        let error = ended(Err(PassError::End(not_found())), kept.clone()).expect_err("failed");
        assert!(error.is_not_found());
        // Any other manifest failure is the end's own error.
        let down = PassError::Manifest(Side::Target, ClientError::Decode("cut".into()));
        assert!(matches!(
            ended(Err(down), kept.clone()),
            Err(ClientError::Decode(_))
        ));
    }

    #[test]
    fn a_pass_ends_up_to_date_applied_or_with_what_stopped_it() {
        let memo = SyncMemo::new();
        assert_eq!(
            ended(Ok((None, memo.clone())), memo.clone()).expect("up to date"),
            (SyncOutcome::UpToDate, memo.clone())
        );
        let report = SyncReport {
            applied: vec![ConfigSyncDomain::Prompts],
            ..SyncReport::default()
        };
        assert_eq!(
            ended(Ok((Some(report.clone()), memo.clone())), memo.clone()).expect("applied"),
            (SyncOutcome::Applied(report), memo.clone())
        );
        let stopped = ended(Err(PassError::Stopped), memo.clone()).expect_err("stopped");
        assert!(stopped.to_string().contains("stopped"), "{stopped}");
        let refused = PassError::Protocol("configuration apply refused (x): too new".into());
        let refused = ended(Err(refused), memo).expect_err("refused");
        assert!(refused.to_string().contains("too new"), "{refused}");
    }
}
