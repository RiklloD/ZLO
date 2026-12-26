//! Provider-neutral security posture for the Docker worker container.
//!
//! Local Docker and Railway both launch the same kind of untrusted worker;
//! they differ only in how IronClaw reaches the Docker daemon and persists
//! `/workspace`. Keep the security-sensitive launch flags here so a provider
//! adapter cannot silently drift to a weaker worker.

use std::path::{Path, PathBuf};

pub(super) const DOCKER_WORKER_USER: &str = "1000:1000";
pub(super) const DOCKER_WORKER_PIDS_LIMIT: i64 = 1024;
pub(super) const DOCKER_WORKER_NANO_CPUS: i64 = 1_000_000_000;
pub(super) const DOCKER_WORKER_CPUS: f64 = DOCKER_WORKER_NANO_CPUS as f64 / 1_000_000_000_f64;
pub(super) const DOCKER_WORKER_TMPFS: &str = "rw,noexec,nosuid,size=64m";
pub(super) const DOCKER_WORKER_LOG_DRIVER: &str = "json-file";
pub(super) const DOCKER_WORKER_LOG_MAX_SIZE: &str = "1m";
pub(super) const DOCKER_WORKER_LOG_MAX_FILES: &str = "1";

/// Hardened seccomp profile for the Docker worker container (SAND-04).
///
/// Default action is `SCMP_ACT_ALLOW`, with an explicit `SCMP_ACT_ERRNO` deny
/// list for container-escape syscalls: ptrace, process memory access, mount
/// operations, namespace manipulation, kernel module loading, key management,
/// BPF, io_uring, and related attack surfaces.
///
/// Opt-in: callers enable it via [`DockerWorkerSecuritySpec::with_seccomp_profile`]
/// or [`DockerWorkerSecuritySpec::with_seccomp_profile_path`].
#[allow(dead_code)]
pub(super) const DOCKER_WORKER_SECCOMP_PROFILE_JSON: &str = r#"{
  "defaultAction": "SCMP_ACT_ALLOW",
  "architectures": ["SCMP_ARCH_X86_64", "SCMP_ARCH_X86", "SCMP_ARCH_X32"],
  "syscalls": [
    {
      "names": [
        "ptrace",
        "process_vm_readv",
        "process_vm_writev",
        "mount",
        "umount2",
        "pivot_root",
        "chroot",
        "unshare",
        "setns",
        "keyctl",
        "add_key",
        "request_key",
        "bpf",
        "userfaultfd",
        "perf_event_open",
        "kexec_load",
        "kexec_file_load",
        "init_module",
        "finit_module",
        "delete_module",
        "reboot",
        "swapon",
        "swapoff",
        "io_uring_setup",
        "io_uring_enter",
        "io_uring_register",
        "open_by_handle_at",
        "name_to_handle_at"
      ],
      "action": "SCMP_ACT_ERRNO"
    }
  ]
}"#;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct DockerWorkerSecuritySpec {
    network_mode: Option<String>,
    seccomp_profile_path: Option<PathBuf>,
}

impl DockerWorkerSecuritySpec {
    pub(super) fn new(network_mode: Option<String>) -> Self {
        Self {
            network_mode,
            seccomp_profile_path: None,
        }
    }

