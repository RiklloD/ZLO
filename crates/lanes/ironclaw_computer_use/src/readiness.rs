//! Whether computer use can run on this machine: the engine, and on macOS
//! the two permissions it needs (Accessibility for clicks and typing, Screen
//! Recording for window pictures).
//!
//! The engine runs as a child of the backend, so macOS charges both
//! permissions to the process that started the backend, which is the one
//! asking here: what this process is granted is what the engine gets. The
//! checks are the preflight calls (`AXIsProcessTrusted`,
//! `CGPreflightScreenCaptureAccess`): status reads that never prompt and
//! never add the process to a System Settings list. Linux and Windows have
//! no such grants; on Linux the engine instead needs a desktop session to
//! see, and on GNOME Wayland the Shell helper the engine ships
//! (`desktop`), so readiness reports both rather than "ready" on the
//! engine alone.

use std::sync::Arc;

use ironclaw_product_contracts::computer_use::{
    ComputerUseEngineState, ComputerUseLinuxDesktop, ComputerUsePermissionState,
    ComputerUsePlatform, ComputerUseReadiness, ComputerUseReadinessProbe,
};

use crate::engine::EnginePlatform;
use crate::session::ComputerUse;

/// The permission preflight, behind a seam so tests are deterministic.
/// `None` means it cannot be determined here.
pub trait PermissionPreflight: Send + Sync {
    fn accessibility(&self) -> Option<bool>;
    fn screen_recording(&self) -> Option<bool>;
}

/// The host's own preflight: macOS status calls, `None` elsewhere.
#[derive(Debug, Default, Clone, Copy)]
pub struct HostPermissionPreflight;

impl PermissionPreflight for HostPermissionPreflight {
    fn accessibility(&self) -> Option<bool> {
        mac::accessibility()
    }

    fn screen_recording(&self) -> Option<bool> {
        mac::screen_recording()
    }
}

/// Where the engine state comes from: the host, read on every probe, since
/// an engine can be installed or removed while the backend runs.
type EngineStateSource = Box<dyn Fn() -> ComputerUseEngineState + Send + Sync>;

/// Where the Linux desktop state comes from, read on every probe (the
/// person may install the helper or log in again while the backend runs).
/// Only asked on Linux.
pub type LinuxDesktopSource = Box<dyn Fn() -> ComputerUseLinuxDesktop + Send + Sync>;

/// [`ComputerUseReadinessProbe`] for the machine the backend runs on.
pub struct HostComputerUseReadiness {
    platform: ComputerUsePlatform,
    engine: EngineStateSource,
    preflight: Arc<dyn PermissionPreflight>,
    linux: LinuxDesktopSource,
}

impl HostComputerUseReadiness {
    /// For `host`: its platform, and its engine as it is at each probe.
    pub fn for_host(host: Arc<ComputerUse>) -> Self {
        let platform = contract_platform(host.platform());
        let desktop_host = Arc::clone(&host);
        Self::new(
            platform,
            Box::new(move || {
                if host.turned_off() {
                    ComputerUseEngineState::Disabled
                } else if host.attached().is_some() {
                    ComputerUseEngineState::Present
                } else {
                    ComputerUseEngineState::Missing
                }
            }),
            Arc::new(HostPermissionPreflight),
            Box::new(move || {
                let home = std::env::var_os("HOME").map(std::path::PathBuf::from);
                let engine = desktop_host.attached();
                let screen_path = desktop_host.config().virtual_screen.as_ref();
                let virtual_screen =
                    screen_path.is_some_and(|path| crate::screen::available(path.as_ref()));
                crate::desktop::linux_desktop(
                    crate::desktop::Session::current().or_virtual_screen(virtual_screen),
                    home.as_deref(),
                    engine.as_ref().map(|engine| engine.root.as_path()),
                    &crate::desktop::run_bounded,
                )
            }),
        )
    }

    pub fn new(
        platform: ComputerUsePlatform,
        engine: EngineStateSource,
        preflight: Arc<dyn PermissionPreflight>,
        linux: LinuxDesktopSource,
    ) -> Self {
        Self {
            platform,
            engine,
            preflight,
            linux,
        }
    }
}

