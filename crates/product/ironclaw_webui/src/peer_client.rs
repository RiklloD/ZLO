//! The linking side of peer links: redeem a pairing code from another
//! environment, keep its token in the operator secret store, and call its
//! peer routes.
//!
//! Transport rule (the same one the desktop client follows): a token is only
//! ever sent over https or to loopback — never plain http to a 100.64/10
//! address, which other CGNAT VPNs share with Tailscale — and only to an
//! address whose public descriptor reports the linked environment's id — a LAN address that now answers as
//! another machine never receives it. Each call walks the link's addresses
//! in order and uses the first that answers as that environment.
//!
//! A link in use stays alive: the other side slides its grant on each use
//! and says the new expiry in `PEER_LINK_EXPIRES_HEADER`, which renews the
//! record here. Forgetting a link first asks the other side to revoke its
//! grant (best effort, bounded by `REVOKE_TIMEOUT`), so no stale grant
//! lingers there. `link` and `forget` run one at a time per environment.

use std::collections::HashMap;
use std::net::IpAddr;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use ironclaw_host_api::ids::SecretHandle;
use ironclaw_product_contracts::environment_access::{
    ENVIRONMENT_DESCRIPTOR_PATH, ENVIRONMENT_PROTOCOL_VERSION, EnvironmentAccessService,
    EnvironmentDescriptor, EnvironmentId, PAIR_PATH, PEER_LINK_TTL_DAYS, PairClient, PairRequest,
    PairedDevice,
};
use ironclaw_product_contracts::operator_secrets::OperatorSecretValueStore;
use ironclaw_product_contracts::peer::{
    BalancePreference, DeviceFacts, EnvironmentResources, LinkEnvironmentRequest,
    PEER_LINK_EXPIRES_HEADER, PEER_RESOURCES_PATH, PEER_SELF_PATH, PeerLinkError, PeerLinkRecords,
    PeerLinkService, PeerLinkSummary, PeerToolRequest, peer_link_token_handle, peer_tool_path,
};
use ironclaw_product_contracts::surface::{ProductSurface, ProductSurfaceCaller};
use secrecy::{ExposeSecret, SecretString};
use serde_json::Value;

/// How long a verified address stays trusted without a fresh descriptor read.
const VERIFIED_FOR: Duration = Duration::from_secs(120);
const DESCRIPTOR_TIMEOUT: Duration = Duration::from_secs(4);
const CALL_TIMEOUT: Duration = Duration::from_secs(90);
/// The other side's revoke on forget waits no longer than this.
const REVOKE_TIMEOUT: Duration = Duration::from_secs(5);
/// A live link this close to its expiry is pinged so the other side
/// slides its grant ([`HttpPeerLinkService::renew_expiring`]).
const PEER_LINK_RENEW_WITHIN_DAYS: i64 = 7;

/// [`PeerLinkService`] over HTTP.
pub struct HttpPeerLinkService {
    records: Arc<dyn PeerLinkRecords>,
    tokens: Arc<dyn OperatorSecretValueStore>,
    access: Arc<dyn EnvironmentAccessService>,
    client: reqwest::Client,
    app_version: String,
    /// `(url, environment_id) -> when it last answered as that environment`.
    verified: Mutex<HashMap<(String, String), Instant>>,
    /// One `link`/`forget` at a time per linked environment, so two links to
    /// one computer never interleave their token and record writes.
    link_locks: Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>,
    /// Local product surface + owner caller, installed once at startup for
    /// backend-carried config sync and thread moves.
    local: OnceLock<(Arc<dyn ProductSurface>, ProductSurfaceCaller)>,
}

/// Crate-private send error separating HTTP 404 (older peer lacking a route)
/// from all other peer errors.
pub(crate) enum PeerSendError {
    NotFound(String),
    Other(PeerLinkError),
}

impl From<PeerSendError> for PeerLinkError {
    fn from(value: PeerSendError) -> Self {
        match value {
            PeerSendError::NotFound(label) => PeerLinkError::Refused(format!(
                "{label} does not support this peer route yet (update it)"
            )),
            PeerSendError::Other(err) => err,
        }
    }
}

