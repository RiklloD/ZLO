use std::sync::Arc;

use ironclaw_filesystem::{InMemoryBackend, ScopedFilesystem};
use ironclaw_host_api::ids::{InvocationId, UserId};
use ironclaw_host_api::mount::{MountGrant, MountPermissions, MountView};
use ironclaw_host_api::path::{MountAlias, ScopedPath, VirtualPath};
use ironclaw_host_api::resource::ResourceScope;

use super::{StoreUserSkillFiles, UserSkillFiles};

fn scope() -> ResourceScope {
    ResourceScope::local_default(
        UserId::new("cli-skills-user").expect("valid user"),
        InvocationId::new(),
    )
    .expect("valid scope")
}

fn filesystem() -> Arc<ScopedFilesystem<InMemoryBackend>> {
    let mounts = MountView::new(vec![MountGrant::new(
        MountAlias::new("/skills").expect("alias"),
        VirtualPath::new("/tenants/t/users/u/skills").expect("target"),
        MountPermissions::read_write_list_delete(),
    )])
    .expect("mount view");
    Arc::new(ScopedFilesystem::with_fixed_view(
        Arc::new(InMemoryBackend::new()),
        mounts,
    ))
}

async fn write(fs: &ScopedFilesystem<InMemoryBackend>, scope: &ResourceScope, path: &str) {
    fs.write_bytes(
        scope,
        &ScopedPath::new(path).expect("path"),
        path.as_bytes().to_vec(),
    )
    .await
    .expect("write");
}

/// Only folders carrying a `SKILL.md` are skills; dot-files (install
/// metadata) stay behind; nested files keep their bundle-relative path.
#[tokio::test]
async fn mirrors_skill_folders_with_relative_paths_and_skips_metadata() {
    let fs = filesystem();
    let owner = scope();
    write(&fs, &owner, "/skills/alpha/SKILL.md").await;
    write(&fs, &owner, "/skills/alpha/scripts/run.py").await;
    write(&fs, &owner, "/skills/alpha/.install.json").await;
    write(&fs, &owner, "/skills/notes/README.md").await;

    let skills = StoreUserSkillFiles::new(Arc::clone(&fs), owner)
        .user_skills()
        .await
        .expect("skills read");

    assert_eq!(skills.len(), 1, "a folder without SKILL.md is not a skill");
    let alpha = &skills[0];
    assert_eq!(alpha.name, "alpha");
    let mut paths: Vec<&str> = alpha.files.iter().map(|(p, _)| p.as_str()).collect();
    paths.sort_unstable();
    assert_eq!(paths, vec!["SKILL.md", "scripts/run.py"]);
    let (_, body) = alpha
        .files
        .iter()
        .find(|(p, _)| p == "scripts/run.py")
        .expect("script mirrored");
    assert_eq!(body.as_slice(), b"/skills/alpha/scripts/run.py");
}
