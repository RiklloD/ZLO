//! This machine's CPU, memory and disk headroom (and how hot its CPU runs): for load balancing new
//! work across linked environments, and for the app's Computer tab. Best
//! effort: a reading that fails reports zeros (or no CPU share), which
//! [`EnvironmentResources::pressure`] treats as idle.

use std::sync::Mutex;
use std::time::{Duration, Instant};

use ironclaw_product_contracts::peer::EnvironmentResources;

/// Read the current load, CPU share, memory and disk.
pub async fn probe() -> EnvironmentResources {
    tokio::task::spawn_blocking(|| {
        let mut resources = read();
        resources.cpu_usage = cpu_usage();
        (resources.disk_total_bytes, resources.disk_available_bytes) = disk();
        resources.cpu_temperature_c = crate::temperature::cpu_celsius();
        resources
    })
    .await
    .unwrap_or_default()
}

/// CPU time counted since boot, summed over every core.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct CpuTicks {
    busy: u64,
    total: u64,
}

/// The share of `to`'s CPU time since `from` that was busy.
fn busy_share(from: CpuTicks, to: CpuTicks) -> Option<f64> {
    let total = to.total.checked_sub(from.total).filter(|t| *t > 0)?;
    let busy = to.busy.checked_sub(from.busy)?;
    Some((busy as f64 / total as f64).clamp(0.0, 1.0))
}

/// A share is measured between two readings. Readings closer than this
/// reuse the last share: a few ticks apart they would only be noise.
const CPU_WINDOW_MIN: Duration = Duration::from_millis(500);
/// A reading older than this is not measured against.
const CPU_WINDOW_MAX: Duration = Duration::from_secs(30);
/// How long the first reading waits for a second one to measure against.
const CPU_FIRST_WINDOW: Duration = Duration::from_millis(200);

/// The reading before, when it was taken and the share it gave.
static LAST_CPU: Mutex<Option<(Instant, CpuTicks, Option<f64>)>> = Mutex::new(None);

/// CPU in use since the reading before (the first reading measures a
/// short window of its own). Callers share one history, so whoever asks
/// gets the share since anyone last asked.
fn cpu_usage() -> Option<f64> {
    let last = *LAST_CPU.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((at, _, share)) = last
        && at.elapsed() < CPU_WINDOW_MIN
        && share.is_some()
    {
        return share;
    }
    let mut now = cpu_ticks()?;
    let from = match last {
        // A reading from long ago would average the hours since: measure
        // a short window instead.
        Some((at, ticks, _)) if now.total > ticks.total && at.elapsed() <= CPU_WINDOW_MAX => ticks,
        _ => {
            let first = now;
            std::thread::sleep(CPU_FIRST_WINDOW);
            now = cpu_ticks()?;
            first
        }
    };
    let share = busy_share(from, now);
    *LAST_CPU.lock().unwrap_or_else(|e| e.into_inner()) = Some((Instant::now(), now, share));
    share
}

/// `cpu  user nice system idle iowait irq softirq steal …`: idle and
/// iowait are the time not spent working.
#[cfg(any(target_os = "linux", test))]
fn parse_proc_stat(stat: &str) -> Option<CpuTicks> {
    let mut fields = stat.lines().next()?.split_whitespace();
    if fields.next()? != "cpu" {
        return None;
    }
    // guest and guest_nice (fields 9 and 10) are already inside user and nice.
    let ticks: Vec<u64> = fields.take(8).filter_map(|f| f.parse().ok()).collect();
    if ticks.len() < 4 {
        return None;
    }
    let total: u64 = ticks.iter().sum();
    let idle = ticks[3] + ticks.get(4).copied().unwrap_or(0);
    Some(CpuTicks {
        busy: total.saturating_sub(idle),
        total,
    })
}

#[cfg(target_os = "linux")]
fn cpu_ticks() -> Option<CpuTicks> {
    parse_proc_stat(&std::fs::read_to_string("/proc/stat").ok()?)
}

#[cfg(target_os = "macos")]
fn cpu_ticks() -> Option<CpuTicks> {
    let mut info = libc::host_cpu_load_info {
        cpu_ticks: [0; libc::CPU_STATE_MAX as usize],
    };
    let mut count = (std::mem::size_of::<libc::host_cpu_load_info>()
        / std::mem::size_of::<libc::integer_t>())
        as libc::mach_msg_type_number_t;
    // Every `mach_host_self` call adds a reference to the host port's send
    // right; asked for once, a long-running backend never runs out of them.
    static HOST: std::sync::OnceLock<libc::mach_port_t> = std::sync::OnceLock::new();
    #[allow(deprecated)] // libc points at the `mach2` crate; one call does not earn a dependency.
    // SAFETY: takes no arguments and returns this task's host port.
    let host = *HOST.get_or_init(|| unsafe { libc::mach_host_self() });
    // SAFETY: `info` is a `host_cpu_load_info` and `count` its length in
    // `integer_t`s, as `HOST_CPU_LOAD_INFO` asks; the kernel writes at most
    // `count` of them. `host` is this task's own send right.
    #[allow(deprecated)]
    let status = unsafe {
        libc::host_statistics(
            host,
            libc::HOST_CPU_LOAD_INFO,
            (&raw mut info).cast(),
            &raw mut count,
        )
    };
    if status != libc::KERN_SUCCESS {
        return None;
    }
    let total: u64 = info.cpu_ticks.iter().map(|t| u64::from(*t)).sum();
    let idle = u64::from(info.cpu_ticks[libc::CPU_STATE_IDLE as usize]);
    Some(CpuTicks {
        busy: total - idle,
        total,
    })
}