impl HttpPeerLinkService {
    pub fn new(
        records: Arc<dyn PeerLinkRecords>,
        tokens: Arc<dyn OperatorSecretValueStore>,
        access: Arc<dyn EnvironmentAccessService>,
        app_version: impl Into<String>,
    ) -> Result<Self, PeerLinkError> {
        let client = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(5))
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .map_err(|error| {
                tracing::debug!(%error, "peer client build failed");
                PeerLinkError::Unavailable
            })?;
        Ok(Self {
            records,
            tokens,
            access,
            client,
            app_version: app_version.into(),
            verified: Mutex::new(HashMap::new()),
            link_locks: Mutex::new(HashMap::new()),
            local: OnceLock::new(),
        })
    }

    /// Install the local `ProductSurface` and owner caller for backend-carried
    /// sync and thread moves (first call wins).
    pub fn set_local(&self, surface: Arc<dyn ProductSurface>, owner: ProductSurfaceCaller) {
        if self.local.set((surface, owner)).is_err() {
            tracing::debug!("peer client local surface already installed");
        }
    }

    pub(crate) fn local(&self) -> Option<&(Arc<dyn ProductSurface>, ProductSurfaceCaller)> {
        self.local.get()
    }

    fn handle(environment_id: &str) -> Result<SecretHandle, PeerLinkError> {
        SecretHandle::new(peer_link_token_handle(environment_id)).map_err(|error| {
            tracing::debug!(%error, "peer link token handle invalid");
            PeerLinkError::Unavailable
        })
    }

    async fn token(&self, environment_id: &str) -> Result<SecretString, PeerLinkError> {
        self.tokens
            .read(&Self::handle(environment_id)?)
            .await
            .map_err(|_| PeerLinkError::Unavailable)?
            .ok_or_else(|| PeerLinkError::NotLinked(environment_id.to_string()))
    }

    async fn link_record(&self, environment_id: &str) -> Result<PeerLinkSummary, PeerLinkError> {
        self.records
            .get(environment_id)
            .await?
            .ok_or_else(|| PeerLinkError::NotLinked(environment_id.to_string()))
    }

    async fn descriptor(&self, base: &str) -> Result<EnvironmentDescriptor, PeerLinkError> {
        let response = self
            .client
            .get(format!("{base}{ENVIRONMENT_DESCRIPTOR_PATH}"))
            .timeout(DESCRIPTOR_TIMEOUT)
            .send()
            .await
            .map_err(|_| PeerLinkError::Unreachable(base.to_string()))?;
        if !response.status().is_success() {
            return Err(PeerLinkError::Unreachable(base.to_string()));
        }
        response
            .json::<EnvironmentDescriptor>()
            .await
            .map_err(|_| PeerLinkError::Invalid(format!("{base} is not a ZLO backend")))
    }

    /// Whether `base` answers as `environment_id` (cached briefly).
    async fn answers_as(&self, base: &str, environment_id: &str) -> bool {
        let key = (base.to_string(), environment_id.to_string());
        if let Ok(map) = self.verified.lock()
            && let Some(at) = map.get(&key)
            && at.elapsed() < VERIFIED_FOR
        {
            return true;
        }
        let descriptor = self.descriptor(base).await.ok();
        let ok = descriptor.as_ref().is_some_and(|d| {
            d.environment_id == environment_id
                && d.protocol_version == ENVIRONMENT_PROTOCOL_VERSION
        });
        if ok && let Some(d) = descriptor.as_ref()
            && d.device.os.is_some()
        {
            // Backfill `os`/`arch`/`hostname` on existing links paired before
            // `DeviceFacts` existed (non-blocking against `link`/`forget`).
            let lock = self.link_lock(environment_id);
            if let Ok(_guard) = lock.try_lock()
                && let Ok(Some(mut current)) = self.records.get(environment_id).await
                && current.device != d.device
            {
                current.device = d.device.clone();
                if let Err(error) = self.records.put(&current).await {
                    tracing::debug!(%error, "peer device facts backfill failed");
                }
            }
        }
        if let Ok(mut map) = self.verified.lock() {
            if ok {
                map.insert(key, Instant::now());
            } else {
                map.remove(&key);
            }
        }
        ok
    }

    /// The lock that serializes `link`/`forget` for `environment_id`.
    fn link_lock(&self, environment_id: &str) -> Arc<tokio::sync::Mutex<()>> {
        match self.link_locks.lock() {
            Ok(mut map) => Arc::clone(map.entry(environment_id.to_string()).or_default()),
            // A poisoned map only loses serialization, never a link.
            Err(_) => Arc::new(tokio::sync::Mutex::new(())),
        }
    }

    async fn mark_revoked(&self, link: &PeerLinkSummary) {
        if link.revoked {
            return;
        }
        // Non-blocking lock: if `link` or `forget` is actively mutating this
        // peer right now, never deadlock or overwrite its newer record.
        let lock = self.link_lock(&link.environment_id);
        let Ok(_guard) = lock.try_lock() else {
            return;
        };
        let Ok(Some(mut current)) = self.records.get(&link.environment_id).await else {
            return;
        };
        if current.revoked || current.linked_at != link.linked_at {
            return;
        }
        current.revoked = true;
        if let Err(error) = self.records.put(&current).await {
            tracing::debug!(%error, "could not record a revoked peer link");
        }
    }

    /// The other side renewed the link's grant on this use: renew the
    /// record here too (only ever forward, never past one full period).
    /// Serialized non-blockingly against `link`/`forget` and checked against
    /// `linked_at`, so a slow call never clobbers a forgotten or replaced link.
    pub(crate) async fn renewed(
        &self,
        link: &PeerLinkSummary,
        headers: &reqwest::header::HeaderMap,
    ) {
        let Some(at) = headers
            .get(PEER_LINK_EXPIRES_HEADER)
            .and_then(|v| v.to_str().ok())
            .and_then(|v| DateTime::parse_from_rfc3339(v).ok())
            .map(|at| at.with_timezone(&Utc))
        else {
            return;
        };
        let ceiling = Utc::now() + chrono::Duration::days(PEER_LINK_TTL_DAYS);
        let at = at.min(ceiling);
        if at <= link.expires_at {
            return;
        }
        let lock = self.link_lock(&link.environment_id);
        let Ok(_guard) = lock.try_lock() else {
            return;
        };
        let Ok(Some(mut renewed)) = self.records.get(&link.environment_id).await else {
            return; // forgotten meanwhile: nothing to renew
        };
        if renewed.revoked || renewed.linked_at != link.linked_at || at <= renewed.expires_at {
            return; // revoked or relinked meanwhile, or already renewed
        }
        renewed.expires_at = at;
        if let Err(error) = self.records.put(&renewed).await {
            tracing::debug!(%error, "renewed peer link expiry not recorded");
        }
    }

    /// Keep idle links alive: ping every live link within
    /// [`PEER_LINK_RENEW_WITHIN_DAYS`] of its expiry with one authenticated
    /// resources read, which the other side answers by sliding its grant
    /// (renewing the record here through [`Self::renewed`]). Best effort:
    /// an offline or older peer is left as it is and tried on the next
    /// sweep. Returns how many links now expire later than before.
    pub async fn renew_expiring(&self) -> usize {
        let links = match self.records.list().await {
            Ok(links) => links,
            Err(error) => {
                tracing::debug!(%error, "peer links not listed for renewal");
                return 0;
            }
        };
        let now = Utc::now();
        let horizon = now + chrono::Duration::days(PEER_LINK_RENEW_WITHIN_DAYS);
        let mut renewed = 0;
        for link in links.into_iter().filter(|l| !l.revoked) {
            if link.expires_at <= now {
                self.mark_revoked(&link).await;
                continue;
            }
            if link.expires_at > horizon {
                continue;
            }
            if let Err(error) = self
                .send(&link.environment_id, PEER_RESOURCES_PATH, None)
                .await
            {
                tracing::debug!(%error, "expiring peer link not renewed");
                continue;
            }
            match self.records.get(&link.environment_id).await {
                Ok(Some(after)) if after.expires_at > link.expires_at => {
                    renewed += 1;
                }
                Ok(_) => {}
                Err(error) => {
                    tracing::debug!(%error, "could not re-read peer link after renewal");
                }
            }
        }
        renewed
    }

    /// Ask the linked environment to revoke this link's grant there. Best
    /// effort: an unreachable or older peer keeps the grant until it
    /// expires or is revoked from its own Paired devices.
    async fn revoke_remote(&self, link: &PeerLinkSummary, token: &SecretString) {
        for base in &link.urls {
            if !transport_allowed(base) || !self.answers_as(base, &link.environment_id).await {
                continue;
            }
            match self
                .client
                .delete(format!("{base}{PEER_SELF_PATH}"))
                .bearer_auth(token.expose_secret())
                .timeout(REVOKE_TIMEOUT)
                .send()
                .await
            {
                Ok(response) => {
                    tracing::debug!(status = %response.status(), "peer link revoked on the other side");
                    return;
                }
                Err(error) => tracing::debug!(%error, "peer link revoke not delivered"),
            }
        }
    }

    /// A new link failed its proof: revoke only this attempt's grant there
    /// (with this attempt's own token), and put back what it replaced here.
    async fn undo_attempt(
        &self,
        link: &PeerLinkSummary,
        token: &SecretString,
        previous: Option<PeerLinkSummary>,
        previous_token: Option<SecretString>,
    ) -> Result<(), PeerLinkError> {
        if tokio::time::timeout(REVOKE_TIMEOUT, self.revoke_remote(link, token))
            .await
            .is_err()
        {
            tracing::debug!("failed link attempt's grant not revoked in time");
        }
        let handle = Self::handle(&link.environment_id)?;
        match (previous, previous_token) {
            (Some(record), Some(old_token)) => {
                self.tokens
                    .put(&handle, old_token)
                    .await
                    .map_err(|_| PeerLinkError::Unavailable)?;
                self.records.put(&record).await?;
            }
            _ => {
                self.records.remove(&link.environment_id).await?;
                self.tokens
                    .delete(&handle)
                    .await
                    .map_err(|_| PeerLinkError::Unavailable)?;
            }
        }
        Ok(())
    }

    /// One authenticated request over the first address that answers as
    /// the linked environment, distinguishing HTTP 404 for capability probing.
    pub(crate) async fn send_json<B: serde::Serialize + Sync + ?Sized>(
        &self,
        environment_id: &str,
        path: &str,
        body: Option<&B>,
    ) -> Result<Value, PeerSendError> {
        let link = self
            .link_record(environment_id)
            .await
            .map_err(PeerSendError::Other)?;
        if link.expires_at <= Utc::now() {
            self.mark_revoked(&link).await;
            return Err(PeerSendError::Other(PeerLinkError::Revoked(
                link.label.clone(),
            )));
        }
        let token = self
            .token(environment_id)
            .await
            .map_err(PeerSendError::Other)?;
        let mut last = PeerLinkError::Unreachable(link.label.clone());
        for base in &link.urls {
            if !transport_allowed(base) {
                continue;
            }
            if !self.answers_as(base, environment_id).await {
                continue;
            }
            let url = format!("{base}{path}");
            let request = match body {
                Some(body) => self.client.post(&url).json(body),
                None => self.client.get(&url),
            };
            let response = match request
                .bearer_auth(token.expose_secret())
                .timeout(CALL_TIMEOUT)
                .send()
                .await
            {
                Ok(response) => response,
                Err(_) => {
                    last = PeerLinkError::Unreachable(link.label.clone());
                    continue;
                }
            };
            let status = response.status();
            if status.is_success() {
                self.renewed(&link, response.headers()).await;
                return response.json::<Value>().await.map_err(|_| {
                    PeerSendError::Other(PeerLinkError::Refused(format!(
                        "{} sent an unreadable answer",
                        link.label
                    )))
                });
            }
            let detail = response
                .json::<Value>()
                .await
                .ok()
                .and_then(|v| v["message"].as_str().map(str::to_string))
                .unwrap_or_else(|| format!("{} answered {status}", link.label));
            match status.as_u16() {
                401 => {
                    self.mark_revoked(&link).await;
                    return Err(PeerSendError::Other(PeerLinkError::Revoked(
                        link.label.clone(),
                    )));
                }
                403 => return Err(PeerSendError::Other(PeerLinkError::Refused(detail))),
                404 => return Err(PeerSendError::NotFound(link.label.clone())),
                _ => last = PeerLinkError::Unreachable(link.label.clone()),
            }
        }
        Err(PeerSendError::Other(last))
    }

    async fn send(
        &self,
        environment_id: &str,
        path: &str,
        body: Option<&PeerToolRequest>,
    ) -> Result<Value, PeerLinkError> {
        self.send_json(environment_id, path, body)
            .await
            .map_err(|err| match err {
                PeerSendError::NotFound(label) => PeerLinkError::Refused(format!(
                    "{label} does not support linked environments yet (update it)"
                )),
                PeerSendError::Other(err) => err,
            })
    }
}

