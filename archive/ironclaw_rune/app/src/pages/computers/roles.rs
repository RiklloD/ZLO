//! Settings → Computers: the words that keep three different things
//! apart on the page, as plain functions the views and tests share.
//!
//! - **Threads**: whether the ZLO app here can open and start threads on a
//!   saved computer (`threads_status`).
//! - **Agents**: the two agent-link directions between this computer and
//!   that one, each with its own status pill (`DirStatus`), and the one
//!   fix the card offers (`AgentFix`).
//! - **Paired devices**: what each device allowed into a computer is
//!   (`DeviceRole`): an agent link, a desktop ZLO app, or a phone — so two
//!   rows that both say "fedora" never look alike, and a revoke says what
//!   it stops.
//!
//! Every function takes the computer names it needs as arguments, so the
//! macOS words ("This Mac") and the Linux words ("This computer") are
//! tested on either OS; the views pass `zlo_client::os_words`.

use zlo_client::environment_access::{DeviceScope, DeviceSummary, PeerLinkAccess};
use zlo_client::peer_link_pair::{Blocker, LinkState};

use crate::pages::common::Tone;
use crate::remote::EnvState;
use crate::remote::linked::access_label;

/// The one-line explanation under the paired-devices heading. `target`
/// is the computer they reach, mid-sentence.
pub(crate) fn devices_explainer(target: &str) -> String {
    format!("Apps and agent links allowed to reach {target}.")
}

/// What each agent-link access level allows, said once on the page (the
/// legend bar under the first computer's Agents rows).
pub(crate) const ACCESS_LEVELS: [(PeerLinkAccess, &str); 3] = [
    (PeerLinkAccess::ReadOnly, "see tasks & threads"),
    (
        PeerLinkAccess::Operate,
        "start, message & stop its own threads",
    ),
    (PeerLinkAccess::Full, "everything local agents can do"),
];

/// The heading over a computer's paired devices. `target` is the computer
/// they reach, mid-sentence ("this Mac", "this computer", "fedora").
pub(crate) fn devices_heading(target: &str) -> String {
    format!("Paired devices on {target}")
}

// ── Threads ──────────────────────────────────────────────────────────────

/// The legacy-token warning, folded into the Threads row.
pub(crate) const LEGACY_TOKEN_NOTE: &str = "Using a legacy token — re-pair for a per-device token.";

/// The one place a saved computer's card says its connection state: the
/// Threads row's pill, and the line under it when there is more to say
/// (why it is blocked, a legacy token).
#[derive(Clone)]
pub(crate) struct ThreadsRow {
    pub pill: &'static str,
    pub tone: Tone,
    /// What a live connection is for, beside the pill.
    pub caption: Option<&'static str>,
    pub note: Option<String>,
}

/// What a connected computer's Threads row allows.
pub(crate) const THREADS_CAPTION: &str = "Open & start threads there";

/// Whether the app can open and start threads on a saved computer.
pub(crate) fn threads_row(st: &EnvState, legacy_token: bool) -> ThreadsRow {
    let (pill, tone) = threads_status(st, legacy_token);
    let note = match st {
        EnvState::Blocked(why) => Some(why.clone()),
        _ if legacy_token => Some(LEGACY_TOKEN_NOTE.to_string()),
        _ => None,
    };
    let caption = matches!(st, EnvState::Connected).then_some(THREADS_CAPTION);
    ThreadsRow {
        pill,
        tone,
        caption,
        note,
    }
}

fn threads_status(st: &EnvState, legacy_token: bool) -> (&'static str, Tone) {
    match st {
        EnvState::Connected if legacy_token => ("Connected", Tone::Warning),
        EnvState::Connected => ("Connected", Tone::Success),
        EnvState::Connecting => ("Connecting…", Tone::Secondary),
        EnvState::Silent => ("Not answering", Tone::Secondary),
        EnvState::Asleep | EnvState::Saved => ("Offline", Tone::Secondary),
        EnvState::Blocked(why) if needs_pairing(why) => ("Needs pairing", Tone::Danger),
        EnvState::Blocked(_) => ("Can't connect", Tone::Danger),
    }
}

