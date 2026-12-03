//! This machine's CPU and memory headroom, for load balancing new work
//! across linked environments. Best effort: a reading that fails reports
//! zeros, which [`EnvironmentResources::pressure`] treats as idle.

use ironclaw_product_contracts::peer::EnvironmentResources;

/// Read the current load and memory.
pub async fn probe() -> EnvironmentResources {
    tokio::task::spawn_blocking(read).await.unwrap_or_default()
}

fn cpu_count() -> u32 {
    std::thread::available_parallelism()
        .map(|n| u32::try_from(n.get()).unwrap_or(u32::MAX))
        .unwrap_or(0)
}

/// Parse a Linux cgroup memory limit file (`memory.max` or `memory.limit_in_bytes`).
/// Returns `None` for unlimited (`"max"` or cgroup v1 sentinel values near `i64::MAX`).
#[cfg(any(target_os = "linux", test))]
fn parse_cgroup_memory_limit(raw: &str) -> Option<u64> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed == "max" {
        return None;
    }
    let bytes = trimmed.parse::<u64>().ok()?;
    // Cgroup v1 reports ~9 EiB (PAGE_COUNTER_MAX) when no limit is configured.
    if bytes == 0 || bytes >= (1_u64 << 60) {
        return None;
    }
    Some(bytes)
}

/// Clamp host `/proc/meminfo` readings to a container's cgroup memory limit.
/// `cgroup_inactive_file` (reclaimable page cache from `memory.stat`) is
/// subtracted from `cgroup_current` so heavy file I/O (e.g. Cargo builds) does
/// not make available container memory look artificially low.
#[cfg(any(target_os = "linux", test))]
fn apply_cgroup_memory_limit(
    host_total: u64,
    host_available: u64,
    cgroup_limit: Option<u64>,
    cgroup_current: Option<u64>,
    cgroup_inactive_file: Option<u64>,
) -> (u64, u64) {
    let Some(limit) = cgroup_limit else {
        return (host_total, host_available);
    };
    let effective_total = if host_total == 0 {
        limit
    } else {
        host_total.min(limit)
    };
    let cgroup_available = match cgroup_current {
        Some(used) => {
            let working_set = used.saturating_sub(cgroup_inactive_file.unwrap_or(0));
            limit.saturating_sub(working_set)
        }
        None => effective_total,
    };
    let effective_available = if host_available == 0 {
        cgroup_available.min(effective_total)
    } else {
        host_available.min(cgroup_available).min(effective_total)
    };
    (effective_total, effective_available)
}

#[cfg(any(target_os = "linux", test))]
fn parse_cgroup_stat_field(stat: &str, key: &str) -> Option<u64> {
    stat.lines().find_map(|line| {
        let mut parts = line.split_whitespace();
        (parts.next()? == key).then(|| parts.next()?.parse::<u64>().ok())?
    })
}

/// Reads the container root cgroup (`/sys/fs/cgroup/...`). Covers Docker/OCI
/// containers; host processes inside a nested systemd slice without a cgroup
/// namespace still fall back to host `/proc/meminfo`.
#[cfg(target_os = "linux")]
fn read_cgroup_memory() -> (Option<u64>, Option<u64>, Option<u64>) {
    // Cgroup v2 unified hierarchy.
    if let Ok(raw_max) = std::fs::read_to_string("/sys/fs/cgroup/memory.max") {
        let limit = parse_cgroup_memory_limit(&raw_max);
        let current = std::fs::read_to_string("/sys/fs/cgroup/memory.current")
            .ok()
            .and_then(|raw| raw.trim().parse::<u64>().ok());
        let inactive_file = std::fs::read_to_string("/sys/fs/cgroup/memory.stat")
            .ok()
            .and_then(|raw| parse_cgroup_stat_field(&raw, "inactive_file"));
        return (limit, current, inactive_file);
    }
    // Cgroup v1 fallback.
    if let Ok(raw_limit) = std::fs::read_to_string("/sys/fs/cgroup/memory/memory.limit_in_bytes") {
        let limit = parse_cgroup_memory_limit(&raw_limit);
        let current = std::fs::read_to_string("/sys/fs/cgroup/memory/memory.usage_in_bytes")
            .ok()
            .and_then(|raw| raw.trim().parse::<u64>().ok());
        let inactive_file = std::fs::read_to_string("/sys/fs/cgroup/memory/memory.stat")
            .ok()
            .and_then(|raw| parse_cgroup_stat_field(&raw, "total_inactive_file"));
        return (limit, current, inactive_file);
    }
    (None, None, None)
}

