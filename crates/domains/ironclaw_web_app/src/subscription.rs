//! Push subscription record grammar and validation.
//!
//! A subscription is what the browser's `PushManager.subscribe()` returns:
//! an endpoint capability URL on a push service plus the client's P-256
//! public key (`p256dh`) and 16-byte auth secret (`auth`). The endpoint URL
//! is a bearer capability — anyone holding it can attempt (unreadable)
//! deliveries — so records never render it into errors or logs; only the
//! host is ever surfaced.

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use serde::{Deserialize, Serialize};

use crate::error::WebAppError;

/// Longest accepted endpoint URL. Real push-service endpoints run ~150-300
/// bytes; 1 KiB leaves headroom without accepting unbounded input.
pub const MAX_ENDPOINT_BYTES: usize = 1024;

/// Browsers enrolled per user. A user realistically holds a handful of
/// browser profiles; the cap bounds fan-out and storage.
pub const MAX_SUBSCRIPTIONS_PER_USER: usize = 16;

const MAX_USER_AGENT_BYTES: usize = 256;
/// Uncompressed P-256 point: 0x04 || x || y.
const P256_UNCOMPRESSED_POINT_LEN: usize = 65;
const AUTH_SECRET_LEN: usize = 16;

/// A validated push service endpoint URL.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(try_from = "String")]
pub struct PushEndpoint(String);

impl PushEndpoint {
    pub fn new(raw: impl Into<String>) -> Result<Self, WebAppError> {
        let raw = raw.into();
        Self::validate(&raw)?;
        Ok(Self(raw))
    }

    fn validate(raw: &str) -> Result<(), WebAppError> {
        if raw.len() > MAX_ENDPOINT_BYTES {
            return Err(WebAppError::InvalidSubscription {
                reason: format!("endpoint exceeds {MAX_ENDPOINT_BYTES} bytes"),
            });
        }
        let parsed = url::Url::parse(raw).map_err(|_| WebAppError::InvalidSubscription {
            reason: "endpoint is not a valid URL".to_string(),
        })?;
        if parsed.scheme() != "https" {
            return Err(WebAppError::InvalidSubscription {
                reason: "endpoint must use https".to_string(),
            });
        }
        if !parsed.username().is_empty() || parsed.password().is_some() {
            return Err(WebAppError::InvalidSubscription {
                reason: "endpoint must not carry userinfo".to_string(),
            });
        }
        if parsed.fragment().is_some() {
            return Err(WebAppError::InvalidSubscription {
                reason: "endpoint must not carry a fragment".to_string(),
            });
        }
        if parsed.port().is_some() {
            return Err(WebAppError::InvalidSubscription {
                reason: "endpoint must use the default https port".to_string(),
            });
        }
        if parsed.host_str().is_none() {
            return Err(WebAppError::InvalidSubscription {
                reason: "endpoint has no host".to_string(),
            });
        }
        Ok(())
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl TryFrom<String> for PushEndpoint {
    type Error = WebAppError;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        Self::new(value)
    }
}

/// Client keys from `PushSubscription.getKey()` — base64url (unpadded).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "UncheckedPushSubscriptionKeys")]
pub struct PushSubscriptionKeys {
    /// Uncompressed P-256 public key (65 bytes decoded), base64url.
    pub p256dh: String,
    /// 16-byte auth secret, base64url.
    pub auth: String,
}

#[derive(Debug, Clone, Deserialize)]
struct UncheckedPushSubscriptionKeys {
    p256dh: String,
    auth: String,
}

impl PushSubscriptionKeys {
    pub fn new(p256dh: impl Into<String>, auth: impl Into<String>) -> Result<Self, WebAppError> {
        let p256dh = p256dh.into();
        let auth = auth.into();
        let p256dh_bytes = decode_b64url_field("p256dh", &p256dh)?;
        if p256dh_bytes.len() != P256_UNCOMPRESSED_POINT_LEN || p256dh_bytes[0] != 0x04 {
            return Err(WebAppError::InvalidSubscription {
                reason: "p256dh must decode to a 65-byte uncompressed P-256 point".to_string(),
            });
        }
        let auth_bytes = decode_b64url_field("auth", &auth)?;
        if auth_bytes.len() != AUTH_SECRET_LEN {
            return Err(WebAppError::InvalidSubscription {
                reason: "auth must decode to 16 bytes".to_string(),
            });
        }
        Ok(Self { p256dh, auth })
    }

    pub fn p256dh_bytes(&self) -> Result<Vec<u8>, WebAppError> {
        decode_b64url_field("p256dh", &self.p256dh)
    }