fn needs_pairing(why: &str) -> bool {
    let why = why.to_ascii_lowercase();
    why.contains("pair") || why.contains("token") || why.contains("revoked")
}

/// The OS badge beside a computer or device: `None` when the scan did not
/// say.
pub(crate) fn os_badge(os: &str) -> Option<&'static str> {
    let os = os.trim().to_ascii_lowercase();
    match os.as_str() {
        "macos" | "darwin" | "mac" | "osx" => Some("macOS"),
        "linux" => Some("Linux"),
        "windows" => Some("Windows"),
        "android" => Some("Android"),
        "ios" | "ipados" => Some("iOS"),
        _ => None,
    }
}

/// Whether a device's OS string names a phone or tablet. The mesh map
/// and the paired-devices list share it, so they never disagree.
pub(crate) fn is_mobile(os: &str) -> bool {
    let os = os.to_ascii_lowercase();
    ["android", "ios", "iphone", "ipados"]
        .iter()
        .any(|m| os.contains(m))
}

// ── Agents, each way ─────────────────────────────────────────────────────

/// One agent-link direction, as its pill says it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum DirStatus {
    /// Live; the access when the link's record says.
    Linked(Option<PeerLinkAccess>),
    /// The link is there but was revoked (or expired) on the other side.
    Revoked,
    NotLinked,
    /// What stops it, in a few words.
    Blocked(String),
}

impl DirStatus {
    pub(crate) fn pill(&self) -> String {
        match self {
            Self::Linked(Some(access)) => format!("✓ {}", access_label(*access)),
            Self::Linked(None) => "✓ Linked".into(),
            Self::Revoked => "✗ Revoked".into(),
            Self::NotLinked => "— Not linked".into(),
            Self::Blocked(_) => "✗ Blocked".into(),
        }
    }

    /// The reason under a blocked row, on its own wrapping line.
    pub(crate) fn reason(&self) -> Option<&str> {
        match self {
            Self::Blocked(why) => Some(why),
            _ => None,
        }
    }

    pub(crate) fn tone(&self) -> Tone {
        match self {
            Self::Linked(Some(PeerLinkAccess::Full)) => Tone::Warning,
            Self::Linked(_) => Tone::Success,
            Self::Revoked | Self::Blocked(_) => Tone::Danger,
            Self::NotLinked => Tone::Secondary,
        }
    }
}

/// `from → to`, the label of one direction's row.
pub(crate) fn direction_title(from: &str, to: &str) -> String {
    format!("{from} → {to}")
}

/// One direction's status from the last check (`state`) and, when known,
/// the link's own record: its access and whether it was revoked.
/// `target` is the computer the link reaches, `holder` the one that holds
/// it, both mid-sentence.
pub(crate) fn dir_status(
    state: &LinkState,
    record: Option<(PeerLinkAccess, bool)>,
    target: &str,
    holder: &str,
) -> DirStatus {
    match state {
        // Made on this pass: whatever the old record said is gone.
        LinkState::Linked => DirStatus::Linked(record.map(|(access, _)| access)),
        // A stale revoked record never hides a real blocker.
        LinkState::Kept | LinkState::Blocked(Blocker::NotLinked)
            if record.is_some_and(|(_, revoked)| revoked) =>
        {
            DirStatus::Revoked
        }
        LinkState::Kept => DirStatus::Linked(record.map(|(access, _)| access)),
        LinkState::Blocked(Blocker::NotLinked) => DirStatus::NotLinked,
        LinkState::Blocked(Blocker::TargetUnreachableAddress) => {
            DirStatus::Blocked(format!("turn on Tailscale access on {target}"))
        }
        LinkState::Blocked(Blocker::HolderNeedsUpdate) => {
            DirStatus::Blocked(format!("update ZLO on {holder}"))
        }
        LinkState::Blocked(Blocker::TargetNeedsUpdate) => {
            DirStatus::Blocked(format!("update ZLO on {target}"))
        }
        LinkState::Blocked(Blocker::Failed(why)) => {
            DirStatus::Blocked(why.lines().next().unwrap_or_default().to_string())
        }
    }
}

