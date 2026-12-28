//! Whether this computer runs on a battery of its own.

/// It has a battery: a laptop. `None` when the system does not say.
#[cfg(target_os = "linux")]
pub fn has_battery() -> Option<bool> {
    has_battery_in(std::path::Path::new("/sys/class/power_supply"))
}

/// A mouse or a phone at the cable lists a battery too, in scope `Device`.
#[cfg(target_os = "linux")]
fn has_battery_in(supplies: &std::path::Path) -> Option<bool> {
    let says = |supply: &std::path::Path, name: &str, what: &str| {
        std::fs::read_to_string(supply.join(name)).is_ok_and(|text| text.trim() == what)
    };
    let supplies = std::fs::read_dir(supplies).ok()?; // silent-ok: no such list, not known
    Some(supplies.flatten().any(|supply| {
        let supply = supply.path();
        says(&supply, "type", "Battery") && !says(&supply, "scope", "Device")
    }))
}

/// It has a battery: a laptop. `None` when the system does not say.
#[cfg(target_os = "macos")]
pub fn has_battery() -> Option<bool> {
    let said = std::process::Command::new("/usr/bin/pmset")
        .args(["-g", "batt"])
        .stdin(std::process::Stdio::null())
        .output()
        .ok()?; // silent-ok: not known
    let said = said.status.success().then_some(said.stdout)?;
    Some(String::from_utf8_lossy(&said).contains("InternalBattery"))
}

/// It has a battery: a laptop. `None` when the system does not say.
#[cfg(not(any(target_os = "linux", target_os = "macos")))]
pub fn has_battery() -> Option<bool> {
    None
}

#[cfg(test)]
#[cfg(target_os = "linux")]
mod tests {
    use super::has_battery_in;

    #[test]
    fn a_mouse_makes_no_laptop() {
        let at = tempfile::tempdir().expect("dir");
        let supply = |name: &str, files: &[(&str, &str)]| {
            let dir = at.path().join(name);
            std::fs::create_dir(&dir).expect("supply");
            for (file, text) in files {
                std::fs::write(dir.join(file), format!("{text}\n")).expect("file");
            }
        };
        assert_eq!(has_battery_in(&at.path().join("none")), None);
        supply("AC", &[("type", "Mains")]);
        supply(
            "hidpp_battery_0",
            &[("type", "Battery"), ("scope", "Device")],
        );
        assert_eq!(has_battery_in(at.path()), Some(false));
        supply("BAT0", &[("type", "Battery")]);
        assert_eq!(has_battery_in(at.path()), Some(true));
    }
}
