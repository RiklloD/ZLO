//! Tests of `surface::moves`.

use super::session::{publish_staged, read_chunk, verify_landed};
use super::*;

#[test]
fn saved_file_references_are_found_and_folders_skipped() {
    let text = "see [Attached image \"a b.png\" is saved at: /x/a.png] and \
                [Attached folder \"src\" is saved at: /x/src] [Attached file \"n.txt\"]";
    assert_eq!(
        saved_files(text),
        vec![("a b.png".to_string(), "/x/a.png".to_string())]
    );
}

#[test]
fn parts_are_bounded_and_never_empty() {
    assert_eq!(parts(&[]), vec![0..0]);
    let big = json!({"content": "x".repeat(PART_BYTES / 3)});
    let rows = vec![big.clone(), big.clone(), big];
    assert_eq!(parts(&rows).len(), 2);
}

#[test]
fn an_overlong_row_is_cut_on_a_char_boundary() {
    let row = bounded_row(json!({"content": "é".repeat(THREAD_MOVE_MAX_ROW_BYTES)}));
    assert!(row.to_string().len() <= THREAD_MOVE_MAX_ROW_BYTES);
}

/// A file that stays behind loses its path wherever the row names it:
/// a path named twice is stripped twice and left behind once.
#[tokio::test]
async fn a_path_named_twice_is_stripped_everywhere() {
    let gone = "/no/such/dir/shot.png";
    let reference = format!("[Attached image \"shot.png\"{SAVED_AT}{gone}]");
    let mut rows = vec![json!({
        "kind": "user",
        "content": format!("{reference} and again {reference}"),
    })];
    let plan = carried_files(&mut rows, "t", Path::new("/tmp")).await;
    let text = rows[0]["content"].as_str().unwrap_or_default();
    assert!(!text.contains(gone), "{text}");
    assert_eq!(
        text.matches("[Attached image \"shot.png\"]").count(),
        2,
        "{text}"
    );
    assert_eq!(plan.left_behind, vec!["shot.png".to_string()]);
    assert!(plan.files.is_empty());
}

#[tokio::test]
async fn session_profile_folder_files_and_attached_folders_are_carried_and_secrets_skipped() {
    let dir = tempfile::tempdir().unwrap();
    // Keep a `.cache` ancestor above `home` so the test also pins that
    // `SKIP_DIR_NAMES` is checked relative to `user_home`, not its parents.
    let home = dir.path().join(".cache/home");
    let home = home.as_path();
    let session_dir = home.join(".ironclaw/profiles/default/zurich-flats");
    tokio::fs::create_dir_all(session_dir.join("node_modules"))
        .await
        .unwrap();
    tokio::fs::create_dir_all(session_dir.join(".cache"))
        .await
        .unwrap();
    let shortlist = session_dir.join("SHORTLIST.md");
    let sibling = session_dir.join("geocache.json");
    let secret = session_dir.join(".env");
    let ignored = session_dir.join("node_modules/pkg.js");
    let cached = session_dir.join(".cache/cached.txt");
    tokio::fs::write(&shortlist, "# Shortlist").await.unwrap();
    tokio::fs::write(&sibling, "{}").await.unwrap();
    tokio::fs::write(&secret, "SECRET=1").await.unwrap();
    tokio::fs::write(&ignored, "module.exports = {}")
        .await
        .unwrap();
    tokio::fs::write(&cached, "skip me").await.unwrap();

    let attached_dir = home.join("Desktop/docs");
    tokio::fs::create_dir_all(&attached_dir).await.unwrap();
    let note = attached_dir.join("notes.txt");
    tokio::fs::write(&note, "hello").await.unwrap();

    let mut rows = vec![
        json!({
            "kind": "user",
            "content": format!("[Attached folder \"docs\"{SAVED_AT}{}]", attached_dir.display()),
        }),
        json!({
            "kind": "assistant",
            "content": format!("Saved results to {}", shortlist.display()),
        }),
    ];
    let plan = carried_files(&mut rows, "t1", home).await;
    let rels: Vec<Option<&str>> = plan
        .files
        .iter()
        .map(|f| f.target_rel_path.as_deref())
        .collect();
    assert!(
        rels.contains(&Some(
            ".ironclaw/profiles/default/zurich-flats/SHORTLIST.md"
        )),
        "expected SHORTLIST.md, got {rels:?}"
    );
    assert!(
        rels.contains(&Some(
            ".ironclaw/profiles/default/zurich-flats/geocache.json"
        )),
        "expected sibling geocache.json, got {rels:?}"
    );
    assert!(
        rels.contains(&Some("folders/docs/notes.txt")),
        "expected attached folder file, got {rels:?}"
    );
    assert!(
        !plan
            .files
            .iter()
            .any(|f| f.name == ".env" || f.name == "pkg.js" || f.name == "cached.txt"),
        "secrets, node_modules, and in-home .cache must never be carried: {:?}",
        plan.files
    );
    // Only the unnamed sibling is walked: a row names the shortlist, the
    // person attached the folder.
    let walked: Vec<&str> = plan
        .files
        .iter()
        .filter(|f| f.walked)
        .map(|f| f.name.as_str())
        .collect();
    assert_eq!(walked, vec!["geocache.json"]);
}

