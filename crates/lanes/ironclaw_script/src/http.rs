//! `http`: a script's requests, over the policy egress of `ironclaw_network`.
//!
//! Which hosts a script may reach is checked by the orchestrator against its
//! declared uses. Here the policy of each request allows its own host and no
//! other, so a redirect cannot lead anywhere else, and private and loopback
//! addresses stay refused.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use ironclaw_host_api::action::{
    NetworkMethod, NetworkPolicy, NetworkScheme, NetworkTargetPattern,
};
use ironclaw_host_api::resource::ResourceScope;
use ironclaw_host_api::script::{ScriptCallError, ScriptCaller, ScriptOps};
use ironclaw_network::{
    NetworkHttpEgress, NetworkHttpError, NetworkHttpRequest, NetworkHttpResponse,
    PolicyNetworkHttpEgress, ReqwestNetworkTransport, network_target_for_url,
};
use serde::Deserialize;
use serde_json::{Map, Value, json};

const TIMEOUT: Duration = Duration::from_secs(60);
const MAX_URL_BYTES: usize = 8 * 1024;
const MAX_HEADERS: usize = 64;
const MAX_HEADER_BYTES: usize = 16 * 1024;
const MAX_REQUEST_BODY_BYTES: usize = 2 * 1024 * 1024;
const MAX_RESPONSE_BODY_BYTES: u64 = 2 * 1024 * 1024;
/// Some services refuse a request that does not say what sent it.
const USER_AGENT: &str = "zlo-script";

/// The `http` operation of scripts.
pub struct HttpScriptOps {
    egress: Arc<dyn NetworkHttpEgress>,
}

impl HttpScriptOps {
    /// The hardened production egress.
    pub fn for_host() -> Self {
        Self {
            egress: Arc::new(PolicyNetworkHttpEgress::new(ReqwestNetworkTransport::new(
                TIMEOUT,
            ))),
        }
    }
}

#[derive(Deserialize)]
struct Request {
    #[serde(default)]
    method: Option<String>,
    url: String,
    #[serde(default)]
    headers: Option<Map<String, Value>>,
    #[serde(default)]
    body: Option<String>,
}

#[async_trait]
impl ScriptOps for HttpScriptOps {
    fn id(&self) -> &'static str {
        "http"
    }

    fn handles(&self, op: &str) -> bool {
        op == "http"
    }

    async fn call(
        &self,
        _caller: &ScriptCaller,
        op: &str,
        args: Value,
    ) -> Result<Value, ScriptCallError> {
        if op != "http" {
            return Err(ScriptCallError::unavailable(format!(
                "`{op}` is not available here"
            )));
        }
        let request: Request = serde_json::from_value(args)
            .map_err(|error| ScriptCallError::invalid(format!("http: {error}")))?;
        let response = self
            .egress
            .execute(network_request(request)?)
            .await
            .map_err(call_error)?;
        Ok(answer(response))
    }
}

fn network_request(request: Request) -> Result<NetworkHttpRequest, ScriptCallError> {
    let method = method(request.method.as_deref().unwrap_or("GET"))?;
    if request.url.len() > MAX_URL_BYTES {
        return Err(ScriptCallError::invalid(format!(
            "the address has more than {MAX_URL_BYTES} bytes"
        )));
    }
    let target = network_target_for_url(&request.url).map_err(|error| {
        ScriptCallError::invalid(format!("the address cannot be used: {error}"))
    })?;
    // In a policy a `*` stands for other hosts; in an address it means none.
    if target.host.contains('*') {
        return Err(ScriptCallError::invalid(
            "the address has a `*` in its host",
        ));
    }
    let allowed = match target.scheme {
        NetworkScheme::Https => NetworkTargetPattern {
            scheme: Some(NetworkScheme::Https),
            host_pattern: target.host,
            port: target.port,
        },
        // Most plain addresses only redirect to the same host over HTTPS.
        NetworkScheme::Http => NetworkTargetPattern {
            scheme: None,
            host_pattern: target.host,
            port: None,
        },
    };
    let body = request.body.unwrap_or_default().into_bytes();
    if body.len() > MAX_REQUEST_BODY_BYTES {
        return Err(ScriptCallError::invalid(format!(
            "the body has {} bytes; {MAX_REQUEST_BODY_BYTES} is the most",
            body.len()
        )));
    }
    Ok(NetworkHttpRequest {
        scope: ResourceScope::system(),
        method,
        url: request.url,
        headers: headers(request.headers.unwrap_or_default())?,
        body,
        policy: NetworkPolicy {
            allowed_targets: vec![allowed],
            deny_private_ip_ranges: true,
            max_egress_bytes: None,
        },
        response_body_limit: Some(MAX_RESPONSE_BODY_BYTES),
        timeout_ms: u32::try_from(TIMEOUT.as_millis()).ok(), // silent-ok: `None` is the transport's own timeout, which is the same
    })
}

