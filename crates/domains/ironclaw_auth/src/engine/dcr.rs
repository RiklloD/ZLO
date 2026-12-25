//! RFC 7591 dynamic client registration — implemented ONCE, as generic
//! hosted-MCP behavior. A recipe without `client_credentials` declares that
//! the vendor's client is discovered and registered dynamically:
//!
//! 1. resolve the authorization server from RFC 9728 protected-resource
//!    metadata for the declared canonical resource,
//! 2. fetch RFC 8414 authorization-server metadata (authorize/token/
//!    registration endpoints; the recipe's endpoints are static placeholders),
//! 3. register a client with the static vendor callback as its redirect URI,
//! 4. persist the client and reuse it for every later flow.
//!
//! The client is a public one (`none`) wherever the server allows it; a server
//! that only takes confidential clients gets the first method it advertises,
//! and the method the registration answered with is the one every token request
//! uses. A server without a registration endpoint that accepts Client ID
//! Metadata Documents is given the address of the document this host serves,
//! which needs a callback base the server can reach (https).

use ironclaw_host_api::{ids::SecretHandle, resource::ResourceScope};

use ironclaw_extension_contracts::recipe::{HttpsEndpoint, TokenExchangeAuth};
use secrecy::{ExposeSecret, SecretString};
use serde::{Deserialize, Serialize};

use crate::{
    AuthProductError, AuthorizationServerAdmissionMetadata, OAuthClientId, OAuthRedirectUri,
    ProtectedResourceAdmissionMetadata,
};

use super::exchange::EffectiveOAuthClient;
use super::{AuthEngine, http};

/// Prefix of the per-vendor persisted registered-client handle.
pub const DCR_CLIENT_HANDLE_PREFIX: &str = "oauth-dcr-client";

#[derive(Debug, Serialize)]
struct DcrRegistrationRequest<'a> {
    client_name: &'a str,
    redirect_uris: Vec<&'a str>,
    grant_types: Vec<&'a str>,
    response_types: Vec<&'a str>,
    token_endpoint_auth_method: &'a str,
    /// Servers that bind scopes to the client refuse an authorize request for
    /// one the registration did not name.
    #[serde(skip_serializing_if = "Option::is_none")]
    scope: Option<&'a str>,
}

/// How a dynamically registered client authenticates at the token endpoint
/// (RFC 7591 §2 names).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum DcrClientAuth {
    None,
    ClientSecretPost,
    ClientSecretBasic,
}

impl DcrClientAuth {
    /// A public client where the server allows one, else a secret in the body,
    /// else a Basic header. `None` when the server takes none of the three. A
    /// server that names no methods is asked for a public client: its answer
    /// carries the method it actually registered.
    fn choose(advertised: Option<&[String]>) -> Option<Self> {
        let Some(advertised) = advertised.filter(|methods| !methods.is_empty()) else {
            return Some(Self::None);
        };
        [Self::None, Self::ClientSecretPost, Self::ClientSecretBasic]
            .into_iter()
            .find(|method| advertised.iter().any(|name| name == method.as_str()))
    }

    fn parse(name: &str) -> Option<Self> {
        [Self::None, Self::ClientSecretPost, Self::ClientSecretBasic]
            .into_iter()
            .find(|method| method.as_str() == name)
    }

    fn as_str(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::ClientSecretPost => "client_secret_post",
            Self::ClientSecretBasic => "client_secret_basic",
        }
    }

    fn exchange_auth(self) -> TokenExchangeAuth {
        match self {
            Self::None | Self::ClientSecretPost => TokenExchangeAuth::PostBody,
            Self::ClientSecretBasic => TokenExchangeAuth::Basic,
        }
    }
}

/// The document a server reads when this host is its own registration
/// (OAuth Client ID Metadata Document). It holds nothing but what every
/// authorize request already shows.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct OAuthClientMetadataDocument {
    pub client_id: String,
    pub client_name: String,
    pub redirect_uris: Vec<String>,
    pub grant_types: Vec<&'static str>,
    pub response_types: Vec<&'static str>,
    pub token_endpoint_auth_method: &'static str,
}

