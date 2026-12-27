//! Test-only engine packages, written to disk or zipped, so every test runs
//! a real package through `Engine::load` (never the real engine: nothing
//! here touches the screen).

use std::io::Write;
use std::path::Path;

use crate::engine::EnginePlatform;

/// Open Computer Use's real tool catalog (its `tools/list`), so schema
/// repairs and tool names are tested against what the engine offers.
pub(crate) const OCU_CATALOG: &str = include_str!("testdata/ocu-catalog.json");
pub(crate) const GUIDE: &str = "GUIDE: start with get_app_state.";

/// This machine's platform as a manifest names it.
pub(crate) fn platform_name() -> String {
    let platform = EnginePlatform::current().expect("tests run on a supported platform");
    serde_json::to_value(platform)
        .unwrap()
        .as_str()
        .unwrap()
        .to_string()
}

/// The manifest of a test package for `engine`, starting `engine.sh` with
/// `args`.
pub(crate) fn manifest(engine: &str, dialect: &str, args: &[&str]) -> String {
    serde_json::json!({
        "schema": "zlo.computer_use_engine.v1",
        "engine": engine,
        "name": format!("Test {engine}"),
        "version": "1.0.0-test",
        "platform": platform_name(),
        "launch": {"executable": "bin/engine.sh", "args": args, "env": {"FIXED_SWITCH": "1"}},
        "catalog": "catalog.json",
        "guidance": "guidance.md",
        "pointer": format!("Use the {engine} computer_use tools; start with get_app_state."),
        "result_dialect": dialect,
        "session_env": {"cursor_observation_file": "TEST_CURSOR_FILE"},
    })
    .to_string()
}

/// Write a package for `engine` into `root`: `script` becomes its executable.
pub(crate) fn write_package(root: &Path, engine: &str, dialect: &str, script: &str, args: &[&str]) {
    std::fs::create_dir_all(root.join("bin")).unwrap();
    std::fs::write(
        root.join("zlo-engine.json"),
        manifest(engine, dialect, args),
    )
    .unwrap();
    std::fs::write(root.join("catalog.json"), OCU_CATALOG).unwrap();
    std::fs::write(root.join("guidance.md"), GUIDE).unwrap();
    let exe = root.join("bin/engine.sh");
    std::fs::write(&exe, format!("#!/bin/sh\n{script}")).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&exe, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
}

/// A zip with `entries` (name, contents, unix mode); a `None` body is a dir.
pub(crate) fn zip_of(entries: &[(&str, Option<&[u8]>, u32)]) -> Vec<u8> {
    let mut out = std::io::Cursor::new(Vec::new());
    {
        let mut writer = zip::ZipWriter::new(&mut out);
        for (name, body, mode) in entries {
            let options = zip::write::SimpleFileOptions::default()
                .compression_method(zip::CompressionMethod::Stored)
                .unix_permissions(*mode);
            match body {
                Some(body) => {
                    writer.start_file(*name, options).unwrap();
                    writer.write_all(body).unwrap();
                }
                None => writer.add_directory(*name, options).unwrap(),
            }
        }
        writer.finish().unwrap();
    }
    out.into_inner()
}

/// A release zip of a package for `engine`, plus `extra` entries.
pub(crate) fn package_zip(engine: &str, extra: &[(&str, Option<&[u8]>, u32)]) -> Vec<u8> {
    let manifest = manifest(engine, "open_computer_use", &[]);
    let mut entries: Vec<(&str, Option<&[u8]>, u32)> = vec![
        ("zlo-engine.json", Some(manifest.as_bytes()), 0o644),
        ("catalog.json", Some(OCU_CATALOG.as_bytes()), 0o644),
        ("guidance.md", Some(GUIDE.as_bytes()), 0o666),
        ("bin/", None, 0o755),
        ("bin/engine.sh", Some(b"#!/bin/sh\n"), 0o4755),
        ("__MACOSX/._bin", Some(b"meta"), 0o644),
    ];
    entries.extend_from_slice(extra);
    zip_of(&entries)
}

/// Install a package for `engine` as the plugin would leave it under
/// `zlo_home` (`engines/<generation>/` and `current` naming it), the way
/// another backend's install looks to this one.
pub(crate) fn install_on_disk(
    zlo_home: &Path,
    generation: &str,
    engine: &str,
    dialect: &str,
    script: &str,
    args: &[&str],
) {
    #[cfg(unix)]
    use std::os::unix::fs::PermissionsExt;
    let plugin = zlo_home.join("plugins/computer-use");
    for dir in [
        zlo_home.join("plugins"),
        plugin.clone(),
        plugin.join("engines"),
    ] {
        std::fs::create_dir_all(&dir).unwrap();
        #[cfg(unix)]
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).unwrap();
    }
    let root = plugin.join("engines").join(generation);
    write_package(&root, engine, dialect, script, args);
    // Windows starts no script by itself: there a `.cmd` hands it to the shell.
    #[cfg(windows)]
    {
        let shell = ironclaw_host_os::shell::program().unwrap();
        let start = format!("@\"{}\" \"%~dp0engine.sh\" %*\r\n", shell.display());
        std::fs::write(root.join("bin/engine.cmd"), start).unwrap();
        let manifest = manifest(engine, dialect, args).replace("engine.sh", "engine.cmd");
        std::fs::write(root.join("zlo-engine.json"), manifest).unwrap();
    }
    std::fs::write(plugin.join("current"), generation).unwrap();
}

/// Clear `current`, as a removal elsewhere leaves it.
pub(crate) fn clear_current(zlo_home: &Path) {
    let _gone = std::fs::remove_file(zlo_home.join("plugins/computer-use/current"));
}