impl ComputerUseReadinessProbe for HostComputerUseReadiness {
    fn readiness(&self) -> ComputerUseReadiness {
        let engine = (self.engine)();
        if self.platform != ComputerUsePlatform::Macos {
            return ComputerUseReadiness {
                platform: self.platform,
                engine,
                accessibility: ComputerUsePermissionState::NotApplicable,
                screen_recording: ComputerUsePermissionState::NotApplicable,
                linux: (self.platform == ComputerUsePlatform::Linux).then(|| (self.linux)()),
            };
        }
        let state = |granted: Option<bool>| match granted {
            Some(true) => ComputerUsePermissionState::Granted,
            Some(false) => ComputerUsePermissionState::Missing,
            None => ComputerUsePermissionState::Unknown,
        };
        ComputerUseReadiness {
            platform: self.platform,
            engine,
            accessibility: state(self.preflight.accessibility()),
            screen_recording: state(self.preflight.screen_recording()),
            linux: None,
        }
    }
}

fn contract_platform(platform: Option<EnginePlatform>) -> ComputerUsePlatform {
    match platform {
        Some(EnginePlatform::MacosArm64 | EnginePlatform::MacosX86_64) => {
            ComputerUsePlatform::Macos
        }
        Some(EnginePlatform::LinuxX86_64 | EnginePlatform::LinuxArm64) => {
            ComputerUsePlatform::Linux
        }
        Some(EnginePlatform::WindowsX86_64 | EnginePlatform::WindowsArm64) => {
            ComputerUsePlatform::Windows
        }
        None => ComputerUsePlatform::Unsupported,
    }
}

#[cfg(target_os = "macos")]
mod mac {
    #[link(name = "ApplicationServices", kind = "framework")]
    unsafe extern "C" {
        fn AXIsProcessTrusted() -> bool;
    }

    #[link(name = "CoreGraphics", kind = "framework")]
    unsafe extern "C" {
        fn CGPreflightScreenCaptureAccess() -> bool;
    }

    pub(super) fn accessibility() -> Option<bool> {
        // SAFETY: a status query with no arguments; it never prompts.
        Some(unsafe { AXIsProcessTrusted() })
    }

    pub(super) fn screen_recording() -> Option<bool> {
        // SAFETY: a status query with no arguments; it never prompts.
        Some(unsafe { CGPreflightScreenCaptureAccess() })
    }
}

#[cfg(not(target_os = "macos"))]
mod mac {
    pub(super) fn accessibility() -> Option<bool> {
        None
    }

