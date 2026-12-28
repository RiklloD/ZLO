//! A skill too large for one page travels between two computers in parts,
//! carried page by page the way the app and a peer link carry it.

#![deny(clippy::let_underscore_must_use)]

use std::collections::BTreeMap;

use ironclaw_assistant::config_sync::items;
use ironclaw_product_contracts::config_sync::{
    ConfigSyncApplyReport, ConfigSyncApplyRequest, ConfigSyncDomain, ConfigSyncDomainPayload,
    ConfigSyncExportRequest,
};

use crate::config_sync_merge_contract::{BOX, Host, MAC, caller, host, scope};

const SKILLS: ConfigSyncDomain = ConfigSyncDomain::Skills;

/// One skills leg from `from` to `to`, asking for a large skill in
/// `parts`; the pages numbered in `lost` are exported but never applied
/// (a connection that dropped them).
async fn leg(from: &Host, to: &Host, parts: bool, lost: &[usize]) -> Vec<ConfigSyncApplyReport> {
    let index = to
        .service
        .export(
            caller(),
            ConfigSyncExportRequest {
                domains: vec![SKILLS],
                index_only: true,
                ..Default::default()
            },
        )
        .await
        .expect("index");
    let have: BTreeMap<String, String> = match index.domains.get(&SKILLS) {
        Some(ConfigSyncDomainPayload::Skills(page)) => page
            .items
            .iter()
            .map(|item| (item.key.clone(), item.hash.clone()))
            .collect(),
        _ => BTreeMap::new(),
    };
    let mut reports = Vec::new();
    let mut after = None;
    for page in 0.. {
        let snapshot = from
            .service
            .export(
                caller(),
                ConfigSyncExportRequest {
                    domains: vec![SKILLS],
                    have: have.clone(),
                    after: after.clone(),
                    peer: Some(to.id.to_string()),
                    parts,
                    ..Default::default()
                },
            )
            .await
            .expect("export");
        let next = match snapshot.domains.get(&SKILLS) {
            Some(ConfigSyncDomainPayload::Skills(page)) => page.next.clone(),
            _ => None,
        };
        if let (Some(next), Some(after)) = (&next, &after) {
            assert!(next > after, "the cursor advances");
        }
        if !lost.contains(&page) {
            let request = ConfigSyncApplyRequest {
                snapshot,
                domains: Vec::new(),
                merge_back: false,
                primary: None,
                roles: None,
            };
            reports.push(to.service.apply(caller(), request).await.expect("apply"));
        }
        after = next;
        if after.is_none() {
            break;
        }
    }
    reports
}

/// A skill of about 7 MiB: a `SKILL.md`, 600 small files (more than an
/// install takes from outside), and one file larger than a whole page.
fn big_skill() -> Vec<(String, Vec<u8>)> {
    let noise = |len: usize, seed: u32| -> Vec<u8> {
        (0..len as u32)
            .map(|n| {
                n.wrapping_mul(2_654_435_761)
                    .wrapping_add(seed)
                    .to_le_bytes()[3]
            })
            .collect()
    };
    let mut files = vec![(
        "SKILL.md".to_string(),
        b"---\nname: big\ndescription: a large skill\n---\n# Big\n".to_vec(),
    )];
    for n in 0..600 {
        files.push((format!("assets/icons/{n:03}.svg"), noise(5_000, n)));
    }
    files.push(("assets/hero.webp".into(), noise(4 * 1024 * 1024 + 5, 99)));
    files
}

async fn bundle(host: &Host, name: &str) -> Option<String> {
    host.skills
        .export_bundle_for_scope(scope(), name)
        .await
        .ok()
        .map(|files| items::files_hash(&files))
}

fn warnings(reports: &[ConfigSyncApplyReport]) -> Vec<String> {
    reports
        .iter()
        .flat_map(|report| report.domains.values())
        .flat_map(|outcome| outcome.warnings.clone())
        .collect()
}

async fn with_big_skill_on_the_mac() -> (Host, Host) {
    let (mac, boxed) = (host(MAC), host(BOX));
    mac.skills
        .replace_bundle_for_scope(scope(), "big", big_skill())
        .await
        .expect("install on the mac");
    assert!(
        bundle(&mac, "big").await.is_some(),
        "a large skill reads back whole"
    );
    (mac, boxed)
}

#[tokio::test]
async fn a_skill_larger_than_a_page_arrives_whole_in_parts() {
    let (mac, boxed) = with_big_skill_on_the_mac().await;

    // A carrier that does not ask for parts (an older backend on an end):
    // the skill is said to be too large and left where it is.
    let reports = leg(&mac, &boxed, false, &[]).await;
    let said = warnings(&reports);
    assert!(
        said.iter().any(|w| w.contains("big (too large")),
        "{said:?}"
    );
    assert_eq!(bundle(&boxed, "big").await, None);

    let reports = leg(&mac, &boxed, true, &[]).await;
    assert!(warnings(&reports).is_empty(), "{:?}", warnings(&reports));
    assert!(reports.len() >= 3, "{} pages", reports.len());
    assert_eq!(bundle(&boxed, "big").await, bundle(&mac, "big").await);
    let content = boxed
        .skills
        .read_content_for_scope(scope(), "big")
        .await
        .expect("big")
        .content;
    assert_eq!(content.lines().nth(1), Some("name: big"));

    // Both now hold it: nothing more is sent, in parts or not.
    let again = leg(&mac, &boxed, true, &[]).await;
    assert_eq!(again.len(), 1);
    assert!(warnings(&again).is_empty());
}

#[tokio::test]
async fn a_skill_whose_parts_did_not_all_arrive_is_not_taken_and_comes_next_time() {
    let (mac, boxed) = with_big_skill_on_the_mac().await;

    let said = warnings(&leg(&mac, &boxed, true, &[1]).await);
    assert!(
        said.iter()
            .any(|w| w.starts_with("skill big was not synced") && w.contains("sent again")),
        "{said:?}"
    );
    assert_eq!(
        bundle(&boxed, "big").await,
        None,
        "half a skill is never written"
    );

    let reports = leg(&mac, &boxed, true, &[]).await;
    assert!(warnings(&reports).is_empty(), "{:?}", warnings(&reports));
    assert_eq!(bundle(&boxed, "big").await, bundle(&mac, "big").await);
}
