#![deny(clippy::let_underscore_must_use)]
mod backend_client;
mod cli;
mod commands;
mod context;
mod diagnostics_bundle;
mod dto;
mod file_write;
mod first_party;
mod folder_grants;
mod host_info;
mod malloc;
mod operator_env;
mod render;
mod runtime;
mod serve_invocation;
mod setup_bundle;
mod tailscale;
mod triage;
mod webui_token;

fn main() -> anyhow::Result<()> {
    #[cfg(windows)]
    {
        name_home();
        ironclaw_host_os::process::keep_own_output();
    }
    // Mirror the v1 binary's behavior so dev workflows can keep LLM
    // keys / base URLs in `.env`. Silent on missing file — production
    // hosts use shell-exported env or systemd unit env, not `.env` —
    // but any other error (parse failure, permission denied) is
    // surfaced to stderr so a malformed file does not boot the host
    // with stale env. The boot itself still proceeds because
    // operators may have already exported the same keys in their
    // shell.
    if let Err(error) = dotenvy::dotenv()
        && !error.not_found()
    {
        eprintln!("warning: failed to load .env: {error}");
    }
    cli::run()
}

/// Windows calls the home folder `USERPROFILE`; everything ZLO reads and
/// starts asks for `HOME`, so both are set from here on. A `HOME` somebody
/// set is kept.
#[cfg(windows)]
fn name_home() {
    if std::env::var_os("HOME").is_some_and(|home| !home.is_empty()) {
        return;
    }
    if let Some(home) = std::env::var_os("USERPROFILE") {
        // SAFETY: the first thing `main` does: no other thread runs yet.
        unsafe { std::env::set_var("HOME", home) };
    }
}
