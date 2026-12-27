//! `zlo mcp install|uninstall` and the client half of `zlo mcp status`:
//! the `zlo` entry in Claude Code's `~/.claude.json` (`mcpServers.zlo`) and
//! Codex's `~/.codex/config.toml` (`[mcp_servers.zlo]`), edited in place
//! without touching the rest of either file.

use std::io::Write as _;
use std::path::{Path, PathBuf};

use anyhow::Context as _;
use serde_json::{Value, json};

use super::{
    ClientChoice, ConfigPaths, DEFAULT_TIMEOUT_SECS, InstallArgs, SERVER_NAME, UninstallArgs,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Change {
    Added,
    Updated,
    Unchanged,
    Removed,
    Absent,
}

impl Change {
    pub(super) fn writes(self) -> bool {
        matches!(self, Self::Added | Self::Updated | Self::Removed)
    }

    pub(super) fn describe(self, dry_run: bool) -> &'static str {
        match (self, dry_run) {
            (Self::Added, false) => "added zlo to",
            (Self::Added, true) => "would add zlo to",
            (Self::Updated, false) => "updated zlo in",
            (Self::Updated, true) => "would update zlo in",
            (Self::Unchanged, _) => "zlo already registered in",
            (Self::Removed, false) => "removed zlo from",
            (Self::Removed, true) => "would remove zlo from",
            (Self::Absent, _) => "zlo not registered in",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Client {
    Claude,
    Codex,
}

impl Client {
    pub(super) fn label(self) -> &'static str {
        match self {
            Self::Claude => "Claude Code",
            Self::Codex => "Codex",
        }
    }

    pub(super) fn key(self) -> &'static str {
        match self {
            Self::Claude => "claude",
            Self::Codex => "codex",
        }
    }
}

pub(super) fn home() -> anyhow::Result<PathBuf> {
    std::env::var_os("HOME")
        .filter(|home| !home.is_empty())
        .map(PathBuf::from)
        .ok_or_else(|| anyhow::anyhow!("HOME is not set; pass --claude-config/--codex-config"))
}

/// The config path for `client`, and whether the client looks installed
/// (explicit path, existing file, or its home folder exists).
pub(super) fn config_path(client: Client, paths: &ConfigPaths) -> anyhow::Result<(PathBuf, bool)> {
    let explicit = match client {
        Client::Claude => paths.claude_config.clone(),
        Client::Codex => paths.codex_config.clone(),
    };
    if let Some(path) = explicit {
        return Ok((path, true));
    }
    let home = home()?;
    Ok(match client {
        Client::Claude => {
            let path = home.join(".claude.json");
            let found = path.exists() || home.join(".claude").is_dir();
            (path, found)
        }
        Client::Codex => {
            let dir = std::env::var_os("CODEX_HOME")
                .filter(|dir| !dir.is_empty())
                .map(PathBuf::from)
                .unwrap_or_else(|| home.join(".codex"));
            let path = dir.join("config.toml");
            (path, dir.is_dir())
        }
    })
}

pub(super) fn chosen(choice: ClientChoice) -> &'static [Client] {
    match choice {
        ClientChoice::Claude => &[Client::Claude],
        ClientChoice::Codex => &[Client::Codex],
        ClientChoice::All => &[Client::Claude, Client::Codex],
    }
}

pub(super) fn read_optional(path: &Path) -> anyhow::Result<Option<String>> {
    match std::fs::read_to_string(path) {
        Ok(text) => Ok(Some(text)),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(anyhow::anyhow!("read {}: {error}", path.display())),
    }
}

