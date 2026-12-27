//! Reads the schema files an extension manifest refers to, bounded, checked
//! against the consented bytes and validated as JSON Schema.

use ironclaw_extension_registry::ExtensionPackage;
use ironclaw_filesystem::{FilesystemError, RootFilesystem};
use ironclaw_host_api::{
    capability_profile::CapabilityProfileSchemaRef,
    messaging::{STANDARD_SCHEMA_REF_PREFIX, resolve_standard_schema_ref},
    path::VirtualPath,
};
use serde_json::Value;

use crate::HostRuntimeError;

/// A package schema file larger than this is refused.
pub const MAX_HOT_SCHEMA_BYTES: usize = 64 * 1024;
pub(crate) async fn read_json_ref<F>(
    fs: &F,
    package: &ExtensionPackage,
    root: &VirtualPath,
    reference: &CapabilityProfileSchemaRef,
    field: &'static str,
) -> Result<Value, HostRuntimeError>
where
    F: RootFilesystem + ?Sized,
{
    // A standard-bound tool's schema lives in the compiled-in messaging
    // registry (`ironclaw_host_api::messaging`), never on the package's
    // filesystem root. This is the single choke point both `input_schema_ref`
    // and `output_schema_ref` reads go through, so gating here (rather than
    // at each call site) resolves both without duplicating the prefix check.
    // Must run before `resolve_under_root`/the filesystem read below: a
    // `standard:` ref can never exist on disk, so falling through would hit
    // the filesystem for a path that can never resolve there instead of
    // failing closed with the ref named.
    if reference.as_str().starts_with(STANDARD_SCHEMA_REF_PREFIX) {
        return match resolve_standard_schema_ref(reference.as_str()) {
            Some(raw) => {
                let schema = serde_json::from_str(raw).map_err(|error| {
                    HostRuntimeError::invalid_request(format!(
                        "{field} {} must contain valid JSON schema: {error}",
                        reference.as_str()
                    ))
                })?;
                jsonschema::options()
                    .should_validate_formats(true)
                    .build(&schema)
                    .map_err(|error| {
                        HostRuntimeError::invalid_request(format!(
                            "{field} {} must contain valid JSON schema: {error}",
                            reference.as_str()
                        ))
                    })?;
                Ok(schema)
            }
            None => Err(HostRuntimeError::invalid_request(format!(
                "{field} {} references unknown standard schema",
                reference.as_str()
            ))),
        };
    }
    let path = resolve_under_root(root, reference)?;
    let bytes = read_bounded(fs, &path, MAX_HOT_SCHEMA_BYTES, field).await?;
    verify_consented(package, &path, &bytes, field)?;
    let schema = serde_json::from_slice(&bytes).map_err(|error| {
        HostRuntimeError::invalid_request(format!(
            "{field} {} must contain valid JSON schema: {error}",
            reference.as_str()
        ))
    })?;
    jsonschema::validator_for(&schema).map_err(|error| {
        HostRuntimeError::invalid_request(format!(
            "{field} {} must contain valid JSON schema: {error}",
            reference.as_str()
        ))
    })?;
    Ok(schema)
}

/// Model-facing schema bytes are part of what a consent grant
/// covers: verify the exact buffer about to be parsed and published against
/// the package's consented hash (fail-closed for a package that needs consent
/// and carries no pins). A mismatch refuses this capability's publication and
/// names the package as tampered.
fn verify_consented(
    package: &ExtensionPackage,
    path: &VirtualPath,
    bytes: &[u8],
    field: &'static str,
) -> Result<(), HostRuntimeError> {
    package.verify_asset(path, bytes).map_err(|error| {
        tracing::debug!(
            extension_id = package.id.as_str(),
            %error,
            field,
            "refusing to publish a schema that is not the consented one"
        );
        HostRuntimeError::invalid_request(format!(
            "extension {} is tampered: {field} {}: {error}",
            package.id.as_str(),
            path.as_str()
        ))
    })
}

async fn read_bounded<F>(
    fs: &F,
    path: &VirtualPath,
    max_bytes: usize,
    field: &'static str,
) -> Result<Vec<u8>, HostRuntimeError>
where
    F: RootFilesystem + ?Sized,
{
    let bytes = fs
        .read_file_bounded(path, max_bytes)
        .await
        .map_err(|error| map_read_error(path, field, error))?
        .ok_or_else(|| {
            HostRuntimeError::invalid_request(format!(
                "{field} at {} exceeds {max_bytes} bytes",
                path.as_str()
            ))
        })?;
    if bytes.len() > max_bytes {
        return Err(HostRuntimeError::invalid_request(format!(
            "{field} at {} exceeds {max_bytes} bytes",
            path.as_str()
        )));
    }
    Ok(bytes)
}

