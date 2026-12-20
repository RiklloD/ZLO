//! A skill write that was cut short is finished by the next one, and a
//! folder that is not ours is still refused.

use std::collections::BTreeMap;

use super::*;

const SKILLS: &str = "/projects/skills";

fn intent_path(skill_name: &str) -> String {
    format!("{SKILLS}/.{skill_name}.install-intent.json")
}

/// The record an interrupted write of `skill_name` leaves behind.
async fn leave_intent<R: RootFilesystem + ?Sized>(root: &R, skill_name: &str) {
    write_file(
        root,
        &intent_path(skill_name),
        format!(
            r#"{{"skill_name":"{skill_name}","bundle_digest":"sha256:00","phase":"writing_files","started_at":1}}"#
        ),
    )
    .await;
}

/// Every file under the skill's folder, by its path inside it.
async fn skill_files<R: RootFilesystem + ?Sized>(
    root: &R,
    skill_name: &str,
) -> BTreeMap<String, Vec<u8>> {
    let base = format!("{SKILLS}/{skill_name}");
    let mut files = BTreeMap::new();
    let mut folders = vec![VirtualPath::new(base.clone()).unwrap()];
    while let Some(folder) = folders.pop() {
        for entry in root.list_dir(&folder).await.unwrap() {
            match entry.file_type {
                ironclaw_filesystem::FileType::Directory => folders.push(entry.path),
                _ => {
                    let contents = root
                        .read_file_bounded(&entry.path, MAX_INSTALL_BUNDLE_FILE_BYTES)
                        .await
                        .unwrap()
                        .unwrap();
                    let relative = entry
                        .path
                        .as_str()
                        .strip_prefix(&format!("{base}/"))
                        .unwrap()
                        .to_string();
                    files.insert(relative, contents);
                }
            }
        }
    }
    files
}

fn bundle(files: &[(&str, &str)]) -> SkillBundleSnapshot {
    SkillBundleSnapshot::from_files(
        files
            .iter()
            .map(|(path, contents)| (path.to_string(), contents.as_bytes().to_vec()))
            .collect(),
    )
}

fn expected(files: &[(&str, &str)]) -> BTreeMap<String, Vec<u8>> {
    files
        .iter()
        .map(|(path, contents)| (path.to_string(), contents.as_bytes().to_vec()))
        .collect()
}

#[tokio::test]
async fn install_finishes_a_first_install_that_was_cut_short() {
    let filesystem = Arc::new(InMemoryBackend::default());
    // The process died after two supporting files, before `SKILL.md`. One
    // of them is half written and one is from a bundle the retry no longer
    // carries.
    write_file(
        filesystem.as_ref(),
        "/projects/skills/cut-short/scripts/run.py",
        "print('ha".to_string(),
    )
    .await;
    write_file(
        filesystem.as_ref(),
        "/projects/skills/cut-short/references/dropped.md",
        "# Dropped\n".to_string(),
    )
    .await;
    leave_intent(filesystem.as_ref(), "cut-short").await;
    let context = skill_management_context(filesystem.clone(), skill_mounts());
    let content = skill_md("cut-short", "description", "PROMPT");

    let installed = install_skill(
        &context,
        SkillInstallRequest {
            name: None,
            content: &content,
            files: &[SkillInstallFile {
                relative_path: "scripts/run.py",
                contents: b"print('whole')\n",
            }],
            source: SkillInstallSource::User,
            source_url: None,
        },
    )
    .await
    .expect("the retry finishes the interrupted install");

    assert_eq!(installed.name, "cut-short");
    assert_eq!(
        skill_files(filesystem.as_ref(), "cut-short").await,
        expected(&[
            ("SKILL.md", &content),
            ("scripts/run.py", "print('whole')\n")
        ]),
    );
    assert_missing(filesystem.as_ref(), &intent_path("cut-short")).await;
    assert_eq!(list_skills(&context).await.unwrap().len(), 1);
}

