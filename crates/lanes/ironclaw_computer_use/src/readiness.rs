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
//! no such grants.

use std::sync::Arc;

use ironclaw_product_contracts::computer_use::{
    ComputerUseEngineState, ComputerUsePermissionState, ComputerUsePlatform, ComputerUseReadiness,
    ComputerUseReadinessProbe,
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

/// [`ComputerUseReadinessProbe`] for the machine the backend runs on.
pub struct HostComputerUseReadiness {
    platform: ComputerUsePlatform,
    engine: EngineStateSource,
    preflight: Arc<dyn PermissionPreflight>,
}

impl HostComputerUseReadiness {
    /// For `host`: its platform, and its engine as it is at each probe.
    pub fn for_host(host: Arc<ComputerUse>) -> Self {
        let platform = contract_platform(host.platform());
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
        )
    }

    pub fn new(
        platform: ComputerUsePlatform,
        engine: EngineStateSource,
        preflight: Arc<dyn PermissionPreflight>,
    ) -> Self {
        Self {
            platform,
            engine,
            preflight,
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
            )
            .readiness();
            assert!(!without.ready());
        }
        let unsupported = HostComputerUseReadiness::new(
            ComputerUsePlatform::Unsupported,
            Box::new(|| ComputerUseEngineState::Missing),
            Arc::new(Panics),
        )
        .readiness();
        assert!(!unsupported.ready());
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