#[cfg(target_os = "linux")]
fn read() -> EnvironmentResources {
    let load_1m = std::fs::read_to_string("/proc/loadavg")
        .ok()
        .and_then(|raw| raw.split_whitespace().next()?.parse().ok())
        .unwrap_or(0.0);
    let meminfo = std::fs::read_to_string("/proc/meminfo").unwrap_or_default();
    let field = |name: &str| -> u64 {
        meminfo
            .lines()
            .find(|line| line.starts_with(name))
            .and_then(|line| line.split_whitespace().nth(1)?.parse::<u64>().ok())
            .map_or(0, |kib| kib.saturating_mul(1024))
    };
    let (cgroup_limit, cgroup_current, cgroup_inactive_file) = read_cgroup_memory();
    let (memory_total_bytes, memory_available_bytes) = apply_cgroup_memory_limit(
        field("MemTotal:"),
        field("MemAvailable:"),
        cgroup_limit,
        cgroup_current,
        cgroup_inactive_file,
    );
    EnvironmentResources {
        cpu_count: cpu_count(),
        load_1m,
        memory_total_bytes,
        memory_available_bytes,
        active_turns: 0,
    }
}

#[cfg(target_os = "macos")]
fn read() -> EnvironmentResources {
    fn sysctl(name: &str) -> Option<String> {
        let out = std::process::Command::new("/usr/sbin/sysctl")
            .args(["-n", name])
            .output()
            .ok()?;
        out.status
            .success()
            .then(|| String::from_utf8_lossy(&out.stdout).trim().to_string())
    }
    // `{ 1.23 1.10 0.98 }`
    let load_1m = sysctl("vm.loadavg")
        .and_then(|raw| {
            raw.trim_matches(|c| c == '{' || c == '}' || c == ' ')
                .split_whitespace()
                .next()?
                .parse()
                .ok()
        })
        .unwrap_or(0.0);
    let total = sysctl("hw.memsize")
        .and_then(|raw| raw.parse::<u64>().ok())
        .unwrap_or(0);
    let available = vm_stat_available().unwrap_or(0).min(total);
    EnvironmentResources {
        cpu_count: cpu_count(),
        load_1m,
        memory_total_bytes: total,
        memory_available_bytes: available,
        active_turns: 0,
    }
}

/// Free + inactive + speculative + purgeable pages, as Activity Monitor
/// counts memory that can be handed out without pressure.
#[cfg(target_os = "macos")]
fn vm_stat_available() -> Option<u64> {
    let out = std::process::Command::new("/usr/bin/vm_stat")
        .output()
        .ok()?;
    let text = String::from_utf8_lossy(&out.stdout);
    let page_size = text
        .lines()
        .next()
        .and_then(|line| {
            let start = line.find("page size of ")? + "page size of ".len();
            line[start..].split_whitespace().next()?.parse::<u64>().ok()
        })
        .unwrap_or(16_384);
    let pages = |name: &str| -> u64 {
        text.lines()
            .find(|line| line.starts_with(name))
            .and_then(|line| {
                line.rsplit(':')
                    .next()?
                    .trim()
                    .trim_end_matches('.')
                    .parse()
                    .ok()
            })
            .unwrap_or(0)
    };
    let free = pages("Pages free")
        + pages("Pages inactive")
        + pages("Pages speculative")
        + pages("Pages purgeable");
    Some(free.saturating_mul(page_size))
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
fn read() -> EnvironmentResources {
    EnvironmentResources {
        cpu_count: cpu_count(),
        ..EnvironmentResources::default()
    }
}

#[cfg(test)]
mod tests {
    #[tokio::test]
    async fn the_probe_reports_this_machines_cpus() {
        let r = super::probe().await;
        assert!(r.cpu_count > 0);
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        assert!(r.memory_total_bytes > 0);
    }

    #[test]
    fn cgroup_memory_limit_clamps_host_headroom() {
        assert_eq!(super::parse_cgroup_memory_limit("max\n"), None);
        assert_eq!(
            super::parse_cgroup_memory_limit("9223372036854771712\n"),
            None
        );
        assert_eq!(
            super::parse_cgroup_memory_limit("8589934592\n"),
            Some(8 * 1024 * 1024 * 1024)
        );

        let host_total = 64 * 1024 * 1024 * 1024;
        let host_avail = 48 * 1024 * 1024 * 1024;
        let limit = 8 * 1024 * 1024 * 1024;
        let used = 6 * 1024 * 1024 * 1024;
        let (total, avail) =
            super::apply_cgroup_memory_limit(host_total, host_avail, Some(limit), Some(used), None);
        assert_eq!(total, limit);
        assert_eq!(avail, 2 * 1024 * 1024 * 1024);

        // Reclaimable page cache (`inactive_file`) is excluded from working set.
        let inactive = 3 * 1024 * 1024 * 1024;
        let stat = "anon 3221225472\ninactive_file 3221225472\nactive_file 0\n";
        assert_eq!(
            super::parse_cgroup_stat_field(stat, "inactive_file"),
            Some(inactive)
        );
        let (total_ws, avail_ws) = super::apply_cgroup_memory_limit(
            host_total,
            host_avail,
            Some(limit),
            Some(used),
            Some(inactive),
        );
        assert_eq!(total_ws, limit);
        assert_eq!(avail_ws, 5 * 1024 * 1024 * 1024);

        // Unlimited cgroup preserves host readings.
        assert_eq!(
            super::apply_cgroup_memory_limit(host_total, host_avail, None, Some(used), None),
            (host_total, host_avail)
        );
    }
}