#[tokio::test]
async fn install_whose_cleanup_failed_is_finished_by_the_retry() {
    // Nothing is planted here: the first attempt really fails at
    // `scripts/run.py` and really cannot take its partial folder down.
    let inner = Arc::new(InMemoryBackend::default());
    let failing = skill_management_context_with_root(
        Arc::new(CleanupDeleteDenyingFilesystem {
            inner: inner.clone(),
        }),
        skill_mounts(),
    );
    let content = skill_md("cleanup-retry", "description", "PROMPT");
    let files = [
        SkillInstallFile {
            relative_path: "references/guide.md",
            contents: b"# Guide\n",
        },
        SkillInstallFile {
            relative_path: "scripts/run.py",
            contents: b"print('ok')\n",
        },
    ];
    let request = SkillInstallRequest {
        name: None,
        content: &content,
        files: &files,
        source: SkillInstallSource::User,
        source_url: None,
    };
    install_skill(&failing, request)
        .await
        .expect_err("first attempt fails and leaves its partial folder");
    assert_file_contents(
        inner.as_ref(),
        "/projects/skills/cleanup-retry/references/guide.md",
        b"# Guide\n",
    )
    .await;
    assert_missing(inner.as_ref(), "/projects/skills/cleanup-retry/SKILL.md").await;

    let healthy = skill_management_context(inner.clone(), skill_mounts());
    install_skill(&healthy, request)
        .await
        .expect("the retry is not refused as a foreign folder");

    assert_eq!(
        skill_files(inner.as_ref(), "cleanup-retry").await,
        expected(&[
            ("SKILL.md", &content),
            ("references/guide.md", "# Guide\n"),
            ("scripts/run.py", "print('ok')\n"),
        ]),
    );
    assert_missing(inner.as_ref(), &intent_path("cleanup-retry")).await;
}

#[tokio::test]
async fn replace_finishes_a_first_install_that_was_cut_short() {
    // The manifest write fails once: the folder is left with supporting
    // files and no `SKILL.md`, as a crash at that point leaves it.
    let backend = Arc::new(
        FaultInjecting::new(InMemoryBackend::default()).with_fault(
            Fault::on(FilesystemOperation::WriteFile)
                .path("replace-first/SKILL.md")
                .nth(1)
                .backend("injected manifest write failure"),
        ),
    );
    let context = skill_management_context_with_root(backend.clone(), skill_mounts());
    let manifest = skill_md("replace-first", "description", "PROMPT");

    let error = replace_skill_bundle(
        &context,
        "replace-first",
        bundle(&[
            ("SKILL.md", &manifest),
            ("references/dropped.md", "# Dropped\n"),
            ("scripts/run.py", "print('first')\n"),
        ]),
        None,
    )
    .await
    .expect_err("the manifest write fails");
    assert_eq!(error.kind(), SkillManagementErrorKind::InvalidSkill);
    assert_missing(backend.as_ref(), "/projects/skills/replace-first/SKILL.md").await;
    assert_file_contents(
        backend.as_ref(),
        "/projects/skills/replace-first/scripts/run.py",
        b"print('first')\n",
    )
    .await;
    let intent = read_file(backend.as_ref(), &intent_path("replace-first")).await;
    let intent: serde_json::Value = serde_json::from_str(&intent).expect("intent is JSON");
    assert_eq!(intent["skill_name"], "replace-first");
    assert_eq!(intent["phase"], "writing_files");
    assert!(
        intent["bundle_digest"]
            .as_str()
            .is_some_and(|digest| digest.starts_with("sha256:"))
    );
    assert!(intent["started_at"].as_u64().is_some_and(|at| at > 0));

    // The retry carries a newer bundle, without one of the files.
    let files = [
        ("SKILL.md", manifest.as_str()),
        ("scripts/run.py", "print('second')\n"),
    ];
    replace_skill_bundle(&context, "replace-first", bundle(&files), None)
        .await
        .expect("the retry finishes the interrupted install");

    assert_eq!(
        skill_files(backend.as_ref(), "replace-first").await,
        expected(&files)
    );
    assert_missing(backend.as_ref(), &intent_path("replace-first")).await;
}

