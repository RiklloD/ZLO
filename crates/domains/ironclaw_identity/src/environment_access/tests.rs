use std::sync::Arc;

use ironclaw_filesystem::{InMemoryBackend, ScopedFilesystem};
use ironclaw_host_api::{
    mount::{MountGrant, MountPermissions, MountView},
    path::{MountAlias, VirtualPath},
};

use super::*;

pub(super) fn root() -> Arc<InMemoryBackend> {
    Arc::new(InMemoryBackend::default())
}

fn open(root: &Arc<InMemoryBackend>) -> FilesystemEnvironmentAccess<InMemoryBackend> {
    let view = MountView::new(vec![MountGrant::new(
        MountAlias::new("/tenant-shared").expect("alias"),
        VirtualPath::new("/tenants/test/shared").expect("path"),
        MountPermissions::read_write_list_delete(),
    )])
    .expect("view");
    FilesystemEnvironmentAccess::new(
        Arc::new(ScopedFilesystem::with_fixed_view(Arc::clone(root), view)),
        TenantId::new("tenant-a").expect("tenant"),
        UserId::new("owner").expect("user"),
        AgentId::new("agent").expect("agent"),
        None,
    )
}

pub(super) async fn ready(
    root: &Arc<InMemoryBackend>,
) -> FilesystemEnvironmentAccess<InMemoryBackend> {
    let access = open(root);
    access.ensure_environment("Studio").await.expect("ensure");
    access
}

fn client(label: &str) -> PairClient {
    PairClient {
        label: label.to_string(),
        os: "macOS".to_string(),
        app_version: "0.1.0".to_string(),
        environment_id: None,
    }
}

#[tokio::test]
async fn environment_id_is_created_once_and_survives_reopen() {
    let root = root();
    let first = open(&root)
        .ensure_environment("Studio")
        .await
        .expect("first");
    let again = open(&root)
        .ensure_environment("Other name")
        .await
        .expect("again");
    assert_eq!(first, again, "id and label are fixed after the first start");
    assert_eq!(first.label, "Studio");
    assert_eq!(
        open(&root).environment().await.expect("read"),
        first,
        "a reopened store reads the same identity"
    );
}

#[tokio::test]
async fn a_renamed_environment_keeps_its_name_across_restarts() {
    let root = root();
    let first = ready(&root).await;
    let renamed = first
        .rename_environment("  Fedora desk  ")
        .await
        .expect("rename");
    assert_eq!(renamed.label, "Fedora desk");
    // The next start passes the host name again; the owner's name stays.
    let again = open(&root)
        .ensure_environment("fedora")
        .await
        .expect("restart");
    assert_eq!(again.label, "Fedora desk");
    assert_eq!(again.environment_id, renamed.environment_id);
    assert_eq!(
        first.rename_environment(" \n ").await,
        Err(EnvironmentAccessError::InvalidLabel),
        "a blank name is refused, not saved"
    );
}

#[tokio::test]
async fn issued_code_is_crockford_and_stored_only_as_a_hash() {
    let root = root();
    let access = ready(&root).await;
    let issued = access
        .issue_pairing_code(Default::default())
        .await
        .expect("issue");
    let canonical = normalize_pairing_code(&issued.code).expect("well-formed");
    assert_eq!(issued.code, display_pairing_code(&canonical));
    assert!(issued.expires_at > Utc::now() + Duration::minutes(4));

    let raw_path =
        scoped_path(format!("{ENVIRONMENT_ROOT}/pairing-codes/{canonical}.json")).expect("path");
    assert!(
        access
            .read_record::<StoredPairingCode>(&raw_path)
            .await
            .expect("read")
            .is_none(),
        "the plain code must never be a storage key"
    );
    let hashed = pairing_code_path(&canonical).expect("path");
    let versioned = access
        .filesystem
        .get(&access.scope, &hashed)
        .await
        .expect("get")
        .expect("stored under its hash");
    let body = String::from_utf8(versioned.entry.body.to_vec()).expect("utf8");
    assert!(!body.contains(&canonical), "{body}");
}

