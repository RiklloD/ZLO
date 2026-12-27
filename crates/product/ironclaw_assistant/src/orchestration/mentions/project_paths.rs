//! Full paths a person writes into the folder their conversation works in.
//! IronClaw's loop has that folder at `/project` and never sees a full path
//! of this computer: a message that names one is told what it is there.

use std::path::Path;

use ironclaw_host_api::path::PROJECT_ALIAS;

/// Paths told of one message; whoever pastes more has pasted a listing.
const MAX_NAMED: usize = 24;

/// What `text` names in `project` by its full path (or from `home`, by
/// `~/`), as the loop has it, each once and in the text's order.
pub(in crate::orchestration) fn named(
    text: &str,
    project: &Path,
    home: Option<&Path>,
) -> Vec<String> {
    let full = project.to_str().map(str::to_string);
    // Windows takes both separators, and people write both.
    let slashes = full
        .as_ref()
        .filter(|full| cfg!(windows) && full.contains('\\'))
        .map(|full| full.replace('\\', "/"));
    let short = home
        .and_then(|home| project.strip_prefix(home).ok())
        .and_then(Path::to_str)
        .filter(|rest| !rest.is_empty())
        .map(|rest| format!("~/{}", portable(rest)));
    let mut found: Vec<(usize, String)> = Vec::new();
    for spelling in [full, slashes, short].into_iter().flatten() {
        for (at, _) in text.match_indices(&spelling) {
            let before = text[..at].chars().next_back();
            if before.is_some_and(|c| c.is_alphanumeric() || "/._-~".contains(c)) {
                continue; // the end of some longer path
            }
            if let Some(rest) = rest_of(&text[at + spelling.len()..], before) {
                found.push((at, format!("{PROJECT_ALIAS}{}", portable(rest))));
            }
        }
    }
    found.sort_by_key(|(at, _)| *at);
    let mut out: Vec<String> = Vec::new();
    for (_, path) in found {
        if !out.contains(&path) && out.len() < MAX_NAMED {
            out.push(path);
        }
    }
    out
}

/// The rest of a path below the folder it began with. None when the folder's
/// name only begins another's (`garden` in `garden-notes`). A path in quotes
/// or backticks may hold spaces.
fn rest_of(after: &str, before: Option<char>) -> Option<&str> {
    let closing = match before {
        Some(quote @ ('"' | '\'' | '`')) => Some(quote),
        Some('“') => Some('”'),
        Some('„') => Some('“'),
        Some('«') => Some('»'),
        _ => None,
    };
    let quoted = closing.and_then(|closing| {
        let line = after.lines().next()?;
        line.split_once(closing).map(|(inside, _)| inside)
    });
    let rest = quoted.unwrap_or_else(|| {
        let ends = |c: char| c.is_whitespace() || "'\"`<>,;”“»".contains(c);
        let word = after.split(ends).next().unwrap_or_default();
        word.trim_end_matches(['.', ':', '!', '?', ')', ']', '}'])
    });
    let rest = rest.trim_end_matches(std::path::is_separator);
    (rest.is_empty() || rest.starts_with(std::path::is_separator)).then_some(rest)
}

/// A path of this system with `/` between its parts.
fn portable(path: &str) -> String {
    if cfg!(windows) {
        path.replace('\\', "/")
    } else {
        path.to_string()
    }
}

/// What the loop is told of `named`. None of nothing.
pub(super) fn block(named: &[String]) -> Option<String> {
    let (first, more) = named.split_first()?;
    let folder = format!("This conversation works in the folder {PROJECT_ALIAS}.");
    Some(if more.is_empty() {
        format!("{folder} The path in the message above is {first} for your tools.")
    } else {
        format!(
            "{folder} The paths in the message above are, in this order, for your tools: {}",
            named.join(", ")
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_full_path_in_the_folder_is_named_as_the_loop_has_it() {
        let (project, home) = (Path::new("/home/robin/garden"), Path::new("/home/robin"));
        let named = |text: &str| named(text, project, Some(home));
        for (text, paths) in [
            (
                "Mend /home/robin/garden/src/water.py.",
                vec!["/project/src/water.py"],
            ),
            ("See ~/garden/notes.md, please", vec!["/project/notes.md"]),
            ("What is in /home/robin/garden/?", vec!["/project"]),
            (
                "(~/garden/b.md) then `/home/robin/garden/my beds.md` then ~/garden/b.md",
                vec!["/project/b.md", "/project/my beds.md"],
            ),
            (
                "/home/robin/garden-notes/a.md and /mnt/home/robin/garden/a.md",
                vec![],
            ),
            ("/home/robin/other/a.md", vec![]),
            ("nothing", vec![]),
        ] {
            assert_eq!(named(text), paths, "{text}");
        }
        assert_eq!(block(&[]), None);
        // What is said of them is not itself withheld from the loop.
        let told = block(&named("~/garden/a.md and ~/garden/b.md")).unwrap();
        assert!(told.contains("/project/a.md, /project/b.md"), "{told}");
        let seen = ironclaw_safety::redact_model_input_text(&told);
        assert!(!seen.was_modified(), "{seen:?}");
    }
}