/// Write `contents` to `path` via a temp file in the same folder + rename,
/// keeping the old file's permissions (a symlinked config is written
/// through to its target).
pub(super) fn write_config(path: &Path, contents: &str) -> anyhow::Result<()> {
    let target = if path.is_symlink() {
        ironclaw_host_os::file::real_path(path)
            .with_context(|| format!("resolve symlink {}", path.display()))?
    } else {
        path.to_path_buf()
    };
    let parent = target
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .map(Path::to_path_buf)
        .unwrap_or_else(|| PathBuf::from("."));
    std::fs::create_dir_all(&parent).with_context(|| format!("create {}", parent.display()))?;
    let permissions = std::fs::metadata(&target)
        .ok()
        .map(|meta| meta.permissions());
    let mut tmp = tempfile::NamedTempFile::new_in(&parent)
        .with_context(|| format!("create temp file in {}", parent.display()))?;
    tmp.write_all(contents.as_bytes())
        .and_then(|()| tmp.flush())
        .and_then(|()| tmp.as_file().sync_all())
        .with_context(|| format!("write temp file for {}", target.display()))?;
    if let Some(permissions) = permissions {
        std::fs::set_permissions(tmp.path(), permissions)
            .with_context(|| format!("copy permissions of {}", target.display()))?;
    }
    tmp.persist(&target)
        .map_err(|error| anyhow::anyhow!("replace {}: {}", target.display(), error.error))?;
    Ok(())
}

// --- Claude Code: ~/.claude.json ------------------------------------------

pub(super) fn parse_claude(text: Option<&str>, path: &Path) -> anyhow::Result<Value> {
    let text = text.map(str::trim).unwrap_or("");
    if text.is_empty() {
        return Ok(json!({}));
    }
    let value: Value = serde_json::from_str(text)
        .with_context(|| format!("{} is not valid JSON; not touching it", path.display()))?;
    anyhow::ensure!(
        value.is_object(),
        "{} is not a JSON object; not touching it",
        path.display()
    );
    Ok(value)
}

pub(super) fn claude_set(doc: &mut Value, command: &str, args: &[&str]) -> anyhow::Result<Change> {
    let root = doc
        .as_object_mut()
        .ok_or_else(|| anyhow::anyhow!("Claude config is not a JSON object"))?;
    let servers = root
        .entry("mcpServers")
        .or_insert_with(|| json!({}))
        .as_object_mut()
        .ok_or_else(|| anyhow::anyhow!("`mcpServers` in the Claude config is not an object"))?;
    let wanted = [
        ("type", json!("stdio")),
        ("command", json!(command)),
        ("args", json!(args)),
    ];
    match servers.get_mut(SERVER_NAME).and_then(Value::as_object_mut) {
        Some(entry) => {
            let same = wanted
                .iter()
                .all(|(key, value)| entry.get(*key) == Some(value));
            if same {
                return Ok(Change::Unchanged);
            }
            // Keep the user's own keys (e.g. `env`) on the entry.
            for (key, value) in wanted {
                entry.insert(key.to_owned(), value);
            }
            Ok(Change::Updated)
        }
        None => {
            let existed = servers.contains_key(SERVER_NAME);
            let entry: serde_json::Map<String, Value> = wanted
                .into_iter()
                .map(|(key, value)| (key.to_owned(), value))
                .collect();
            servers.insert(SERVER_NAME.to_owned(), Value::Object(entry));
            Ok(if existed {
                Change::Updated
            } else {
                Change::Added
            })
        }
    }
}

pub(super) fn claude_remove(doc: &mut Value) -> Change {
    let removed = doc
        .get_mut("mcpServers")
        .and_then(Value::as_object_mut)
        .and_then(|servers| servers.remove(SERVER_NAME));
    if removed.is_some() {
        Change::Removed
    } else {
        Change::Absent
    }
}

pub(super) fn claude_entry(doc: &Value) -> Option<Registration> {
    let entry = doc.get("mcpServers")?.get(SERVER_NAME)?;
    Some(Registration {
        command: entry
            .get("command")
            .and_then(Value::as_str)
            .map(str::to_owned),
        args: string_list(
            entry
                .get("args")
                .and_then(Value::as_array)
                .map(Vec::as_slice),
        ),
    })
}

pub(super) fn string_list(items: Option<&[Value]>) -> Vec<String> {
    items
        .unwrap_or_default()
        .iter()
        .filter_map(Value::as_str)
        .map(str::to_owned)
        .collect()
}

