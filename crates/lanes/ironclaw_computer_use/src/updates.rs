//! Newer engine releases, read from each engine's own repository so an engine
//! can update without a new ZLO build.
//!
//! Every engine release publishes its descriptor as a release asset named
//! `<engine>.json`, in the same shape as `engines/<engine>.json`. The host
//! serves the newest one at `<source>/releases/latest/download/<engine>.json`.
//! The Plugins page asks for it (at most once an hour) and a release is taken
//! only when:
//!
//! - it parses as a descriptor and passes the same checks as a shipped one;
//! - it names the same engine and the same repository as the shipped
//!   descriptor;
//! - every package it lists is an asset of that release in that repository;
//! - its release sorts after the shipped one (a repository whose "latest"
//!   points back never offers a downgrade);
//! - the release's `<engine>.json.sig` is an Ed25519 signature of those exact
//!   bytes (prefixed with [`SIGNATURE_CONTEXT`]) by one of the shipped
//!   descriptor's `signing_keys`. An engine without keys updates only with
//!   ZLO.
//!
//! The trust anchor for an update is therefore the release signer's key,
//! compiled into ZLO, not the repository: whoever takes over the repository
//! account or a release workflow cannot ship an engine without that private
//! key, which never leaves the signer's machine (the engine repositories'
//! `scripts/sign-release.sh`). Download hosts and signing keys always stay
//! the shipped descriptor's, and every other install check still applies to
//! the package: the SHA-256 the signed descriptor names, archive bounds,
//! manifest, executable, macOS code signature.

use std::cmp::Ordering;
use std::time::Duration;

use ed25519_dalek::{Signature, VerifyingKey};

use crate::descriptor::EngineDescriptor;
use crate::plugin::EngineDownloader;

/// Signed ahead of the descriptor's bytes, so a signature made for anything
/// else never verifies as a release.
pub(crate) const SIGNATURE_CONTEXT: &[u8] = b"zlo.engine_descriptor.v1\n";
/// Largest signature file read (128 hex characters and a newline).
pub(crate) const MAX_SIGNATURE_BYTES: u64 = 1024;

/// Largest descriptor read (a real one is about 2 KiB).
pub(crate) const MAX_DESCRIPTOR_BYTES: u64 = 64 * 1024;
/// How long one descriptor read may take.
pub(crate) const FETCH_TIMEOUT: Duration = Duration::from_secs(20);
/// A check that found every engine's newest release is good this long.
pub(crate) const CHECK_EVERY: Duration = Duration::from_secs(60 * 60);
/// A check where some read failed is tried again after this long.
pub(crate) const RETRY_AFTER: Duration = Duration::from_secs(10 * 60);
/// How long a status read waits for a check; a slower one finishes in the
/// background and the next read shows it.
pub(crate) const CHECK_WAIT: Duration = Duration::from_secs(4);

/// Where `shipped`'s newest release descriptor is published.
pub(crate) fn latest_url(shipped: &EngineDescriptor) -> String {
    format!(
        "{}/releases/latest/download/{}.json",
        shipped.source.trim_end_matches('/'),
        shipped.engine
    )
}

/// Where `release`'s descriptor signature is published: the exact release,
/// never "latest", so it always belongs to the descriptor already read.
pub(crate) fn signature_url(shipped: &EngineDescriptor, release: &str) -> String {
    format!(
        "{}/releases/download/{release}/{}.json.sig",
        shipped.source.trim_end_matches('/'),
        shipped.engine
    )
}

/// A hex Ed25519 public key.
pub(crate) fn verifying_key(hex_key: &str) -> Result<VerifyingKey, String> {
    let raw = hex::decode(hex_key).map_err(|error| format!("not hex: {error}"))?;
    let raw: [u8; 32] = raw
        .try_into()
        .map_err(|raw: Vec<u8>| format!("{} bytes, not 32", raw.len()))?;
    VerifyingKey::from_bytes(&raw).map_err(|error| error.to_string())
}

