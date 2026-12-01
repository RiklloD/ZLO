//! The engines ZLO offers as Computer Use plugins: one data file per engine
//! in `engines/`, naming its release and the pinned SHA-256 of each
//! platform's package. Adding an engine is adding a file here; nothing else
//! about it is compiled in. A newer release an engine's repository publishes
//! later is picked up at run time (`crate::updates`).

use std::collections::BTreeMap;
use std::sync::OnceLock;

use serde::Deserialize;

use crate::engine::{EngineId, EnginePlatform};

/// The descriptors, in the order the plugin card lists them.
const DESCRIPTORS: &[&str] = &[
    include_str!("../engines/open-computer-use.json"),
    include_str!("../engines/cua-driver.json"),
];

/// The engine an install without a named engine installs (older clients).
pub(crate) const DEFAULT_ENGINE: &str = "open-computer-use";

/// One platform's package.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EngineAsset {
    /// An `https` URL.
    pub url: String,
    /// Lowercase hex SHA-256 of the file.
    pub sha256: String,
}

/// One engine on offer.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EngineDescriptor {
    pub engine: EngineId,
    pub name: String,
    pub summary: String,
    /// The git repository the releases come from.
    pub source: String,
    /// The release (git tag) an install downloads.
    pub release: String,
    pub assets: BTreeMap<EnginePlatform, EngineAsset>,
    /// The `https` hosts a download may touch: the asset's host and the
    /// storage host it redirects to.
    pub hosts: Vec<String>,
    /// Hex Ed25519 public keys of the engine's release signer. A newer
    /// release found in `source` after this ZLO was built is offered only
    /// with a signature from one of them (`crate::updates`); without any,
    /// the engine updates only with ZLO. Read from the shipped descriptor
    /// only, never from a release.
    #[serde(default)]
    pub signing_keys: Vec<String>,
}

impl EngineDescriptor {
    /// The package for `platform`, if the engine ships one.
    pub fn asset(&self, platform: Option<EnginePlatform>) -> Option<&EngineAsset> {
        self.assets.get(&platform?)
    }

    pub(crate) fn check(&self) -> Result<(), String> {
        let release_ok = !self.release.is_empty()
            && self.release.len() <= 48
            && self
                .release
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'));
        if !release_ok {
            return Err(format!("{}: release tag {:?}", self.engine, self.release));
        }
        if self.hosts.is_empty() {
            return Err(format!("{}: no download hosts", self.engine));
        }
        for key in &self.signing_keys {
            crate::updates::verifying_key(key)
                .map_err(|error| format!("{}: signing key: {error}", self.engine))?;
        }
        for asset in self.assets.values() {
            let hex = asset.sha256.len() == 64
                && asset
                    .sha256
                    .bytes()
                    .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b));
            if !asset.url.starts_with("https://") || !hex {
                return Err(format!("{}: asset {}", self.engine, asset.url));
            }
        }
        Ok(())
    }
}

/// Every engine on offer. A descriptor that does not parse is left out and
/// logged; the crate tests rule that out for the shipped files.
pub fn engine_descriptors() -> &'static [EngineDescriptor] {
    static ALL: OnceLock<Vec<EngineDescriptor>> = OnceLock::new();
    ALL.get_or_init(|| parse_all(DESCRIPTORS))
}

fn parse_all(sources: &[&str]) -> Vec<EngineDescriptor> {
    let mut all: Vec<EngineDescriptor> = Vec::new();
    for source in sources {
        match serde_json::from_str::<EngineDescriptor>(source)
            .map_err(|error| error.to_string())
            .and_then(|descriptor| descriptor.check().map(|()| descriptor))
        {
            Ok(descriptor) if all.iter().all(|seen| seen.engine != descriptor.engine) => {
                all.push(descriptor);
            }
            Ok(descriptor) => {
                tracing::error!(engine = %descriptor.engine, "computer-use engine listed twice");
            }
            Err(error) => tracing::error!(%error, "computer-use engine descriptor unreadable"),
        }
    }
    all
}

pub fn engine_descriptor(engine: &EngineId) -> Option<&'static EngineDescriptor> {
    engine_descriptors()
        .iter()
        .find(|descriptor| descriptor.engine == *engine)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shipped_descriptors_parse_and_are_unique() {
        assert_eq!(engine_descriptors().len(), DESCRIPTORS.len());
        let default = EngineId::new(DEFAULT_ENGINE).unwrap();
        assert!(engine_descriptor(&default).is_some());
    }

    /// Every shipped engine is installable on the platforms ZLO ships
    /// first, from a real pin: a placeholder checksum would make Install
    /// fail for everyone.
    #[test]
    fn shipped_engines_pin_real_packages_for_macos_and_linux() {
        for descriptor in engine_descriptors() {
            for platform in [
                EnginePlatform::MacosArm64,
                EnginePlatform::LinuxX86_64,
                EnginePlatform::LinuxArm64,
            ] {
                let asset = descriptor
                    .asset(Some(platform))
                    .unwrap_or_else(|| panic!("{} has no {platform:?} package", descriptor.engine));
                assert!(
                    asset.sha256.bytes().any(|b| b != b'0'),
                    "{} {platform:?}: placeholder checksum",
                    descriptor.engine
                );
                assert!(asset.url.contains(&descriptor.release), "{}", asset.url);
                assert!(asset.url.starts_with(&descriptor.source), "{}", asset.url);
            }
        }
    }

    /// Every shipped engine can update between ZLO builds: its descriptor
    /// names the release signer's keys (primary and spare).
    #[test]
    fn shipped_engines_name_their_release_signing_keys() {
        for descriptor in engine_descriptors() {
            assert!(
                descriptor.signing_keys.len() >= 2,
                "{}: a primary and a spare signing key",
                descriptor.engine
            );
        }
    }

    #[test]
    fn a_broken_or_duplicate_descriptor_is_left_out() {
        let good = include_str!("../engines/open-computer-use.json");
        let bad = good.replace("https://", "http://");
        assert_eq!(parse_all(&[good, good]).len(), 1);
        assert!(parse_all(&[&bad]).is_empty());
        assert!(parse_all(&["{}"]).is_empty());
    }
}
