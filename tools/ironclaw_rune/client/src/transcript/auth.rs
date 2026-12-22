//! What a sign-in gate asks for, read from the gateway's auth challenge.
//!
//! The challenge arrives two ways: the projection's gate item carries it as
//! `auth_context` (`AuthPromptContextView`), and the live `auth_required`
//! frame carries the whole `AuthPromptView`. Both reduce to one
//! [`AuthCard`], chosen by `challenge_kind` (never by provider name), so the
//! card can offer the right action: a browser sign-in link, a paste field, or
//! a code to carry to the other side.
//!
//! Nothing secret is kept: a device link's scannable payload is the vendor's
//! login token, so it is dropped here and never reaches a row.

use ironclaw_extension_contracts::auth_prompt::{
    AuthPromptChallengeKind, AuthPromptContextView, AuthPromptView, ConnectionPromptContext,
    DeviceLinkPromptView, PairingPromptView,
};
use ironclaw_extension_contracts::device_link::DeviceLinkStepKind;

/// A sign-in gate's challenge, as the card draws it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AuthCard {
    /// Credential-authority namespace (`google`, `github`): what a pasted
    /// token is stored under. Never used to route the UI.
    pub provider: Option<String>,
    /// The account being connected ("work@example.com", "GitHub PAT").
    pub account_label: Option<String>,
    /// The installed extension this sign-in belongs to, when the challenge
    /// names it (a channel connection or a device link).
    pub extension_id: Option<String>,
    pub challenge: AuthChallenge,
    /// When its link or code stops working (unix ms).
    pub expires_at: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AuthChallenge {
    /// Sign in from the browser. `url` is `None` when this install cannot
    /// offer a link (no OAuth client or callback configured).
    OAuth { url: Option<String> },
    /// Paste a token or key; it goes to the gateway, never into a row.
    ManualToken {
        placeholder: Option<String>,
        submit_label: Option<String>,
    },
    /// Carry a host-issued code to the other side (`/start CODE`).
    Pairing {
        code: String,
        instructions: String,
        deep_link: Option<String>,
    },
    /// A vendor's own "link a device" steps.
    DeviceLink {
        instructions: String,
        code: Option<String>,
        /// The step needs what this card cannot show: a code to scan (its
        /// payload is the vendor's login token, never kept here) or a value
        /// to type. The WebUI's card for the same gate draws it, so this one
        /// hands off to the browser.
        in_browser: bool,
    },
    /// Account choice, setup or reauthorize: the generic card.
    Other,
}

/// The name people know a sign-in's service by: `github` is GitHub.
pub fn service_name(provider: &str) -> String {
    match provider {
        "github" => return "GitHub".into(),
        "nearai" => return "NEAR AI".into(),
        _ => {}
    }
    let words = provider.replace(['_', '-'], " ");
    let mut letters = words.trim().chars();
    letters.next().map_or(words.clone(), |first| {
        first.to_uppercase().chain(letters).collect()
    })
}

/// What the gateway says of a sign-in it knows nothing more about.
const SAYS_NOTHING: &str = "Authenticate to continue";

impl AuthCard {
    /// Whether the link still works for a person who follows it at `now_ms`:
    /// signing in takes a moment, too.
    pub fn works_at(&self, now_ms: i64) -> bool {
        const TO_SIGN_IN_MS: i64 = 60_000;
        self.expires_at
            .is_none_or(|end| now_ms + TO_SIGN_IN_MS < end)
    }

    /// The card's title and line in a person's words: which account it is,
    /// and nothing where the gateway has nothing to add.
    pub(super) fn told(&self, headline: String, body: Option<String>) -> (String, Option<String>) {
        let headline = match &self.provider {
            Some(provider) if headline == "Authentication required" => {
                format!("Sign in to {}", service_name(provider))
            }
            _ => headline,
        };
        (headline, body.filter(|b| !b.starts_with(SAYS_NOTHING)))
    }

    /// From the projection gate's `auth_context`.
    pub(super) fn from_context(view: &AuthPromptContextView) -> Self {
        Self::build(Parts {
            kind: Some(view.challenge_kind),
            provider: view.provider.as_deref(),
            account_label: view.account_label.as_deref(),
            authorization_url: view.authorization_url.as_deref(),
            connection: view.connection.as_ref(),
            pairing: view.pairing.as_ref(),
            device_link: view.device_link.as_ref(),
            expires_at: view.expires_at.map(|at| at.timestamp_millis()),
        })
    }

