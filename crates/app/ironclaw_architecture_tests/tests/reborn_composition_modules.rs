//! Vertical `RuntimeModule` gates for `ironclaw_composition` (2026-12-01).
//!
//! Kept out of `reborn_composition_boundaries.rs` so neither file outgrows the
//! 1,500-line ARCH-SPRAWL budget. Every test is `reborn_`-prefixed so the
//! `code_style.yml` filter (`cargo test -p ironclaw_architecture_tests reborn`)
//! runs it.

#![deny(clippy::let_underscore_must_use)]
#[allow(dead_code)]
mod ratchet_support;

use std::path::PathBuf;

use ratchet_support::{crate_path, workspace_root};

fn composition_src_path() -> PathBuf {
    crate_path(&workspace_root(), "crates/ironclaw_composition/src")
}

// ---------------------------------------------------------------------------
// Vertical `RuntimeModule` gates (composition decomposition, 2026-12-01).
//
// New composition wiring lives as a crate-private `RuntimeModule` under
// `src/modules/<slice>.rs` calling owner-crate factories. Everything outside
// `src/modules/` is legacy wiring on a shrink-only allowlist. Both gates are
// purely local (per-file / per-directory), so parallel agents adding slices or
// tests never contend on a shared number.
// ---------------------------------------------------------------------------

/// Every production `.rs` file under `crates/app/ironclaw_composition/src/`
/// that sits OUTSIDE `modules/`, relative to `src/`, sorted. Shrink-only: a
/// new file outside `modules/` fails, and a row whose file is gone fails.
const LEGACY_COMPOSITION_PRODUCTION_FILES: &[&str] = &[
    "admin_secrets.rs",
    "agent_runtime_paths.rs",
    "automation/conversation_turn_submitter.rs",
    "automation/mod.rs",
    "automation/trigger_poller.rs",
    "automation/trigger_poller/active_run_lookup.rs",
    "automation/trigger_poller_trusted_submit.rs",
    "backend_store_assembly.rs",
    "builtin_capability_policy.rs",
    "capability_authorization.rs",
    "cli_bridge_serve.rs",
    "deployment.rs",
    "embeddings.rs",
    "error.rs",
    "extension_host_assembly.rs",
    "factory.rs",
    "factory/auth_engine_assembly.rs",
    "factory/production_backend_assembly.rs",
    "factory/production_build_assembly.rs",
    "factory/runtime_lane_assembly.rs",
    "factory/test_support.rs",
    "factory/trigger_creation_assembly.rs",
    "filesystem_assembly.rs",
    "goal_check_runner.rs",
    "google_oauth_secret_store.rs",
    "host_access_assembly.rs",
    "input.rs",
    "lib.rs",
    "llm_admin/mod.rs",
    "llm_admin/openai_compat_serve.rs",
    "memory_binding.rs",
    "memory_page_parts.rs",
    "memory_provider_factory.rs",
    "model_gateway_assembly.rs",
    "multi_machine.rs",
    "notification_store_assembly.rs",
    "observability/budget.rs",
    "observability/budget_events.rs",
    "observability/budget_evidence.rs",
    "observability/mod.rs",
    "observability/operator_metrics.rs",
    "observability/trajectory_observer.rs",
    "operator_secret_store.rs",
    "outbound_store_assembly.rs",
    "plugin_host.rs",
    "product_capability.rs",
    "product_surface.rs",
    "production_runtime_policy.rs",
    "profile_approval_mode.rs",
    "readiness.rs",
    "root/default_system_prompt.rs",
    "root/mod.rs",
    "root/product_live_adapters.rs",
    "root/profile.rs",
    "runtime.rs",
    "runtime/approval.rs",
    "runtime/approval_interaction_assembly.rs",
    "runtime/assembly.rs",
    "runtime/assembly_support.rs",
    "runtime/auth_interaction.rs",
    "runtime/capability_host.rs",
    "runtime/capability_host/notification_channels_set.rs",
    "runtime/capability_host/outbound_delivery.rs",
    "runtime/capability_host/refreshing_capability_port.rs",
    "runtime/capability_host/result_preview.rs",
    "runtime/handles.rs",
    "runtime/harness_accessors.rs",
    "runtime/latency.rs",
    "runtime/production.rs",
    "runtime/runtime_turn_scheduler.rs",
    "runtime/stage_kernel.rs",
    "runtime/stage_loop.rs",
    "runtime/stage_loop_memory.rs",
    "runtime/stage_substrate.rs",
    "runtime/stage_surfaces.rs",
    "runtime/stage_trigger_poller.rs",
    "runtime/startup_guards.rs",
    "runtime/store_parts.rs",
    "runtime/subagent_delivery_test_support.rs",
    "runtime/test_support.rs",
    "runtime/trigger_execution_preflight.rs",
    "runtime/turn_settlement.rs",
    "runtime/turns.rs",
    "runtime_input.rs",
    "runtime_mounts.rs",
    "sandbox.rs",
    "setup_transfer.rs",
    "standalone_bootstrap_assembly.rs",
    "storage_catalog.rs",
    "support/fs/mod.rs",
    "support/fs/mount_filesystem_reader.rs",
    "support/mod.rs",
    "trigger_poller_assembly.rs",
    "worktree_host.rs",
];