#[cfg(windows)]
fn cpu_ticks() -> Option<CpuTicks> {
    let (busy, total) = ironclaw_host_os::machine::cpu_time().ok()?; // silent-ok: best effort, see the module docs
    Some(CpuTicks { busy, total })
}

#[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
fn cpu_ticks() -> Option<CpuTicks> {
    None
}

/// The size of the volume that holds the home folder, and how much of it
/// is free to use: `(total, available)` bytes, zeros when unread.
#[cfg(unix)]
#[allow(clippy::unnecessary_cast)] // the fields' widths differ by platform
fn disk() -> (u64, u64) {
    use std::os::unix::ffi::OsStrExt;
    let home = std::env::var_os("HOME").unwrap_or_else(|| "/".into());
    let Ok(path) = std::ffi::CString::new(home.as_bytes()) else {
        return (0, 0);
    };
    let mut stat = std::mem::MaybeUninit::<libc::statvfs>::uninit();
    // SAFETY: `path` is a NUL-terminated string and `stat` room for one
    // `statvfs`, which the call fills when it returns 0.
    let stat = unsafe {
        if libc::statvfs(path.as_ptr(), stat.as_mut_ptr()) != 0 {
            return (0, 0);
        }
        stat.assume_init()
    };
    let block = stat.f_frsize as u64;
    (
        (stat.f_blocks as u64).saturating_mul(block),
        (stat.f_bavail as u64).saturating_mul(block),
    )
}

#[cfg(windows)]
fn disk() -> (u64, u64) {
    let home = std::env::var_os("USERPROFILE").unwrap_or_else(|| r"C:\".into());
    ironclaw_host_os::machine::disk(home.as_ref()).unwrap_or_default() // silent-ok: best effort, see the module docs
}

#[cfg(not(any(unix, windows)))]
fn disk() -> (u64, u64) {
    (0, 0)
}

fn cpu_count() -> u32 {
    std::thread::available_parallelism()
        .map(|n| u32::try_from(n.get()).unwrap_or(u32::MAX))
        .unwrap_or(0)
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
    EnvironmentResources {
        cpu_count: cpu_count(),
        load_1m,
        memory_total_bytes: field("MemTotal:"),
        memory_available_bytes: field("MemAvailable:"),
        ..EnvironmentResources::default()
    }
}

#[cfg(target_os = "macos")]
fn read() -> EnvironmentResources {
    // The app reads this every couple of seconds while its Computer tab
    // shows: the load comes from a call and the memory size is read once,
    // so a reading starts one process (`vm_stat`), not three.
    static MEMORY_TOTAL: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    let total = *MEMORY_TOTAL.get_or_init(|| {
        std::process::Command::new("/usr/sbin/sysctl")
            .args(["-n", "hw.memsize"])
            .output()
            .ok()
            .filter(|out| out.status.success())
            .and_then(|out| String::from_utf8_lossy(&out.stdout).trim().parse().ok())
            .unwrap_or(0)
    });
    let mut load = [0.0_f64; 1];
    // SAFETY: `load` has room for the one average asked for.
    let load_1m = if unsafe { libc::getloadavg(load.as_mut_ptr(), 1) } == 1 {
        load[0]
    } else {
        0.0
    };
    let available = vm_stat_available().unwrap_or(0).min(total);
    EnvironmentResources {
        cpu_count: cpu_count(),
        load_1m,
        memory_total_bytes: total,
        memory_available_bytes: available,
        ..EnvironmentResources::default()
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

/// Windows keeps no load average: the CPU share says how busy it is.
#[cfg(windows)]
fn read() -> EnvironmentResources {
    let (total, available) = ironclaw_host_os::machine::memory().unwrap_or_default(); // silent-ok: best effort, see the module docs
    EnvironmentResources {
        cpu_count: cpu_count(),
        memory_total_bytes: total,
        memory_available_bytes: available,
        ..EnvironmentResources::default()
    }
}

#[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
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
        #[cfg(any(target_os = "linux", target_os = "macos", windows))]
        {
            assert!(r.memory_total_bytes > 0);
            let cpu = r.cpu_usage.expect("a CPU share");
            assert!((0.0..=1.0).contains(&cpu), "{cpu}");
            assert!(r.disk_total_bytes > 0);
            assert!(r.disk_available_bytes <= r.disk_total_bytes);
            // Virtual machines and CI runners have no sensors; a reading
            // that is there is a believable one.
            if let Some(t) = r.cpu_temperature_c {
                assert!((1.0..150.0).contains(&t), "{t}");
            }
        }
    }

    #[test]
    fn proc_stat_counts_idle_and_iowait_as_not_busy() {
        let stat = "cpu  100 0 50 800 50 0 0 0 0 0\ncpu0 1 2 3 4 5 6 7 8 9 10\n";
        let ticks = super::parse_proc_stat(stat).expect("ticks");
        assert_eq!((ticks.busy, ticks.total), (150, 1000));
        assert_eq!(super::parse_proc_stat("intr 1 2 3"), None);
    }

    #[test]
    fn the_share_is_the_busy_part_of_the_time_between_two_readings() {
        let at = |busy, total| super::CpuTicks { busy, total };
        assert_eq!(super::busy_share(at(100, 1000), at(175, 1100)), Some(0.75));
        // No time passed, or a counter went backwards: nothing to say.
        assert_eq!(super::busy_share(at(100, 1000), at(100, 1000)), None);
        assert_eq!(super::busy_share(at(100, 1000), at(50, 1100)), None);
    }
}