/// What one discovery needs beside the vendor: the resource, where its
/// metadata was admitted, and the scopes the client will ask for.
#[derive(Clone, Copy)]
pub(super) struct DcrTarget<'a> {
    pub(super) resource: Option<&'a str>,
    pub(super) protected_resource_metadata_url: Option<&'a HttpsEndpoint>,
    pub(super) scopes: &'a [String],
}

#[derive(Debug, Deserialize)]
struct DcrRegistrationResponse {
    client_id: String,
    #[serde(default)]
    client_secret: Option<String>,
    #[serde(default)]
    token_endpoint_auth_method: Option<String>,
}

/// The persisted registered client (stored as JSON secret material under the
/// per-vendor handle).
#[derive(Serialize, Deserialize)]
struct StoredDcrClient {
    client_id: String,
    #[serde(default)]
    client_secret: Option<String>,
    authorization_endpoint: String,
    token_endpoint: String,
    redirect_uri: String,
    /// Absent on registrations made before the method was kept: those are
    /// public clients, and use the recipe's own exchange method.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    client_auth: Option<DcrClientAuth>,
}

impl AuthEngine {
    /// Resolve (and on flow preparation, register) the dynamic client for a
    /// vendor whose recipe carries no deployment client credentials.
    pub(super) async fn dcr_client(
        &self,
        scope: &ResourceScope,
        vendor: &str,
        target: DcrTarget<'_>,
        register_if_missing: bool,
    ) -> Result<EffectiveOAuthClient, AuthProductError> {
        let expected_redirect_uri = if register_if_missing {
            Some(self.callback_base.registered_redirect_uri_for(vendor)?)
        } else {
            None
        };
        if let Some(stored) = self.load_dcr_client(scope, vendor).await? {
            if expected_redirect_uri
                .as_ref()
                .is_none_or(|expected| stored.redirect_uri == expected.as_str())
            {
                return stored_to_effective(stored);
            }
            tracing::debug!(
                vendor,
                "replacing dynamic OAuth client registered for an old callback"
            );
        }
        if !register_if_missing {
            // Exchange/refresh must never register: the client had to exist
            // before the vendor could redirect back.
            return Err(AuthProductError::MalformedConfig);
        }
        // Serialize registrations so concurrent first flows register one
        // client, not several.
        let _registration_guard = self.dcr_registration_lock.lock().await;
        if let Some(stored) = self.load_dcr_client(scope, vendor).await?
            && expected_redirect_uri
                .as_ref()
                .is_none_or(|expected| stored.redirect_uri == expected.as_str())
        {
            return stored_to_effective(stored);
        }
        let stored = self.discover_and_register(scope, vendor, target).await?;
        self.persist_dcr_client(scope, vendor, &stored).await?;
        stored_to_effective(stored)
    }

    async fn discover_and_register(
        &self,
        scope: &ResourceScope,
        vendor: &str,
        target: DcrTarget<'_>,
    ) -> Result<StoredDcrClient, AuthProductError> {
        // 1. Resolve the authorization-server issuer. Registration is opt-in
        // through protected resource metadata: an issuer is never invented
        // from the resource when the server did not advertise one.
        let resource = target.resource.ok_or(AuthProductError::MalformedConfig)?;
        let issuer = self
            .advertised_issuer(scope, vendor, target, resource)
            .await?;

        // 2. Authorization-server metadata (RFC 8414, else OpenID discovery).
        let (metadata, metadata_url) = self
            .authorization_server_metadata(scope, vendor, &issuer)
            .await?;
        let redirect_uri = self.callback_base.registered_redirect_uri_for(vendor)?;
        let Some(registration_endpoint) = metadata.registration_endpoint.as_ref() else {
            return self.metadata_document_client(vendor, &metadata, &redirect_uri);
        };
        validate_registration_site(registration_endpoint.as_str(), &metadata_url)?;

        // 3. Register (RFC 7591) with the static vendor callback.
        let Some(client_auth) =
            DcrClientAuth::choose(metadata.token_endpoint_auth_methods_supported.as_deref())
        else {
            tracing::warn!(
                vendor,
                "vendor accepts no client authentication this host has"
            );
            return Err(AuthProductError::MalformedConfig);
        };
        let scope_text = (!target.scopes.is_empty()).then(|| target.scopes.join(" "));
        let registration = DcrRegistrationRequest {
            client_name: &self.dcr_client_name,
            redirect_uris: vec![redirect_uri.as_str()],
            grant_types: vec!["authorization_code", "refresh_token"],
            response_types: vec!["code"],
            token_endpoint_auth_method: client_auth.as_str(),
            scope: scope_text.as_deref(),
        };
        let body =
            serde_json::to_vec(&registration).map_err(|_| AuthProductError::BackendUnavailable)?;
        let response = self
            .execute_vendor_post_json(scope, registration_endpoint.as_str(), body)
            .await?;
        if !(200..300).contains(&response.status) {
            tracing::warn!(
                vendor,
                status = response.status,
                "dynamic client registration rejected"
            );
            return Err(AuthProductError::BackendUnavailable);
        }
        let registered: DcrRegistrationResponse = serde_json::from_slice(&response.body)
            .map_err(|_| AuthProductError::BackendUnavailable)?;
        if registered.client_id.trim().is_empty() {
            return Err(AuthProductError::BackendUnavailable);
        }
        // The server may register another method than the one asked for.
        let client_auth = registered
            .token_endpoint_auth_method
            .as_deref()
            .and_then(DcrClientAuth::parse)
            .unwrap_or(client_auth);
        if client_auth != DcrClientAuth::None && registered.client_secret.is_none() {
            tracing::warn!(vendor, "confidential client registered without a secret");
            return Err(AuthProductError::BackendUnavailable);
        }

        Ok(StoredDcrClient {
            client_id: registered.client_id,
            client_secret: registered.client_secret,
            authorization_endpoint: metadata.authorization_endpoint.as_str().to_string(),
            token_endpoint: metadata.token_endpoint.as_str().to_string(),
            redirect_uri: redirect_uri.as_str().to_string(),
            client_auth: Some(client_auth),
        })
    }