// --- Codex: ~/.codex/config.toml ------------------------------------------

/// Codex cuts MCP tool calls at 60s unless told otherwise; long
/// `t3_delegate` waits need the bridge's timeout.
pub(super) const CODEX_TOOL_TIMEOUT_KEY: &str = "tool_timeout_sec";

pub(super) fn parse_codex(
    text: Option<&str>,
    path: &Path,
) -> anyhow::Result<toml_edit::DocumentMut> {
    text.unwrap_or("")
        .parse::<toml_edit::DocumentMut>()
        .with_context(|| format!("{} is not valid TOML; not touching it", path.display()))
}

pub(super) fn codex_set(
    doc: &mut toml_edit::DocumentMut,
    command: &str,
    args: &[&str],
) -> anyhow::Result<Change> {
    let servers = doc
        .entry("mcp_servers")
        .or_insert_with(|| {
            let mut table = toml_edit::Table::new();
            table.set_implicit(true);
            toml_edit::Item::Table(table)
        })
        .as_table_like_mut()
        .ok_or_else(|| anyhow::anyhow!("`mcp_servers` in the Codex config is not a table"))?;
    let existing = servers.get(SERVER_NAME).map(codex_registration);
    let wanted_args: Vec<String> = args.iter().map(|arg| (*arg).to_owned()).collect();
    if let Some(Some(current)) = &existing
        && current.command.as_deref() == Some(command)
        && current.args == wanted_args
    {
        return Ok(Change::Unchanged);
    }
    let mut arg_array = toml_edit::Array::new();
    for arg in args {
        arg_array.push(*arg);
    }
    match servers
        .get_mut(SERVER_NAME)
        .and_then(toml_edit::Item::as_table_like_mut)
    {
        Some(entry) => {
            // Keep the user's own keys (env, timeouts) on the entry.
            entry.insert("command", toml_edit::value(command));
            entry.insert("args", toml_edit::value(arg_array));
            Ok(Change::Updated)
        }
        None => {
            let mut table = toml_edit::Table::new();
            table.insert("command", toml_edit::value(command));
            table.insert("args", toml_edit::value(arg_array));
            table.insert(
                CODEX_TOOL_TIMEOUT_KEY,
                toml_edit::value(i64::try_from(DEFAULT_TIMEOUT_SECS).unwrap_or(600)),
            );
            let existed = servers.contains_key(SERVER_NAME);
            servers.insert(SERVER_NAME, toml_edit::Item::Table(table));
            Ok(if existed {
                Change::Updated
            } else {
                Change::Added
            })
        }
    }
}

pub(super) fn codex_remove(doc: &mut toml_edit::DocumentMut) -> Change {
    let removed = doc
        .get_mut("mcp_servers")
        .and_then(toml_edit::Item::as_table_like_mut)
        .and_then(|servers| servers.remove(SERVER_NAME));
    if removed.is_some() {
        Change::Removed
    } else {
        Change::Absent
    }
}

pub(super) fn codex_registration(item: &toml_edit::Item) -> Option<Registration> {
    let entry = item.as_table_like()?;
    Some(Registration {
        command: entry
            .get("command")
            .and_then(toml_edit::Item::as_str)
            .map(str::to_owned),
        args: entry
            .get("args")
            .and_then(toml_edit::Item::as_array)
            .map(|array| {
                array
                    .iter()
                    .filter_map(|value| value.as_str().map(str::to_owned))
                    .collect()
            })
            .unwrap_or_default(),
    })
}

pub(super) fn codex_entry(doc: &toml_edit::DocumentMut) -> Option<Registration> {
    doc.get("mcp_servers")?
        .as_table_like()?
        .get(SERVER_NAME)
        .and_then(codex_registration)
}

// --- shared edit driver ----------------------------------------------------

#[derive(Debug, Clone, serde::Serialize, PartialEq, Eq)]
pub(super) struct Registration {
    pub(super) command: Option<String>,
    pub(super) args: Vec<String>,
}

