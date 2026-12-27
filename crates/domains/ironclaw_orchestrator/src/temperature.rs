//! How hot this machine's CPU runs: the hottest die sensor, in °C, for
//! the app's Computer tab. Best effort and needs no privileges: `None`
//! where the platform has no sensor we can read (virtual machines, Intel
//! Macs, Windows).

/// A sensor reading outside this range is a sensor that is not wired up
/// (Apple's PMU reports one at -9199 °C), not a temperature.
#[cfg(any(unix, test))]
const BELIEVABLE: std::ops::Range<f64> = 1.0..150.0;

/// The hottest CPU die right now.
pub(crate) fn cpu_celsius() -> Option<f64> {
    read()
}

/// The hottest of the readings that are believable.
#[cfg(any(unix, test))]
fn hottest(readings: impl IntoIterator<Item = f64>) -> Option<f64> {
    readings
        .into_iter()
        .filter(|t| BELIEVABLE.contains(t))
        .reduce(f64::max)
}

// ── Linux: hwmon, then thermal zones ──

/// One hwmon chip: its driver name and its `temp*` sensors as
/// (label, millidegrees).
#[cfg(any(target_os = "linux", test))]
struct Chip {
    name: String,
    sensors: Vec<(Option<String>, i64)>,
}

/// hwmon drivers that measure the CPU package or dies.
#[cfg(any(target_os = "linux", test))]
const CPU_CHIPS: &[&str] = &[
    "coretemp",    // Intel
    "k10temp",     // AMD
    "zenpower",    // AMD, out-of-tree
    "k8temp",      // old AMD
    "cpu_thermal", // Raspberry Pi and other ARM boards
    "cpu-thermal",
    "soc_thermal",
];

/// The CPU temperature the chips report: from a CPU driver, its package
/// or die sensor where it labels one (Intel `Package id N`, AMD `Tdie`),
/// then AMD's `Tctl` (on some Ryzen and Threadripper parts it runs 10 to
/// 27 °C above the die, for the fans), else the hottest of its sensors.
#[cfg(any(target_os = "linux", test))]
fn from_chips(chips: &[Chip]) -> Option<f64> {
    let cpu: Vec<&(Option<String>, i64)> = chips
        .iter()
        .filter(|c| CPU_CHIPS.contains(&c.name.as_str()))
        .flat_map(|c| c.sensors.iter())
        .collect();
    let labelled = |wanted: fn(&str) -> bool| {
        hottest(
            cpu.iter()
                .filter(|(label, _)| label.as_deref().is_some_and(wanted))
                .map(|(_, milli)| *milli as f64 / 1000.0),
        )
    };
    labelled(|l| l.starts_with("Package id") || l == "Tdie")
        .or_else(|| labelled(|l| l == "Tctl"))
        .or_else(|| hottest(cpu.iter().map(|(_, milli)| *milli as f64 / 1000.0)))
}

/// Thermal zones that are the CPU, by their `type`.
#[cfg(any(target_os = "linux", test))]
fn from_zones(zones: &[(String, i64)]) -> Option<f64> {
    hottest(
        zones
            .iter()
            .filter(|(kind, _)| {
                matches!(
                    kind.as_str(),
                    "x86_pkg_temp" | "cpu-thermal" | "cpu_thermal" | "soc_thermal" | "cpu"
                )
            })
            .map(|(_, milli)| *milli as f64 / 1000.0),
    )
}

#[cfg(target_os = "linux")]
fn read() -> Option<f64> {
    use std::fs;
    use std::path::Path;
    let text = |path: &Path| -> Option<String> {
        // silent-ok: a sensor file that cannot be read is a sensor not shown
        fs::read_to_string(path).ok().map(|s| s.trim().to_string())
    };
    let mut chips = Vec::new();
    // silent-ok: no hwmon class (a container) means no chips to read
    if let Ok(dir) = fs::read_dir("/sys/class/hwmon") {
        for entry in dir.flatten() {
            let path = entry.path();
            let Some(name) = text(&path.join("name")) else {
                continue;
            };
            let mut sensors = Vec::new();
            for file in fs::read_dir(&path).into_iter().flatten().flatten() {
                let file_name = file.file_name();
                let Some(id) = file_name
                    .to_str()
                    .and_then(|f| f.strip_prefix("temp")?.strip_suffix("_input"))
                else {
                    continue;
                };
                let Some(milli) = text(&file.path()).and_then(|v| v.parse::<i64>().ok()) else {
                    continue;
                };
                sensors.push((text(&path.join(format!("temp{id}_label"))), milli));
            }
            chips.push(Chip { name, sensors });
        }
    }
    from_chips(&chips).or_else(|| {
        let zones: Vec<(String, i64)> = fs::read_dir("/sys/class/thermal")
            .into_iter()
            .flatten()
            .flatten()
            .filter_map(|zone| {
                let path = zone.path();
                let kind = text(&path.join("type"))?;
                let milli = text(&path.join("temp"))?.parse().ok()?;
                Some((kind, milli))
            })
            .collect();
        from_zones(&zones)
    })
}

// ── macOS: the IOHID temperature services ──