#[tokio::test]
async fn a_folder_without_a_skill_and_without_its_intent_is_still_refused() {
    let filesystem = Arc::new(InMemoryBackend::default());
    write_file(
        filesystem.as_ref(),
        "/projects/skills/foreign/notes.md",
        "# Mine\n".to_string(),
    )
    .await;
    let context = skill_management_context(filesystem.clone(), skill_mounts());
    let manifest = skill_md("foreign", "description", "PROMPT");
    let kept = expected(&[("notes.md", "# Mine\n")]);

    // No intent at all, then one that names another skill: neither makes
    // the folder ours.
    for other_skills_intent in [false, true] {
        if other_skills_intent {
            write_file(
                filesystem.as_ref(),
                &intent_path("foreign"),
                r#"{"skill_name":"another","bundle_digest":"sha256:00","phase":"writing_files","started_at":1}"#
                    .to_string(),
            )
            .await;
        }
        let replaced = replace_skill_bundle(
            &context,
            "foreign",
            bundle(&[("SKILL.md", &manifest), ("scripts/run.py", "print('x')\n")]),
            None,
        )
        .await
        .expect_err("replace refuses a foreign folder");
        assert_eq!(replaced.kind(), SkillManagementErrorKind::Conflict);

        let restored =
            restore_skill_bundle(&context, "foreign", bundle(&[("SKILL.md", &manifest)]))
                .await
                .expect_err("restore refuses a foreign folder");
        assert_eq!(restored.kind(), SkillManagementErrorKind::Conflict);

        let installed = install_skill(
            &context,
            SkillInstallRequest {
                name: None,
                content: &manifest,
                files: &[],
                source: SkillInstallSource::User,
                source_url: None,
            },
        )
        .await
        .expect_err("install refuses a foreign folder");
        assert_eq!(installed.kind(), SkillManagementErrorKind::Conflict);

        assert_eq!(skill_files(filesystem.as_ref(), "foreign").await, kept);
    }
}

#[tokio::test]
async fn replace_finishes_an_upgrade_that_was_cut_short_while_writing() {
    let filesystem = Arc::new(InMemoryBackend::default());
    // The old manifest still stands; one script is half overwritten, one
    // file of the new bundle landed, one file only the old bundle had is
    // still here.
    let old_manifest = skill_md("upgrade", "old description", "OLD");
    for (path, contents) in [
        ("SKILL.md", old_manifest.as_str()),
        ("scripts/run.py", "print('ne"),
        ("references/new.md", "# New\n"),
        ("references/old.md", "# Old\n"),
    ] {
        write_file(
            filesystem.as_ref(),
            &format!("{SKILLS}/upgrade/{path}"),
            contents.to_string(),
        )
        .await;
    }
    leave_intent(filesystem.as_ref(), "upgrade").await;
    let context = skill_management_context(filesystem.clone(), skill_mounts());
    let new_manifest = skill_md("upgrade", "new description", "NEW");
    let files = [
        ("SKILL.md", new_manifest.as_str()),
        ("references/new.md", "# New\n"),
        ("scripts/run.py", "print('new')\n"),
    ];

    replace_skill_bundle(&context, "upgrade", bundle(&files), None)
        .await
        .expect("the retry finishes the interrupted upgrade");

    assert_eq!(
        skill_files(filesystem.as_ref(), "upgrade").await,
        expected(&files)
    );
    assert_missing(filesystem.as_ref(), &intent_path("upgrade")).await;
}