pub(super) enum Edit<'a> {
    Install { command: &'a str },
    Uninstall,
}

/// Apply `edit` to `client`'s config at `path`; the change and the new text
/// (written unless `dry_run`).
pub(super) fn edit_config(
    client: Client,
    path: &Path,
    edit: &Edit<'_>,
    dry_run: bool,
) -> anyhow::Result<(Change, Option<String>)> {
    let text = read_optional(path)?;
    if text.is_none() && matches!(edit, Edit::Uninstall) {
        return Ok((Change::Absent, None));
    }
    let (change, rendered) = match client {
        Client::Claude => {
            let mut doc = parse_claude(text.as_deref(), path)?;
            let change = match edit {
                Edit::Install { command } => claude_set(&mut doc, command, &["mcp"])?,
                Edit::Uninstall => claude_remove(&mut doc),
            };
            let mut rendered = serde_json::to_string_pretty(&doc)?;
            rendered.push('\n');
            (change, rendered)
        }
        Client::Codex => {
            let mut doc = parse_codex(text.as_deref(), path)?;
            let change = match edit {
                Edit::Install { command } => codex_set(&mut doc, command, &["mcp"])?,
                Edit::Uninstall => codex_remove(&mut doc),
            };
            (change, doc.to_string())
        }
    };
    if change.writes() && !dry_run {
        write_config(path, &rendered)?;
    }
    Ok((change, change.writes().then_some(rendered)))
}

pub(super) fn read_registration(
    client: Client,
    path: &Path,
) -> anyhow::Result<Option<Registration>> {
    let Some(text) = read_optional(path)? else {
        return Ok(None);
    };
    Ok(match client {
        Client::Claude => claude_entry(&parse_claude(Some(&text), path)?),
        Client::Codex => codex_entry(&parse_codex(Some(&text), path)?),
    })
}

pub(super) fn resolve_binary(explicit: Option<&Path>) -> anyhow::Result<String> {
    let path = match explicit {
        Some(path) => std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf()),
        None => match std::env::current_exe() {
            Ok(path) => path,
            Err(_) => return Ok("zlo".to_owned()),
        },
    };
    path.to_str()
        .map(str::to_owned)
        .ok_or_else(|| anyhow::anyhow!("{} is not valid UTF-8; pass --binary", path.display()))
}

pub(super) fn install(args: InstallArgs) -> anyhow::Result<()> {
    let command = resolve_binary(args.binary.as_deref())?;
    let edit = Edit::Install { command: &command };
    let mut touched = 0;
    for &client in chosen(args.client) {
        let (path, found) = config_path(client, &args.paths)?;
        if args.client == ClientChoice::All && !found {
            println!(
                "{}: not found on this machine; skipped (pass --client {} to create {})",
                client.label(),
                client.key(),
                path.display()
            );
            continue;
        }
        touched += 1;
        let (change, rendered) = edit_config(client, &path, &edit, args.dry_run)?;
        println!(
            "{}: {} {}",
            client.label(),
            change.describe(args.dry_run),
            path.display()
        );
        if args.dry_run && rendered.is_some() {
            println!("  {SERVER_NAME}: command = {command:?}, args = [\"mcp\"]");
        }
    }
    if touched == 0 {
        println!("No MCP client was updated.");
    } else if !args.dry_run {
        println!("Restart the client to pick up `zlo`. Check it with `zlo mcp status`.");
    }
    Ok(())
}