    /// Materialize the embedded hardened seccomp profile to `dir` (which should
    /// be a private `0700` directory on Unix) and enable it for this spec.
    ///
    /// Returns an error if the profile cannot be written.
    ///
    /// Opt-in API: not yet called from production code; the unit test
    /// [`tests::seccomp_profile_is_valid_json_and_included_in_docker_args`]
    /// verifies the materialization and docker args rendering.
    #[allow(dead_code)]
    pub(super) fn with_seccomp_profile(mut self, dir: &Path) -> std::io::Result<Self> {
        std::fs::create_dir_all(dir)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))?;
        }
        let path = dir.join("seccomp.json");
        std::fs::write(&path, DOCKER_WORKER_SECCOMP_PROFILE_JSON)?;
        self.seccomp_profile_path = Some(path);
        Ok(self)
    }

    /// Enable seccomp with an existing profile file path (e.g. one configured
    /// by the deployment).
    ///
    /// Opt-in API: not yet called from production code.
    #[allow(dead_code)]
    pub(super) fn with_seccomp_profile_path(mut self, path: PathBuf) -> Self {
        self.seccomp_profile_path = Some(path);
        self
    }

    /// The embedded hardened seccomp profile JSON.
    ///
    /// Opt-in API: not yet called from production code.
    #[allow(dead_code)]
    pub(super) fn seccomp_profile_json() -> &'static str {
        DOCKER_WORKER_SECCOMP_PROFILE_JSON
    }

    pub(super) fn user(&self) -> String {
        DOCKER_WORKER_USER.to_string()
    }

    pub(super) fn cap_drop(&self) -> Vec<String> {
        vec!["ALL".to_string()]
    }

    pub(super) fn readonly_rootfs(&self) -> bool {
        true
    }

    pub(super) fn network_mode(&self) -> Option<String> {
        self.network_mode.clone()
    }

    pub(super) fn pids_limit(&self) -> i64 {
        DOCKER_WORKER_PIDS_LIMIT
    }

    pub(super) fn nano_cpus(&self) -> i64 {
        DOCKER_WORKER_NANO_CPUS
    }

    pub(super) fn tmpfs_options(&self) -> String {
        DOCKER_WORKER_TMPFS.to_string()
    }

    pub(super) fn log_driver(&self) -> String {
        DOCKER_WORKER_LOG_DRIVER.to_string()
    }

    pub(super) fn log_options(&self) -> Vec<(String, String)> {
        vec![
            (
                "max-size".to_string(),
                DOCKER_WORKER_LOG_MAX_SIZE.to_string(),
            ),
            (
                "max-file".to_string(),
                DOCKER_WORKER_LOG_MAX_FILES.to_string(),
            ),
        ]
    }

    pub(super) fn security_options(&self) -> Vec<String> {
        let mut options = vec!["no-new-privileges:true".to_string()];
        if let Some(path) = &self.seccomp_profile_path {
            options.push(format!("seccomp={}", path.display()));
        }
        options
    }

    /// Render the shared posture for a trusted adapter that invokes the
    /// Docker CLI. Provider-owned image, workspace, and resource-limit args
    /// are appended separately.
    pub(super) fn docker_run_args(&self) -> Vec<String> {
        let mut args = Vec::new();
        if let Some(network_mode) = &self.network_mode {
            args.extend(["--network".to_string(), network_mode.clone()]);
        }
        args.push("--read-only".to_string());
        args.extend(["--user".to_string(), self.user()]);
        for capability in self.cap_drop() {
            args.extend(["--cap-drop".to_string(), capability]);
        }
        for option in self.security_options() {
            args.extend(["--security-opt".to_string(), option]);
        }
        args.extend(["--pids-limit".to_string(), self.pids_limit().to_string()]);
        args.extend(["--cpus".to_string(), format!("{DOCKER_WORKER_CPUS:.1}")]);
        args.extend([
            "--tmpfs".to_string(),
            format!("/tmp:{}", self.tmpfs_options()),
        ]);
        args.extend(["--log-driver".to_string(), self.log_driver()]);
        for (key, value) in self.log_options() {
            args.extend(["--log-opt".to_string(), format!("{key}={value}")]);
        }
        args
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn docker_cli_renderer_contains_the_complete_shared_posture() {
        let args = DockerWorkerSecuritySpec::new(Some("none".to_string())).docker_run_args();
        assert_eq!(
            args,
            vec![
                "--network",
                "none",
                "--read-only",
                "--user",
                DOCKER_WORKER_USER,
                "--cap-drop",
                "ALL",
                "--security-opt",
                "no-new-privileges:true",
                "--pids-limit",
                "1024",
                "--cpus",
                "1.0",
                "--tmpfs",
                "/tmp:rw,noexec,nosuid,size=64m",
                "--log-driver",
                "json-file",
                "--log-opt",
                "max-size=1m",
                "--log-opt",
                "max-file=1",
            ]
        );
        assert_eq!(DOCKER_WORKER_CPUS, 1.0);
    }

    /// SAND-04: the hardened seccomp profile is valid JSON, contains the
    /// expected deny list, and `docker_run_args` includes the
    /// `--security-opt seccomp=<path>` when the profile is materialized.
    #[test]
    fn seccomp_profile_is_valid_json_and_included_in_docker_args() {
        // The embedded profile is valid JSON.
        let profile: serde_json::Value =
            serde_json::from_str(DOCKER_WORKER_SECCOMP_PROFILE_JSON).expect("valid JSON");
        assert_eq!(profile["defaultAction"].as_str(), Some("SCMP_ACT_ALLOW"));
        let syscalls = profile["syscalls"].as_array().expect("syscalls array");
        assert!(!syscalls.is_empty());
        let names = syscalls[0]["names"].as_array().expect("names array");
        assert!(names.iter().any(|n| n.as_str() == Some("ptrace")));
        assert!(names.iter().any(|n| n.as_str() == Some("mount")));
        assert!(names.iter().any(|n| n.as_str() == Some("unshare")));
        assert_eq!(syscalls[0]["action"].as_str(), Some("SCMP_ACT_ERRNO"));

        // Materialize the profile and verify docker args include it.
        let dir = tempfile::tempdir().expect("tempdir");
        let spec = DockerWorkerSecuritySpec::new(Some("none".to_string()))
            .with_seccomp_profile(dir.path())
            .expect("materialize seccomp profile");
        let args = spec.docker_run_args();
        let seccomp_opt = args
            .windows(2)
            .find(|w| w[0] == "--security-opt" && w[1].starts_with("seccomp="))
            .expect("seccomp security-opt in args");
        assert!(seccomp_opt[1].starts_with("seccomp="));
        // The referenced file exists and contains the profile JSON.
        let profile_path = seccomp_opt[1]
            .strip_prefix("seccomp=")
            .expect("seccomp prefix");
        let content = std::fs::read_to_string(profile_path).expect("read seccomp profile");
        assert_eq!(content, DOCKER_WORKER_SECCOMP_PROFILE_JSON);
    }
}