#[tokio::test]
async fn redeem_succeeds_once_then_every_miss_is_invalid_code() {
    let root = root();
    let access = ready(&root).await;
    let issued = access
        .issue_pairing_code(Default::default())
        .await
        .expect("issue");
    let lowercase_no_dashes = issued.code.replace('-', "").to_ascii_lowercase();
    let paired = access
        .redeem_pairing_code(&lowercase_no_dashes, client("Air"))
        .await
        .expect("redeem");
    let environment = access.environment().await.expect("env");
    assert_eq!(paired.environment_id, environment.environment_id.as_str());
    assert!(
        paired
            .token
            .starts_with(&format!("icd_{}_", paired.device_id))
    );
    // base64url may itself contain `_`, so strip the prefix rather than split.
    let secret = paired
        .token
        .strip_prefix(&format!("icd_{}_", paired.device_id))
        .expect("secret");
    assert_eq!(secret.len(), 43, "32 bytes, base64url, no padding");

    for attempt in [issued.code.as_str(), "ZZZZ-ZZZZ-ZZZZ", "not a code", ""] {
        assert_eq!(
            access.redeem_pairing_code(attempt, client("Air")).await,
            Err(EnvironmentAccessError::InvalidCode),
            "{attempt}"
        );
    }
}

#[tokio::test]
async fn expired_code_is_invalid_code() {
    let root = root();
    let access = ready(&root).await;
    let canonical = mint_pairing_code();
    let past = Utc::now() - Duration::minutes(10);
    access
        .put_record(
            &pairing_code_path(&canonical).expect("path"),
            &StoredPairingCode {
                created_at: past,
                expires_at: past + PAIRING_CODE_TTL,
                consumed_at: None,
                scopes: DeviceScope::all(),
                peer_link: None,
            },
            CasExpectation::Absent,
        )
        .await
        .expect("seed");
    assert_eq!(
        access.redeem_pairing_code(&canonical, client("Air")).await,
        Err(EnvironmentAccessError::InvalidCode)
    );
}

#[tokio::test]
async fn concurrent_redemptions_of_one_code_have_exactly_one_winner() {
    let root = root();
    let access = Arc::new(ready(&root).await);
    let issued = access
        .issue_pairing_code(Default::default())
        .await
        .expect("issue");
    let mut tasks = Vec::new();
    for n in 0..8 {
        let access = Arc::clone(&access);
        let code = issued.code.clone();
        tasks.push(tokio::spawn(async move {
            access
                .redeem_pairing_code(&code, client(&format!("racer {n}")))
                .await
        }));
    }
    let mut wins = 0;
    for task in tasks {
        match task.await.expect("join") {
            Ok(_) => wins += 1,
            Err(error) => assert_eq!(error, EnvironmentAccessError::InvalidCode),
        }
    }
    assert_eq!(wins, 1);
    assert_eq!(
        access.list_devices(None).await.expect("list").devices.len(),
        1
    );
}

