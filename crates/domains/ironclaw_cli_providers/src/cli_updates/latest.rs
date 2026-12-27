//! The newest release of an installation, from where its updater gets it:
//! the vendor's release channel for a native install, the npm registry for
//! a package-manager install, Homebrew's own index for Homebrew. HTTP goes
//! through `ironclaw_network` (HTTPS, one allowed host per request).

use std::path::Path;
use std::process::Stdio;
use std::time::Duration;

use ironclaw_host_api::action::{
    NetworkMethod, NetworkPolicy, NetworkScheme, NetworkTargetPattern,
};
use ironclaw_host_api::resource::ResourceScope;
use ironclaw_host_os::process::GroupCommand as _;
use ironclaw_network::{NetworkHttpEgress, NetworkHttpRequest};
use tokio::io::AsyncReadExt;
use tokio::process::Command;

use super::install::LatestSource;
use super::probe::Version;

const CLAUDE_RELEASES_HOST: &str = "downloads.claude.ai";
const CODEX_CHANNEL_HOST: &str = "releases.openai.com";
const CODEX_CHANNEL_URL: &str = "https://releases.openai.com/codex/channels/latest";
const AGY_MANIFEST_HOST: &str = "antigravity-cli-auto-updater-974169037036.us-central1.run.app";
const NPM_HOST: &str = "registry.npmjs.org";

/// Larger than any of these answers (Codex's lists every asset).
const BODY_LIMIT: u64 = 1024 * 1024;
const TIMEOUT_MS: u32 = 10_000;
/// How long `brew info` may take.
const BREW_TIMEOUT: Duration = Duration::from_secs(60);
const BREW_CAP: u64 = 1024 * 1024;

/// The newest release `source` names, `None` when it could not be read.
pub(crate) async fn lookup(
    egress: &dyn NetworkHttpEgress,
    source: &LatestSource,
) -> Option<Version> {
    match source {
        LatestSource::ClaudeNative { channel } => {
            let url = format!("https://{CLAUDE_RELEASES_HOST}/claude-code-releases/{channel}");
            let body = get(egress, CLAUDE_RELEASES_HOST, url).await?;
            let text = String::from_utf8(body).ok()?;
            exact(text.trim())
        }
        LatestSource::CodexNative => {
            let body = get(egress, CODEX_CHANNEL_HOST, CODEX_CHANNEL_URL.into()).await?;
            let release: serde_json::Value = serde_json::from_slice(&body).ok()?;
            let tag = release.get("tag_name")?.as_str()?;
            exact(tag.strip_prefix("rust-v")?)
        }
        LatestSource::AgyManifest { target } => {
            let url = format!("https://{AGY_MANIFEST_HOST}/manifests/{target}.json");
            let body = get(egress, AGY_MANIFEST_HOST, url).await?;
            let manifest: serde_json::Value = serde_json::from_slice(&body).ok()?;
            exact(manifest.get("version")?.as_str()?)
        }
        LatestSource::Npm { package } => {
            let url = format!("https://{NPM_HOST}/{}/latest", package.replace('/', "%2F"));
            let body = get(egress, NPM_HOST, url).await?;
            let latest: serde_json::Value = serde_json::from_slice(&body).ok()?;
            exact(latest.get("version")?.as_str()?)
        }
        LatestSource::Homebrew { brew, name, cask } => homebrew(brew, name, *cask).await,
        LatestSource::Unknown => None,
    }
}

/// Exactly `x.y.z`: a release channel answers nothing else.
fn exact(text: &str) -> Option<Version> {
    let version = Version::find(text)?;
    (version.to_string() == text).then_some(version)
}

async fn get(egress: &dyn NetworkHttpEgress, host: &str, url: String) -> Option<Vec<u8>> {
    let request = NetworkHttpRequest {
        scope: ResourceScope::system(),
        method: NetworkMethod::Get,
        url,
        headers: vec![("accept".into(), "application/json, text/plain".into())],
        body: Vec::new(),
        policy: NetworkPolicy {
            allowed_targets: vec![NetworkTargetPattern {
                scheme: Some(NetworkScheme::Https),
                host_pattern: host.to_string(),
                port: None,
            }],
            deny_private_ip_ranges: true,
            max_egress_bytes: None,
        },
        response_body_limit: Some(BODY_LIMIT),
        timeout_ms: Some(TIMEOUT_MS),
    };
    match egress.execute(request).await {
        Ok(response) if response.status == 200 => Some(response.body),
        Ok(response) => {
            tracing::debug!(
                host,
                status = response.status,
                "cli updates: release lookup refused"
            );
            None
        }
        Err(error) => {
            tracing::debug!(host, %error, "cli updates: release lookup failed");
            None
        }
    }
}

/// What Homebrew's index says the stable release is (no index refresh:
/// `brew upgrade` refreshes it itself).
async fn homebrew(brew: &Path, name: &str, cask: bool) -> Option<Version> {
    let mut command = Command::new(brew);
    command
        .args([
            "info",
            "--json=v2",
            if cask { "--cask" } else { "--formula" },
            name,
        ])
        .env("HOMEBREW_NO_AUTO_UPDATE", "1")
        .env("HOMEBREW_NO_ENV_HINTS", "1")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        // Its own group, killed afterwards: brew's Ruby and git helpers go
        // with it, also on a timeout.
        .lead_group()
        .kill_on_drop(true);
    let mut child = match command.spawn() {
        Ok(child) => child,
        Err(error) => {
            tracing::debug!(%error, "cli updates: brew info did not start");
            return None;
        }
    };
    let group = crate::rpc::group_of(&child);
    let stdout = child.stdout.take()?;
    let run = async {
        let mut out = Vec::new();
        let read = stdout.take(BREW_CAP).read_to_end(&mut out).await;
        let exited = child.wait().await;
        (read, exited, out)
    };
    let outcome = tokio::time::timeout(BREW_TIMEOUT, run).await;
    if let Some(pgid) = group {
        crate::rpc::kill_group(pgid, "cli updates: brew info group");
    }
    let Ok((read, exited, out)) = outcome else {
        tracing::debug!("cli updates: brew info timed out");
        return None;
    };
    if read.is_err() || !exited.ok()?.success() {
        return None;
    }
    let info: serde_json::Value = serde_json::from_slice(&out).ok()?;
    let version = if cask {
        info.get("casks")?.get(0)?.get("version")?.as_str()?
    } else {
        info.get("formulae")?
            .get(0)?
            .get("versions")?
            .get("stable")?
            .as_str()?
    };
    // Casks may add a build after a comma (`1.5.30,6546581994995712`).
    Version::find(version.split(',').next()?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_channel_answer_must_be_a_bare_version() {
        assert_eq!(exact("2.1.346"), Some(Version(2, 1, 346)));
        assert_eq!(exact("2.1.346-beta"), None);
        assert_eq!(exact("<html>"), None);
    }
}
