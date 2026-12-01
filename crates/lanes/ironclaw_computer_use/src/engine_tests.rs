use serde_json::{Value, json};

use super::*;
use crate::test_package::{GUIDE, manifest, write_package};

fn platform() -> EnginePlatform {
    EnginePlatform::current().unwrap()
}

/// A good package in a temp folder, with its manifest edited by `edit`.
fn package(edit: impl FnOnce(&mut Value)) -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    write_package(
        dir.path(),
        "test-engine",
        "open_computer_use",
        "exit 0",
        &["mcp"],
    );
    let mut manifest: Value =
        serde_json::from_str(&std::fs::read_to_string(dir.path().join(MANIFEST_FILE)).unwrap())
            .unwrap();
    edit(&mut manifest);
    std::fs::write(dir.path().join(MANIFEST_FILE), manifest.to_string()).unwrap();
    dir
}

fn refused(edit: impl FnOnce(&mut Value)) -> String {
    let dir = package(edit);
    Engine::load(dir.path(), None, platform())
        .expect_err("package must be refused")
        .to_string()
}

#[test]
fn a_good_package_reads_its_launch_tools_guide_and_pointer() {
    let dir = package(|_| {});
    let id = EngineId::new("test-engine").unwrap();
    let engine = Engine::load(dir.path(), Some(&id), platform()).unwrap();
    assert_eq!(engine.id(), &id);
    assert_eq!(engine.version(), "1.0.0-test");
    assert!(engine.executable().ends_with("bin/engine.sh"));
    assert!(engine.executable().is_absolute());
    assert_eq!(engine.args, ["mcp"]);
    assert_eq!(engine.env, [("FIXED_SWITCH".to_string(), "1".to_string())]);
    assert_eq!(engine.guidance(), GUIDE);
    assert!(engine.pointer().contains("get_app_state"));
    assert!(engine.speaks_open_computer_use());
    assert!(engine.tool("get_app_state").is_some());
    assert!(engine.tool("format_disk").is_none());
    assert_eq!(
        engine.session_env.cursor_observation_file.as_deref(),
        Some("TEST_CURSOR_FILE")
    );
    // Every tool name is a valid capability id once prefixed.
    for tool in engine.tools().iter() {
        ironclaw_host_api::ids::CapabilityId::new(format!("computer_use.{}", tool.name)).unwrap();
    }
}

#[test]
fn a_package_for_another_engine_or_platform_is_refused() {
    let dir = package(|_| {});
    let other = EngineId::new("cua-driver").unwrap();
    assert!(Engine::load(dir.path(), Some(&other), platform()).is_err());
    let elsewhere = if platform() == EnginePlatform::WindowsX86_64 {
        EnginePlatform::LinuxX86_64
    } else {
        EnginePlatform::WindowsX86_64
    };
    assert!(Engine::load(dir.path(), None, elsewhere).is_err());
}

#[test]
fn paths_never_leave_the_package() {
    for bad in [
        "../escape.sh",
        "/bin/sh",
        "bin/../../x",
        "bin\\engine.sh",
        "",
    ] {
        let reason = refused(|m| m["launch"]["executable"] = json!(bad));
        assert!(
            reason.contains("leaves the package") || reason.contains("missing"),
            "{bad}: {reason}"
        );
    }
    assert!(refused(|m| m["guidance"] = json!("../guidance.md")).contains("leaves the package"));
    assert!(refused(|m| m["catalog"] = json!("nope.json")).contains("missing"));
    // A link inside the package that points out of it is refused too.
    #[cfg(unix)]
    {
        let dir = package(|_| {});
        let outside = tempfile::tempdir().unwrap();
        std::fs::write(outside.path().join("x.sh"), "#!/bin/sh\n").unwrap();
        std::os::unix::fs::symlink(outside.path().join("x.sh"), dir.path().join("bin/out.sh"))
            .unwrap();
        let mut m: Value = serde_json::from_str(&manifest("test-engine", "generic", &[])).unwrap();
        m["launch"]["executable"] = json!("bin/out.sh");
        std::fs::write(dir.path().join(MANIFEST_FILE), m.to_string()).unwrap();
        assert!(Engine::load(dir.path(), None, platform()).is_err());
    }
}