    /// The issuer the resource's own metadata names. An admitted document is
    /// the only one read; without one, the path-specific well-known address is
    /// tried before the origin's (RFC 9728 §3.1, as the MCP specification
    /// orders them).
    async fn advertised_issuer(
        &self,
        scope: &ResourceScope,
        vendor: &str,
        target: DcrTarget<'_>,
        resource: &str,
    ) -> Result<String, AuthProductError> {
        let candidates = match target.protected_resource_metadata_url {
            Some(url) => vec![url.as_str().to_string()],
            None => {
                let path = protected_resource_metadata_url(resource)?;
                let root = protected_resource_metadata_root_url(resource)?;
                if path == root {
                    vec![path]
                } else {
                    vec![path, root]
                }
            }
        };
        for url in candidates {
            let response = self.execute_vendor_get(scope, &url, Vec::new()).await?;
            if !(200..300).contains(&response.status) {
                tracing::debug!(
                    vendor,
                    status = response.status,
                    "no protected-resource metadata at this address"
                );
                continue;
            }
            let metadata: ProtectedResourceAdmissionMetadata =
                serde_json::from_slice(&response.body)
                    .map_err(|_| AuthProductError::BackendUnavailable)?;
            if metadata.resource.as_str() != resource {
                return Err(AuthProductError::MalformedConfig);
            }
            // RFC 9728 leaves the choice among several to the client.
            return metadata
                .authorization_servers
                .first()
                .map(|issuer| issuer.as_str().to_string())
                .ok_or(AuthProductError::MalformedConfig);
        }
        Err(AuthProductError::MalformedConfig)
    }

    async fn authorization_server_metadata(
        &self,
        scope: &ResourceScope,
        vendor: &str,
        issuer: &str,
    ) -> Result<(AuthorizationServerAdmissionMetadata, String), AuthProductError> {
        for url in authorization_server_metadata_urls(issuer)? {
            let response = self.execute_vendor_get(scope, &url, Vec::new()).await?;
            if !(200..300).contains(&response.status) {
                tracing::debug!(vendor, status = response.status, "AS metadata fetch failed");
                continue;
            }
            let metadata: AuthorizationServerAdmissionMetadata =
                serde_json::from_slice(&response.body)
                    .map_err(|_| AuthProductError::BackendUnavailable)?;
            if !same_issuer(metadata.issuer.as_str(), issuer) {
                return Err(AuthProductError::MalformedConfig);
            }
            return Ok((metadata, url));
        }
        Err(AuthProductError::BackendUnavailable)
    }