#[tokio::test]
async fn device_token_authenticates_until_revoked_including_after_reopen() {
    let root = root();
    let access = ready(&root).await;
    let issued = access
        .issue_pairing_code(Default::default())
        .await
        .expect("issue");
    let paired = access
        .redeem_pairing_code(&issued.code, client("Air"))
        .await
        .expect("redeem");
    let device_id = DeviceId::new(paired.device_id.clone()).expect("id");

    let grant = access
        .authenticate_device(&paired.token)
        .await
        .expect("auth")
        .expect("live token");
    assert_eq!(grant.device_id, device_id);
    assert_eq!(
        grant.scopes,
        DeviceScope::all(),
        "no scope list is every scope"
    );
    assert_eq!(grant.peer_link, None);

    // A peer-link code grants no ordinary scope below full access, and the
    // grant expires after the link lifetime.
    let link_code = access
        .issue_pairing_code(PairingCodeRequest {
            scopes: None,
            peer_link: Some(PeerLinkAccess::Operate),
        })
        .await
        .expect("issue link code");
    assert_eq!(link_code.peer_link, Some(PeerLinkAccess::Operate));
    let link = access
        .redeem_pairing_code(&link_code.code, client("Laptop"))
        .await
        .expect("redeem link");
    let link_grant = access
        .authenticate_device(&link.token)
        .await
        .expect("auth")
        .expect("live link");
    assert!(link_grant.scopes.is_empty());
    assert_eq!(link_grant.peer_link, Some(PeerLinkAccess::Operate));
    let scoped = access
        .issue_pairing_code(PairingCodeRequest {
            scopes: Some(vec![DeviceScope::OrchestrationRead]),
            peer_link: None,
        })
        .await
        .expect("issue scoped");
    let reader = access
        .redeem_pairing_code(&scoped.code, client("Phone"))
        .await
        .expect("redeem scoped");
    let reader_grant = access
        .authenticate_device(&reader.token)
        .await
        .expect("auth")
        .expect("live reader");
    assert_eq!(reader_grant.scopes, vec![DeviceScope::OrchestrationRead]);
    let rows = access.list_devices(None).await.expect("list").devices;
    let link_row = rows
        .iter()
        .find(|row| row.device_id == link.device_id)
        .expect("link row");
    assert!(link_row.expires_at.is_some());
    let forged = format!(
        "icd_{}_AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA",
        paired.device_id
    );
    assert_eq!(
        access.authenticate_device(&forged).await.expect("auth"),
        None
    );

    access.revoke_device(&device_id).await.expect("revoke");
    access
        .revoke_device(&device_id)
        .await
        .expect("revoke is idempotent");
    assert_eq!(
        access
            .authenticate_device(&paired.token)
            .await
            .expect("auth"),
        None
    );

    let reopened = open(&root);
    assert_eq!(
        reopened
            .authenticate_device(&paired.token)
            .await
            .expect("auth"),
        None,
        "revocation is durable across a restart"
    );
    let listed = reopened
        .list_devices(Some(&device_id))
        .await
        .expect("list")
        .devices;
    assert_eq!(listed.len(), 3, "revoked devices stay listed");
    assert!(listed[0].revoked_at.is_some());
    assert!(listed[0].current);
    assert!(
        listed[0].last_seen_at.is_some(),
        "the first auth recorded last_seen_at"
    );
}

#[tokio::test]
async fn revoking_an_unknown_device_is_not_found() {
    let root = root();
    let access = ready(&root).await;
    let unknown = DeviceId::new("0123456789abcdef0123456789abcdef").expect("id");
    assert_eq!(
        access.revoke_device(&unknown).await,
        Err(EnvironmentAccessError::DeviceNotFound)
    );
}

#[tokio::test]
async fn tailnet_owner_pairing_records_how_the_device_paired() {
    let root = root();
    let access = ready(&root).await;
    let paired = access
        .pair_tailnet_owner(
            "owner@example.com",
            PairClient {
                environment_id: Some(" env-laptop ".into()),
                ..client("Laptop")
            },
        )
        .await
        .expect("pair");
    // A device that names no environment lists none.
    access
        .pair_tailnet_owner("owner@example.com", client("Phone"))
        .await
        .expect("pair phone");
    let listed = access.list_devices(None).await.expect("list").devices;
    assert_eq!(listed.len(), 2);
    let laptop = listed
        .iter()
        .find(|d| d.device_id == paired.device_id)
        .expect("laptop listed");
    assert_eq!(laptop.paired_by, DevicePairedBy::TailnetIdentity);
    assert!(!laptop.current);
    // The pairing app's own environment is kept, so its app can pair back.
    assert_eq!(laptop.environment_id.as_deref(), Some("env-laptop"));
    let phone = listed.iter().find(|d| d.label == "Phone").expect("phone");
    assert_eq!(phone.environment_id, None);
}