/// Apple silicon names its CPU die sensors `PMU tdie<N>` (and `PMU2
/// tdie<N>` on the second die); the rest are the battery, the SSD and
/// board sensors.
#[cfg(any(target_os = "macos", test))]
fn is_cpu_die(product: &str) -> bool {
    product.contains("tdie")
}

#[cfg(target_os = "macos")]
mod iohid {
    //! The IOHID event system, as Activity-Monitor-style tools read it:
    //! services matched on Apple's vendor usage page, temperature events.
    //! Private to IOKit but stable since the M1, and it needs no root
    //! (`powermetrics` and the SMC do).

    use std::ffi::{c_char, c_int, c_void};

    type CfRef = *const c_void;

    #[repr(C)]
    struct Opaque {
        _private: [u8; 0],
    }

    const NUMBER_SINT32: isize = 3; // kCFNumberSInt32Type (a CFIndex)
    const UTF8: u32 = 0x0800_0100; // kCFStringEncodingUTF8
    const EVENT_TEMPERATURE: i64 = 15; // kIOHIDEventTypeTemperature
    const FIELD_TEMPERATURE: i32 = 15 << 16;

    #[link(name = "CoreFoundation", kind = "framework")]
    unsafe extern "C" {
        static kCFTypeDictionaryKeyCallBacks: Opaque;
        static kCFTypeDictionaryValueCallBacks: Opaque;
        fn CFRelease(cf: CfRef);
        fn CFNumberCreate(alloc: CfRef, kind: isize, value: *const c_void) -> CfRef;
        fn CFStringCreateWithCString(alloc: CfRef, s: *const c_char, encoding: u32) -> CfRef;
        fn CFStringGetCString(s: CfRef, buf: *mut c_char, len: isize, encoding: u32) -> u8;
        fn CFGetTypeID(cf: CfRef) -> usize;
        fn CFStringGetTypeID() -> usize;
        fn CFDictionaryCreate(
            alloc: CfRef,
            keys: *const CfRef,
            values: *const CfRef,
            count: isize,
            key_callbacks: *const Opaque,
            value_callbacks: *const Opaque,
        ) -> CfRef;
        fn CFArrayGetCount(array: CfRef) -> isize;
        fn CFArrayGetValueAtIndex(array: CfRef, index: isize) -> CfRef;
    }

    #[link(name = "IOKit", kind = "framework")]
    unsafe extern "C" {
        fn IOHIDEventSystemClientCreate(alloc: CfRef) -> CfRef;
        fn IOHIDEventSystemClientSetMatching(client: CfRef, matching: CfRef) -> c_int;
        fn IOHIDEventSystemClientCopyServices(client: CfRef) -> CfRef;
        fn IOHIDServiceClientCopyProperty(service: CfRef, key: CfRef) -> CfRef;
        fn IOHIDServiceClientCopyEvent(service: CfRef, kind: i64, options: i32, ts: i64) -> CfRef;
        fn IOHIDEventGetFloatValue(event: CfRef, field: i32) -> f64;
    }

    /// A Core Foundation object this code owns: released when dropped.
    struct Owned(CfRef);

    impl Owned {
        fn new(cf: CfRef) -> Option<Self> {
            (!cf.is_null()).then(|| Self(cf))
        }
    }

    impl Drop for Owned {
        fn drop(&mut self) {
            // SAFETY: `self.0` is a non-null object from a Create/Copy call,
            // released exactly once here.
            unsafe { CFRelease(self.0) }
        }
    }

    fn cf_string(s: &std::ffi::CStr) -> Option<Owned> {
        // SAFETY: `s` is NUL-terminated UTF-8; a null allocator is the default.
        Owned::new(unsafe { CFStringCreateWithCString(std::ptr::null(), s.as_ptr(), UTF8) })
    }

    fn cf_i32(v: i32) -> Option<Owned> {
        // SAFETY: `v` is an `i32`, as `kCFNumberSInt32Type` says.
        Owned::new(unsafe {
            CFNumberCreate(std::ptr::null(), NUMBER_SINT32, (&raw const v).cast())
        })
    }