/// Infrastructure files of `src/modules/` — the seam itself, not slices.
const MODULE_INFRA_STEMS: &[&str] = &["mod", "context", "test_support", "tests"];

/// Per-slice production-LOC ceiling: a slice that outgrows it is doing owner
/// work and should push logic into the owning crate's factory.
const RUNTIME_MODULE_LOC_CEILING: usize = 250;

const NEW_WIRING_GUIDANCE: &str = "New composition wiring must live as a vertical \
     `RuntimeModule` under `src/modules/<slice>.rs` calling owner-crate factories; do not \
     add new legacy files outside `src/modules/`.";

/// Production `.rs` files of composition `src`, as `(path relative to src,
/// raw source)`, sorted. The feature-gated `src/test_support` root is test
/// seam, not production mass (same exclusion as the LOC counters), so adding
/// test support never collides with these gates.
fn composition_production_sources() -> Vec<(String, String)> {
    let src = composition_src_path();
    let files: Vec<PathBuf> = ratchet_support::production_rust_files(&src)
        .into_iter()
        .filter(|path| !ratchet_support::is_test_support_root(&src, path))
        .collect();
    assert!(
        files.len() > 20,
        "production walk of {} found only {} files — the walk lost the tree",
        src.display(),
        files.len()
    );
    files
        .into_iter()
        .map(|path| {
            let relative = path
                .strip_prefix(&src)
                .expect("walk stays under src")
                .to_string_lossy()
                .replace('\\', "/");
            let source = std::fs::read_to_string(&path)
                .unwrap_or_else(|error| panic!("read {}: {error}", path.display()));
            (relative, source)
        })
        .collect()
}

/// Pure check for the shrink-only legacy allowlist. `production_files` are
/// paths relative to `src/`; files under `modules/` are ignored.
fn legacy_allowlist_violations(production_files: &[String], allowlist: &[&str]) -> Vec<String> {
    let mut violations = Vec::new();
    let mut sorted = allowlist.to_vec();
    sorted.sort_unstable();
    if sorted != allowlist {
        violations.push("LEGACY_COMPOSITION_PRODUCTION_FILES must stay sorted".to_string());
    }
    let actual: std::collections::BTreeSet<&str> = production_files
        .iter()
        .map(String::as_str)
        .filter(|path| !path.starts_with("modules/"))
        .collect();
    let listed: std::collections::BTreeSet<&str> = allowlist.iter().copied().collect();
    for unlisted in actual.difference(&listed) {
        violations.push(format!(
            "`src/{unlisted}` is a production file outside `src/modules/` that is not in \
             LEGACY_COMPOSITION_PRODUCTION_FILES. {NEW_WIRING_GUIDANCE}"
        ));
    }
    for stale in listed.difference(&actual) {
        violations.push(format!(
            "LEGACY_COMPOSITION_PRODUCTION_FILES lists `src/{stale}`, which is no longer a \
             production file — delete the stale row (the list is shrink-only)"
        ));
    }
    violations
}