pub(super) fn uninstall(args: UninstallArgs) -> anyhow::Result<()> {
    for &client in chosen(args.client) {
        let (path, _) = config_path(client, &args.paths)?;
        let (change, _) = edit_config(client, &path, &Edit::Uninstall, args.dry_run)?;
        println!(
            "{}: {} {}",
            client.label(),
            change.describe(args.dry_run),
            path.display()
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn install_edit(cmd: &str) -> Edit<'_> {
        Edit::Install { command: cmd }
    }

    #[test]
    fn claude_install_preserves_other_keys_and_is_idempotent() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join(".claude.json");
        std::fs::write(
            &path,
            r#"{"numStartups": 12, "projects": {"/x": {"a": 1}},
               "mcpServers": {"other": {"type": "stdio", "command": "other-bin"}}}"#,
        )
        .expect("seed");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o640)).expect("chmod");
        }

        let (change, _) =
            edit_config(Client::Claude, &path, &install_edit("/opt/zlo"), false).expect("install");
        assert_eq!(change, Change::Added);
        let doc: Value =
            serde_json::from_str(&std::fs::read_to_string(&path).expect("read")).expect("json");
        assert_eq!(doc["numStartups"], 12);
        assert_eq!(doc["projects"]["/x"]["a"], 1);
        assert_eq!(doc["mcpServers"]["other"]["command"], "other-bin");
        assert_eq!(
            doc["mcpServers"]["zlo"],
            json!({"type": "stdio", "command": "/opt/zlo", "args": ["mcp"]})
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&path).expect("meta").permissions().mode();
            assert_eq!(mode & 0o777, 0o640, "permissions kept");
        }

        let (change, _) =
            edit_config(Client::Claude, &path, &install_edit("/opt/zlo"), false).expect("again");
        assert_eq!(change, Change::Unchanged);
        let (change, _) =
            edit_config(Client::Claude, &path, &install_edit("/new/zlo"), false).expect("update");
        assert_eq!(change, Change::Updated);
        assert_eq!(
            read_registration(Client::Claude, &path).expect("read"),
            Some(Registration {
                command: Some("/new/zlo".into()),
                args: vec!["mcp".into()]
            })
        );

        let (change, _) =
            edit_config(Client::Claude, &path, &Edit::Uninstall, false).expect("uninstall");
        assert_eq!(change, Change::Removed);
        let (change, _) =
            edit_config(Client::Claude, &path, &Edit::Uninstall, false).expect("again");
        assert_eq!(change, Change::Absent);
        let doc: Value =
            serde_json::from_str(&std::fs::read_to_string(&path).expect("read")).expect("json");
        assert_eq!(doc["mcpServers"]["other"]["command"], "other-bin");
        assert!(doc["mcpServers"].get("zlo").is_none());
    }

    #[test]
    fn claude_missing_file_dry_run_and_bad_json() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("sub").join(".claude.json");
        let (change, rendered) =
            edit_config(Client::Claude, &path, &install_edit("zlo"), true).expect("dry run");
        assert_eq!(change, Change::Added);
        assert!(rendered.expect("planned").contains("\"zlo\""));
        assert!(!path.exists(), "dry run writes nothing");
        let (change, _) =
            edit_config(Client::Claude, &path, &Edit::Uninstall, false).expect("absent file");
        assert_eq!(change, Change::Absent);
        assert!(!path.exists(), "uninstall does not create the file");

        edit_config(Client::Claude, &path, &install_edit("zlo"), false).expect("create");
        assert!(
            read_registration(Client::Claude, &path)
                .expect("read")
                .is_some()
        );

        std::fs::write(&path, "{ not json").expect("corrupt");
        assert!(edit_config(Client::Claude, &path, &install_edit("zlo"), false).is_err());
        assert_eq!(
            std::fs::read_to_string(&path).expect("read"),
            "{ not json",
            "a broken config is left alone"
        );
    }

    #[test]
    fn codex_install_preserves_comments_tables_and_is_idempotent() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("config.toml");
        let seed = "# my codex settings\nmodel = \"gpt-5\"\n\n[mcp_servers.other]\ncommand = \"other-bin\" # keep me\nargs = [\"x\"]\n\n[profiles.fast]\nmodel = \"mini\"\n";
        std::fs::write(&path, seed).expect("seed");

        let (change, _) =
            edit_config(Client::Codex, &path, &install_edit("/opt/zlo"), false).expect("install");
        assert_eq!(change, Change::Added);
        let text = std::fs::read_to_string(&path).expect("read");
        assert!(text.contains("command = \"other-bin\" # keep me"), "{text}");
        assert!(text.starts_with("# my codex settings\n"), "{text}");
        let doc: toml::Table = toml::from_str(&text).expect("valid toml");
        assert_eq!(
            doc["mcp_servers"]["zlo"]["command"].as_str(),
            Some("/opt/zlo")
        );
        assert_eq!(
            doc["mcp_servers"]["zlo"]["args"].as_array().expect("args")[0].as_str(),
            Some("mcp")
        );
        assert_eq!(
            doc["mcp_servers"]["zlo"][CODEX_TOOL_TIMEOUT_KEY].as_integer(),
            Some(600)
        );
        assert_eq!(doc["profiles"]["fast"]["model"].as_str(), Some("mini"));

        let (change, _) =
            edit_config(Client::Codex, &path, &install_edit("/opt/zlo"), false).expect("again");
        assert_eq!(change, Change::Unchanged);

        // A user-tuned entry keeps its own keys on update.
        std::fs::write(
            &path,
            text.replace(
                "tool_timeout_sec = 600",
                "tool_timeout_sec = 1200\nenv = { A = \"1\" }",
            ),
        )
        .expect("tune");
        let (change, _) =
            edit_config(Client::Codex, &path, &install_edit("/new/zlo"), false).expect("update");
        assert_eq!(change, Change::Updated);
        let doc: toml::Table =
            toml::from_str(&std::fs::read_to_string(&path).expect("read")).expect("toml");
        assert_eq!(
            doc["mcp_servers"]["zlo"]["command"].as_str(),
            Some("/new/zlo")
        );
        assert_eq!(
            doc["mcp_servers"]["zlo"][CODEX_TOOL_TIMEOUT_KEY].as_integer(),
            Some(1200)
        );
        assert_eq!(doc["mcp_servers"]["zlo"]["env"]["A"].as_str(), Some("1"));

        let (change, _) =
            edit_config(Client::Codex, &path, &Edit::Uninstall, false).expect("uninstall");
        assert_eq!(change, Change::Removed);
        let (change, _) =
            edit_config(Client::Codex, &path, &Edit::Uninstall, false).expect("again");
        assert_eq!(change, Change::Absent);
        let text = std::fs::read_to_string(&path).expect("read");
        assert!(text.contains("command = \"other-bin\" # keep me"), "{text}");
        assert!(!text.contains("zlo"), "{text}");
        assert_eq!(text, seed, "uninstall restores the original text");
    }

    #[test]
    fn codex_missing_file_dry_run_and_inline_tables() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join(".codex").join("config.toml");
        let (change, rendered) =
            edit_config(Client::Codex, &path, &install_edit("zlo"), true).expect("dry run");
        assert_eq!(change, Change::Added);
        assert!(rendered.expect("planned").contains("[mcp_servers.zlo]"));
        assert!(!path.exists());
        edit_config(Client::Codex, &path, &install_edit("zlo"), false).expect("create");
        let text = std::fs::read_to_string(&path).expect("read");
        assert!(text.contains("[mcp_servers.zlo]"), "{text}");
        assert!(
            !text.contains("[mcp_servers]\n"),
            "no empty parent header: {text}"
        );

        // Inline `mcp_servers = { … }` is edited in place too.
        std::fs::write(&path, "mcp_servers = { other = { command = \"o\" } }\n").expect("seed");
        edit_config(Client::Codex, &path, &install_edit("zlo"), false).expect("inline");
        let doc: toml::Table =
            toml::from_str(&std::fs::read_to_string(&path).expect("read")).expect("toml");
        assert_eq!(doc["mcp_servers"]["other"]["command"].as_str(), Some("o"));
        assert_eq!(doc["mcp_servers"]["zlo"]["command"].as_str(), Some("zlo"));

        std::fs::write(&path, "mcp_servers = \"nope\"\n").expect("seed");
        assert!(edit_config(Client::Codex, &path, &install_edit("zlo"), false).is_err());
    }
}
