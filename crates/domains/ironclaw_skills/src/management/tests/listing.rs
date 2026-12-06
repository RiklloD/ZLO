use super::*;

/// One SKILL.md whose frontmatter does not parse must not hide every other skill.
///
/// A skill dropped into the store with `starter kit: engine` in an unquoted description is
/// invalid YAML. Listing used to return `InvalidSkill` for the whole call, so Settings → Skills
/// said "No skills installed", the chat `/` menu went empty, and `skill_list` failed — for all
/// skills, not the broken one.
#[tokio::test]
async fn one_unparseable_skill_does_not_hide_the_others() {
    let filesystem = Arc::new(InMemoryBackend::default());
    write_file(
        filesystem.as_ref(),
        "/projects/skills/good/SKILL.md",
        skill_md("good", "a working skill", "PROMPT"),
    )
    .await;
    write_file(
        filesystem.as_ref(),
        "/projects/skills/broken/SKILL.md",
        "---\nname: broken\ndescription: ships a starter kit: engine, gallery\n---\n\nBody\n"
            .to_string(),
    )
    .await;
    let context = skill_management_context(filesystem, skill_mounts());

    let listed = list_skills(&context).await.expect("listing survives");
    let names: Vec<_> = listed.iter().map(|skill| skill.name.as_str()).collect();
    assert_eq!(names, vec!["good"]);

    let found = search_skills(
        &context,
        SkillSearchRequest {
            query: "",
            limit: 10,
        },
    )
    .await
    .expect("search survives");
    let names: Vec<_> = found
        .skills
        .iter()
        .map(|skill| skill.name.as_str())
        .collect();
    assert_eq!(names, vec!["good"]);
}