#[tokio::test]
async fn chunked_file_lands_whole_and_rejects_path_traversal() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join("home");
    let attachments = home.join(".ironclaw/attachments");
    let thread = ThreadId::new("t-chunk").unwrap();
    let part0 = ThreadMoveFile {
        name: "big.bin".into(),
        path: "/Users/mac/.ironclaw/profiles/default/proj/big.bin".into(),
        data: base64::engine::general_purpose::STANDARD.encode(b"hello "),
        target_rel_path: Some(".ironclaw/profiles/default/proj/big.bin".into()),
        offset: 0,
        more: true,
        sha256: None,
        walked: false,
    };
    let part1 = ThreadMoveFile {
        name: "big.bin".into(),
        path: "/Users/mac/.ironclaw/profiles/default/proj/big.bin".into(),
        data: base64::engine::general_purpose::STANDARD.encode(b"world!"),
        target_rel_path: Some(".ironclaw/profiles/default/proj/big.bin".into()),
        offset: 6,
        more: false,
        sha256: None,
        walked: false,
    };
    let (s0, p0) = land_file_chunk(&home, &attachments, &thread, &part0)
        .await
        .unwrap();
    let (s1, p1) = land_file_chunk(&home, &attachments, &thread, &part1)
        .await
        .unwrap();
    assert_eq!(s0, s1);
    assert_eq!(p0, p1);
    assert_eq!(p0, home.join(".ironclaw/profiles/default/proj/big.bin"));
    publish_staged(&s1, &p1).await.unwrap();
    assert_eq!(tokio::fs::read(&p0).await.unwrap(), b"hello world!");

    let bad = ThreadMoveFile {
        name: "x".into(),
        path: "/x".into(),
        data: String::new(),
        target_rel_path: Some("../escape.txt".into()),
        offset: 0,
        more: false,
        sha256: None,
        walked: false,
    };
    assert!(
        land_file_chunk(&home, &attachments, &thread, &bad)
            .await
            .is_err()
    );
}