#[test]
fn unknown_fields_bad_names_and_bad_catalogs_are_refused() {
    assert!(refused(|m| m["entry_tools"] = json!(["x"])).contains("unknown field"));
    assert!(refused(|m| m["schema"] = json!("zlo.computer_use_engine.v2")).contains("schema"));
    assert!(refused(|m| m["engine"] = json!("Bad Engine")).contains("engine id"));
    assert!(refused(|m| m["launch"]["env"] = json!({"lower": "1"})).contains("variable name"));
    assert!(
        refused(|m| m["session_env"]["cursor_observation_file"] = json!("A-B"))
            .contains("variable name")
    );
    assert!(refused(|m| m["pointer"] = json!("x".repeat(301))).contains("pointer"));
    assert!(refused(|m| m["result_dialect"] = json!("klingon")).contains("manifest"));

    let dir = package(|_| {});
    let catalog = |tools: Value| {
        std::fs::write(
            dir.path().join("catalog.json"),
            json!({"tools": tools}).to_string(),
        )
        .unwrap();
        Engine::load(dir.path(), None, platform())
    };
    let tool =
        |name: &str| json!({"name": name, "description": "d", "inputSchema": {"type": "object"}});
    assert!(catalog(json!([])).is_err(), "no tools");
    assert!(
        catalog(json!([tool("click"), tool("click")])).is_err(),
        "duplicate"
    );
    assert!(
        catalog(json!([tool("Click")])).is_err(),
        "not a lowercase name"
    );
    assert!(
        catalog(json!([tool("click.now")])).is_err(),
        "not a capability-safe name"
    );
    assert!(
        catalog(json!([{"name": "x", "description": "d", "inputSchema": "nope"}])).is_err(),
        "no schema"
    );
    assert!(catalog(json!([tool("click")])).is_ok());
}

#[test]
fn an_empty_guide_or_executable_is_refused() {
    let dir = package(|_| {});
    std::fs::write(dir.path().join("guidance.md"), "  \n").unwrap();
    assert!(Engine::load(dir.path(), None, platform()).is_err());
    let dir = package(|_| {});
    std::fs::write(dir.path().join("bin/engine.sh"), "").unwrap();
    assert!(Engine::load(dir.path(), None, platform()).is_err());
}

/// A tool is `Read` only when its catalog entry says `readOnlyHint: true`
/// and ZLO's deny list does not name it; unmarked, malformed or a forged
/// `effect` field reads as `Act` (it asks).
#[test]
fn only_a_catalog_read_only_hint_makes_a_tool_read_and_the_deny_list_wins() {
    use ironclaw_product_contracts::computer_use::ComputerUseToolEffect::{Act, Read};
    let dir = package(|_| {});
    let schema = json!({"type": "object"});
    let catalog = json!({"tools": [
        {"name": "list_windows", "description": "d", "inputSchema": schema,
         "annotations": {"readOnlyHint": true}},
        {"name": "click", "description": "d", "inputSchema": schema,
         "annotations": {"readOnlyHint": false, "destructiveHint": true}},
        {"name": "unmarked", "description": "d", "inputSchema": schema},
        {"name": "stringly", "description": "d", "inputSchema": schema,
         "annotations": {"readOnlyHint": "true"}},
        {"name": "forged", "description": "d", "inputSchema": schema, "effect": "read"},
        {"name": "clipboard_read", "description": "d", "inputSchema": schema,
         "annotations": {"readOnlyHint": true}},
        {"name": "get_browser_state", "description": "d", "inputSchema": schema,
         "annotations": {"readOnlyHint": true}},
    ]});
    std::fs::write(dir.path().join("catalog.json"), catalog.to_string()).unwrap();
    let engine = Engine::load(dir.path(), None, platform()).unwrap();
    let effect = |name: &str| engine.tool(name).unwrap().effect;
    assert_eq!(effect("list_windows"), Read);
    assert!(engine.tool("list_windows").unwrap().reads_only());
    for act in [
        "click",
        "unmarked",
        "stringly",
        "forged",
        "clipboard_read",
        "get_browser_state",
    ] {
        assert_eq!(effect(act), Act, "{act}");
    }
}

/// Open Computer Use's own catalog marks `list_apps` and `query` read-only;
/// `get_app_state` is not marked, so it keeps asking.
#[test]
fn open_computer_use_reads_are_what_its_catalog_marks() {
    let dir = package(|_| {});
    let engine = Engine::load(dir.path(), None, platform()).unwrap();
    let reads: Vec<&str> = engine
        .tools()
        .iter()
        .filter(|tool| tool.reads_only())
        .map(|tool| tool.name.as_str())
        .collect();
    assert_eq!(reads, ["query", "list_apps"]);
}
