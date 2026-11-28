//! A `GET` that follows redirects without loosening the boundary. The
//! transport never follows one; a host-owned fetch whose server answers with
//! a redirect (a release asset handed to its storage host) follows it here,
//! one hop at a time, each hop a fresh request through the same egress with
//! the same policy, body limit and timeout. Only `https` targets are
//! followed, and at most `max_redirects` of them.

use ironclaw_host_api::action::{
    NetworkMethod, NetworkPolicy, NetworkScheme, NetworkTargetPattern,
};
use ironclaw_host_api::resource::ResourceScope;
use thiserror::Error;

use crate::egress::NetworkHttpEgress;
use crate::error::NetworkHttpError;
use crate::types::{NetworkHttpRequest, NetworkHttpResponse};

#[derive(Debug, Error)]
pub enum RedirectGetError {
    #[error("only GET requests follow redirects")]
    NotGet,
    #[error(transparent)]
    Egress(#[from] NetworkHttpError),
    #[error("a redirect without a usable Location")]
    InvalidLocation,
    #[error("a redirect away from https")]
    NotHttps,
    #[error("more than {max} redirects")]
    TooManyRedirects { max: usize },
    #[error("the server answered {status}")]
    Status { status: u16 },
}

/// Download one file as the host (system scope): a `GET` to `url` allowed
/// only to `https` on `hosts`, private addresses denied, the answer at most
/// `max_bytes`, following up to `max_redirects` redirects inside `hosts`.
/// Anything but a final 200 is an error.
pub async fn https_download<E: NetworkHttpEgress + ?Sized>(
    egress: &E,
    url: &str,
    hosts: &[&str],
    max_bytes: u64,
    timeout_ms: u32,
    max_redirects: usize,
) -> Result<Vec<u8>, RedirectGetError> {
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
    let response = get_following_redirects(egress, request, max_redirects).await?;
    match response.status {
        200 => Ok(response.body),
        status => Err(RedirectGetError::Status { status }),
    }
}

fn is_redirect(status: u16) -> bool {
    matches!(status, 301 | 302 | 303 | 307 | 308)
}

/// Send `request` (a `GET`) and follow up to `max_redirects` redirects. The
/// answer is the first non-redirect response, whatever its status.
pub async fn get_following_redirects<E: NetworkHttpEgress + ?Sized>(
    egress: &E,
    request: NetworkHttpRequest,
    max_redirects: usize,
) -> Result<NetworkHttpResponse, RedirectGetError> {
    if request.method != NetworkMethod::Get {
        return Err(RedirectGetError::NotGet);
    }
    let mut hop = request;
    for _ in 0..=max_redirects {
        let response = egress.execute(hop.clone()).await?;
        if !is_redirect(response.status) {
            return Ok(response);
        }
        let location = response
            .headers
            .iter()
            .find(|(name, _)| name.eq_ignore_ascii_case("location"))
            .map(|(_, value)| value.as_str())
            .ok_or(RedirectGetError::InvalidLocation)?;
        let next = url::Url::parse(&hop.url)
            .and_then(|base| base.join(location))
            .map_err(|_parse_error| RedirectGetError::InvalidLocation)?;
        if next.scheme() != "https" {
            return Err(RedirectGetError::NotHttps);
        }
        hop.url = next.into();
    }
    Err(RedirectGetError::TooManyRedirects { max: max_redirects })
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use async_trait::async_trait;

    use ironclaw_host_api::action::{NetworkPolicy, NetworkScheme, NetworkTargetPattern};
    use ironclaw_host_api::resource::ResourceScope;

    use super::*;
    use crate::types::NetworkUsage;

    /// One scripted answer: status and headers.
    type Answer = (u16, Vec<(String, String)>);

    /// Answers in order and records every request it was sent.
    struct Script {
        answers: Mutex<Vec<Answer>>,
        seen: Mutex<Vec<NetworkHttpRequest>>,
    }

    #[async_trait]
    impl NetworkHttpEgress for Script {
        async fn execute(
            &self,
            request: NetworkHttpRequest,
        ) -> Result<NetworkHttpResponse, NetworkHttpError> {
            self.seen.lock().unwrap().push(request);
            let (status, headers) = self.answers.lock().unwrap().remove(0);
            Ok(NetworkHttpResponse {
                status,
                headers,
                body: b"body".to_vec(),
                usage: NetworkUsage::default(),
            })
        }
    }

    fn script(answers: Vec<Answer>) -> Script {
        Script {
            answers: Mutex::new(answers),
            seen: Mutex::new(Vec::new()),
        }
    }

    fn redirect(to: &str) -> Answer {
        (302, vec![("Location".to_string(), to.to_string())])
    }

    fn get(url: &str) -> NetworkHttpRequest {
        NetworkHttpRequest {
            scope: ResourceScope::system(),
            method: NetworkMethod::Get,
            url: url.to_string(),
            headers: vec![("accept".to_string(), "*/*".to_string())],
            body: Vec::new(),
            policy: NetworkPolicy {
                allowed_targets: vec![NetworkTargetPattern {
                    scheme: Some(NetworkScheme::Https),
                    host_pattern: "a.example.com".to_string(),
                    port: None,
                }],
                deny_private_ip_ranges: true,
                max_egress_bytes: None,
            },
            response_body_limit: Some(1234),
            timeout_ms: Some(5_000),
        }
    }

    #[tokio::test]
    async fn each_hop_is_a_fresh_request_under_the_same_policy() {
        let egress = script(vec![
            redirect("https://b.example.com/x?sig=1"),
            redirect("/y"),
            (200, Vec::new()),
        ]);
        let response = get_following_redirects(&egress, get("https://a.example.com/asset"), 4)
            .await
            .unwrap();
        assert_eq!(response.status, 200);
        let seen = egress.seen.lock().unwrap();
        let urls: Vec<&str> = seen.iter().map(|r| r.url.as_str()).collect();
        assert_eq!(
            urls,
            [
                "https://a.example.com/asset",
                "https://b.example.com/x?sig=1",
                "https://b.example.com/y",
            ]
        );
        let first = get("https://a.example.com/asset");
        for hop in seen.iter() {
            assert_eq!(hop.policy, first.policy);
            assert_eq!(hop.response_body_limit, Some(1234));
            assert_eq!(hop.timeout_ms, Some(5_000));
            assert_eq!(hop.headers, first.headers);
        }
    }

    #[tokio::test]
    async fn refuses_plain_http_loops_bad_locations_and_non_get() {
        let insecure = script(vec![redirect("http://a.example.com/x")]);
        assert!(matches!(
            get_following_redirects(&insecure, get("https://a.example.com/"), 4).await,
            Err(RedirectGetError::NotHttps)
        ));

        let looping = script((0..3).map(|_| redirect("https://a.example.com/")).collect());
        assert!(matches!(
            get_following_redirects(&looping, get("https://a.example.com/"), 2).await,
            Err(RedirectGetError::TooManyRedirects { max: 2 })
        ));
        assert_eq!(looping.seen.lock().unwrap().len(), 3);

        let nowhere = script(vec![(302, Vec::new())]);
        assert!(matches!(
            get_following_redirects(&nowhere, get("https://a.example.com/"), 4).await,
            Err(RedirectGetError::InvalidLocation)
        ));

        let mut post = get("https://a.example.com/");
        post.method = NetworkMethod::Post;
        let unused = script(Vec::new());
        assert!(matches!(
            get_following_redirects(&unused, post, 4).await,
            Err(RedirectGetError::NotGet)
        ));
        assert!(unused.seen.lock().unwrap().is_empty());

        // A non-redirect error status is the caller's to read.
        let missing = script(vec![(404, Vec::new())]);
        let response = get_following_redirects(&missing, get("https://a.example.com/"), 4)
            .await
            .unwrap();
        assert_eq!(response.status, 404);
    }

    #[tokio::test]
    async fn a_download_is_an_https_get_inside_its_hosts_and_needs_a_200() {
        let egress = script(vec![
            redirect("https://storage.example.com/x"),
            (200, Vec::new()),
        ]);
        let hosts = ["releases.example.com", "storage.example.com"];
        let body = https_download(
            &egress,
            "https://releases.example.com/e.zip",
            &hosts,
            99,
            7,
            4,
        )
        .await
        .unwrap();
        assert_eq!(body, b"body");
        for hop in egress.seen.lock().unwrap().iter() {
            assert_eq!(hop.method, NetworkMethod::Get);
            let system = ResourceScope::system();
            assert_eq!(hop.scope.tenant_id, system.tenant_id);
            assert_eq!(hop.scope.user_id, system.user_id);
            assert_eq!(hop.response_body_limit, Some(99));
            assert_eq!(hop.timeout_ms, Some(7));
            assert!(hop.policy.deny_private_ip_ranges);
            let allowed: Vec<_> = hop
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
        }

        let missing = script(vec![(404, Vec::new())]);
        assert!(matches!(
            https_download(
                &missing,
                "https://releases.example.com/e.zip",
                &hosts,
                99,
                7,
                4
            )
            .await,
            Err(RedirectGetError::Status { status: 404 })
        ));
    }
}