/// What a Windows computer sends names its files the way it does.
#[test]
fn a_thread_from_windows_is_repointed_too() {
    let file = |path: &str, rel: &str| ThreadMoveFile {
        name: "data.csv".into(),
        path: path.into(),
        data: String::new(),
        target_rel_path: Some(rel.into()),
        offset: 0,
        more: false,
        sha256: None,
        walked: false,
    };
    let home = Path::new("/home/ana");
    let at = |file: &ThreadMoveFile, landed: &str| -> Vec<(String, String)> {
        dir_repoints(file, Path::new(landed), home)
            .into_iter()
            .map(|(from, to)| (from, to.replace('\\', "/")))
            .collect()
    };
    let session = file(
        r"C:\Users\ana\.zlo\profiles\default\flats\sub\data.csv",
        ".zlo/profiles/default/flats/sub/data.csv",
    );
    assert_eq!(
        at(
            &session,
            "/home/ana/.zlo/profiles/default/flats/sub/data.csv"
        ),
        [
            (
                r"C:\Users\ana\.zlo\profiles\default\flats\sub".to_string(),
                "/home/ana/.zlo/profiles/default/flats/sub".to_string()
            ),
            (
                r"C:\Users\ana\.zlo\profiles\default\flats".to_string(),
                "/home/ana/.zlo/profiles/default/flats".to_string()
            ),
        ]
    );
    let attached = file(
        r"C:\Users\ana\Desktop\docs\a\data.csv",
        "folders/docs/a/data.csv",
    );
    assert_eq!(
        at(&attached, "/srv/t1/folders/docs/a/data.csv"),
        [(
            r"C:\Users\ana\Desktop\docs".to_string(),
            "/srv/t1/folders/docs".to_string()
        )]
    );
}

#[test]
fn quoted_paths_with_spaces_and_nested_folder_repoints_work() {
    let home = Path::new("/Users/lorik");
    let text = r#"{"input_summary":"/Users/lorik/Documents/My Report 2026.pdf"} and `/Users/lorik/Desktop/Screenshot 1.png`"#;
    let paths = extract_mentioned_paths(text, home);
    assert!(
        paths.contains(&PathBuf::from("/Users/lorik/Documents/My Report 2026.pdf")),
        "expected spaced PDF path, got {paths:?}"
    );
    assert!(
        paths.contains(&PathBuf::from("/Users/lorik/Desktop/Screenshot 1.png")),
        "expected spaced PNG path, got {paths:?}"
    );

    let nested = ThreadMoveFile {
        name: "data.csv".into(),
        path: "/Users/lorik/.ironclaw/profiles/default/zurich-flats/sub/data.csv".into(),
        data: String::new(),
        target_rel_path: Some(".ironclaw/profiles/default/zurich-flats/sub/data.csv".into()),
        offset: 0,
        more: false,
        sha256: None,
        walked: false,
    };
    let landed = Path::new("/home/rikllo/.ironclaw/profiles/default/zurich-flats/sub/data.csv");
    let repoints: Vec<_> = dir_repoints(&nested, landed, Path::new("/home/rikllo"))
        .into_iter()
        .map(|(from, to)| (from, to.replace('\\', "/")))
        .collect();
    assert!(
        repoints.contains(&(
            "/Users/lorik/.ironclaw/profiles/default/zurich-flats".into(),
            "/home/rikllo/.ironclaw/profiles/default/zurich-flats".into(),
        )),
        "expected root session dir repoint, got {repoints:?}"
    );

    let folder_file = ThreadMoveFile {
        name: "notes.txt".into(),
        path: "/Users/lorik/Desktop/my docs/sub/notes.txt".into(),
        data: String::new(),
        target_rel_path: Some("folders/my_docs/sub/notes.txt".into()),
        offset: 0,
        more: false,
        sha256: None,
        walked: false,
    };
    let folder_landed =
        Path::new("/home/rikllo/.ironclaw/attachments/t1/folders/my_docs/sub/notes.txt");
    let folder_repoints = dir_repoints(&folder_file, folder_landed, Path::new("/home/rikllo"));
    assert_eq!(
        folder_repoints,
        vec![(
            "/Users/lorik/Desktop/my docs".into(),
            "/home/rikllo/.ironclaw/attachments/t1/folders/my_docs".into(),
        )]
    );
}