    /// From the live `auth_required` frame.
    pub(super) fn from_prompt(view: &AuthPromptView) -> Self {
        Self::build(Parts {
            kind: view.challenge_kind,
            provider: view.provider.as_deref(),
            account_label: view.account_label.as_deref(),
            authorization_url: view.authorization_url.as_deref(),
            connection: view.connection.as_ref(),
            pairing: view.pairing.as_ref(),
            device_link: view.device_link.as_ref(),
            expires_at: view.expires_at.map(|at| at.timestamp_millis()),
        })
    }

    fn build(p: Parts<'_>) -> Self {
        let challenge = match p.kind {
            Some(AuthPromptChallengeKind::OAuthUrl) => AuthChallenge::OAuth {
                url: p.authorization_url.and_then(web_link),
            },
            Some(AuthPromptChallengeKind::ManualToken) => AuthChallenge::ManualToken {
                placeholder: p
                    .connection
                    .and_then(|c| c.input_placeholder.clone())
                    .filter(|s| !s.trim().is_empty()),
                submit_label: p
                    .connection
                    .and_then(|c| c.submit_label.clone())
                    .filter(|s| !s.trim().is_empty()),
            },
            Some(AuthPromptChallengeKind::Pairing) => match p.pairing {
                Some(pairing) => AuthChallenge::Pairing {
                    code: pairing.code.clone(),
                    instructions: pairing.instructions.clone(),
                    deep_link: pairing.deep_link.as_deref().and_then(web_link),
                },
                None => AuthChallenge::Other,
            },
            Some(AuthPromptChallengeKind::DeviceLink) => match p.device_link {
                Some(link) => {
                    let code = link.code.clone().filter(|c| !c.trim().is_empty());
                    let in_browser = code.is_none()
                        && matches!(
                            link.step,
                            DeviceLinkStepKind::Display | DeviceLinkStepKind::InputRequired
                        );
                    AuthChallenge::DeviceLink {
                        instructions: link.instructions.clone(),
                        code,
                        in_browser,
                    }
                }
                None => AuthChallenge::Other,
            },
            Some(AuthPromptChallengeKind::Other) | None => AuthChallenge::Other,
        };
        let extension_id = p
            .device_link
            .and_then(|d| d.extension_id.clone())
            .or_else(|| p.pairing.map(|x| x.channel.clone()))
            .or_else(|| p.connection.map(|c| c.channel.clone()))
            .filter(|s| !s.trim().is_empty());
        Self {
            provider: p.provider.map(str::to_string).filter(|s| !s.is_empty()),
            account_label: p
                .account_label
                .map(str::to_string)
                .filter(|s| !s.is_empty()),
            extension_id,
            challenge,
            expires_at: p.expires_at,
        }
    }
}

struct Parts<'a> {
    kind: Option<AuthPromptChallengeKind>,
    provider: Option<&'a str>,
    account_label: Option<&'a str>,
    authorization_url: Option<&'a str>,
    connection: Option<&'a ConnectionPromptContext>,
    pairing: Option<&'a PairingPromptView>,
    device_link: Option<&'a DeviceLinkPromptView>,
    expires_at: Option<i64>,
}

/// A link the app may hand to the browser: http(s) only, so a crafted
/// challenge can never make the app open a file or a custom scheme.
fn web_link(raw: &str) -> Option<String> {
    let url = raw.trim();
    let lower = url
        .get(..8)
        .map(str::to_ascii_lowercase)
        .unwrap_or_default();
    (lower.starts_with("https://") || lower.starts_with("http://"))
        .then(|| url.to_string())
        .filter(|u| !u.chars().any(char::is_whitespace))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_web_links_are_kept() {
        assert_eq!(
            web_link(" https://accounts.example/o?x=1 ").as_deref(),
            Some("https://accounts.example/o?x=1")
        );
        assert_eq!(
            web_link("HTTP://127.0.0.1:3000/cb").as_deref(),
            Some("HTTP://127.0.0.1:3000/cb")
        );
        assert_eq!(web_link("file:///etc/passwd"), None);
        assert_eq!(web_link("zlo://open"), None);
        assert_eq!(web_link("https://a b"), None);
        assert_eq!(web_link("é"), None);
    }
}