#[tokio::test]
async fn replace_finishes_an_upgrade_that_was_cut_short_while_removing_stale_files() {
    // The new bundle lands whole; removing a file it no longer has fails
    // once.
    let backend = Arc::new(
        FaultInjecting::new(InMemoryBackend::default()).with_fault(
            Fault::on(FilesystemOperation::Delete)
                .path("stale-upgrade/references/old.md")
                .nth(1)
                .backend("injected stale delete failure"),
        ),
    );
    let context = skill_management_context_with_root(backend.clone(), skill_mounts());
    let old_manifest = skill_md("stale-upgrade", "old description", "OLD");
    replace_skill_bundle(
        &context,
        "stale-upgrade",
        bundle(&[
            ("SKILL.md", &old_manifest),
            ("references/old.md", "# Old\n"),
            ("scripts/run.py", "print('old')\n"),
        ]),
        None,
    )
    .await
    .expect("first install");
    assert_missing(backend.as_ref(), &intent_path("stale-upgrade")).await;

    let new_manifest = skill_md("stale-upgrade", "new description", "NEW");
    let files = [
        ("SKILL.md", new_manifest.as_str()),
        ("scripts/run.py", "print('new')\n"),
    ];
    replace_skill_bundle(&context, "stale-upgrade", bundle(&files), None)
        .await
        .expect_err("removing the stale file fails");
    // The interruption is on record, and says how far the write had come.
    let intent = read_file(backend.as_ref(), &intent_path("stale-upgrade")).await;
    let intent: serde_json::Value = serde_json::from_str(&intent).expect("intent is JSON");
    assert_eq!(intent["phase"], "removing_stale");
    assert_file_contents(
        backend.as_ref(),
        "/projects/skills/stale-upgrade/references/old.md",
        b"# Old\n",
    )
    .await;

    replace_skill_bundle(&context, "stale-upgrade", bundle(&files), None)
        .await
        .expect("the retry finishes the interrupted upgrade");

    assert_eq!(
        skill_files(backend.as_ref(), "stale-upgrade").await,
        expected(&files)
    );
    assert_missing(backend.as_ref(), &intent_path("stale-upgrade")).await;
}

#[tokio::test]
async fn restore_fails_closed_on_malformed_intent_and_preserves_folder() {
    let filesystem = Arc::new(InMemoryBackend::default());
    write_file(
        filesystem.as_ref(),
        "/projects/skills/torn/scripts/run.py",
        "print('keep me')".to_string(),
    )
    .await;
    // A malformed/empty intent record must fail closed rather than authorizing
    // recursive deletion of a potentially foreign folder.
    write_file(filesystem.as_ref(), &intent_path("torn"), String::new()).await;
    let context = skill_management_context(filesystem.clone(), skill_mounts());
    let manifest = skill_md("torn", "description", "PROMPT");
    let files = [
        ("SKILL.md", manifest.as_str()),
        ("scripts/run.py", "print('whole')\n"),
    ];

    let error = restore_skill_bundle(&context, "torn", bundle(&files))
        .await
        .expect_err("malformed intent must fail closed with Conflict");
    assert_eq!(error.kind(), SkillManagementErrorKind::Conflict);
    assert_eq!(
        skill_files(filesystem.as_ref(), "torn").await,
        expected(&[("scripts/run.py", "print('keep me')")])
    );
}

#[tokio::test]
async fn restore_writes_manifest_last_so_interrupted_restore_retries_cleanly() {
    let backend = Arc::new(
        FaultInjecting::new(InMemoryBackend::default()).with_fault(
            Fault::on(FilesystemOperation::WriteFile)
                .path("restored/scripts/run.py")
                .nth(1)
                .backend("injected supporting file write failure"),
        ),
    );
    let context = skill_management_context_with_root(backend.clone(), skill_mounts());
    let manifest = skill_md("restored", "description", "PROMPT");
    // Put SKILL.md first in the snapshot to prove restore reorders it last.
    let files = [
        ("SKILL.md", manifest.as_str()),
        ("scripts/run.py", "print('ok')\n"),
    ];

    let err = restore_skill_bundle(&context, "restored", bundle(&files)).await;
    assert!(err.is_err(), "first restore should fail on injected fault");
    assert_missing(backend.as_ref(), "/projects/skills/restored/SKILL.md").await;

    restore_skill_bundle(&context, "restored", bundle(&files))
        .await
        .expect("retry after interrupted restore must succeed");
    assert_eq!(
        skill_files(backend.as_ref(), "restored").await,
        expected(&files)
    );
    assert_missing(backend.as_ref(), &intent_path("restored")).await;
}

