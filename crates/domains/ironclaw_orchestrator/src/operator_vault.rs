//! [`SecretVault`] over the host's encrypted operator secret store.
//!
//! Answered `delivery: ref` secrets are kept under a one-use handle: `take`
//! reads and deletes, so a `secretRef` is spent once. The store is the
//! product-contracts port (`OperatorSecretValueStore`); composition supplies
//! its substrate-backed implementation and, where one exists on this machine,
//! a secret-reference reader (1Password).

use std::path::PathBuf;
use std::sync::Arc;

use async_trait::async_trait;
use ironclaw_host_api::ids::SecretHandle;
use ironclaw_product_contracts::operator_secrets::OperatorSecretValueStore;
use ironclaw_product_contracts::peer::SecretReferenceReader;
use secrecy::SecretString;

use crate::agent_requests::SecretVault;

/// [`SecretVault`] over the encrypted operator secret store.
pub struct OperatorSecretVault {
    store: Arc<dyn OperatorSecretValueStore>,
    reader: Option<Arc<dyn SecretReferenceReader>>,
    files_dir: PathBuf,
}

impl OperatorSecretVault {
    /// `files_dir` is the owner-only folder for `delivery: file` secrets.
    pub fn new(
        store: Arc<dyn OperatorSecretValueStore>,
        reader: Option<Arc<dyn SecretReferenceReader>>,
        files_dir: PathBuf,
    ) -> Self {
        Self {
            store,
            reader,
            files_dir,
        }
    }
}

fn handle(raw: &str) -> Result<SecretHandle, String> {
    SecretHandle::new(raw).map_err(|e| format!("invalid secret handle: {e}"))
}

#[async_trait]
impl SecretVault for OperatorSecretVault {
    async fn put(&self, name: &str, value: SecretString) -> Result<(), String> {
        self.store
            .put(&handle(name)?, value)
            .await
            .map_err(|e| e.stable_reason().to_string())
    }

    async fn take(&self, name: &str) -> Result<Option<SecretString>, String> {
        let handle = handle(name)?;
        let value = self
            .store
            .read(&handle)
            .await
            .map_err(|e| e.stable_reason().to_string())?;
        if value.is_some() {
            self.store
                .delete(&handle)
                .await
                .map_err(|e| e.stable_reason().to_string())?;
        }
        Ok(value)
    }

    fn reference_reader(&self) -> Option<Arc<dyn SecretReferenceReader>> {
        self.reader.as_ref().map(Arc::clone)
    }

    fn files_dir(&self) -> PathBuf {
        self.files_dir.clone()
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::sync::Mutex;

    use ironclaw_product_contracts::operator_secrets::OperatorSecretValueStoreError;
    use secrecy::ExposeSecret;

    use super::*;

    #[derive(Default)]
    struct MemoryStore(Mutex<HashMap<String, String>>);

    #[async_trait]
    impl OperatorSecretValueStore for MemoryStore {
        async fn put(
            &self,
            handle: &SecretHandle,
            value: SecretString,
        ) -> Result<(), OperatorSecretValueStoreError> {
            self.0.lock().expect("store lock").insert(
                handle.as_str().to_string(),
                value.expose_secret().to_string(),
            );
            Ok(())
        }

        async fn contains(
            &self,
            handle: &SecretHandle,
        ) -> Result<bool, OperatorSecretValueStoreError> {
            Ok(self
                .0
                .lock()
                .expect("store lock")
                .contains_key(handle.as_str()))
        }

        async fn handles(&self) -> Result<Vec<SecretHandle>, OperatorSecretValueStoreError> {
            Ok(Vec::new())
        }

        async fn read(
            &self,
            handle: &SecretHandle,
        ) -> Result<Option<SecretString>, OperatorSecretValueStoreError> {
            Ok(self
                .0
                .lock()
                .expect("store lock")
                .get(handle.as_str())
                .map(|value| SecretString::from(value.clone())))
        }

        async fn delete(
            &self,
            handle: &SecretHandle,
        ) -> Result<bool, OperatorSecretValueStoreError> {
            Ok(self
                .0
                .lock()
                .expect("store lock")
                .remove(handle.as_str())
                .is_some())
        }
    }

    #[tokio::test]
    async fn take_spends_a_stored_secret_once() {
        let store = Arc::new(MemoryStore::default());
        let vault = OperatorSecretVault::new(store.clone(), None, PathBuf::from("files"));
        vault
            .put(
                "agent_request_secret_1",
                SecretString::from("value".to_string()),
            )
            .await
            .expect("put");

        let first = vault.take("agent_request_secret_1").await.expect("take");
        assert_eq!(
            first.map(|v| v.expose_secret().to_string()),
            Some("value".to_string())
        );
        assert!(store.0.lock().expect("store lock").is_empty());
        assert!(
            vault
                .take("agent_request_secret_1")
                .await
                .expect("take")
                .is_none()
        );
        assert!(vault.reference_reader().is_none());
        assert_eq!(vault.files_dir(), PathBuf::from("files"));
    }

    #[tokio::test]
    async fn invalid_handles_are_rejected_before_the_store() {
        let vault = OperatorSecretVault::new(
            Arc::new(MemoryStore::default()),
            None,
            PathBuf::from("files"),
        );
        let error = vault
            .put("../escape", SecretString::from("value".to_string()))
            .await
            .expect_err("invalid handle");
        assert!(error.starts_with("invalid secret handle"), "{error}");
    }
}