/// A used peer link slides its expiry forward (at most once a renewal
/// period), and the grant says the new expiry; an unused one keeps its own.
#[tokio::test]
async fn a_used_peer_link_renews_its_expiry() {
    let root = root();
    let access = ready(&root).await;
    let code = access
        .issue_pairing_code(PairingCodeRequest {
            scopes: None,
            peer_link: Some(PeerLinkAccess::Operate),
        })
        .await
        .expect("issue");
    let link = access
        .redeem_pairing_code(&code.code, client("Fedora"))
        .await
        .expect("redeem");
    let device_id = DeviceId::new(link.device_id.clone()).expect("id");
    // Ten days of the link's life have gone by since it was last renewed.
    let aged = Utc::now() + Duration::days(PEER_LINK_TTL_DAYS - 10);
    access
        .mutate_device(&device_id, move |d| d.expires_at = Some(aged))
        .await
        .expect("age");

    let grant = access
        .authenticate_device(&link.token)
        .await
        .expect("auth")
        .expect("live link");
    let renewed = grant.expires_at.expect("a link expires");
    assert!(
        renewed > Utc::now() + Duration::days(PEER_LINK_TTL_DAYS) - Duration::minutes(1),
        "the use renewed the link for a whole period: {renewed}"
    );
    let stored = access.list_devices(None).await.expect("list").devices;
    assert_eq!(
        stored[0].expires_at,
        Some(renewed),
        "the renewal is durable"
    );

    // A use right after does not write again.
    let again = access
        .authenticate_device(&link.token)
        .await
        .expect("auth")
        .expect("live");
    assert_eq!(again.expires_at, Some(renewed));

    // A device paired by an app never expires, used or not.
    let app_code = access
        .issue_pairing_code(Default::default())
        .await
        .expect("issue");
    let app = access
        .redeem_pairing_code(&app_code.code, client("Air"))
        .await
        .expect("redeem");
    let app_grant = access
        .authenticate_device(&app.token)
        .await
        .expect("auth")
        .expect("live");
    assert_eq!(app_grant.expires_at, None);

    // An expired link is not brought back by a use.
    let past = Utc::now() - Duration::minutes(1);
    access
        .mutate_device(&device_id, move |d| d.expires_at = Some(past))
        .await
        .expect("expire");
    assert_eq!(
        access.authenticate_device(&link.token).await.expect("auth"),
        None
    );
}

/// Pairing again from the same computer (its app, or its backend's peer
/// link) supersedes that computer's older live grant of the same kind; a
/// grant of the other kind, or another computer's, is untouched.
#[tokio::test]
async fn pairing_again_from_one_computer_revokes_its_older_grant() {
    let root = root();
    let access = ready(&root).await;
    let from = |env: &str, label: &str| PairClient {
        environment_id: Some(env.into()),
        ..client(label)
    };
    let first = access
        .pair_tailnet_owner("owner@example.com", from("env-fedora", "Fedora"))
        .await
        .expect("first");
    let other = access
        .pair_tailnet_owner("owner@example.com", from("env-studio", "Studio"))
        .await
        .expect("other");
    let link_code = access
        .issue_pairing_code(PairingCodeRequest {
            scopes: None,
            peer_link: Some(PeerLinkAccess::Operate),
        })
        .await
        .expect("issue");
    let link = access
        .redeem_pairing_code(&link_code.code, from("env-fedora", "Fedora"))
        .await
        .expect("peer link");
    // A phone names no environment: never superseded.
    let phone = access
        .pair_tailnet_owner("owner@example.com", client("Phone"))
        .await
        .expect("phone");

    let code = access
        .issue_pairing_code(Default::default())
        .await
        .expect("issue");
    let second = access
        .redeem_pairing_code(&code.code, from("env-fedora", "Fedora"))
        .await
        .expect("second");

    let live = |token: String| {
        let access = &access;
        async move {
            access
                .authenticate_device(&token)
                .await
                .expect("auth")
                .is_some()
        }
    };
    assert!(
        !live(first.token.clone()).await,
        "the older app grant is revoked"
    );
    assert!(live(second.token).await);
    assert!(live(other.token).await, "another computer's grant stays");
    assert!(live(link.token).await, "the peer link is another kind");
    assert!(live(phone.token).await);
    let rows = access.list_devices(None).await.expect("list").devices;
    let old = rows
        .iter()
        .find(|d| d.device_id == first.device_id)
        .expect("kept");
    assert!(old.revoked_at.is_some(), "revoked, never deleted");
}

