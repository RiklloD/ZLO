use ironclaw_host_api::process::RuntimeProcessError;

use super::reject_nul;

pub(super) const REBORN_NETWORK_MODE_ENV: &str = "IRONCLAW_REBORN_NETWORK_MODE";
const REBORN_HTTP_PROXY_ENV: &str = "IRONCLAW_REBORN_HTTP_PROXY";
const REBORN_HTTP_BROKER_SOCKET_ENV: &str = "IRONCLAW_REBORN_HTTP_BROKER_SOCKET";
const REBORN_HTTP_BROKER_URL_ENV: &str = "IRONCLAW_REBORN_HTTP_BROKER_URL";
const REBORN_SECRET_MODE_ENV: &str = "IRONCLAW_REBORN_SECRET_MODE";
const REBORN_SECRET_BROKER_ENV: &str = "IRONCLAW_REBORN_SECRET_BROKER_URL";
const REBORN_SECRET_BROKER_SOCKET_ENV: &str = "IRONCLAW_REBORN_SECRET_BROKER_SOCKET";
pub(super) const RESERVED_BROKER_ENV_KEYS: &[&str] = &[
    REBORN_NETWORK_MODE_ENV,
    REBORN_HTTP_PROXY_ENV,
    REBORN_HTTP_BROKER_SOCKET_ENV,
    REBORN_HTTP_BROKER_URL_ENV,
    REBORN_SECRET_MODE_ENV,
    REBORN_SECRET_BROKER_ENV,
    REBORN_SECRET_BROKER_SOCKET_ENV,
    "http_proxy",
    "https_proxy",
    "HTTP_PROXY",
    "HTTPS_PROXY",
];

/// Marks both network and secret access as disabled, after refusing a caller
/// that tries to set any reserved name itself.
pub(super) fn push_disabled_broker_env(env: &mut Vec<String>) -> Result<(), RuntimeProcessError> {
    reject_reserved_broker_env_overrides(env)?;
    push_reserved_env(env, REBORN_NETWORK_MODE_ENV, "disabled")?;
    push_reserved_env(env, REBORN_SECRET_MODE_ENV, "disabled")
}

fn reject_reserved_broker_env_overrides(env: &[String]) -> Result<(), RuntimeProcessError> {
    for entry in env {
        let Some((key, _)) = entry.split_once('=') else {
            continue;
        };
        if RESERVED_BROKER_ENV_KEYS.contains(&key) {
            return Err(RuntimeProcessError::ExecutionFailed(format!(
                "environment variable {key} is reserved for the Reborn sandbox"
            )));
        }
    }
    Ok(())
}

fn push_reserved_env(
    env: &mut Vec<String>,
    key: &str,
    value: &str,
) -> Result<(), RuntimeProcessError> {
    if env
        .iter()
        .any(|entry| entry.starts_with(&format!("{key}=")))
    {
        return Err(RuntimeProcessError::ExecutionFailed(format!(
            "environment variable {key} is reserved for the Reborn sandbox"
        )));
    }
    reject_nul("environment variable name", key)?;
    reject_nul("environment variable value", value)?;
    env.push(format!("{key}={value}"));
    Ok(())
}