/// A chunked file lands whole only when it matches the SHA-256 its source
/// sent: a mismatch is refused and the landed bytes go; a part from an
/// older source (no hash) is taken as before.
#[tokio::test]
async fn a_landed_file_is_checked_against_its_source_hash() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join("home");
    let attachments = home.join(".ironclaw/attachments");
    let thread = ThreadId::new("t-hash").unwrap();
    let body = b"hello world!";
    let whole = sha256_hex(Sha256::digest(body).as_slice());
    let mut file = ThreadMoveFile {
        name: "n.txt".into(),
        path: "/Users/mac/Desktop/n.txt".into(),
        data: base64::engine::general_purpose::STANDARD.encode(&body[..6]),
        target_rel_path: None,
        offset: 0,
        more: true,
        sha256: Some(whole.clone()),
        walked: false,
    };
    land_file_chunk(&home, &attachments, &thread, &file)
        .await
        .unwrap();
    file.data = base64::engine::general_purpose::STANDARD.encode(&body[6..]);
    file.offset = 6;
    file.more = false;
    let (staged, _dest) = land_file_chunk(&home, &attachments, &thread, &file)
        .await
        .unwrap();
    assert!(verify_landed(&staged, &file).await.is_ok());
    assert_eq!(read_chunk(&staged, 6).await.unwrap(), b"world!");

    file.sha256 = Some("0".repeat(64));
    let err = verify_landed(&staged, &file).await.unwrap_err();
    assert_eq!(err.code(), "move_file_damaged");
    assert!(!staged.exists(), "a damaged staged file does not stay");

    file.sha256 = None;
    let (staged, _dest) = land_file_chunk(&home, &attachments, &thread, &file)
        .await
        .unwrap();
    assert!(verify_landed(&staged, &file).await.is_ok());
}

/// A walked file (no row names it) that changed or went while it was sent
/// is dropped with a note in the timeline, and the move goes on; a named
/// file that arrives damaged still refuses the move.
#[tokio::test]
async fn a_walked_file_damaged_in_flight_stays_behind_with_a_note() {
    let f = crate::orchestration::repo_surface_tests::fixture(false).await;
    let store = f.engine.store();
    let thread = ThreadId::new("mine").unwrap();
    let staged = f.repo.join("geocache.part");
    let dest = f.repo.join("geocache.json");
    let mut file = ThreadMoveFile {
        name: "geocache.json".into(),
        path: "/Users/mac/.ironclaw/profiles/default/p/geocache.json".into(),
        data: String::new(),
        target_rel_path: None,
        offset: 0,
        more: false,
        sha256: Some(GONE.into()),
        walked: true,
    };
    tokio::fs::write(&dest, "{\"existing\":true}")
        .await
        .unwrap();
    tokio::fs::write(&staged, "{\"half\":").await.unwrap();
    let kept = landed_or_left(store, &thread, &staged, &dest, &file, "Mac").await;
    assert!(!kept.unwrap(), "left behind, not refused");
    assert!(!staged.exists(), "the partial staged file goes");
    assert_eq!(
        tokio::fs::read_to_string(&dest).await.unwrap(),
        "{\"existing\":true}",
        "existing destination file must survive a damaged walked transfer"
    );
    let notes = store.carried_rows_page(&thread, 0, 10).await.unwrap();
    assert_eq!(notes.len(), 1);
    assert!(
        notes[0].contains("geocache.json stayed on Mac"),
        "{notes:?}"
    );

    file.walked = false;
    tokio::fs::write(&staged, "{\"half\":").await.unwrap();
    let err = landed_or_left(store, &thread, &staged, &dest, &file, "Mac")
        .await
        .unwrap_err();
    assert_eq!(err.code(), "move_file_damaged");
    assert_eq!(
        tokio::fs::read_to_string(&dest).await.unwrap(),
        "{\"existing\":true}",
        "existing destination file must survive an explicit hash failure"
    );
}