    pub(super) fn screen_recording() -> Option<bool> {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Fixed(Option<bool>, Option<bool>);

    impl PermissionPreflight for Fixed {
        fn accessibility(&self) -> Option<bool> {
            self.0
        }
        fn screen_recording(&self) -> Option<bool> {
            self.1
        }
    }

    use ironclaw_product_contracts::computer_use::{
        ComputerUseDisplayServer, ComputerUseWaylandHelper,
    };

    fn desktop(
        display_server: ComputerUseDisplayServer,
        wayland_helper: ComputerUseWaylandHelper,
    ) -> ComputerUseLinuxDesktop {
        ComputerUseLinuxDesktop {
            display_server,
            gnome: true,
            wayland_helper,
        }
    }

    fn x11() -> LinuxDesktopSource {
        Box::new(|| {
            desktop(
                ComputerUseDisplayServer::X11,
                ComputerUseWaylandHelper::NotNeeded,
            )
        })
    }

    fn probe(
        platform: ComputerUsePlatform,
        engine: ComputerUseEngineState,
        ax: Option<bool>,
        screen: Option<bool>,
    ) -> ComputerUseReadiness {
        HostComputerUseReadiness::new(
            platform,
            Box::new(move || engine),
            Arc::new(Fixed(ax, screen)),
            Box::new(|| panic!("desktop read off Linux")),
        )
        .readiness()
    }

    #[test]
    fn readiness_reports_each_permission_from_the_preflight() {
        use ComputerUsePermissionState::*;
        let ready = probe(
            ComputerUsePlatform::Macos,
            ComputerUseEngineState::Present,
            Some(true),
            Some(true),
        );
        assert!(ready.ready());
        let screen = probe(
            ComputerUsePlatform::Macos,
            ComputerUseEngineState::Present,
            Some(true),
            Some(false),
        );
        assert_eq!(
            (screen.accessibility, screen.screen_recording),
            (Granted, Missing)
        );
        assert!(!screen.ready());
        let unknown = probe(
            ComputerUsePlatform::Macos,
            ComputerUseEngineState::Present,
            None,
            Some(true),
        );
        assert_eq!(unknown.accessibility, Unknown);
        assert!(!unknown.ready());
        let no_engine = probe(
            ComputerUsePlatform::Macos,
            ComputerUseEngineState::Missing,
            Some(true),
            Some(true),
        );
        assert!(!no_engine.ready());
    }

    #[test]
    fn linux_and_windows_need_only_the_engine_and_are_never_probed() {
        struct Panics;
        impl PermissionPreflight for Panics {
            fn accessibility(&self) -> Option<bool> {
                panic!("probed off macOS")
            }
            fn screen_recording(&self) -> Option<bool> {
                panic!("probed off macOS")
            }
        }
        for platform in [ComputerUsePlatform::Linux, ComputerUsePlatform::Windows] {
            let with = HostComputerUseReadiness::new(
                platform,
                Box::new(|| ComputerUseEngineState::Present),
                Arc::new(Panics),
                x11(),
            )
            .readiness();
            assert_eq!(
                with.accessibility,
                ComputerUsePermissionState::NotApplicable
            );
            assert!(with.ready(), "{platform:?} with an engine is ready");
            let without = HostComputerUseReadiness::new(
                platform,
                Box::new(|| ComputerUseEngineState::Missing),
                Arc::new(Panics),
                x11(),
            )
            .readiness();
            assert!(!without.ready());
        }
        let unsupported = HostComputerUseReadiness::new(
            ComputerUsePlatform::Unsupported,
            Box::new(|| ComputerUseEngineState::Missing),
            Arc::new(Panics),
            Box::new(|| panic!("desktop read off Linux")),
        )
        .readiness();
        assert!(!unsupported.ready());
        assert_eq!(unsupported.linux, None);
    }

    /// An engine on disk is not enough on Linux: with no desktop session it
    /// sees no windows, and on GNOME Wayland it needs its Shell helper
    /// installed and loaded. Each case says what to do.
    #[test]
    fn linux_is_not_ready_without_a_desktop_or_its_wayland_helper() {
        use ComputerUseDisplayServer::{None as Headless, Wayland, X11};
        use ComputerUseWaylandHelper::{Active, Missing, NotLoaded, NotNeeded, Unsupported};
        let linux = |display, helper| {
            HostComputerUseReadiness::new(
                ComputerUsePlatform::Linux,
                Box::new(|| ComputerUseEngineState::Present),
                Arc::new(Fixed(None, None)),
                Box::new(move || desktop(display, helper)),
            )
            .readiness()
        };
        for (display, helper, ready, says) in [
            (X11, NotNeeded, true, None),
            (Wayland, Active, true, None),
            (
                Wayland,
                Missing,
                false,
                Some("install the GNOME Wayland helper"),
            ),
            (Wayland, NotLoaded, false, Some("log out and back in")),
            (
                Wayland,
                Unsupported,
                false,
                Some("GNOME 50+ for session safety"),
            ),
            (Wayland, Unsupported, false, Some("will not enable it")),
            (
                Wayland,
                Unsupported,
                false,
                Some("Open Computer Use engine"),
            ),
            (Headless, NotNeeded, false, Some("no desktop session")),
        ] {
            let readiness = linux(display, helper);
            assert_eq!(readiness.ready(), ready, "{display:?} {helper:?}");
            match says {
                Some(words) => assert!(
                    readiness
                        .linux_guidance()
                        .is_some_and(|g| g.contains(words)),
                    "{display:?} {helper:?}: {:?}",
                    readiness.linux_guidance()
                ),
                None => assert_eq!(readiness.linux_guidance(), None),
            }
        }
        // GNOME 50+ is never told that a login will help.
        let unsupported = linux(Wayland, Unsupported)
            .linux_guidance()
            .unwrap_or_default();
        assert!(
            !unsupported.contains("log out and back in"),
            "{unsupported}"
        );
    }

    #[test]
    fn the_engine_state_follows_the_host_as_it_changes() {
        let host = Arc::new(ComputerUse::new(crate::ComputerUseConfig::default()));
        let readiness = HostComputerUseReadiness::for_host(Arc::clone(&host));
        assert_eq!(
            readiness.readiness().engine,
            ComputerUseEngineState::Missing
        );
    }
}
