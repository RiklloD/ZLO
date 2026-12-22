//! In-memory fakes for the product tier's ports, used by contract tests and
//! downstream consumer tests.
//!
//! The extension-tier half of the original module (egress transport, delivery
//! sink) moved with its ports to
//! `ironclaw_extension_contracts::test_support::fakes`; a fake belongs beside
//! the port it implements.

use std::collections::BTreeMap;
use std::sync::Mutex;

use async_trait::async_trait;
use ironclaw_host_api::ids::SecretHandle;
use secrecy::{ExposeSecret, SecretString};

use crate::operator_secrets::{OperatorSecretValueStore, OperatorSecretValueStoreError};

/// In-memory [`OperatorSecretValueStore`] for consumers that need a working
/// store without a secret substrate.
///
/// It is deliberately *not* a stand-in for the production adapter's substrate
/// behaviour: the lease protocol, the crypto and the backend error mapping all
/// live behind the port and are pinned where they are implemented
/// (`ironclaw_composition::operator_secret_store`). What this fake is
/// for is driving a caller's own policy and fail-closed paths — including the
/// failing case, which a real store can only be pushed into with an injected
/// backend fault.
pub struct FakeOperatorSecretValueStore {
    values: Mutex<BTreeMap<String, String>>,
    calls: Mutex<BTreeMap<&'static str, usize>>,
    failing_ops: Vec<OperatorSecretValueOp>,
    reason: &'static str,
}

/// Which [`OperatorSecretValueStore`] operation a
/// [`FakeOperatorSecretValueStore`] should fail.
///
/// Per-operation rather than all-or-nothing because the fail-closed paths worth
/// testing are per-operation: "provider delete must not report success when the
/// key delete fails" needs `put` and `contains` to keep working.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum OperatorSecretValueOp {
    Put,
    Contains,
    Handles,
    Read,
    Delete,
}

impl OperatorSecretValueOp {
    fn as_str(self) -> &'static str {
        match self {
            Self::Put => "put",
            Self::Contains => "contains",
            Self::Handles => "handles",
            Self::Read => "read",
            Self::Delete => "delete",
        }
    }
}

impl FakeOperatorSecretValueStore {
    /// A working store.
    pub fn new() -> Self {
        Self {
            values: Mutex::new(BTreeMap::new()),
            calls: Mutex::new(BTreeMap::new()),
            failing_ops: Vec::new(),
            reason: "BackendUnavailable",
        }
    }

    /// A store whose every operation fails with `reason`.
    ///
    /// For a caller's fail-closed paths: the production adapter reports the
    /// substrate's `stable_reason`, so `reason` should be one of those strings
    /// (`"BackendUnavailable"`, `"MissingCredential"`, …) rather than free text.
    pub fn failing(reason: &'static str) -> Self {
        Self {
            values: Mutex::new(BTreeMap::new()),
            calls: Mutex::new(BTreeMap::new()),
            failing_ops: vec![
                OperatorSecretValueOp::Put,
                OperatorSecretValueOp::Contains,
                OperatorSecretValueOp::Handles,
                OperatorSecretValueOp::Read,
                OperatorSecretValueOp::Delete,
            ],
            reason,
        }
    }

    /// A store where only `ops` fail, with `reason`; everything else works.
    pub fn failing_on(
        ops: impl IntoIterator<Item = OperatorSecretValueOp>,
        reason: &'static str,
    ) -> Self {
        Self {
            values: Mutex::new(BTreeMap::new()),
            calls: Mutex::new(BTreeMap::new()),
            failing_ops: ops.into_iter().collect(),
            reason,
        }
    }

    /// How many times `op` has been called.
    ///
    /// Lets a caller assert *how* it reads the store — one batched
    /// [`OperatorSecretValueStore::handles`] versus N per-handle
    /// [`OperatorSecretValueStore::contains`] probes — at the port rather than
    /// by counting a substrate's filesystem operations.
    pub fn call_count(&self, op: OperatorSecretValueOp) -> usize {
        self.calls
            .lock()
            .expect("fake state lock poisoned") // safety: test-support fake state; poisoned mutex means another test already panicked;
            .get(op.as_str())
            .copied()
            .unwrap_or(0)
    }

    fn guard(&self, op: OperatorSecretValueOp) -> Result<(), OperatorSecretValueStoreError> {
        *self
            .calls
            .lock()
            .expect("fake state lock poisoned") // safety: test-support fake state; poisoned mutex means another test already panicked;
            .entry(op.as_str())
            .or_insert(0) += 1;
        if self.failing_ops.contains(&op) {
            return Err(OperatorSecretValueStoreError::new(self.reason));
        }
        Ok(())
    }

    fn values(&self) -> std::sync::MutexGuard<'_, BTreeMap<String, String>> {
        self.values.lock().expect("fake state lock poisoned") // safety: test-support fake state; poisoned mutex means another test already panicked;
    }
}

impl Default for FakeOperatorSecretValueStore {
    fn default() -> Self {
        Self::new()
    }
}

#[async_trait]
impl OperatorSecretValueStore for FakeOperatorSecretValueStore {
    async fn put(
        &self,
        handle: &SecretHandle,
        value: SecretString,
    ) -> Result<(), OperatorSecretValueStoreError> {
        self.guard(OperatorSecretValueOp::Put)?;
        self.values().insert(
            handle.as_str().to_string(),
            value.expose_secret().to_string(),
        );
        Ok(())
    }

    async fn contains(&self, handle: &SecretHandle) -> Result<bool, OperatorSecretValueStoreError> {
        self.guard(OperatorSecretValueOp::Contains)?;
        Ok(self.values().contains_key(handle.as_str()))
    }

    async fn handles(&self) -> Result<Vec<SecretHandle>, OperatorSecretValueStoreError> {
        self.guard(OperatorSecretValueOp::Handles)?;
        self.values()
            .keys()
            .map(|handle| {
                SecretHandle::new(handle.clone())
                    .map_err(|_| OperatorSecretValueStoreError::new("MissingCredential"))
            })
            .collect()
    }

    async fn read(
        &self,
        handle: &SecretHandle,
    ) -> Result<Option<SecretString>, OperatorSecretValueStoreError> {
        self.guard(OperatorSecretValueOp::Read)?;
        Ok(self
            .values()
            .get(handle.as_str())
            .map(|value| SecretString::from(value.clone())))
    }

    async fn delete(&self, handle: &SecretHandle) -> Result<bool, OperatorSecretValueStoreError> {
        self.guard(OperatorSecretValueOp::Delete)?;
        Ok(self.values().remove(handle.as_str()).is_some())
    }
}