/// A move's git state end to end on a real repository: the source's
/// capture (pushed commit, a dirty edit, an untracked file) carried as the
/// patch file, then set up as the arrived thread's own worktree holding
/// the same commit and both changes.
#[tokio::test]
async fn a_moved_threads_git_work_lands_as_a_worktree_with_its_changes() {
    let f = crate::orchestration::repo_surface_tests::fixture(false).await;
    let sh = crate::orchestration::repo_surface_tests::sh;
    sh(
        &f.repo,
        "git init -q --bare ../origin.git && git remote add origin ../origin.git && git push -q origin main 2>/dev/null",
    );
    let commit = std::process::Command::new("git")
        .args(["rev-parse", "HEAD"])
        .current_dir(&f.repo)
        .output()
        .unwrap();
    let commit = String::from_utf8(commit.stdout).unwrap().trim().to_string();
    sh(&f.repo, "echo edited > a.txt && echo new > c.txt");

    // Source: the header part 0 sends, its patch carried as a file.
    let source = ThreadId::new("mine").unwrap();
    let record = f.engine.store().thread(&source).await.unwrap().unwrap();
    let header = f.engine.move_header(&record).await.unwrap();
    let mut workspace = header.workspace.expect("a git folder");
    assert_eq!(workspace["base_commit"], json!(commit));
    let patch = base64::engine::general_purpose::STANDARD
        .decode(workspace["patch"].take().as_str().unwrap())
        .unwrap();
    let named_by = format!("{WORKSPACE_PATCH_REF}{source}");
    workspace["patch_file"] = json!(named_by);

    // Target: the patch lands, is checked, and goes back in the workspace.
    let home = f.repo.parent().unwrap().join("home");
    let attachments = home.join(".ironclaw/attachments");
    let arrived = ThreadId::new("theirs").unwrap();
    let file = ThreadMoveFile {
        name: "workspace.patch".into(),
        path: named_by,
        data: base64::engine::general_purpose::STANDARD.encode(&patch),
        target_rel_path: None,
        offset: 0,
        more: false,
        sha256: Some(sha256_hex(Sha256::digest(&patch).as_slice())),
        walked: false,
    };
    let (staged, landed) = land_file_chunk(&home, &attachments, &arrived, &file)
        .await
        .unwrap();
    verify_landed(&staged, &file).await.unwrap();
    publish_staged(&staged, &landed).await.unwrap();
    let workspace = with_landed_patch(&workspace, &home, &attachments, &arrived).await;
    let note = f.engine.arrive_workspace(&arrived, &workspace, "Mac").await;
    let tree = note
        .split("is in a worktree on this computer: ")
        .nth(1)
        .unwrap_or_else(|| panic!("no worktree: {note}"))
        .trim_end_matches('.');
    let tree = Path::new(tree);

    let head = std::process::Command::new("git")
        .args(["rev-parse", "HEAD"])
        .current_dir(tree)
        .output()
        .unwrap();
    assert_eq!(String::from_utf8(head.stdout).unwrap().trim(), commit);
    // Git for Windows is set up to end lines its own way.
    let read = |file: &str| {
        let text = std::fs::read_to_string(tree.join(file)).unwrap();
        text.replace("\r\n", "\n")
    };
    assert_eq!(read("a.txt"), "edited\n");
    assert_eq!(read("c.txt"), "new\n");
}

/// An inner surface with an empty timeline (the rows are carried ones).
struct EmptyTimeline;

#[async_trait::async_trait]
impl ironclaw_product_contracts::surface::ProductSurfaceDouble for EmptyTimeline {
    async fn query(
        &self,
        _: ProductSurfaceCaller,
        _: ProductSurfaceQueryRequest,
    ) -> Result<ironclaw_product_contracts::surface::ProductSurfaceQueryPage, ProductSurfaceError>
    {
        Ok(
            ironclaw_product_contracts::surface::ProductSurfaceQueryPage {
                items: vec![json!({"messages": []})],
                next_cursor: None,
            },
        )
    }
}

