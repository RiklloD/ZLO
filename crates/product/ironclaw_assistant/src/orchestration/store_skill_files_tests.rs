use std::sync::Arc;

use ironclaw_filesystem::{InMemoryBackend, ScopedFilesystem};
use ironclaw_host_api::ids::{InvocationId, UserId};
use ironclaw_host_api::mount::{MountGrant, MountPermissions, MountView};
use ironclaw_host_api::path::{MountAlias, ScopedPath, VirtualPath};
use ironclaw_host_api::resource::ResourceScope;

use ironclaw_filesystem::RootFilesystem;

use super::{StoreUserSkillFiles, UserSkillFiles};

impl<F> StoreUserSkillFiles<F>
where
    F: RootFilesystem + 'static,
{
    fn with_max_total_bytes(mut self, max_total_bytes: usize) -> Self {
        self.max_total_bytes = max_total_bytes;
        self
    }
}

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

#[tokio::test]
async fn skips_oversized_skill_without_failing_other_skills() {
    let fs = filesystem();
    let owner = scope();
    write(&fs, &owner, "/skills/alpha/SKILL.md").await;
    fs.write_bytes(
        &owner,
        &ScopedPath::new("/skills/huge/SKILL.md").expect("path"),
        vec![b'x'; 256],
    )
    .await
    .expect("write huge");
    write(&fs, &owner, "/skills/zeta/SKILL.md").await;

    let skills = StoreUserSkillFiles::new(Arc::clone(&fs), owner)
        .with_max_total_bytes(128)
        .user_skills()
        .await
        .expect("oversized skill must be skipped, not fail the mirror");

    let names: Vec<&str> = skills.iter().map(|s| s.name.as_str()).collect();
    assert_eq!(names, vec!["alpha", "zeta"]);
}

#[tokio::test]
async fn hidden_skills_do_not_consume_mirror_budget() {
    let fs = filesystem();
    let owner = scope();
    fs.write_bytes(
        &owner,
        &ScopedPath::new("/skills/hidden-big/SKILL.md").expect("path"),
        vec![b'x'; 100],
    )
    .await
    .expect("write hidden-big");
    write(&fs, &owner, "/skills/visible/SKILL.md").await;

    let hidden = std::collections::HashSet::from(["hidden-big".to_string()]);
    let skills = StoreUserSkillFiles::new(Arc::clone(&fs), owner)
        .with_max_total_bytes(64)
        .visible_user_skills(&hidden)
        .await
        .expect("visible skills read");

    let names: Vec<&str> = skills.iter().map(|s| s.name.as_str()).collect();
    assert_eq!(names, vec!["visible"]);
}
