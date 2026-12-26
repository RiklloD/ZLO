//! Caller-level release selection, entirely over disposable git repositories.
use super::super::release::ReleaseArtifact;
use super::*;
use crate::commands::update::git::tests::{push_upstream, repos, sh};
use chrono::Utc;
use ironclaw_config::{DEFAULT_RELEASE_REPO, DEFAULT_RELEASE_TAG};
use std::path::PathBuf;

#[test]
fn missing_or_stale_release_uses_only_a_verified_forward_source_build() {
    let r = repos();
    let base = sh(&r.checkout, &["rev-parse", "HEAD"]);
    let tip = push_upstream(&r, &["Next"]);
    let install = InstallKind::Binary {
        target: PathBuf::from("zlo"),
    };
    let source = SourceUpdateSettings {
        repo: r.checkout.clone(),
        branch: Some("main".into()),
        auto_download: false,
    };
    let settings = ReleaseUpdateSettings {
        repo: DEFAULT_RELEASE_REPO.into(),
        tag: DEFAULT_RELEASE_TAG.into(),
        auto_download: true,
    };
    let local = || Checkout::open(&r.checkout).expect("repo");
    let check = |running: &str, published: Option<&str>, building: bool| {
        let manifest = published.map(|sha| ReleaseManifest {
            commit: sha.into(),
            version: "1".into(),
            published_at: Utc::now(),
            subjects: vec![],
            artifacts: [(
                current_artifact_key(&install).expect("platform").into(),
                ReleaseArtifact {
                    url: "https://github.com/RiklloD/ZLO/releases/download/zlo-latest/zlo.tar.gz"
                        .into(),
                    sha256: "a".repeat(64),
                },
            )]
            .into(),
        });
        local_plan(
            &settings,
            &install,
            running,
            (local(), source.clone()),
            manifest,
            |_| building,
        )
        .expect("plan")
    };
    assert_eq!(check(&base, None, true).state, ReleaseState::Building);
    let stale = check(&base, Some(&base), false);
    assert_eq!(stale.state, ReleaseState::Fallback);
    assert_eq!(stale.upstream, tip);
    assert!(stale.manifest.is_none());
    let ready = check(&base, Some(&tip), false);
    assert_eq!(ready.state, ReleaseState::Ready);
    assert!(ready.manifest.is_some());
    assert_eq!(check(&tip, Some(&base), false).behind, 0);
    assert!(!is_forward("behind", 1));
    assert!(!is_forward("diverged", 2));
    assert!(is_forward("ahead", 1));
}