/// The send through the surface keeps the durable journal: fenced from
/// part 0 (`sending`), freed by the abort part while the target cannot hold
/// it all, never freed again once the last part left (by a lost plan or an
/// abort), and closed by `done` (which may be sent again).
#[tokio::test]
async fn a_send_through_the_surface_keeps_the_move_journal() {
    use ironclaw_orchestrator::thread_moves::MoveState;
    let f = crate::orchestration::repo_surface_tests::fixture(false).await;
    let home = f.repo.parent().unwrap().join("home");
    let surface = OrchestratedProductSurface::new(Arc::new(EmptyTimeline), f.engine.clone(), None)
        .with_home(crate::orchestration::profiles::ProfileHome::new(home));
    let caller = ProductSurfaceCaller::new(
        ironclaw_host_api::ids::TenantId::new("t").unwrap(),
        ironclaw_host_api::ids::UserId::new("owner").unwrap(),
        None,
        None,
    );
    let scope = crate::orchestration::surface::scope_of(&caller);
    let mine = ThreadId::new("mine").unwrap();
    // Eight carried rows, large enough to travel in two parts.
    let rows: Vec<String> = (0..8)
        .map(|_| json!({"kind": "user", "content": "x".repeat(250_000)}).to_string())
        .collect();
    let store = f.engine.store();
    store.put_carried_rows(&mine, 0, &rows).await.unwrap();
    let export = |part: u32| {
        let input = json!({"thread_id": "mine", "part": part});
        surface.thread_move(&caller, THREAD_MOVE_EXPORT_COMMAND_ID, input, &scope)
    };
    let entry = || async { f.engine.store().move_journal(&mine).await.unwrap().unwrap() };
    let refused = || async {
        f.engine
            .refuse_moved(&mine)
            .await
            .map_err(|e| e.code().to_string())
    };

    let first = export(0).await.unwrap();
    assert_eq!(first["next_part"], 1, "two parts");
    let sending = entry().await;
    assert_eq!(sending.state, MoveState::Sending);
    assert!(!sending.target_may_hold, "the last part has not left");
    assert_eq!(refused().await, Err("thread_moving".into()));
    // The carrier says the send stopped, before all of it left.
    export(THREAD_MOVE_ABORT_PART).await.unwrap();
    assert_eq!(entry().await.state, MoveState::Aborted);
    assert_eq!(refused().await, Ok(()));

    // All of it left, and the carrier knows the target did not take it.
    export(0).await.unwrap();
    export(1).await.unwrap();
    assert_eq!(refused().await, Err("thread_moving".into()));
    export(THREAD_MOVE_NOT_LANDED_PART).await.unwrap();
    assert_eq!(entry().await.state, MoveState::Aborted);
    assert_eq!(refused().await, Ok(()));

    export(0).await.unwrap();
    let last = export(1).await.unwrap();
    assert!(last["next_part"].is_null());
    assert!(entry().await.target_may_hold, "the target may hold it now");
    // The plan is lost (as a restart loses it): the part is refused and the
    // thread stays fenced.
    sessions().remove("mine");
    let lost = export(1).await.unwrap();
    assert_eq!(lost["error"], "move_expired", "{lost}");
    assert_eq!(refused().await, Err("thread_moving".into()));
    // Neither does an abort free it: both computers would take its turns.
    export(THREAD_MOVE_ABORT_PART).await.unwrap();
    assert_eq!(entry().await.state, MoveState::Sending);
    assert_eq!(refused().await, Err("thread_moving".into()));
    // Nor does a second send that never landed: the first may have.
    export(0).await.unwrap();
    export(THREAD_MOVE_NOT_LANDED_PART).await.unwrap();
    assert_eq!(refused().await, Err("thread_moving".into()));

    // Sent again, whole, then done (twice: a retried `done` is the same).
    export(0).await.unwrap();
    export(1).await.unwrap();
    assert_ne!(entry().await.operation_id, sending.operation_id);
    let done = json!({
        "thread_id": "mine", "to_environment_id": "env-laptop",
        "to_label": "Laptop", "to_thread_id": "far",
    });
    let told = surface.mission_hints.revision();
    for _ in 0..2 {
        let answer = surface
            .thread_move(&caller, THREAD_MOVE_DONE_COMMAND_ID, done.clone(), &scope)
            .await
            .unwrap();
        assert_eq!(answer["ok"], true, "{answer}");
    }
    assert_eq!(
        surface.mission_hints.revision(),
        told + 2,
        "the garden hears that it left"
    );
    let closed = entry().await;
    assert_eq!(closed.state, MoveState::SourceClosed);
    assert_eq!(closed.remote_thread_id.as_deref(), Some("far"));
    assert_eq!(closed.to_environment_label.as_deref(), Some("Laptop"));
    assert_eq!(refused().await, Err("thread_moved".into()));
    let again = export(0).await.unwrap();
    assert_eq!(again["error"], "thread_moved", "{again}");
}