/// The vertical slice a `src/`-relative path belongs to, if any.
fn runtime_module_slice(relative: &str) -> Option<&str> {
    let rest = relative.strip_prefix("modules/")?;
    let first = rest.split('/').next()?;
    let stem = first.strip_suffix(".rs").unwrap_or(first);
    (!MODULE_INFRA_STEMS.contains(&stem)).then_some(stem)
}

fn is_ident_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'_'
}

/// Byte offsets where `needle` occurs as a token start (not preceded by an
/// identifier byte).
fn token_starts(code: &str, needle: &str) -> Vec<usize> {
    let bytes = code.as_bytes();
    code.match_indices(needle)
        .map(|(index, _)| index)
        .filter(|&index| index == 0 || !is_ident_byte(bytes[index - 1]))
        .collect()
}

fn leading_ident(text: &str) -> &str {
    let text = text.trim_start();
    let end = text
        .bytes()
        .position(|byte| !is_ident_byte(byte))
        .unwrap_or(text.len());
    &text[..end]
}

/// The module names a path prefix reaches: `prefix::name` or the first
/// segment of each top-level item of `prefix::{a, b::c, …}`.
fn names_after_prefix(code: &str, prefix: &str) -> Vec<String> {
    let mut names = Vec::new();
    for start in token_starts(code, prefix) {
        let rest = code[start + prefix.len()..].trim_start();
        if let Some(group) = rest.strip_prefix('{') {
            let mut depth = 0usize;
            let mut item_start = 0usize;
            for (index, ch) in group.char_indices() {
                match ch {
                    '{' => depth += 1,
                    '}' if depth == 0 => {
                        names.push(leading_ident(&group[item_start..index]).to_string());
                        break;
                    }
                    '}' => depth -= 1,
                    ',' if depth == 0 => {
                        names.push(leading_ident(&group[item_start..index]).to_string());
                        item_start = index + 1;
                    }
                    _ => {}
                }
            }
        } else {
            names.push(leading_ident(rest).to_string());
        }
    }
    names.retain(|name| !name.is_empty());
    names
}

/// The slice names `runtime_modules()` in `modules/mod.rs` registers, read
/// from its `Box::new(<slice>::…)` entries.
fn registered_runtime_modules(mod_rs_code: &str) -> Option<std::collections::BTreeSet<String>> {
    let start = token_starts(mod_rs_code, "fn runtime_modules")
        .into_iter()
        .next()?;
    let body_open = start + mod_rs_code[start..].find('{')?;
    let mut depth = 0usize;
    let mut body_end = None;
    for (offset, ch) in mod_rs_code[body_open..].char_indices() {
        match ch {
            '{' => depth += 1,
            '}' => {
                depth -= 1;
                if depth == 0 {
                    body_end = Some(body_open + offset);
                    break;
                }
            }
            _ => {}
        }
    }
    let body = &mod_rs_code[body_open..body_end?];
    let mut registered = std::collections::BTreeSet::new();
    for (index, _) in body.match_indices("Box::new(") {
        let rest = body[index + "Box::new(".len()..].trim_start();
        let name = leading_ident(rest);
        if !name.is_empty() && rest[name.len()..].trim_start().starts_with("::") {
            registered.insert(name.to_string());
        }
    }
    Some(registered)
}

/// Directory nesting depth of a file relative to `src/modules/`.
/// `modules/alpha.rs` and `modules/alpha/mod.rs` are both depth 0 (their
/// `super` is `crate::modules`); `modules/alpha/sub.rs` is depth 1
/// (`super::super` is `crate::modules`).
fn slice_module_depth(path: &str) -> usize {
    let rest = path.strip_prefix("modules/").unwrap_or(path);
    let slashes = rest.matches('/').count();
    if rest.ends_with("/mod.rs") {
        slashes.saturating_sub(1)
    } else {
        slashes
    }
}

/// True when `stripped_code` (comments, strings, and `#[cfg(test)]` already
/// removed) contains an `impl ... RuntimeModule for ...` header, including
/// multi-line formatting.
fn has_runtime_module_impl(stripped_code: &str) -> bool {
    let flat = stripped_code
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    token_starts(&flat, "RuntimeModule")
        .into_iter()
        .any(|index| {
            let after = &flat[index + "RuntimeModule".len()..];
            if !after.starts_with(" for ") {
                return false;
            }
            let stmt_start = flat[..index]
                .rfind([';', '{', '}'])
                .map_or(0, |pos| pos + 1);
            let head = flat[stmt_start..index].trim_start();
            head.starts_with("impl ") || head.starts_with("impl<")
        })
}

