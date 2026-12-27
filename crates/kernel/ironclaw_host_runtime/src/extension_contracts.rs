//! Host-runtime extension discovery over the default manifest contracts.
//!
//! The two *default sets* this module used to define now live with the
//! vocabulary they enumerate — `ironclaw_host_api::host_port::
//! default_host_port_catalog` and `ironclaw_extension_registry::
//! default_host_api_contract_registry` (WS3 row 3, PROPOSAL §6.5.9). What stays
//! here is the discovery that binds them to a `RootFilesystem`, which is
//! host-runtime's own job.

use ironclaw_extension_registry::{
    ExtensionDiscovery, ExtensionError, ExtensionRegistry, default_host_api_contract_registry,
};
use ironclaw_filesystem::RootFilesystem;
use ironclaw_host_api::{
    host_port::{HostPortCatalog, default_host_port_catalog},
    path::VirtualPath,
};

/// Discover installed extensions through host-runtime's default host API
/// contracts and default host-port validation catalog.
pub async fn discover_extensions_with_default_host_api_contracts<F>(
    fs: &F,
    root: &VirtualPath,
) -> Result<ExtensionRegistry, ExtensionError>
where
    F: RootFilesystem,
{
    let host_port_catalog = default_host_port_catalog()?;
    discover_extensions_with_default_host_api_contracts_and_catalog(fs, root, &host_port_catalog)
        .await
}

/// Discover installed extensions through host-runtime's default host API
/// contracts and caller-supplied host-port validation catalog.
pub async fn discover_extensions_with_default_host_api_contracts_and_catalog<F>(
    fs: &F,
    root: &VirtualPath,
    host_port_catalog: &HostPortCatalog,
) -> Result<ExtensionRegistry, ExtensionError>
where
    F: RootFilesystem,
{
    let contracts = default_host_api_contract_registry()?;
    ExtensionDiscovery::discover_with_manifest_contracts(
        fs,
        root,
        ironclaw_extension_registry::ManifestSource::InstalledLocal,
        host_port_catalog,
        &contracts,
    )
    .await
}
