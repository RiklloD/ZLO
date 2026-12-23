//! Section names: typed, reused case-insensitively, never preset.

use super::*;

/// Typing a section reuses an existing one whatever its case, makes a
/// new one otherwise, and saves nothing when blank.
#[test]
fn a_typed_section_joins_or_makes_one() {
    let known = sections([Some("Work"), Some("work "), None, Some("School")]);
    assert_eq!(known, ["School", "Work"]);
    assert_eq!(resolve_section("  work ", &known).as_deref(), Some("Work"));
    assert_eq!(resolve_section("Life", &known).as_deref(), Some("Life"));
    assert_eq!(resolve_section("   ", &known), None);
    let long = "x".repeat(60);
    assert_eq!(
        resolve_section(&long, &known).map(|s| s.chars().count()),
        Some(40)
    );
    assert!(in_section(Some("WORK"), Some("Work")));
    assert!(!in_section(None, Some("Work")));
    assert!(in_section(None, None));
}