    /// A client that is this host's own metadata document, for a server that
    /// registers nobody. Only an https callback base can be read by the server.
    fn metadata_document_client(
        &self,
        vendor: &str,
        metadata: &AuthorizationServerAdmissionMetadata,
        redirect_uri: &OAuthRedirectUri,
    ) -> Result<StoredDcrClient, AuthProductError> {
        let document = self.client_metadata_document(vendor)?;
        if metadata.client_id_metadata_document_supported != Some(true) || document.is_none() {
            tracing::warn!(
                vendor,
                "vendor registers no clients itself; an operator has to add OAuth client credentials"
            );
        }
        let document = document
            .filter(|_| metadata.client_id_metadata_document_supported == Some(true))
            .ok_or(AuthProductError::MalformedConfig)?;
        Ok(StoredDcrClient {
            client_id: document.client_id,
            client_secret: None,
            authorization_endpoint: metadata.authorization_endpoint.as_str().to_string(),
            token_endpoint: metadata.token_endpoint.as_str().to_string(),
            redirect_uri: redirect_uri.as_str().to_string(),
            client_auth: Some(DcrClientAuth::None),
        })
    }

    /// The Client ID Metadata Document of `vendor`'s client, or `None` when the
    /// callback base is not one another server could read it from.
    pub fn client_metadata_document(
        &self,
        vendor: &str,
    ) -> Result<Option<OAuthClientMetadataDocument>, AuthProductError> {
        let Some(client_id) = self.callback_base.client_metadata_url_for(vendor) else {
            return Ok(None);
        };
        Ok(Some(OAuthClientMetadataDocument {
            client_id,
            client_name: self.dcr_client_name.clone(),
            redirect_uris: vec![
                self.callback_base
                    .redirect_uri_for(vendor)?
                    .as_str()
                    .to_string(),
            ],
            grant_types: vec!["authorization_code", "refresh_token"],
            response_types: vec!["code"],
            token_endpoint_auth_method: DcrClientAuth::None.as_str(),
        }))
    }

    async fn load_dcr_client(
        &self,
        scope: &ResourceScope,
        vendor: &str,
    ) -> Result<Option<StoredDcrClient>, AuthProductError> {
        let handle = dcr_client_handle(vendor)?;
        let lease = match self.secret_store.lease_once(scope, &handle).await {
            Ok(lease) => lease,
            Err(error) if error.is_unknown_secret() || error.is_expired() => return Ok(None),
            Err(error) => return Err(http::map_secret_store_error(error)),
        };
        let material = match self.secret_store.consume(scope, lease.id).await {
            Ok(material) => material,
            Err(error) if error.is_unreadable_material() => {
                tracing::debug!(
                    vendor,
                    "replacing unreadable machine-generated OAuth client registration"
                );
                return Ok(None);
            }
            Err(error) => return Err(http::map_secret_store_error(error)),
        };
        let stored: StoredDcrClient = match serde_json::from_str(material.expose_secret()) {
            Ok(stored) => stored,
            Err(error) => {
                tracing::debug!(
                    vendor,
                    error = %error,
                    "replacing malformed machine-generated OAuth client registration"
                );
                return Ok(None);
            }
        };
        Ok(Some(stored))
    }

    async fn persist_dcr_client(
        &self,
        scope: &ResourceScope,
        vendor: &str,
        client: &StoredDcrClient,
    ) -> Result<(), AuthProductError> {
        let handle = dcr_client_handle(vendor)?;
        let material =
            serde_json::to_string(client).map_err(|_| AuthProductError::BackendUnavailable)?;
        self.secret_store
            .put(scope.clone(), handle, SecretString::from(material), None)
            .await
            .map(|_| ())
            .map_err(http::map_secret_store_error)
    }
}

fn stored_to_effective(stored: StoredDcrClient) -> Result<EffectiveOAuthClient, AuthProductError> {
    Ok(EffectiveOAuthClient {
        client_id: OAuthClientId::new(stored.client_id)?,
        client_secret: stored.client_secret.map(SecretString::from),
        authorization_endpoint: stored.authorization_endpoint,
        token_endpoint: stored.token_endpoint,
        redirect_uri: OAuthRedirectUri::new(stored.redirect_uri)?,
        exchange_auth: stored.client_auth.map(DcrClientAuth::exchange_auth),
    })
}