/// The peer-link device `key` holds on this computer (its access, and
/// whether it was revoked here), read from this computer's paired
/// devices. A link made before devices said which environment they run
/// has no id: it is matched by the computer's name.
pub(crate) fn inbound_link_record(
    devices: &[DeviceSummary],
    key: &str,
    label: &str,
) -> Option<(PeerLinkAccess, bool)> {
    let mut best: Option<(u8, PeerLinkAccess, bool)> = None;
    for d in devices {
        let Some(access) = d.peer_link else { continue };
        let by_id = match d.environment_id.as_deref() {
            Some(id) if id == key => true,
            Some(_) => continue,
            None if d.label.trim().eq_ignore_ascii_case(label.trim()) => false,
            None => continue,
        };
        let revoked = d.revoked_at.is_some();
        // Live before revoked, then an id match before a name match.
        let rank = u8::from(!revoked) * 2 + u8::from(by_id);
        if best.is_none_or(|(r, ..)| rank > r) {
            best = Some((rank, access, revoked));
        }
    }
    best.map(|(_, access, revoked)| (access, revoked))
}

/// The compact agent-link mark on a computer's chip in the mesh map.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum LinkMark {
    /// Agents work both ways.
    TwoWay,
    /// Only this computer's agents work there.
    Outbound,
    /// Only that computer's agents work here.
    Inbound,
    /// A direction is blocked: an amber dot.
    Blocked,
    /// A direction was revoked: a red dot.
    Revoked,
}

impl LinkMark {
    /// Said to screen readers and in tests; the chip draws an icon.
    pub(crate) fn words(self) -> &'static str {
        match self {
            Self::TwoWay => "agents linked both ways",
            Self::Outbound => "agents linked one way, to it",
            Self::Inbound => "agents linked one way, from it",
            Self::Revoked => "an agent link was revoked",
            Self::Blocked => "an agent link is blocked",
        }
    }
}

/// The mark for the two directions (`out`: here to there), `None` when no
/// agents are linked either way.
pub(crate) fn link_mark(out: &DirStatus, back: &DirStatus) -> Option<LinkMark> {
    let all = [out, back];
    if all.iter().any(|d| **d == DirStatus::Revoked) {
        return Some(LinkMark::Revoked);
    }
    if all.iter().any(|d| matches!(d, DirStatus::Blocked(_))) {
        return Some(LinkMark::Blocked);
    }
    match (
        matches!(out, DirStatus::Linked(_)),
        matches!(back, DirStatus::Linked(_)),
    ) {
        (true, true) => Some(LinkMark::TwoWay),
        (true, false) => Some(LinkMark::Outbound),
        (false, true) => Some(LinkMark::Inbound),
        (false, false) => None,
    }
}

/// Whether an agent link reaches a cloud rather than a computer of the
/// person's own: every address is a public host (no tailnet name, LAN
/// address or bare hostname).
pub(crate) fn is_cloud_link(urls: &[String]) -> bool {
    !urls.is_empty()
        && urls.iter().all(|url| {
            let host = zlo_client::environments::host_of(url).to_ascii_lowercase();
            if let Ok(ip) = host.as_str().parse::<std::net::Ipv4Addr>() {
                let cgnat = ip.octets()[0] == 100 && (64..128).contains(&ip.octets()[1]);
                return !(ip.is_private() || ip.is_loopback() || ip.is_link_local() || cgnat);
            }
            // An IPv6 literal or a bare hostname has no dot.
            host.contains('.') && !host.ends_with(".ts.net") && !host.ends_with(".local")
        })
}

/// The one button beside a computer's agent rows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum AgentFix {
    /// A direction was revoked.
    Relink,
    /// A direction is missing or blocked.
    LinkBoth,
}

impl AgentFix {
    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Relink => "Re-link agents (Supervised)",
            Self::LinkBoth => "Link both ways (Supervised)",
        }
    }
}