/// `sig` (hex, surrounding whitespace allowed) signs `raw` with one of
/// `shipped`'s signing keys.
pub(crate) fn verify_signature(
    shipped: &EngineDescriptor,
    raw: &[u8],
    sig: &[u8],
) -> Result<(), String> {
    if shipped.signing_keys.is_empty() {
        return Err("the engine names no release signing key".to_string());
    }
    let text = std::str::from_utf8(sig).map_err(|error| error.to_string())?;
    let bytes = hex::decode(text.trim()).map_err(|error| format!("signature: {error}"))?;
    let signature = Signature::from_slice(&bytes).map_err(|error| error.to_string())?;
    let mut message = Vec::with_capacity(SIGNATURE_CONTEXT.len() + raw.len());
    message.extend_from_slice(SIGNATURE_CONTEXT);
    message.extend_from_slice(raw);
    let signed = shipped.signing_keys.iter().any(|key| {
        verifying_key(key).is_ok_and(|key| key.verify_strict(&message, &signature).is_ok())
    });
    if signed {
        Ok(())
    } else {
        Err("no signing key verifies the release signature".to_string())
    }
}

/// `raw` read as `shipped`'s newest release, when it may replace it: `None`
/// when it is the shipped release or an older one. An error says why the
/// file was refused (for the debug log).
pub(crate) fn adopt(
    shipped: &EngineDescriptor,
    raw: &[u8],
) -> Result<Option<EngineDescriptor>, String> {
    if raw.len() as u64 > MAX_DESCRIPTOR_BYTES {
        return Err("descriptor too large".to_string());
    }
    let mut found: EngineDescriptor =
        serde_json::from_slice(raw).map_err(|error| error.to_string())?;
    found.check()?;
    if found.engine != shipped.engine {
        return Err(format!("names engine {}", found.engine));
    }
    if found.source != shipped.source {
        return Err(format!("names repository {}", found.source));
    }
    let prefix = format!(
        "{}/releases/download/{}/",
        shipped.source.trim_end_matches('/'),
        found.release
    );
    for asset in found.assets.values() {
        let file_ok = asset.url.strip_prefix(&prefix).is_some_and(|file| {
            !file.is_empty()
                && !file.starts_with('.')
                && file
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
        });
        if !file_ok {
            return Err(format!("asset outside the release: {}", asset.url));
        }
    }
    if compare_releases(&found.release, &shipped.release) != Ordering::Greater {
        return Ok(None);
    }
    found.hosts = shipped.hosts.clone();
    found.signing_keys = shipped.signing_keys.clone();
    Ok(Some(found))
}

/// `shipped`'s newest release as its repository publishes it, signed by
/// its release signer: `Ok(None)` when that is no newer than the shipped one,
/// or the engine names no signing key (it updates only with ZLO). The error
/// is for the debug log.
pub(crate) async fn read_latest(
    downloader: &dyn EngineDownloader,
    shipped: &EngineDescriptor,
) -> Result<Option<EngineDescriptor>, String> {
    if shipped.signing_keys.is_empty() {
        return Ok(None);
    }
    let fetch = |url: String, max_bytes: u64| async move {
        let download = downloader.download(&url, &shipped.hosts, max_bytes);
        tokio::time::timeout(FETCH_TIMEOUT, download)
            .await
            .map_err(|elapsed| elapsed.to_string())?
    };
    let raw = fetch(latest_url(shipped), MAX_DESCRIPTOR_BYTES).await?;
    let Some(found) = adopt(shipped, &raw)? else {
        return Ok(None);
    };
    let url = signature_url(shipped, &found.release);
    let sig = fetch(url, MAX_SIGNATURE_BYTES).await?;
    verify_signature(shipped, &raw, &sig)?;
    Ok(Some(found))
}

