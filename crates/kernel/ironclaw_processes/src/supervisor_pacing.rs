//! How often the process supervisor polls the journal and sweeps expired
//! leases while it is idle (`crate::supervisor`).

use std::time::Duration;

/// Ceiling for the idle poll backoff; a slower configured poll keeps its own.
/// The poll is only a safety net: `ProcessWakeNotifier` wakes the loop at
/// once on local submissions, resumes, and freed permits.
const IDLE_POLL_CEILING: Duration = Duration::from_secs(30);
/// Ceiling for the lease-recovery sweep while this worker runs nothing.
/// Well inside the default 90 s lease TTL, so another worker's expired lease
/// is still reclaimed promptly; while work runs here the configured interval
/// applies.
const IDLE_RECOVERY_CEILING: Duration = Duration::from_secs(30);
/// The idle poll never grows past this multiple of the configured poll.
const IDLE_POLL_MAX_FACTOR: u32 = 16;

/// Next idle poll after `idle_polls` empty ones in a row: the configured
/// interval doubled per empty poll, capped at the smaller of 16x the
/// interval and `IDLE_POLL_CEILING` (never below the interval itself).
pub(crate) fn idle_poll_delay(base: Duration, idle_polls: u32) -> Duration {
    let cap = base
        .saturating_mul(IDLE_POLL_MAX_FACTOR)
        .min(IDLE_POLL_CEILING.max(base));
    base.saturating_mul(1u32 << idle_polls.min(IDLE_POLL_MAX_FACTOR.ilog2()))
        .min(cap)
}

/// Lease-recovery period while no process runs on this worker: 16x the
/// configured interval, capped at `IDLE_RECOVERY_CEILING` (never below the
/// interval itself).
pub(crate) fn idle_recovery_delay(base: Duration) -> Duration {
    base.saturating_mul(IDLE_POLL_MAX_FACTOR)
        .min(IDLE_RECOVERY_CEILING.max(base))
}

/// Bring the next poll forward to `base` from now, never push it back.
pub(crate) fn rearm_poll(poll: std::pin::Pin<&mut tokio::time::Sleep>, base: Duration) {
    let soon = tokio::time::Instant::now() + base;
    if poll.deadline() > soon {
        poll.reset(soon);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn idle_poll_backs_off_to_its_cap_and_never_below_the_interval() {
        let ms = Duration::from_millis;
        // The turn runner's 200 ms poll doubles up to 16x.
        let steps: Vec<_> = (0..6).map(|n| idle_poll_delay(ms(200), n)).collect();
        assert_eq!(
            steps,
            [ms(200), ms(400), ms(800), ms(1600), ms(3200), ms(3200)]
        );
        // The default 5 s poll backs off to the 30 s ceiling.
        assert_eq!(
            idle_poll_delay(Duration::from_secs(5), 9),
            Duration::from_secs(30)
        );
        // A slower configured poll keeps its own pace.
        assert_eq!(
            idle_poll_delay(Duration::from_secs(60), 9),
            Duration::from_secs(60)
        );
        // Tight test polls stay tight: at most 16x.
        assert_eq!(idle_poll_delay(ms(1), u32::MAX), ms(16));
    }

    #[test]
    fn idle_lease_recovery_widens_to_its_ceiling_and_never_below_the_interval() {
        // The default 10 s sweep widens to 30 s while nothing runs here.
        assert_eq!(
            idle_recovery_delay(Duration::from_secs(10)),
            Duration::from_secs(30)
        );
        // Tight test sweeps stay tight; slow ones keep their own pace.
        assert_eq!(
            idle_recovery_delay(Duration::from_millis(5)),
            Duration::from_millis(80)
        );
        assert_eq!(
            idle_recovery_delay(Duration::from_secs(60)),
            Duration::from_secs(60)
        );
    }
}