    /// Every temperature service's product name and current reading.
    pub(super) fn readings() -> Vec<(String, f64)> {
        let (Some(page_key), Some(usage_key), Some(product_key)) = (
            cf_string(c"PrimaryUsagePage"),
            cf_string(c"PrimaryUsage"),
            cf_string(c"Product"),
        ) else {
            return Vec::new();
        };
        // Apple's vendor page; usage 5 is its temperature sensors.
        let (Some(page), Some(usage)) = (cf_i32(0xff00), cf_i32(5)) else {
            return Vec::new();
        };
        let keys = [page_key.0, usage_key.0];
        let values = [page.0, usage.0];
        // SAFETY: two keys and two values, all live CF objects; the
        // callbacks are CF's own for CF-typed keys and values.
        let matching = Owned::new(unsafe {
            CFDictionaryCreate(
                std::ptr::null(),
                keys.as_ptr(),
                values.as_ptr(),
                2,
                &raw const kCFTypeDictionaryKeyCallBacks,
                &raw const kCFTypeDictionaryValueCallBacks,
            )
        });
        let Some(matching) = matching else {
            return Vec::new();
        };
        // SAFETY: a null allocator is the default.
        let Some(client) = Owned::new(unsafe { IOHIDEventSystemClientCreate(std::ptr::null()) })
        else {
            return Vec::new();
        };
        // SAFETY: `client` and `matching` are live.
        unsafe { IOHIDEventSystemClientSetMatching(client.0, matching.0) };
        // SAFETY: `client` is live; the array is ours to release.
        let Some(services) = Owned::new(unsafe { IOHIDEventSystemClientCopyServices(client.0) })
        else {
            return Vec::new();
        };
        // SAFETY: `services` is a CFArray.
        let count = unsafe { CFArrayGetCount(services.0) };
        let mut out = Vec::new();
        for ix in 0..count {
            // SAFETY: `ix` is in bounds; the array keeps the service alive.
            let service = unsafe { CFArrayGetValueAtIndex(services.0, ix) };
            if service.is_null() {
                continue;
            }
            // SAFETY: `service` is a live service client; the copy is ours.
            let Some(product) =
                Owned::new(unsafe { IOHIDServiceClientCopyProperty(service, product_key.0) })
            else {
                continue;
            };
            // SAFETY: `product` is a live CF object.
            if unsafe { CFGetTypeID(product.0) != CFStringGetTypeID() } {
                continue;
            }
            let mut buf = [0 as c_char; 128];
            // SAFETY: `buf` has room for `buf.len()` bytes, NUL included.
            if unsafe { CFStringGetCString(product.0, buf.as_mut_ptr(), buf.len() as isize, UTF8) }
                == 0
            {
                continue;
            }
            // SAFETY: CFStringGetCString wrote a NUL-terminated string.
            let name = unsafe { std::ffi::CStr::from_ptr(buf.as_ptr()) }
                .to_string_lossy()
                .into_owned();
            // SAFETY: `service` is live; the event is ours to release.
            let Some(event) = Owned::new(unsafe {
                IOHIDServiceClientCopyEvent(service, EVENT_TEMPERATURE, 0, 0)
            }) else {
                continue;
            };
            // SAFETY: `event` is a live temperature event.
            out.push((name, unsafe {
                IOHIDEventGetFloatValue(event.0, FIELD_TEMPERATURE)
            }));
        }
        out
    }
}

#[cfg(target_os = "macos")]
fn read() -> Option<f64> {
    hottest(
        iohid::readings()
            .into_iter()
            .filter(|(product, _)| is_cpu_die(product))
            .map(|(_, t)| t),
    )
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
fn read() -> Option<f64> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn chip(name: &str, sensors: &[(Option<&str>, i64)]) -> Chip {
        Chip {
            name: name.into(),
            sensors: sensors
                .iter()
                .map(|(l, m)| (l.map(str::to_string), *m))
                .collect(),
        }
    }

    #[test]
    fn intel_reads_its_hottest_package_not_a_core_or_the_nvme() {
        let chips = [
            chip("nvme", &[(Some("Composite"), 71_000)]),
            chip(
                "coretemp",
                &[
                    (Some("Package id 0"), 64_000),
                    (Some("Core 0"), 69_000),
                    (Some("Package id 1"), 66_000),
                ],
            ),
        ];
        assert_eq!(from_chips(&chips), Some(66.0));
    }

    #[test]
    fn amd_reads_tctl_and_an_unlabelled_cpu_chip_its_hottest_sensor() {
        let amd = [chip(
            "k10temp",
            &[(Some("Tctl"), 52_500), (Some("Tccd1"), 58_000)],
        )];
        assert_eq!(from_chips(&amd), Some(52.5));
        // An offset part: Tctl reads high for the fans, Tdie is the die.
        let offset = [chip(
            "k10temp",
            &[(Some("Tctl"), 77_000), (Some("Tdie"), 50_000)],
        )];
        assert_eq!(from_chips(&offset), Some(50.0));
        let pi = [chip("cpu_thermal", &[(None, 48_000), (None, 51_000)])];
        assert_eq!(from_chips(&pi), Some(51.0));
        assert_eq!(from_chips(&[chip("acpitz", &[(None, 27_800)])]), None);
    }

    #[test]
    fn zones_count_only_the_cpu_and_drop_unwired_sensors() {
        let zones = [
            ("acpitz".to_string(), 27_800),
            ("x86_pkg_temp".to_string(), 61_000),
            ("x86_pkg_temp".to_string(), -9_199_000),
        ];
        assert_eq!(from_zones(&zones), Some(61.0));
        assert_eq!(from_zones(&zones[..1]), None);
    }

    #[test]
    fn apple_silicon_counts_its_die_sensors_only() {
        assert!(is_cpu_die("PMU tdie12"));
        assert!(is_cpu_die("PMU2 tdie3"));
        assert!(!is_cpu_die("gas gauge battery"));
        assert!(!is_cpu_die("PMU tdev1"));
        assert!(!is_cpu_die("NAND CH0 temp"));
        assert_eq!(hottest([38.2, -9199.4, 41.6]), Some(41.6));
        assert_eq!(hottest([]), None);
    }
}