/// Release tags in version order: runs of digits compare as numbers, the
/// rest as text (`v0.69.1-zlo.10` after `v0.69.1-zlo.2`, `engine-v0.10.0`
/// after `engine-v0.9.0`).
pub(crate) fn compare_releases(a: &str, b: &str) -> Ordering {
    let (mut a, mut b) = (a.as_bytes(), b.as_bytes());
    loop {
        match (a.first(), b.first()) {
            (None, None) => return Ordering::Equal,
            (None, Some(_)) => return Ordering::Less,
            (Some(_), None) => return Ordering::Greater,
            (Some(x), Some(y)) if x.is_ascii_digit() && y.is_ascii_digit() => {
                let (da, ra) = split_digits(a);
                let (db, rb) = split_digits(b);
                let (da, db) = (trim_zeros(da), trim_zeros(db));
                let order = da.len().cmp(&db.len()).then_with(|| da.cmp(db));
                if order != Ordering::Equal {
                    return order;
                }
                (a, b) = (ra, rb);
            }
            (Some(x), Some(y)) => {
                if x != y {
                    return x.cmp(y);
                }
                (a, b) = (&a[1..], &b[1..]);
            }
        }
    }
}

fn split_digits(s: &[u8]) -> (&[u8], &[u8]) {
    let end = s
        .iter()
        .position(|b| !b.is_ascii_digit())
        .unwrap_or(s.len());
    s.split_at(end)
}

