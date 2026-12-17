//! The linked-computers note an agent's prompt carries while this
//! computer is linked to another (`prompts/linked_machines.md` plus a live
//! roster), read per turn by both prompt paths: the native loop's identity
//! context and the CLI runtimes' `TurnInput::linked_machines`.

use ironclaw_product_contracts::peer::{DeviceFacts, PeerLinkSummary};

use crate::engine::{Engine, Result};
use crate::model::now_ms;
use crate::peer::peer_error;

impl Engine {
    /// The links calls can use now: not revoked, not expired.
    pub(crate) async fn active_links(&self) -> Result<Vec<PeerLinkSummary>> {
        let now = now_ms();
        let links = self.peers()?.links().await.map_err(peer_error)?;
        Ok(links
            .into_iter()
            .filter(|l| !l.revoked && l.expires_at.timestamp_millis() > now)
            .collect())
    }

    /// The linked-computers note for an agent's prompt: what other
    /// computers it can reach and how, with a live roster. `None` when no
    /// link is wired or active, so a lone computer's prompt carries none.
    pub async fn linked_machines_note(&self) -> Option<String> {
        let peers = self.peer_links.get()?;
        let links = match self.active_links().await {
            Ok(links) => links,
            Err(error) => {
                tracing::debug!(%error, "linked computers unreadable; prompt note left out");
                return None;
            }
        };
        if links.is_empty() {
            return None;
        }
        let here = match peers.local_environment().await {
            Ok((_, label)) => label,
            Err(_) => "this computer".to_string(), // silent-ok: a label only
        };
        let mut roster = format!(
            "This computer: {here}{}.\nLinked:",
            device_text(&peers.local_device())
        );
        for link in &links {
            roster.push_str(&format!(
                "\n- {}{}: {} access",
                link.label,
                device_text(&link.device),
                link.access.as_str()
            ));
        }
        Some(format!("{}\n\n{roster}", LINKED_MACHINES_PROMPT.trim()))
    }
}

/// How agents see the network of linked computers (only when one is linked).
const LINKED_MACHINES_PROMPT: &str = include_str!("../prompts/linked_machines.md");

/// ` (macos aarch64, host mbp)`, or nothing when the facts are unknown.
fn device_text(device: &DeviceFacts) -> String {
    let mut parts: Vec<&str> = [device.os.as_deref(), device.arch.as_deref()]
        .into_iter()
        .flatten()
        .collect();
    let host = device.hostname.as_deref().map(|h| format!("host {h}"));
    if let Some(host) = host.as_deref() {
        parts.push(host);
    }
    if parts.is_empty() {
        String::new()
    } else {
        format!(" ({})", parts.join(", "))
    }
}