/// A thread that landed was in no list and the garden was never told: it had
/// left one computer and seemed to be on neither.
#[tokio::test]
async fn a_landed_thread_is_new_in_the_garden_and_the_garden_hears_of_it() {
    let f = crate::orchestration::repo_surface_tests::fixture(false).await;
    let home = f.repo.parent().unwrap().join("home");
    let surface = OrchestratedProductSurface::new(Arc::new(EmptyTimeline), f.engine.clone(), None)
        .with_home(crate::orchestration::profiles::ProfileHome::new(home));
    let caller = ProductSurfaceCaller::new(
        ironclaw_host_api::ids::TenantId::new("t").unwrap(),
        ironclaw_host_api::ids::UserId::new("owner").unwrap(),
        None,
        None,
    );
    let scope = crate::orchestration::surface::scope_of(&caller);
    let mine = ThreadId::new("mine").unwrap();
    let runtime = f.engine.store().thread(&mine);
    let runtime = runtime.await.unwrap().unwrap().runtime_id;
    let part = |first_row: u64, done: bool| {
        let input = json!({
            "from_environment_id": "env-laptop", "from_label": "Laptop",
            "header": {
                "source_thread_id": "far", "title": "Cheap flats",
                "runtime_id": runtime.as_str(), "handoff": "so far", "rows": 2,
            },
            "first_row": first_row, "rows": [{"kind": "user", "content": "hi"}], "done": done,
        });
        surface.thread_move(&caller, THREAD_MOVE_IMPORT_COMMAND_ID, input, &scope)
    };
    let project = |id: String| {
        let view = surface.inbox_view(
            &caller,
            ironclaw_product_contracts::mission::MISSION_MAP_VIEW_ID,
            json!({}),
        );
        async move {
            let map = view.await.unwrap().unwrap();
            let mut all = map["profiles"].as_array().unwrap().iter();
            all.find_map(|p| {
                let mut projects = p["projects"].as_array()?.iter();
                projects.find(|x| x["project_id"] == id.as_str()).cloned()
            })
        }
    };

    let told = surface.mission_hints.revision();
    part(0, false).await.unwrap();
    assert_eq!(surface.mission_hints.revision(), told, "half of it is here");
    // Looked into while the rest was still on its way: what then lands is new.
    let half = part(1, false).await.unwrap();
    let id = half["thread_id"].as_str().unwrap().to_string();
    let thread = ThreadId::new(id.clone()).unwrap();
    let owner = ProfileOwner::from(&scope);
    let store = f.engine.store();
    let at = now_ms();
    store
        .inbox_mark(&owner, &thread, InboxAction::Visit, None, at)
        .await
        .unwrap();
    tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    part(1, true).await.unwrap();
    assert_eq!(surface.mission_hints.revision(), told + 1);
    let there = project(id.clone()).await.expect("in the garden");
    assert_eq!(there["title"], "Cheap flats");
    assert_eq!(there["state"], "complete_unread", "{there}");

    // Opened once, it is read like any other.
    let at = now_ms() + 1;
    store
        .inbox_mark(&owner, &thread, InboxAction::Visit, None, at)
        .await
        .unwrap();
    assert_eq!(project(id).await.unwrap()["state"], "complete_read");
}