fn map_read_error(
    path: &VirtualPath,
    field: &'static str,
    error: FilesystemError,
) -> HostRuntimeError {
    // Isolate (`InvalidRequest`): the declared reference itself is bad — a
    // missing file means the manifest points at something that does not
    // exist, which is a per-capability defect, not a system-wide one.
    //
    // Abort (`Unavailable`): the backend itself is broken. Folding these into
    // `InvalidRequest` would make a genuine storage outage indistinguishable
    // from "one bad schema ref" and let per-capability isolation upstream
    // silently swallow every capability in the surface instead of failing
    // the call loudly.
    match error {
        FilesystemError::NotFound { .. } => {
            HostRuntimeError::invalid_request(format!("missing {field} at {}", path.as_str()))
        }
        FilesystemError::Backend { .. }
        | FilesystemError::BackendBusy { .. }
        | FilesystemError::MountNotFound { .. }
        | FilesystemError::Contract(_) => HostRuntimeError::unavailable(format!(
            "storage backend unavailable while reading {field} at {}",
            path.as_str()
        )),
        _ => HostRuntimeError::invalid_request(format!(
            "failed to read {field} at {}",
            path.as_str()
        )),
    }
}

fn resolve_under_root(
    root: &VirtualPath,
    reference: &CapabilityProfileSchemaRef,
) -> Result<VirtualPath, HostRuntimeError> {
    validate_relative_manifest_asset_ref(reference)?;
    VirtualPath::new(format!(
        "{}/{}",
        root.as_str().trim_end_matches('/'),
        reference.as_str()
    ))
    .map_err(|error| {
        HostRuntimeError::invalid_request(format!(
            "invalid manifest asset ref {} under {}: {error}",
            reference.as_str(),
            root.as_str()
        ))
    })
}

fn validate_relative_manifest_asset_ref(
    reference: &CapabilityProfileSchemaRef,
) -> Result<(), HostRuntimeError> {
    let value = reference.as_str();
    if value.starts_with('/')
        || value.contains('\\')
        || value.chars().any(|ch| ch == '\0' || ch.is_control())
        || value
            .split('/')
            .any(|segment| segment.is_empty() || segment == "." || segment == "..")
    {
        return Err(HostRuntimeError::invalid_request(format!(
            "invalid manifest asset ref {value}: path traversal characters are not allowed"
        )));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Regression test: `map_read_error` must reclassify infrastructure
    /// `FilesystemError` variants (`Backend`, `BackendBusy`, `MountNotFound`,
    /// `Contract`) as `HostRuntimeError::Unavailable`, not fold them into
    /// `InvalidRequest` alongside genuinely bad references (`NotFound`).
    /// Before this fix every non-`NotFound` `FilesystemError` mapped to
    /// `InvalidRequest`, so a real storage outage was indistinguishable from
    /// "this schema ref is bad" and per-capability isolation upstream would
    /// have silently swallowed every extension instead of aborting the call.
    #[test]
    fn map_read_error_reclassifies_infrastructure_errors_as_unavailable() {
        let path = VirtualPath::new("/system/extensions/x/schemas/y.json").unwrap();

        let infra_errors = vec![
            FilesystemError::Backend {
                path: path.clone(),
                operation: ironclaw_filesystem::FilesystemOperation::ReadFile,
                reason: "disk offline".to_string(),
            },
            FilesystemError::BackendBusy {
                path: path.clone(),
                operation: ironclaw_filesystem::FilesystemOperation::ReadFile,
            },
            FilesystemError::MountNotFound { path: path.clone() },
        ];
        for error in infra_errors {
            let mapped = map_read_error(&path, "input_schema_ref", error);
            assert!(
                matches!(mapped, HostRuntimeError::Unavailable { .. }),
                "infrastructure filesystem error must map to Unavailable, got {mapped:?}"
            );
        }

        let not_found = FilesystemError::NotFound {
            path: path.clone(),
            operation: ironclaw_filesystem::FilesystemOperation::ReadFile,
        };
        let mapped = map_read_error(&path, "input_schema_ref", not_found);
        assert!(
            matches!(mapped, HostRuntimeError::InvalidRequest { .. }),
            "a missing schema ref is a per-capability defect and must stay InvalidRequest, got {mapped:?}"
        );
    }
}