fn dcr_client_handle(vendor: &str) -> Result<SecretHandle, AuthProductError> {
    SecretHandle::new(format!("{DCR_CLIENT_HANDLE_PREFIX}-{vendor}"))
        .map_err(|_| AuthProductError::BackendUnavailable)
}

pub(crate) fn protected_resource_metadata_url(resource: &str) -> Result<String, AuthProductError> {
    let parsed = url::Url::parse(resource).map_err(|_| AuthProductError::MalformedConfig)?;
    if parsed.scheme() != "https" {
        return Err(AuthProductError::MalformedConfig);
    }
    let mut metadata = parsed.clone();
    let resource_path = match parsed.path() {
        "/" => "",
        path => path,
    };
    metadata.set_path(&format!(
        "/.well-known/oauth-protected-resource{resource_path}"
    ));
    metadata.set_fragment(None);
    Ok(metadata.to_string())
}

pub(crate) fn protected_resource_metadata_root_url(
    resource: &str,
) -> Result<String, AuthProductError> {
    let mut metadata = url::Url::parse(resource).map_err(|_| AuthProductError::MalformedConfig)?;
    if metadata.scheme() != "https" {
        return Err(AuthProductError::MalformedConfig);
    }
    metadata.set_path("/.well-known/oauth-protected-resource");
    metadata.set_query(None);
    metadata.set_fragment(None);
    Ok(metadata.to_string())
}

pub(crate) fn authorization_server_metadata_url(issuer: &str) -> Result<String, AuthProductError> {
    let mut metadata = url::Url::parse(issuer).map_err(|_| AuthProductError::BackendUnavailable)?;
    if metadata.scheme() != "https" {
        return Err(AuthProductError::BackendUnavailable);
    }
    let issuer_path = metadata.path().trim_end_matches('/');
    metadata.set_path(&format!(
        "/.well-known/oauth-authorization-server{issuer_path}"
    ));
    metadata.set_query(None);
    metadata.set_fragment(None);
    Ok(metadata.to_string())
}

/// Where an issuer's metadata may be, in the order the MCP specification asks
/// for: RFC 8414 first, then OpenID discovery with the path inserted and
/// appended.
pub(crate) fn authorization_server_metadata_urls(
    issuer: &str,
) -> Result<Vec<String>, AuthProductError> {
    let first = authorization_server_metadata_url(issuer)?;
    let mut base = url::Url::parse(issuer).map_err(|_| AuthProductError::BackendUnavailable)?;
    base.set_query(None);
    base.set_fragment(None);
    let path = base.path().trim_end_matches('/').to_string();
    let mut urls = vec![first];
    for openid in [
        format!("/.well-known/openid-configuration{path}"),
        format!("{path}/.well-known/openid-configuration"),
    ] {
        base.set_path(&openid);
        let url = base.to_string();
        if !urls.contains(&url) {
            urls.push(url);
        }
    }
    Ok(urls)
}

/// Issuers are compared exactly but for one closing slash: `https://a.example`
/// and `https://a.example/` are one origin, and deployed servers mix them.
pub(crate) fn same_issuer(left: &str, right: &str) -> bool {
    left.strip_suffix('/').unwrap_or(left) == right.strip_suffix('/').unwrap_or(right)
}

/// A registration endpoint belongs to the site whose metadata named it. Vendors
/// keep it on a sibling host (`api.` beside `auth.`), so the site is compared,
/// not the origin. The request carries no secret, only the public description
/// of this client.
pub(crate) fn validate_registration_site(
    endpoint: &str,
    metadata_url: &str,
) -> Result<(), AuthProductError> {
    let endpoint = url::Url::parse(endpoint).map_err(|_| AuthProductError::BackendUnavailable)?;
    let metadata =
        url::Url::parse(metadata_url).map_err(|_| AuthProductError::BackendUnavailable)?;
    if endpoint.origin() == metadata.origin() {
        return Ok(());
    }
    let (Some(url::Host::Domain(left)), Some(url::Host::Domain(right))) =
        (endpoint.host(), metadata.host())
    else {
        return Err(AuthProductError::BackendUnavailable);
    };
    if endpoint.scheme() != "https"
        || endpoint.port_or_known_default() != metadata.port_or_known_default()
        || !same_site(left, right)
    {
        return Err(AuthProductError::BackendUnavailable);
    }
    Ok(())
}