    pub fn auth_bytes(&self) -> Result<Vec<u8>, WebAppError> {
        decode_b64url_field("auth", &self.auth)
    }
}

impl TryFrom<UncheckedPushSubscriptionKeys> for PushSubscriptionKeys {
    type Error = WebAppError;

    fn try_from(value: UncheckedPushSubscriptionKeys) -> Result<Self, Self::Error> {
        Self::new(value.p256dh, value.auth)
    }
}

fn decode_b64url_field(field: &str, value: &str) -> Result<Vec<u8>, WebAppError> {
    URL_SAFE_NO_PAD
        .decode(value.trim_end_matches('='))
        .map_err(|_| WebAppError::InvalidSubscription {
            reason: format!("{field} is not valid base64url"),
        })
}

/// One enrolled browser.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PushSubscriptionRecord {
    /// Stable id for the enrollment (uuid v4 string).
    pub subscription_id: String,
    pub endpoint: PushEndpoint,
    pub keys: PushSubscriptionKeys,
    /// Bounded, control-stripped browser description for the settings UI.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub user_agent: Option<String>,
    /// RFC 3339 UTC instant the browser enrolled.
    pub created_at: String,
}

impl PushSubscriptionRecord {
    pub fn new(
        endpoint: PushEndpoint,
        keys: PushSubscriptionKeys,
        user_agent: Option<String>,
        created_at: impl Into<String>,
    ) -> Self {
        Self {
            subscription_id: uuid::Uuid::new_v4().to_string(),
            endpoint,
            keys,
            user_agent: user_agent.map(sanitize_user_agent),
            created_at: created_at.into(),
        }
    }
}

fn sanitize_user_agent(raw: String) -> String {
    let cleaned: String = raw
        .chars()
        .filter(|character| !character.is_control())
        .collect();
    if cleaned.len() <= MAX_USER_AGENT_BYTES {
        return cleaned;
    }
    let mut cut = MAX_USER_AGENT_BYTES;
    while cut > 0 && !cleaned.is_char_boundary(cut) {
        cut -= 1;
    }
    cleaned[..cut].to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    pub(crate) fn sample_keys() -> PushSubscriptionKeys {
        // 65-byte uncompressed point (0x04 then 64 bytes) and 16-byte auth.
        let mut point = vec![0x04u8];
        point.extend_from_slice(&[0x11u8; 64]);
        PushSubscriptionKeys::new(
            URL_SAFE_NO_PAD.encode(point),
            URL_SAFE_NO_PAD.encode([0x22u8; 16]),
        )
        .expect("sample keys are valid")
    }

    #[test]
    fn endpoint_rejects_unsafe_shapes() {
        for raw in [
            "http://push.alpha.example/send/abc",
            "https://user:pw@push.alpha.example/send/abc",
            "https://push.alpha.example/send/abc#frag",
            "https://push.alpha.example:8443/send/abc",
            "not a url",
        ] {
            assert!(PushEndpoint::new(raw).is_err(), "{raw:?} must be rejected");
        }
        let long = format!(
            "https://push.alpha.example/send/{}",
            "a".repeat(MAX_ENDPOINT_BYTES)
        );
        assert!(PushEndpoint::new(long).is_err());
    }

    #[test]
    fn keys_validate_decoded_shapes() {
        assert!(PushSubscriptionKeys::new("!!!", "AAAAAAAAAAAAAAAAAAAAAA").is_err());
        // Wrong point length.
        assert!(
            PushSubscriptionKeys::new(URL_SAFE_NO_PAD.encode([0x04; 10]), "AAAAAAAAAAAAAAAAAAAAAA")
                .is_err()
        );
        // Wrong auth length.
        let mut point = vec![0x04u8];
        point.extend_from_slice(&[0u8; 64]);
        assert!(
            PushSubscriptionKeys::new(
                URL_SAFE_NO_PAD.encode(&point),
                URL_SAFE_NO_PAD.encode([0u8; 5])
            )
            .is_err()
        );
        sample_keys();
    }

    #[test]
    fn user_agent_is_bounded_and_control_stripped() {
        let record = PushSubscriptionRecord::new(
            PushEndpoint::new("https://push.alpha.example/send/a").expect("valid"),
            sample_keys(),
            Some(format!("bad\r\nagent {}", "x".repeat(400))),
            "2026-08-08T00:00:00Z",
        );
        let agent = record.user_agent.expect("agent kept");
        assert!(!agent.contains('\n'));
        assert!(agent.len() <= MAX_USER_AGENT_BYTES);
    }
}