/// https anywhere; plain http only to loopback.
pub fn transport_allowed(base: &str) -> bool {
    let Ok(url) = reqwest::Url::parse(base) else {
        return false;
    };
    match url.scheme() {
        "https" => true,
        "http" => match url.host() {
            Some(url::Host::Ipv4(ip)) => IpAddr::V4(ip).is_loopback(),
            Some(url::Host::Ipv6(ip)) => ip.is_loopback(),
            Some(url::Host::Domain(host)) => host == "localhost",
            None => false,
        },
        _ => false,
    }
}

fn normalize_base(raw: &str) -> String {
    raw.trim().trim_end_matches('/').to_string()
}

/// This machine's short host name, read once (`hostname -s`, else
/// `/etc/hostname`). `None` when neither answers.
pub(crate) fn host_name() -> Option<String> {
    static NAME: std::sync::OnceLock<Option<String>> = std::sync::OnceLock::new();
    NAME.get_or_init(|| {
        let from_command = std::process::Command::new("hostname")
            .arg("-s")
            .output()
            .ok() // silent-ok: no `hostname` binary; /etc/hostname follows
            .filter(|out| out.status.success())
            .and_then(|out| String::from_utf8(out.stdout).ok());
        from_command
            .or_else(|| std::fs::read_to_string("/etc/hostname").ok()) // silent-ok: optional fact
            .map(|name| name.trim().to_string())
            .filter(|name| !name.is_empty())
    })
    .clone()
}

