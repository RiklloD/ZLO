//! The backend's readiness checks in the person's words. The backend speaks
//! to whoever hosts ZLO for others: on a computer of one's own its "dev-only
//! profile" is the normal way to run, and no fault.

use zlo_client::product_wire::{RebornOperatorStatusCheck, RebornOperatorStatusState as State};

/// One line of the readiness card.
#[derive(Debug, PartialEq)]
pub struct Line {
    pub id: String,
    pub name: String,
    pub says: String,
    pub fix: Option<String>,
    pub state: State,
}

/// What a part is for, and what it says while it is well.
fn part(id: &str) -> Option<(&'static str, &'static str)> {
    Some(match id {
        "runtime" => ("Agents", "Threads can run here."),
        "storage" => ("Saved work", "Threads, settings and history are kept."),
        "secrets" => ("Keys and sign-ins", "They can be stored and used."),
        "provider_model" => ("Models", "Threads can call a model."),
        "webui" => ("This app's connection", "Apps and phones can connect."),
        "trigger_poller" => ("Schedules", "Automations start on time."),
        "channels" => ("Channels", ""),
        "extensions" => ("Plugins", ""),
        _ => return None,
    })
}

/// ZLO runs for one person, on their own computer.
fn personal(checks: &[RebornOperatorStatusCheck]) -> bool {
    checks
        .iter()
        .any(|c| c.summary.contains("reason=dev-only-profile"))
}

/// The checks worth reading, and how they are together.
pub fn lines(checks: &[RebornOperatorStatusCheck]) -> (State, Vec<Line>) {
    let personal = personal(checks);
    let lines: Vec<Line> = checks
        .iter()
        // Nothing looks after these yet: no news about this computer.
        .filter(|c| c.status != State::Unsupported)
        .filter(|c| !(personal && c.summary.contains("reason=dev-only-profile")))
        .map(|c| {
            // Kept for one person, not hosted: that is all "degraded" says.
            let own = personal && c.id == "runtime" && c.status == State::Degraded;
            let state = if own { State::Ready } else { c.status };
            let well = part(&c.id).filter(|(_, says)| state == State::Ready && !says.is_empty());
            Line {
                id: c.id.clone(),
                name: part(&c.id).map_or_else(|| c.id.replace('_', " "), |(name, _)| name.into()),
                says: well.map_or_else(|| c.summary.clone(), |(_, says)| says.into()),
                fix: c.remediation.clone().filter(|_| state != State::Ready),
                state,
            }
        })
        .collect();
    let overall = [State::Blocked, State::NotConfigured, State::Degraded]
        .into_iter()
        .find(|worst| lines.iter().any(|l| l.state == *worst))
        .unwrap_or(State::Ready);
    (overall, lines)
}

#[cfg(test)]
mod tests {
    use super::*;
    use zlo_client::product_wire::RebornOperatorStatusSeverity as Severity;

    fn check(id: &str, status: State, summary: &str) -> RebornOperatorStatusCheck {
        RebornOperatorStatusCheck {
            id: id.into(),
            status,
            severity: Severity::Info,
            summary: summary.into(),
            remediation: Some("do something".into()),
        }
    }

    /// A healthy install on one's own computer read "Blocked", in red.
    #[test]
    fn a_computer_of_ones_own_is_ready() {
        let checks = [
            check(
                "runtime",
                State::Degraded,
                "Reborn profile Standalone is DevOnly",
            ),
            check("storage", State::Ready, "turn coordinator service is ready"),
            check("channels", State::Unsupported, "probes are not wired yet"),
            check(
                "readiness_composition_profile",
                State::Blocked,
                "readiness diagnostic: component=composition_profile, reason=dev-only-profile",
            ),
        ];
        let (overall, lines) = lines(&checks);
        assert_eq!(overall, State::Ready);
        let read: Vec<_> = lines.iter().map(|l| (&*l.name, &*l.says, &l.fix)).collect();
        assert_eq!(
            read,
            [
                ("Agents", "Threads can run here.", &None),
                (
                    "Saved work",
                    "Threads, settings and history are kept.",
                    &None
                ),
            ]
        );
    }

    /// A real fault keeps the backend's own words and what clears it.
    #[test]
    fn a_fault_still_shows() {
        let checks = [
            check("runtime", State::Ready, "fine"),
            check("secrets", State::Blocked, "the key store is locked"),
        ];
        let (overall, lines) = lines(&checks);
        assert_eq!(overall, State::Blocked);
        assert_eq!(lines[1].says, "the key store is locked");
        assert_eq!(lines[1].fix.as_deref(), Some("do something"));
        // Hosted for others, the same profile is a fault.
        let hosted = [check("runtime", State::Degraded, "a preview")];
        assert_eq!(super::lines(&hosted).0, State::Degraded);
    }
}
