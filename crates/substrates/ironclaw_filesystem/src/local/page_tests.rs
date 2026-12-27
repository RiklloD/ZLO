//! `list_dir_page` stat-cost and vanished-entry tests for the local backend.

use super::*;
use tempfile::tempdir;

fn page_test_root(storage: &std::path::Path, names: &[String]) -> DiskFilesystem {
    for name in names {
        std::fs::write(storage.join(name), b"entry").unwrap();
    }
    let mut root = DiskFilesystem::new();
    root.mount_local(
        VirtualPath::new("/projects").unwrap(),
        HostPath::from_path_buf(storage.to_path_buf()),
    )
    .unwrap();
    root
}

fn names_of(page: &[DirEntry]) -> Vec<&str> {
    page.iter().map(|entry| entry.name.as_str()).collect()
}

/// Regression: every page used to stat every remaining entry, so paging a
/// directory cost O(entries^2 / page) stats.
#[tokio::test]
async fn list_dir_page_stats_only_the_entries_it_returns() {
    let storage = tempdir().unwrap();
    let names: Vec<String> = (0..50).map(|index| format!("entry-{index:02}")).collect();
    let root = page_test_root(storage.path(), &names);
    let path = VirtualPath::new("/projects").unwrap();
    let stats = std::cell::Cell::new(0usize);

    let mut listed = Vec::new();
    let mut cursor: Option<String> = None;
    loop {
        let page = root
            .list_dir_page_with(&path, cursor.as_deref(), 5, async |entry| {
                stats.set(stats.get() + 1);
                entry.metadata().await
            })
            .await
            .unwrap();
        let Some(last) = page.last() else { break };
        cursor = Some(last.name.clone());
        listed.extend(page.into_iter().map(|entry| entry.name));
    }

    assert_eq!(listed, names);
    assert_eq!(stats.get(), names.len());
}

#[tokio::test]
async fn list_dir_page_refills_when_a_candidate_vanishes_before_stat() {
    let storage = tempdir().unwrap();
    let names: Vec<String> = ["a", "b", "c", "d"].map(String::from).to_vec();
    let root = page_test_root(storage.path(), &names);
    let path = VirtualPath::new("/projects").unwrap();

    let page = root
        .list_dir_page_with(&path, None, 2, async |entry| {
            if entry.file_name() == "b" {
                tokio::fs::remove_file(entry.path()).await?;
            }
            // Asked by its path: Windows lists a file with what is known of it.
            tokio::fs::symlink_metadata(entry.path()).await
        })
        .await
        .unwrap();
    assert_eq!(names_of(&page), vec!["a", "c"]);

    let rest = root.list_dir_page(&path, Some("c"), 2).await.unwrap();
    assert_eq!(names_of(&rest), vec!["d"]);
}

#[tokio::test]
async fn list_dir_page_propagates_stat_errors_other_than_not_found() {
    let storage = tempdir().unwrap();
    let root = page_test_root(storage.path(), &["a".to_string()]);
    let path = VirtualPath::new("/projects").unwrap();

    let error = root
        .list_dir_page_with(&path, None, 2, async |_entry| {
            Err(std::io::Error::from(std::io::ErrorKind::PermissionDenied))
        })
        .await
        .unwrap_err();

    assert!(!matches!(error, FilesystemError::NotFound { .. }));
}