/// Two hosts under one registrable domain. A shared `co.uk` or `com.au` is a
/// registry's, not a site's: below a two-letter top level with a short second
/// level, three shared labels are asked for.
fn same_site(left: &str, right: &str) -> bool {
    let shared: Vec<&str> = left
        .rsplit('.')
        .zip(right.rsplit('.'))
        .take_while(|(left, right)| left.eq_ignore_ascii_case(right))
        .map(|(label, _)| label)
        .collect();
    let needed = match shared.as_slice() {
        [top, second, ..] if top.len() == 2 && second.len() <= 3 => 3,
        _ => 2,
    };
    shared.len() >= needed
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn metadata_urls_are_well_formed() {
        assert_eq!(
            protected_resource_metadata_url("https://mcp.example.com/mcp").unwrap(),
            "https://mcp.example.com/.well-known/oauth-protected-resource/mcp"
        );
        assert_eq!(
            protected_resource_metadata_url("https://mcp.example.com/mcp/?tenant=one").unwrap(),
            "https://mcp.example.com/.well-known/oauth-protected-resource/mcp/?tenant=one"
        );
        assert_eq!(
            protected_resource_metadata_root_url("https://mcp.example.com/mcp?tenant=one").unwrap(),
            "https://mcp.example.com/.well-known/oauth-protected-resource"
        );
        assert_eq!(
            authorization_server_metadata_url("https://auth.example.com").unwrap(),
            "https://auth.example.com/.well-known/oauth-authorization-server"
        );
        assert_eq!(
            authorization_server_metadata_url("https://auth.example.com/issuer/path").unwrap(),
            "https://auth.example.com/.well-known/oauth-authorization-server/issuer/path"
        );
        assert!(protected_resource_metadata_url("http://mcp.example.com/mcp").is_err());
    }

    #[test]
    fn registration_endpoint_must_share_the_metadata_site() {
        const METADATA: &str = "https://auth.example.com/.well-known/oauth-authorization-server";
        for allowed in [
            "https://auth.example.com/register",
            "https://api.example.com/login/oauth/register",
            "https://example.com/register",
        ] {
            validate_registration_site(allowed, METADATA).unwrap();
        }
        for refused in [
            "https://attacker.invalid/register",
            "https://example.com.attacker.invalid/register",
            "https://notexample.com/register",
            "http://api.example.com/register",
            "https://api.example.com:8443/register",
            "https://127.0.0.1/register",
        ] {
            assert!(
                validate_registration_site(refused, METADATA).is_err(),
                "{refused}"
            );
        }
        assert!(!same_site("shop.co.uk", "bank.co.uk"));
        assert!(same_site("api.shop.co.uk", "auth.shop.co.uk"));
        assert!(same_site("api.read.ai", "authn.read.ai"));
    }

    #[test]
    fn client_authentication_prefers_a_public_client() {
        let methods = |names: &[&str]| {
            names
                .iter()
                .map(|name| name.to_string())
                .collect::<Vec<_>>()
        };
        assert_eq!(DcrClientAuth::choose(None), Some(DcrClientAuth::None));
        assert_eq!(
            DcrClientAuth::choose(Some(&methods(&["client_secret_basic", "none"]))),
            Some(DcrClientAuth::None)
        );
        assert_eq!(
            DcrClientAuth::choose(Some(&methods(&[
                "client_secret_basic",
                "client_secret_post"
            ]))),
            Some(DcrClientAuth::ClientSecretPost)
        );
        assert_eq!(
            DcrClientAuth::choose(Some(&methods(&["private_key_jwt"]))),
            None
        );
    }

    #[test]
    fn openid_discovery_follows_rfc_8414() {
        assert_eq!(
            authorization_server_metadata_urls("https://auth.example.com/tenant").unwrap(),
            [
                "https://auth.example.com/.well-known/oauth-authorization-server/tenant",
                "https://auth.example.com/.well-known/openid-configuration/tenant",
                "https://auth.example.com/tenant/.well-known/openid-configuration",
            ]
        );
        assert_eq!(
            authorization_server_metadata_urls("https://auth.example.com")
                .unwrap()
                .len(),
            2
        );
        assert!(same_issuer("https://a.example", "https://a.example/"));
        assert!(!same_issuer("https://a.example/x", "https://a.example"));
    }
}