fn trim_zeros(s: &[u8]) -> &[u8] {
    let start = s.iter().position(|b| *b != b'0').unwrap_or(s.len());
    &s[start..]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn shipped() -> EngineDescriptor {
        serde_json::from_str(include_str!("../engines/open-computer-use.json")).unwrap()
    }

    /// The shipped descriptor moved to `release`, as its repository would
    /// publish it.
    fn released(release: &str) -> serde_json::Value {
        let shipped = shipped();
        let mut value: serde_json::Value =
            serde_json::from_str(include_str!("../engines/open-computer-use.json")).unwrap();
        value["release"] = release.into();
        for asset in value["assets"].as_object_mut().unwrap().values_mut() {
            let url = asset["url"]
                .as_str()
                .unwrap()
                .replace(&shipped.release, release);
            asset["url"] = url.into();
        }
        value
    }

    fn adopt_json(value: &serde_json::Value) -> Result<Option<EngineDescriptor>, String> {
        adopt(&shipped(), value.to_string().as_bytes())
    }

    #[test]
    fn the_latest_descriptor_lives_in_the_engines_own_repository() {
        assert_eq!(
            latest_url(&shipped()),
            "https://github.com/RiklloD/better-computer-use-plus/releases/latest/download/open-computer-use.json"
        );
    }

    #[test]
    fn a_newer_release_of_the_same_engine_is_taken() {
        let found = adopt_json(&released("engine-v9.0.0")).unwrap().unwrap();
        assert_eq!(found.release, "engine-v9.0.0");
        assert!(
            found
                .assets
                .values()
                .all(|a| a.url.contains("/engine-v9.0.0/"))
        );
    }

    #[test]
    fn the_same_or_an_older_release_changes_nothing() {
        let shipped = shipped();
        assert_eq!(adopt_json(&released(&shipped.release)).unwrap(), None);
        assert_eq!(adopt_json(&released("engine-v0.0.1")).unwrap(), None);
    }

    #[test]
    fn another_engine_or_repository_is_refused() {
        let mut other = released("engine-v9.0.0");
        other["engine"] = "cua-driver".into();
        assert!(adopt_json(&other).is_err());
        let mut moved = released("engine-v9.0.0");
        moved["source"] = "https://github.com/someone/else".into();
        assert!(adopt_json(&moved).is_err());
    }

    #[test]
    fn a_package_outside_the_release_is_refused() {
        for url in [
            "https://github.com/RiklloD/better-computer-use-plus/releases/download/engine-v0.1.0/x.zip",
            "https://github.com/someone/else/releases/download/engine-v9.0.0/x.zip",
            "https://github.com/RiklloD/better-computer-use-plus/releases/download/engine-v9.0.0/../../x.zip",
            "https://github.com/RiklloD/better-computer-use-plus/releases/download/engine-v9.0.0/a/b.zip",
            "https://github.com/RiklloD/better-computer-use-plus/releases/download/engine-v9.0.0/x.zip?y",
        ] {
            let mut value = released("engine-v9.0.0");
            value["assets"]["macos-arm64"]["url"] = url.into();
            assert!(adopt_json(&value).is_err(), "{url}");
        }
    }

    #[test]
    fn a_release_never_widens_the_download_hosts() {
        let mut value = released("engine-v9.0.0");
        value["hosts"] = serde_json::json!(["github.com", "evil.example"]);
        let found = adopt_json(&value).unwrap().unwrap();
        assert_eq!(found.hosts, shipped().hosts);
    }

    #[test]
    fn a_malformed_or_oversized_descriptor_is_refused() {
        assert!(adopt(&shipped(), b"not json").is_err());
        let mut unknown = released("engine-v9.0.0");
        unknown["extra"] = true.into();
        assert!(adopt_json(&unknown).is_err());
        let mut bad_sum = released("engine-v9.0.0");
        bad_sum["assets"]["macos-arm64"]["sha256"] = "00".into();
        assert!(adopt_json(&bad_sum).is_err());
        let big = vec![b' '; MAX_DESCRIPTOR_BYTES as usize + 1];
        assert!(adopt(&shipped(), &big).is_err());
    }

    #[test]
    fn a_release_never_brings_its_own_signing_keys() {
        let mut value = released("engine-v9.0.0");
        value["signing_keys"] = serde_json::json!([hex::encode([9u8; 32])]);
        let found = adopt_json(&value).unwrap().unwrap();
        assert_eq!(found.signing_keys, shipped().signing_keys);
    }

    /// A signature made by `scripts/sign-release.sh` (OpenSSL `pkeyutl
    /// -rawin` over the context and the file) verifies here; a throwaway key.
    #[test]
    fn an_openssl_signature_from_the_release_script_verifies() {
        let mut shipped = shipped();
        shipped.signing_keys =
            vec!["2a5bb5a2fab5aa781a50f42319ec7f608b162da495c51988db397613eefb01d8".to_string()];
        let raw = b"{\"engine\":\"interop\"}\n";
        let sig = b"caa58ae62e420ced3b82fd772cedbd9414439b53a1a7c37a50d15da6fef4b5d6b89312fb2f1c66f9662c5803609f6897afd9663002b012daead3f70b8d8f1708\n";
        assert_eq!(verify_signature(&shipped, raw, sig), Ok(()));
        // One byte changed, or the signature without its context, fails.
        assert!(verify_signature(&shipped, b"{\"engine\":\"interoq\"}\n", sig).is_err());
        shipped.signing_keys = vec![hex::encode([1u8; 32])];
        assert!(verify_signature(&shipped, raw, sig).is_err(), "another key");
        shipped.signing_keys.clear();
        assert!(
            verify_signature(&shipped, raw, sig).is_err(),
            "no keys, no updates"
        );
    }

    #[test]
    fn a_signature_is_read_only_as_hex_of_the_right_length() {
        let shipped = shipped();
        for sig in [&b""[..], b"zz", b"00", &[0xff, 0xfe]] {
            assert!(verify_signature(&shipped, b"{}", sig).is_err());
        }
    }

    #[test]
    fn the_signature_belongs_to_the_exact_release() {
        assert_eq!(
            signature_url(&shipped(), "engine-v9.0.0"),
            "https://github.com/RiklloD/better-computer-use-plus/releases/download/engine-v9.0.0/open-computer-use.json.sig"
        );
    }

    #[test]
    fn releases_compare_in_version_order() {
        use Ordering::*;
        for (a, b, order) in [
            ("engine-v0.9.0", "engine-v0.8.0", Greater),
            ("engine-v0.10.0", "engine-v0.9.0", Greater),
            ("v0.69.1-zlo.10", "v0.69.1-zlo.2", Greater),
            ("v0.70.0-zlo.1", "v0.69.1-zlo.2", Greater),
            ("engine-v0.8.0", "engine-v0.8.0", Equal),
            ("engine-v0.08.0", "engine-v0.8.0", Equal),
            ("engine-v0.8.0", "engine-v0.8.0.1", Less),
            ("engine-v1.0.0", "engine-v0.99.0", Greater),
        ] {
            assert_eq!(compare_releases(a, b), order, "{a} vs {b}");
        }
    }
}