/// Pure check for the five verticality invariants over composition's
/// production files, given as `(path relative to src, raw source)`.
fn runtime_module_violations(files: &[(String, String)]) -> Vec<String> {
    let mut violations = Vec::new();
    let slices: std::collections::BTreeSet<String> = files
        .iter()
        .filter_map(|(path, _)| runtime_module_slice(path).map(str::to_string))
        .collect();
    let mut slice_loc: std::collections::BTreeMap<&str, usize> = std::collections::BTreeMap::new();

    for (path, source) in files {
        let lines = ratchet_support::production_code_lines(source);
        let code = lines
            .iter()
            .map(|(_, line)| line.as_str())
            .collect::<Vec<_>>()
            .join("\n");
        let stripped = ratchet_support::strip_comments_and_strings(&code);
        let slice = runtime_module_slice(path);

        // 1. `impl RuntimeModule for` only inside a vertical slice (handles multi-line impls).
        if slice.is_none() && has_runtime_module_impl(&stripped) {
            violations.push(format!(
                "src/{path}: `impl RuntimeModule for` outside a vertical slice \
                 file `src/modules/<slice>.rs`. {NEW_WIRING_GUIDANCE}"
            ));
        }

        // 2. The registry in `modules/mod.rs` matches the slice files.
        if path == "modules/mod.rs" {
            match registered_runtime_modules(&stripped) {
                None => violations
                    .push("src/modules/mod.rs: no `fn runtime_modules` registry found".to_string()),
                Some(registered) => {
                    for orphan in slices.difference(&registered) {
                        violations.push(format!(
                            "src/modules/{orphan}.rs is a vertical slice file that \
                             `runtime_modules()` in src/modules/mod.rs does not register"
                        ));
                    }
                    for missing in registered.difference(&slices) {
                        violations.push(format!(
                            "`runtime_modules()` registers `{missing}`, which has no slice \
                             file under src/modules/"
                        ));
                    }
                }
            }
        }

        let Some(slice) = slice else { continue };

        // 3. No slice imports a sibling slice (works for both flat and directory-backed slices).
        let super_prefix = "super::".repeat(slice_module_depth(path) + 1);
        let mut reached = names_after_prefix(&stripped, "crate::modules::");
        reached.extend(names_after_prefix(&stripped, &super_prefix));
        for name in reached {
            if name != slice && slices.contains(&name) {
                violations.push(format!(
                    "src/{path}: slice `{slice}` reaches sibling slice `{name}`; vertical \
                     modules must not depend on each other — share through the owning crate \
                     or the `modules/` seam instead"
                ));
            }
        }

        // 4. No bare `pub` item leaks out of a slice (comments/strings stripped; handles EOL `pub`).
        let stripped_lines: Vec<&str> = stripped.lines().collect();
        for (idx, stripped_line) in stripped_lines.iter().enumerate() {
            let number = lines.get(idx).map_or(idx + 1, |(n, _)| *n);
            let leaks = token_starts(stripped_line, "pub").into_iter().any(|pos| {
                let after = stripped_line[pos + 3..].trim_start();
                if after.is_empty() {
                    let next_non_empty = stripped_lines[idx + 1..]
                        .iter()
                        .map(|l| l.trim_start())
                        .find(|l| !l.is_empty());
                    next_non_empty.is_some_and(|next| !next.starts_with('('))
                } else {
                    !after.starts_with('(')
                }
            });
            if leaks {
                violations.push(format!(
                    "src/{path}:{number}: bare `pub` in vertical slice `{slice}`; use \
                     `pub(super)` or `pub(crate)` so nothing leaks through lib.rs"
                ));
            }
        }

        // 5. Accumulate per-slice production LOC across all files belonging to `slice`.
        *slice_loc.entry(slice).or_default() += ratchet_support::production_line_count(source);
    }

    for (slice, loc) in slice_loc {
        if loc > RUNTIME_MODULE_LOC_CEILING {
            violations.push(format!(
                "src/modules/{slice}: {loc} production lines exceeds the \
                 {RUNTIME_MODULE_LOC_CEILING}-line per-slice ceiling; move the logic into \
                 the owning crate's factory"
            ));
        }
    }
    violations
}