/// A lower-privileged pairing from the same computer never revokes a
/// higher-privileged grant: a read-only code cannot take away a full grant,
/// and a read-only peer link cannot take away a full one.
#[tokio::test]
async fn a_lower_privileged_pairing_does_not_revoke_a_higher_grant() {
    let root = root();
    let access = ready(&root).await;
    let from = |label: &str| PairClient {
        environment_id: Some("env-fedora".into()),
        ..client(label)
    };
    let full = access
        .pair_tailnet_owner("owner@example.com", from("Fedora"))
        .await
        .expect("full");
    let read_code = access
        .issue_pairing_code(PairingCodeRequest {
            scopes: Some(vec![DeviceScope::OrchestrationRead]),
            peer_link: None,
        })
        .await
        .expect("issue");
    let read_only = access
        .redeem_pairing_code(&read_code.code, from("Fedora"))
        .await
        .expect("read-only");

    let full_link_code = access
        .issue_pairing_code(PairingCodeRequest {
            scopes: None,
            peer_link: Some(PeerLinkAccess::Full),
        })
        .await
        .expect("issue");
    let full_link = access
        .redeem_pairing_code(&full_link_code.code, from("Fedora"))
        .await
        .expect("full link");
    let ro_link_code = access
        .issue_pairing_code(PairingCodeRequest {
            scopes: None,
            peer_link: Some(PeerLinkAccess::ReadOnly),
        })
        .await
        .expect("issue");
    let ro_link = access
        .redeem_pairing_code(&ro_link_code.code, from("Fedora"))
        .await
        .expect("read-only link");

    for (name, token) in [
        ("full grant", &full.token),
        ("read-only grant", &read_only.token),
        ("full link", &full_link.token),
        ("read-only link", &ro_link.token),
    ] {
        assert!(
            access
                .authenticate_device(token)
                .await
                .expect("auth")
                .is_some(),
            "{name} stays live"
        );
    }
}

/// Two grants from one computer made at the same moment do not revoke each
/// other: exactly the older (by time, then device id) is superseded.
#[tokio::test]
async fn grants_made_at_once_do_not_revoke_each_other() {
    let root = root();
    let access = ready(&root).await;
    let at = Utc::now();
    let device = |id: &str| StoredDevice {
        device_id: DeviceId::new(id).expect("id"),
        label: "Fedora".into(),
        os: String::new(),
        app_version: String::new(),
        token_hash: String::new(),
        created_at: at,
        last_seen_at: None,
        expires_at: None,
        revoked_at: None,
        paired_by: StoredPairedBy::OneTimeCode,
        tailnet_login: None,
        scopes: DeviceScope::all(),
        peer_link: None,
        environment_id: Some("env-fedora".into()),
    };
    let low = device(&"a".repeat(32));
    let high = device(&"b".repeat(32));
    for record in [&low, &high] {
        access
            .put_record(
                &device_path(&record.device_id).expect("path"),
                record,
                CasExpectation::Absent,
            )
            .await
            .expect("put");
    }
    assert!(supersedes(&high, &low) && !supersedes(&low, &high));
    // Both race to supersede; only one survives.
    access.supersede_older(&low).await;
    access.supersede_older(&high).await;
    let rows = access.list_devices(None).await.expect("list").devices;
    let live: Vec<_> = rows
        .iter()
        .filter(|d| d.revoked_at.is_none())
        .map(|d| d.device_id.clone())
        .collect();
    assert_eq!(live, vec![high.device_id.as_str().to_string()]);

    // Different tailnet logins never cover each other.
    let mut owner_a = device(&"c".repeat(32));
    owner_a.paired_by = StoredPairedBy::TailnetIdentity;
    owner_a.tailnet_login = Some("a@example.com".into());
    let mut owner_b = device(&"d".repeat(32));
    owner_b.paired_by = StoredPairedBy::TailnetIdentity;
    owner_b.tailnet_login = Some("b@example.com".into());
    owner_b.created_at = at + Duration::seconds(1);
    assert!(!supersedes(&owner_b, &owner_a));
}

#[test]
fn client_fields_are_trimmed_stripped_and_capped() {
    assert_eq!(bounded_client_field("  Air\u{0007} ", "x"), "Air");
    assert_eq!(bounded_client_field("   ", "fallback"), "fallback");
    assert_eq!(
        bounded_client_field(&"é".repeat(500), "x").chars().count(),
        MAX_CLIENT_FIELD_CHARS
    );
}
