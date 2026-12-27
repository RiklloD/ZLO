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
    if without_drive(&source).contains(':') {
        return Err(RuntimeProcessError::ExecutionFailed(
            "sandbox bind paths cannot contain ':'".to_string(),
        ));
    }
    Ok(format!(
        "{}:{CONTAINER_WORKSPACE_ROOT}:rw",
        workspace.display()
    ))
}

/// `path` without the `C:` it begins with on Windows, which Docker there takes
/// as part of the path.
fn without_drive(path: &str) -> &str {
    match path.as_bytes() {
        [drive, b':', b'\\' | b'/', ..] if cfg!(windows) && drive.is_ascii_alphabetic() => {
            &path[2..]
        }
        _ => path,
    }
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

    #[cfg(windows)]
    #[test]
    fn windows_drive_letter_is_allowed_in_workspace_bind() {
        let workspace = Path::new(r"C:\Users\alice\work");
        assert_eq!(
            workspace_bind(workspace, None),
            Ok(r"C:\Users\alice\work:/workspace:rw".to_string())
        );
        assert!(workspace_bind(Path::new(r"C:\Users\a:b"), None).is_err());
    }
}