#[test]
fn reborn_composition_legacy_file_allowlist_is_shrink_only() {
    let production: Vec<String> = composition_production_sources()
        .into_iter()
        .map(|(path, _)| path)
        .collect();
    let violations = legacy_allowlist_violations(&production, LEGACY_COMPOSITION_PRODUCTION_FILES);
    assert!(
        violations.is_empty(),
        "composition legacy-file allowlist violations:\n  {}",
        violations.join("\n  ")
    );
}

#[test]
fn reborn_runtime_modules_are_vertical() {
    let files = composition_production_sources();
    let slice_count = files
        .iter()
        .filter(|(path, _)| runtime_module_slice(path).is_some())
        .count();
    assert!(
        slice_count > 0,
        "found no vertical slice files under src/modules/ — the walk lost the tree"
    );
    let violations = runtime_module_violations(&files);
    assert!(
        violations.is_empty(),
        "vertical RuntimeModule violations:\n  {}",
        violations.join("\n  ")
    );
}

#[test]
fn reborn_composition_module_gates_catch_synthetic_violations() {
    fn file(path: &str, source: &str) -> (String, String) {
        (path.to_string(), source.to_string())
    }
    const MOD_RS: &str = "mod alpha;\nmod beta;\n\
        pub(crate) fn runtime_modules() -> Vec<Box<dyn RuntimeModule>> {\n\
        vec![Box::new(alpha::AlphaModule), Box::new(beta::BetaModule)]\n}\n";
    const ALPHA: &str = "use super::{ModuleContributions, RuntimeModule};\n\
        pub(super) struct AlphaModule;\nimpl RuntimeModule for AlphaModule {\n\
        fn id(&self) -> &'static str { \"alpha\" }\n}\n";
    const BETA: &str = "use super::context::RuntimeModuleContext;\n\
        pub(crate) struct BetaModule;\nimpl RuntimeModule for BetaModule {\n\
        fn id(&self) -> &'static str { \"beta\" }\n}\n\
        #[cfg(test)]\nmod tests {\n    pub fn helper() {}\n}\n";
    let clean = || {
        vec![
            file("lib.rs", "mod modules;\n"),
            file("modules/mod.rs", MOD_RS),
            file("modules/context.rs", "pub(crate) struct Ctx;\n"),
            file("modules/alpha.rs", ALPHA),
            file("modules/beta.rs", BETA),
        ]
    };
    let violations_with = |extra: Vec<(String, String)>| {
        let mut files = clean();
        for (path, source) in extra {
            files.retain(|(existing, _)| existing != &path);
            files.push((path, source));
        }
        runtime_module_violations(&files)
    };
    let expect_violation = |extra: Vec<(String, String)>, needle: &str| {
        let violations = violations_with(extra);
        assert!(
            violations
                .iter()
                .any(|violation| violation.contains(needle)),
            "expected a violation containing {needle:?}, got {violations:?}"
        );
    };

    // The clean fixture passes: the gate is not vacuously red.
    assert_eq!(runtime_module_violations(&clean()), Vec::<String>::new());

    // (a) unlisted production file outside modules/, and a stale row.
    let production = vec![
        "lib.rs".to_string(),
        "new_wiring.rs".to_string(),
        "modules/alpha.rs".to_string(),
    ];
    let violations = legacy_allowlist_violations(&production, &["gone.rs", "lib.rs"]);
    assert!(
        violations
            .iter()
            .any(|v| v.contains("src/new_wiring.rs") && v.contains("src/modules/<slice>.rs")),
        "an unlisted legacy file must fail: {violations:?}"
    );
    assert!(
        violations
            .iter()
            .any(|v| v.contains("src/gone.rs") && v.contains("stale")),
        "a stale allowlist row must fail: {violations:?}"
    );
    assert!(
        !violations.iter().any(|v| v.contains("modules/alpha.rs")),
        "files under modules/ are not legacy: {violations:?}"
    );
    assert!(legacy_allowlist_violations(&production, &["lib.rs", "new_wiring.rs"]).is_empty());
    assert!(
        !legacy_allowlist_violations(&production, &["new_wiring.rs", "lib.rs"]).is_empty(),
        "an unsorted allowlist must fail"
    );

    // (b1) `impl RuntimeModule for` outside modules/ (single-line and multi-line).
    expect_violation(
        vec![file(
            "runtime/stage.rs",
            "struct Rogue;\nimpl RuntimeModule for Rogue {}\n",
        )],
        "outside a vertical slice",
    );
    expect_violation(
        vec![file(
            "runtime/stage.rs",
            "struct Rogue;\nimpl\n    RuntimeModule\n    for Rogue {}\n",
        )],
        "outside a vertical slice",
    );
    expect_violation(
        vec![file(
            "modules/mod.rs",
            &format!("{MOD_RS}struct Rogue;\nimpl super::RuntimeModule for Rogue {{}}\n"),
        )],
        "outside a vertical slice",
    );
    // ...but an `impl` inside `#[cfg(test)]` outside modules/ is test code.
    assert!(
        violations_with(vec![file(
            "lib.rs",
            "#[cfg(test)]\nmod tests {\n    impl RuntimeModule for Fake {}\n}\n",
        )])
        .is_empty()
    );

    // (b2) an unregistered vertical module file.
    expect_violation(
        vec![file("modules/gamma.rs", "pub(super) struct GammaModule;\n")],
        "does not register",
    );

    // (b3) cross-module imports: flat, grouped, crate::modules, and directory-backed slices.
    expect_violation(
        vec![file(
            "modules/alpha.rs",
            &format!("{ALPHA}use super::beta::BetaModule;\n"),
        )],
        "reaches sibling slice `beta`",
    );
    expect_violation(
        vec![file(
            "modules/alpha.rs",
            &format!("{ALPHA}use super::{{\n    RuntimeModule,\n    beta::BetaModule,\n}};\n"),
        )],
        "reaches sibling slice `beta`",
    );
    expect_violation(
        vec![file(
            "modules/alpha.rs",
            &format!("{ALPHA}use crate::modules::beta;\n"),
        )],
        "reaches sibling slice `beta`",
    );
    expect_violation(
        vec![file(
            "modules/alpha/mod.rs",
            &format!("{ALPHA}use super::beta::BetaModule;\n"),
        )],
        "reaches sibling slice `beta`",
    );
    expect_violation(
        vec![file(
            "modules/alpha/sub.rs",
            "use super::super::beta::BetaModule;\n",
        )],
        "reaches sibling slice `beta`",
    );

    // (b4) a bare `pub fn` leak (including EOL `pub`), but not `"pub key"` in a string literal.
    expect_violation(
        vec![file(
            "modules/alpha.rs",
            &format!("{ALPHA}pub fn leak() {{}}\n"),
        )],
        "bare `pub`",
    );
    expect_violation(
        vec![file(
            "modules/alpha.rs",
            &format!("{ALPHA}pub\nfn eol_leak() {{}}\n"),
        )],
        "bare `pub`",
    );
    assert!(
        violations_with(vec![file(
            "modules/alpha.rs",
            &format!("{ALPHA}const MSG: &str = \"pub key\";\n"),
        )])
        .is_empty(),
        "string literal containing `pub ` must not trigger bare-pub check"
    );

    // (b5) a slice over the per-module production-LOC ceiling (single file and split across files).
    let oversized = format!(
        "{ALPHA}{}",
        "fn filler() {}\n".repeat(RUNTIME_MODULE_LOC_CEILING)
    );
    expect_violation(
        vec![file("modules/alpha.rs", &oversized)],
        "per-slice ceiling",
    );
    let half = "fn filler() {}\n".repeat((RUNTIME_MODULE_LOC_CEILING / 2) + 10);
    expect_violation(
        vec![
            file("modules/alpha/mod.rs", &half),
            file("modules/alpha/part.rs", &half),
        ],
        "per-slice ceiling",
    );
}
