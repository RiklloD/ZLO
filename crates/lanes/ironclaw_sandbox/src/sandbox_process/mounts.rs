use std::path::Path;

use ironclaw_host_api::{mount::MountView, process::RuntimeProcessError};

use super::{CONTAINER_WORKSPACE_ROOT, reject_nul};

/// The user's own workspace is the only bind a sandbox container gets. A
/// request that carries any mount grant is refused, because no trusted host
/// source backs it.
pub(super) fn workspace_bind(
    workspace: &Path,
    mounts: Option<&MountView>,
) -> Result<String, RuntimeProcessError> {
    if let Some(grant) = mounts.and_then(|mounts| mounts.mounts.first()) {
        return Err(RuntimeProcessError::ExecutionFailed(format!(
            "no trusted sandbox mount source is configured for virtual path {}",
            grant.target
        )));
    }
    let source = workspace.to_string_lossy();
    reject_nul("sandbox bind source", &source)?;
    if source.contains(':') {
        return Err(RuntimeProcessError::ExecutionFailed(
            "sandbox bind paths cannot contain ':'".to_string(),
        ));
    }
    Ok(format!(
        "{}:{CONTAINER_WORKSPACE_ROOT}:rw",
        workspace.display()
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn requests_without_grants_bind_only_the_workspace() {
        let workspace = Path::new("/srv/workspaces/alice");
        let expected = Ok("/srv/workspaces/alice:/workspace:rw".to_string());

        assert_eq!(workspace_bind(workspace, None), expected);
        assert_eq!(
            workspace_bind(workspace, Some(&MountView::default())),
            expected
        );
        assert!(workspace_bind(Path::new("/srv/a:b"), None).is_err());
    }
}