#[async_trait]
impl PeerLinkService for HttpPeerLinkService {
    async fn local_environment(&self) -> Result<(EnvironmentId, String), PeerLinkError> {
        let identity = self
            .access
            .environment()
            .await
            .map_err(|_| PeerLinkError::Unavailable)?;
        Ok((identity.environment_id, identity.label))
    }

    fn local_device(&self) -> DeviceFacts {
        DeviceFacts::this_build(host_name())
    }

    async fn links(&self) -> Result<Vec<PeerLinkSummary>, PeerLinkError> {
        self.records.list().await
    }

    async fn link(
        &self,
        request: LinkEnvironmentRequest,
    ) -> Result<PeerLinkSummary, PeerLinkError> {
        let base = normalize_base(&request.url);
        if !transport_allowed(&base) {
            return Err(PeerLinkError::Invalid(
                "Use an https address (for example its Tailscale HTTPS name) or loopback: \
                 a token never travels over plain http."
                    .into(),
            ));
        }
        let descriptor = self.descriptor(&base).await?;
        if descriptor.protocol_version != ENVIRONMENT_PROTOCOL_VERSION {
            return Err(PeerLinkError::Invalid(format!(
                "{} speaks another remote-access protocol; update one of the two machines",
                descriptor.label
            )));
        }
        if !descriptor.peer_links {
            return Err(PeerLinkError::Invalid(format!(
                "{} does not support linked environments yet (update it)",
                descriptor.label
            )));
        }
        let (local_id, local_label) = self.local_environment().await?;
        if descriptor.environment_id == local_id.as_str() {
            return Err(PeerLinkError::Invalid(
                "That address is this machine.".into(),
            ));
        }
        // Pair, store and prove one attempt at a time per computer.
        let lock = self.link_lock(&descriptor.environment_id);
        let _serialized = lock.lock().await;
        let response = self
            .client
            .post(format!("{base}{PAIR_PATH}"))
            .timeout(Duration::from_secs(15))
            .json(&PairRequest {
                code: request.pairing_code.clone(),
                client: PairClient {
                    label: local_label,
                    os: format!("zlo peer link ({})", std::env::consts::OS),
                    app_version: self.app_version.clone(),
                    // Named, so the other side supersedes an older link of ours.
                    environment_id: Some(local_id.as_str().to_string()),
                },
            })
            .send()
            .await
            .map_err(|_| PeerLinkError::Unreachable(descriptor.label.clone()))?;
        if !response.status().is_success() {
            return Err(PeerLinkError::Invalid(
                "That pairing code is not valid. Make a new one on the other machine \
                 (Settings → Computers → Link code, or `zlo pair --link`)."
                    .into(),
            ));
        }
        let paired: PairedDevice = response
            .json()
            .await
            .map_err(|_| PeerLinkError::Invalid("unreadable pairing answer".into()))?;
        if paired.environment_id != descriptor.environment_id {
            return Err(PeerLinkError::Invalid(
                "The machine answered as a different environment than its address reported.".into(),
            ));
        }
        let environment_id = descriptor.environment_id.clone();
        // What this attempt replaces, to put back if its grant fails proof.
        let previous_token = self
            .tokens
            .read(&Self::handle(&environment_id)?)
            .await
            .ok()
            .flatten();
        let previous = self.records.get(&environment_id).await?;
        let token = SecretString::from(paired.token);
        self.tokens
            .put(&Self::handle(&environment_id)?, token.clone())
            .await
            .map_err(|_| PeerLinkError::Unavailable)?;
        let mut urls = vec![base.clone()];
        for extra in descriptor
            .tailnet_url
            .iter()
            .chain(descriptor.addresses.iter())
            .map(|u| normalize_base(u))
        {
            if !urls.contains(&extra) && transport_allowed(&extra) {
                urls.push(extra);
            }
        }
        let now = Utc::now();
        let link = PeerLinkSummary {
            environment_id: environment_id.clone(),
            label: descriptor.label.clone(),
            urls,
            access: request.access,
            linked_at: now,
            expires_at: now + chrono::Duration::days(PEER_LINK_TTL_DAYS),
            preference: previous.as_ref().map(|p| p.preference).unwrap_or_default(),
            revoked: false,
            device: descriptor.device.clone(),
        };
        self.records.put(&link).await?;
        // Prove the grant works as a peer link before reporting success.
        match self.send(&environment_id, PEER_RESOURCES_PATH, None).await {
            Ok(_) => Ok(link),
            Err(PeerLinkError::Refused(message)) => {
                self.undo_attempt(&link, &token, previous, previous_token)
                    .await?;
                Err(PeerLinkError::Invalid(format!(
                    "{message}. Make the code with “Link code” (peer link), not a device code."
                )))
            }
            Err(PeerLinkError::Revoked(_)) => {
                self.undo_attempt(&link, &token, previous, previous_token)
                    .await?;
                Err(PeerLinkError::Invalid(
                    "The other machine refused the new link. Make a peer-link code there.".into(),
                ))
            }
            Err(other) => Err(other),
        }
    }