pub(crate) fn agent_fix(out: &DirStatus, back: &DirStatus) -> Option<AgentFix> {
    let all = [out, back];
    if all.iter().any(|d| **d == DirStatus::Revoked) {
        Some(AgentFix::Relink)
    } else if all.iter().all(|d| matches!(d, DirStatus::Linked(_))) {
        None
    } else {
        Some(AgentFix::LinkBoth)
    }
}

// ── Paired devices ───────────────────────────────────────────────────────

/// How many phones are paired: live mobile apps only. A desktop app or an
/// agent link is another computer, which has its own chip and card.
pub(crate) fn phone_count(devices: &[DeviceSummary]) -> usize {
    devices
        .iter()
        .filter(|d| d.revoked_at.is_none() && DeviceRole::of(d) == DeviceRole::Mobile)
        .count()
}

/// The mesh map's phones chip: `None` without a phone.
pub(crate) fn phones_label(devices: &[DeviceSummary]) -> Option<String> {
    match phone_count(devices) {
        0 => None,
        1 => Some("1 phone".into()),
        n => Some(format!("{n} phones")),
    }
}

/// What a paired device is, from its record.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum DeviceRole {
    /// Another computer's agents, with what they may do.
    AgentLink(PeerLinkAccess),
    /// The ZLO phone app.
    Mobile,
    /// The ZLO app on another computer.
    Desktop,
    /// The ZLO app on another computer, allowed only to look.
    DesktopReadOnly,
}

impl DeviceRole {
    pub(crate) fn of(d: &DeviceSummary) -> Self {
        match d.peer_link {
            Some(access) => Self::AgentLink(access),
            None if is_mobile(&d.os) => Self::Mobile,
            None if d.scopes == [DeviceScope::OrchestrationRead] => Self::DesktopReadOnly,
            None => Self::Desktop,
        }
    }

    pub(crate) fn badge(self) -> String {
        match self {
            Self::AgentLink(access) => format!("Agent link · {}", access_label(access)),
            Self::Mobile => "Mobile app".into(),
            Self::Desktop => "Desktop app".into(),
            Self::DesktopReadOnly => "Desktop app · Read only".into(),
        }
    }

    pub(crate) fn tone(self) -> Tone {
        match self {
            Self::AgentLink(PeerLinkAccess::Full) => Tone::Warning,
            _ => Tone::Secondary,
        }
    }

    /// What the device does, in a sentence. `label` is the device's name,
    /// `target` the computer it reaches, mid-sentence.
    pub(crate) fn subtitle(self, label: &str, target: &str) -> String {
        match self {
            Self::AgentLink(PeerLinkAccess::ReadOnly) => {
                format!("Lets {label}'s agents see tasks & threads on {target}")
            }
            Self::AgentLink(PeerLinkAccess::Operate) => {
                format!("Lets {label}'s agents start, message & stop their own threads on {target}")
            }
            Self::AgentLink(PeerLinkAccess::Full) => {
                format!("Lets {label}'s agents do everything local agents can on {target}")
            }
            Self::Mobile => {
                format!("Lets the ZLO phone app on {label} open & start threads on {target}")
            }
            Self::Desktop => format!("Lets you open & start threads from {label}'s ZLO app"),
            Self::DesktopReadOnly => format!("Lets {label} view threads on {target} (read only)"),
        }
    }

    /// The first, arming press.
    pub(crate) fn revoke_label(self) -> &'static str {
        match self {
            Self::AgentLink(_) => "Revoke agent",
            Self::Mobile | Self::Desktop | Self::DesktopReadOnly => "Revoke app",
        }
    }

    /// What stops working, said before the second press.
    pub(crate) fn revoke_warning(self, label: &str, target: &str) -> String {
        match self {
            Self::AgentLink(_) => format!(
                "Agents on {label} will stop working on {target}. You can link them again later."
            ),
            Self::Mobile => {
                format!("The ZLO phone app on {label} will lose access to {target}.")
            }
            Self::Desktop => {
                format!("The ZLO app on {label} can no longer open or start threads on {target}.")
            }
            Self::DesktopReadOnly => {
                format!("The ZLO app on {label} can no longer view threads on {target}.")
            }
        }
    }
}

#[cfg(test)]
#[path = "roles_tests.rs"]
mod tests;