#[tokio::test]
async fn the_intent_is_on_disk_before_the_folder_is_touched_and_gone_after() {
    let backend = Arc::new(FaultInjecting::new(InMemoryBackend::default()));
    let context = skill_management_context_with_root(backend.clone(), skill_mounts());
    let manifest = skill_md("ordered", "description", "PROMPT");

    install_skill(
        &context,
        SkillInstallRequest {
            name: None,
            content: &manifest,
            files: &[SkillInstallFile {
                relative_path: "scripts/run.py",
                contents: b"print('one')\n",
            }],
            source: SkillInstallSource::User,
            source_url: None,
        },
    )
    .await
    .expect("install");
    let installed_ops = backend.recorded().len();
    replace_skill_bundle(
        &context,
        "ordered",
        bundle(&[
            ("SKILL.md", &manifest),
            ("scripts/run.py", "print('two')\n"),
        ]),
        None,
    )
    .await
    .expect("replace");

    let recorded = backend.recorded();
    let (install_ops, replace_ops) = recorded.split_at(installed_ops);
    for ops in [install_ops, replace_ops] {
        let changes: Vec<&str> = ops
            .iter()
            .filter(|op| {
                matches!(
                    op.operation,
                    FilesystemOperation::WriteFile
                        | FilesystemOperation::CreateDirAll
                        | FilesystemOperation::Delete
                )
            })
            .map(|op| op.path.as_str())
            .collect();
        let intent = intent_path("ordered");
        assert_eq!(changes.first(), Some(&intent.as_str()), "{changes:?}");
        assert_eq!(changes.last(), Some(&intent.as_str()), "{changes:?}");
        assert!(
            changes
                .iter()
                .any(|path| path.ends_with("/ordered/SKILL.md")),
            "{changes:?}"
        );
    }
    assert_missing(backend.as_ref(), &intent_path("ordered")).await;
}

#[tokio::test]
async fn removing_a_skill_takes_its_unfinished_intent_with_it() {
    let filesystem = Arc::new(InMemoryBackend::default());
    write_file(
        filesystem.as_ref(),
        "/projects/skills/removed/SKILL.md",
        skill_md("removed", "description", "PROMPT"),
    )
    .await;
    leave_intent(filesystem.as_ref(), "removed").await;
    let context = skill_management_context(filesystem.clone(), skill_mounts());

    remove_skill(&context, SkillRemoveRequest { name: "removed" })
        .await
        .expect("remove");

    assert_missing(filesystem.as_ref(), &intent_path("removed")).await;
    // A folder someone makes there afterwards is theirs, not an unfinished
    // write of ours.
    write_file(
        filesystem.as_ref(),
        "/projects/skills/removed/notes.md",
        "# Mine\n".to_string(),
    )
    .await;
    let manifest = skill_md("removed", "description", "PROMPT");
    let error = replace_skill_bundle(
        &context,
        "removed",
        bundle(&[("SKILL.md", &manifest)]),
        None,
    )
    .await
    .expect_err("a foreign folder is refused");
    assert_eq!(error.kind(), SkillManagementErrorKind::Conflict);
}

#[tokio::test]
async fn a_refused_replacement_and_a_repeated_install_leave_no_intent() {
    let backend = Arc::new(FaultInjecting::new(InMemoryBackend::default()));
    let context = skill_management_context_with_root(backend.clone(), skill_mounts());
    let manifest = skill_md("settled", "description", "PROMPT");
    let files = [("SKILL.md", manifest.as_str()), ("scripts", "a file\n")];
    replace_skill_bundle(&context, "settled", bundle(&files), None)
        .await
        .expect("first install");
    let writes_before = backend.count(FilesystemOperation::WriteFile);

    // `scripts` would turn from a file into a folder: refused before
    // anything is touched, the intent included.
    let error = replace_skill_bundle(
        &context,
        "settled",
        bundle(&[("SKILL.md", &manifest), ("scripts/run.py", "print('x')\n")]),
        None,
    )
    .await
    .expect_err("a file cannot become a folder in place");
    assert_eq!(error.kind(), SkillManagementErrorKind::Conflict);
    assert_eq!(backend.count(FilesystemOperation::WriteFile), writes_before);
    assert_missing(backend.as_ref(), &intent_path("settled")).await;

    // An install that died after its last file, before taking its intent
    // away: the same install again finds the skill whole and only clears it.
    leave_intent(backend.as_ref(), "settled").await;
    install_skill(
        &context,
        SkillInstallRequest {
            name: None,
            content: &manifest,
            files: &[SkillInstallFile {
                relative_path: "scripts",
                contents: b"a file\n",
            }],
            source: SkillInstallSource::User,
            source_url: None,
        },
    )
    .await
    .expect("the same install again is a no-op");
    assert_eq!(
        skill_files(backend.as_ref(), "settled").await,
        expected(&files)
    );
    assert_missing(backend.as_ref(), &intent_path("settled")).await;
}