    async fn forget(&self, environment_id: &str) -> Result<bool, PeerLinkError> {
        let lock = self.link_lock(environment_id);
        let _serialized = lock.lock().await;
        if let Some(link) = self.records.get(environment_id).await?
            && let Ok(token) = self.token(environment_id).await
        {
            // Bounded as a whole: an offline peer never stalls a forget.
            if tokio::time::timeout(REVOKE_TIMEOUT, self.revoke_remote(&link, &token))
                .await
                .is_err()
            {
                tracing::debug!("peer link revoke timed out; the grant there lapses on its own");
            }
        }
        let removed = self.records.remove(environment_id).await?;
        if let Ok(handle) = Self::handle(environment_id) {
            self.tokens
                .delete(&handle)
                .await
                .map_err(|_| PeerLinkError::Unavailable)?;
        }
        Ok(removed)
    }

    async fn set_preference(
        &self,
        environment_id: &str,
        preference: BalancePreference,
    ) -> Result<PeerLinkSummary, PeerLinkError> {
        let mut link = self.link_record(environment_id).await?;
        link.preference = preference;
        self.records.put(&link).await?;
        Ok(link)
    }

    async fn call_tool(
        &self,
        environment_id: &str,
        tool: &str,
        request: PeerToolRequest,
    ) -> Result<Value, PeerLinkError> {
        self.send(environment_id, &peer_tool_path(tool), Some(&request))
            .await
    }

    async fn resources(&self, environment_id: &str) -> Result<EnvironmentResources, PeerLinkError> {
        let value = self.send(environment_id, PEER_RESOURCES_PATH, None).await?;
        serde_json::from_value(value)
            .map_err(|_| PeerLinkError::Refused("unreadable resources answer".into()))
    }

    async fn carry_thread(
        &self,
        thread_id: &str,
        environment: &str,
    ) -> Result<Value, PeerLinkError> {
        crate::peer_carry::carry_thread(self, thread_id, environment).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tokens_only_travel_encrypted_or_to_this_machine() {
        assert!(transport_allowed("https://vps.tailabc123.ts.net"));
        assert!(transport_allowed("http://127.0.0.1:3000"));
        assert!(transport_allowed("http://localhost:3000"));
        assert!(!transport_allowed("http://100.101.102.103:3000"));
        assert!(!transport_allowed("http://192.168.1.20:3000"));
        assert!(!transport_allowed("ftp://vps"));
        assert!(!transport_allowed("not a url"));
    }
}