fn method(name: &str) -> Result<NetworkMethod, ScriptCallError> {
    Ok(match name.to_ascii_uppercase().as_str() {
        "GET" => NetworkMethod::Get,
        "POST" => NetworkMethod::Post,
        "PUT" => NetworkMethod::Put,
        "PATCH" => NetworkMethod::Patch,
        "DELETE" => NetworkMethod::Delete,
        "HEAD" => NetworkMethod::Head,
        _ => {
            return Err(ScriptCallError::invalid(
                "`method` is one of GET, POST, PUT, PATCH, DELETE, HEAD",
            ));
        }
    })
}

fn headers(given: Map<String, Value>) -> Result<Vec<(String, String)>, ScriptCallError> {
    if given.len() > MAX_HEADERS {
        return Err(ScriptCallError::invalid(format!(
            "a request takes {MAX_HEADERS} headers at most"
        )));
    }
    let mut headers = Vec::with_capacity(given.len() + 1);
    let mut size = 0usize;
    for (name, value) in given {
        let value = match value {
            Value::String(value) => value,
            Value::Number(_) | Value::Bool(_) => value.to_string(),
            Value::Null => continue,
            Value::Array(_) | Value::Object(_) => {
                return Err(ScriptCallError::invalid(format!(
                    "the header `{name}` must be a text"
                )));
            }
        };
        let name_ok = !name.is_empty()
            && name
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&byte));
        // A line break would start a header of its own.
        let value_ok = !value.chars().any(|c| c.is_control() && c != '\t');
        if !name_ok || !value_ok {
            return Err(ScriptCallError::invalid(format!(
                "the header `{}` cannot be sent",
                name.escape_debug()
            )));
        }
        if name.eq_ignore_ascii_case("host") {
            return Err(ScriptCallError::invalid(
                "the `host` header follows from the address and cannot be set",
            ));
        }
        size = size.saturating_add(name.len()).saturating_add(value.len());
        headers.push((name, value));
    }
    if size > MAX_HEADER_BYTES {
        return Err(ScriptCallError::invalid(format!(
            "the headers have {size} bytes; {MAX_HEADER_BYTES} is the most"
        )));
    }
    if !headers
        .iter()
        .any(|(name, _)| name.eq_ignore_ascii_case("user-agent"))
    {
        headers.push(("user-agent".to_string(), USER_AGENT.to_string()));
    }
    Ok(headers)
}

fn answer(response: NetworkHttpResponse) -> Value {
    let mut headers: BTreeMap<String, String> = BTreeMap::new();
    for (name, value) in response.headers {
        headers
            .entry(name.to_ascii_lowercase())
            .and_modify(|known| {
                known.push_str(", ");
                known.push_str(&value);
            })
            .or_insert(value);
    }
    json!({
        "status": response.status,
        "headers": headers,
        "body": String::from_utf8_lossy(&response.body),
    })
}

fn call_error(error: NetworkHttpError) -> ScriptCallError {
    tracing::debug!(%error, "a script's request failed");
    match error {
        NetworkHttpError::InvalidUrl { reason, .. } => {
            ScriptCallError::invalid(format!("the address cannot be used: {reason}"))
        }
        NetworkHttpError::PolicyDenied { .. } => ScriptCallError::new(
            "refused",
            "the request was refused: the address belongs to this computer or a private network, or it redirects to another host (request that host itself then)",
        ),
        NetworkHttpError::Dns { .. } => ScriptCallError::new(
            "unreachable",
            "the host's name could not be resolved to an address",
        ),
        NetworkHttpError::Transport { reason, .. } => ScriptCallError::new(
            "unreachable",
            format!("the request did not come through: {reason}"),
        ),
        NetworkHttpError::ResponseBodyLimit { limit, .. } => ScriptCallError::new(
            "reply_too_large",
            format!("the answer has more than {limit} bytes: ask for less"),
        ),
    }
}