#[tokio::test]
async fn an_interrupted_install_is_finished_on_a_real_disk() {
    let storage = tempfile::tempdir().expect("storage root");
    let mut disk = ironclaw_filesystem::DiskFilesystem::new();
    disk.mount_local(
        VirtualPath::new("/projects").unwrap(),
        ironclaw_host_api::path::HostPath::from_path_buf(storage.path().to_path_buf()),
    )
    .expect("mount storage root");
    let context = skill_management_context_with_root(Arc::new(disk), skill_mounts());
    let manifest = skill_md("on-disk", "description", "PROMPT");
    let files = [SkillInstallFile {
        relative_path: "scripts/run.py",
        contents: b"print('whole')\n",
    }];
    let request = SkillInstallRequest {
        name: None,
        content: &manifest,
        files: &files,
        source: SkillInstallSource::User,
        source_url: None,
    };
    let skills = storage.path().join("skills");
    let entries = |folder: &std::path::Path| -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(folder)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    };

    // The very first install: the skills root itself does not exist yet.
    install_skill(&context, request)
        .await
        .expect("first install");
    assert_eq!(entries(&skills), ["on-disk"]);

    // As a crash before `SKILL.md` leaves it: no manifest, a half-written
    // script, a file the retry does not carry, and the intent beside it.
    let folder = skills.join("on-disk");
    std::fs::remove_file(folder.join("SKILL.md")).unwrap();
    std::fs::write(folder.join("scripts/run.py"), "print('ha").unwrap();
    std::fs::write(folder.join("dropped.md"), "# Dropped\n").unwrap();
    let intent = skills.join(".on-disk.install-intent.json");
    std::fs::write(
        &intent,
        r#"{"skill_name":"on-disk","bundle_digest":"sha256:00","phase":"writing_files","started_at":1}"#,
    )
    .unwrap();
    assert!(list_skills(&context).await.unwrap().is_empty());

    install_skill(&context, request)
        .await
        .expect("the retry finishes the interrupted install");
    assert_eq!(entries(&skills), ["on-disk"]);
    assert_eq!(entries(&folder), ["SKILL.md", "scripts"]);
    assert_eq!(
        std::fs::read(folder.join("scripts/run.py")).unwrap(),
        b"print('whole')\n"
    );
    assert_eq!(
        std::fs::read_to_string(folder.join("SKILL.md")).unwrap(),
        manifest
    );

    // The same folder without the intent is someone else's.
    std::fs::remove_file(folder.join("SKILL.md")).unwrap();
    let error = install_skill(&context, request)
        .await
        .expect_err("a foreign folder is refused");
    assert_eq!(error.kind(), SkillManagementErrorKind::Conflict);
    assert_eq!(entries(&folder), ["scripts"]);
}

#[tokio::test]
async fn install_rejects_preexisting_skill_directory_without_deleting_contents() {
    let filesystem = Arc::new(InMemoryBackend::default());
    filesystem
        .write_file(
            &VirtualPath::new("/projects/skills/existing-helper/references/guide.md").unwrap(),
            b"# Keep\n",
        )
        .await
        .unwrap();
    let context = skill_management_context(filesystem.clone(), skill_mounts());

    let error = install_skill(
        &context,
        SkillInstallRequest {
            name: None,
            content: &skill_md("existing-helper", "description", "PROMPT"),
            files: &[SkillInstallFile {
                relative_path: "scripts/run.py",
                contents: b"print('new')\n",
            }],
            source: SkillInstallSource::User,
            source_url: None,
        },
    )
    .await
    .unwrap_err();

    assert_eq!(error.kind(), SkillManagementErrorKind::Conflict);
    assert_file_contents(
        filesystem.as_ref(),
        "/projects/skills/existing-helper/references/guide.md",
        b"# Keep\n",
    )
    .await;
    assert_missing(
        filesystem.as_ref(),
        "/projects/skills/existing-helper/SKILL.md",
    )
    .await;
    assert_missing(
        filesystem.as_ref(),
        "/projects/skills/existing-helper/scripts/run.py",
    )
    .await;
}
