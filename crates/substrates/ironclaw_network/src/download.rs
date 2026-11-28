//! A host-owned file download: one `GET` through the policy-checked egress,
//! allowed only to `https` on the given hosts with private addresses denied.
//! The egress itself follows redirects (each hop re-authorized against the
//! same policy, no header carried along), so a release asset handed to its
//! storage host arrives here as one answer.

use ironclaw_host_api::action::{
    NetworkMethod, NetworkPolicy, NetworkScheme, NetworkTargetPattern,
};
use ironclaw_host_api::resource::ResourceScope;
use thiserror::Error;

use crate::egress::NetworkHttpEgress;
use crate::error::NetworkHttpError;
use crate::types::NetworkHttpRequest;

#[derive(Debug, Error)]
pub enum HttpsDownloadError {
    #[error(transparent)]
    Egress(#[from] NetworkHttpError),
    #[error("the server answered {status}")]
    Status { status: u16 },
}

/// Download `url` as the host (system scope): reachable only over `https` on
/// `hosts`, at most `max_bytes`, within `timeout_ms`. Anything but a final
/// 200 is an error.
pub async fn https_download<E: NetworkHttpEgress + ?Sized>(
    egress: &E,
    url: &str,
    hosts: &[&str],
    max_bytes: u64,
    timeout_ms: u32,
) -> Result<Vec<u8>, HttpsDownloadError> {
    let request = NetworkHttpRequest {
        scope: ResourceScope::system(),
        method: NetworkMethod::Get,
        url: url.to_string(),
        headers: Vec::new(),
        body: Vec::new(),
        policy: NetworkPolicy {
            allowed_targets: hosts
                .iter()
                .map(|host| NetworkTargetPattern {
                    scheme: Some(NetworkScheme::Https),
                    host_pattern: (*host).to_string(),
                    port: None,
                })
                .collect(),
            deny_private_ip_ranges: true,
            max_egress_bytes: None,
        },
        response_body_limit: Some(max_bytes),
        timeout_ms: Some(timeout_ms),
    };
    let response = egress.execute(request).await?;
    match response.status {
        200 => Ok(response.body),
        status => Err(HttpsDownloadError::Status { status }),
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use async_trait::async_trait;

    use super::*;
    use crate::types::{NetworkHttpResponse, NetworkUsage};

    /// Answers with `status` and records the request it was sent.
    struct Once {
        status: u16,
        seen: Mutex<Vec<NetworkHttpRequest>>,
    }

    #[async_trait]
    impl NetworkHttpEgress for Once {
        async fn execute(
            &self,
            request: NetworkHttpRequest,
        ) -> Result<NetworkHttpResponse, NetworkHttpError> {
            self.seen.lock().unwrap().push(request);
            Ok(NetworkHttpResponse {
                status: self.status,
                headers: Vec::new(),
                body: b"body".to_vec(),
                usage: NetworkUsage::default(),
            })
        }
    }

    #[tokio::test]
    async fn a_download_is_an_https_get_inside_its_hosts_and_needs_a_200() {
        let egress = Once {
            status: 200,
            seen: Mutex::new(Vec::new()),
        };
        let hosts = ["releases.example.com", "storage.example.com"];
        let body = https_download(&egress, "https://releases.example.com/e.zip", &hosts, 99, 7)
            .await
            .unwrap();
        assert_eq!(body, b"body");
        let request = egress.seen.lock().unwrap().remove(0);
        assert_eq!(request.method, NetworkMethod::Get);
        let system = ResourceScope::system();
        assert_eq!(request.scope.tenant_id, system.tenant_id);
        assert_eq!(request.scope.user_id, system.user_id);
        assert!(request.headers.is_empty() && request.body.is_empty());
        assert_eq!(request.response_body_limit, Some(99));
        assert_eq!(request.timeout_ms, Some(7));
        assert!(request.policy.deny_private_ip_ranges);
        let allowed: Vec<_> = request
            .policy
            .allowed_targets
            .iter()
            .map(|t| (t.scheme, t.host_pattern.as_str()))
            .collect();
        assert_eq!(
            allowed,
            [
                (Some(NetworkScheme::Https), "releases.example.com"),
                (Some(NetworkScheme::Https), "storage.example.com"),
            ]
        );

        let missing = Once {
            status: 404,
            seen: Mutex::new(Vec::new()),
        };
        assert!(matches!(
            https_download(
                &missing,
                "https://releases.example.com/e.zip",
                &hosts,
                99,
                7
            )
            .await,
            Err(HttpsDownloadError::Status { status: 404 })
        ));
    }
}
