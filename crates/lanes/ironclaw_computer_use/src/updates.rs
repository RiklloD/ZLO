//! Newer engine releases, read from each engine's own repository so an engine
//! can update without a new ZLO build.
//!
//! Every engine release publishes its descriptor as a release asset named
//! `<engine>.json`, in the same shape as `engines/<engine>.json`. GitHub
//! serves the newest one at `<source>/releases/latest/download/<engine>.json`.
//! The Plugins page asks for it (at most once an hour) and a release is taken
//! only when:
//!
//! - it parses as a descriptor and passes the same checks as a shipped one;
//! - it names the same engine and the same repository as the shipped
//!   descriptor;
//! - every package it lists is an asset of that release in that repository;
//! - its release sorts after the shipped one (a repository whose "latest"
//!   points back never offers a downgrade).
//!
//! Download hosts always stay the shipped descriptor's: a release can never
//! widen where ZLO downloads from. The package's SHA-256 then comes from the
//! release's own descriptor, so the trust anchor for an update is the engine
//! repository's releases (over HTTPS, through the policy-checked egress), and
//! every other install check still applies: checksum, archive bounds,
//! manifest, executable, macOS code signature.

use std::cmp::Ordering;
use std::time::Duration;

use crate::descriptor::EngineDescriptor;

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
