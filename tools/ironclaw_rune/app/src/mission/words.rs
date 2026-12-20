//! A result as the map can say it. Agents write results as markdown: a
//! heading, a paragraph, a table, a list. The map has one line beside a
//! node and three under a hovered name, so it says the first thing the
//! result states in plain words and leaves the document to the thread.

/// The most characters a one-line result takes before it ends in "…".
const BRIEF_MAX: usize = 120;
/// The most characters the few lines under a hovered name take.
const GIST_MAX: usize = 220;

/// What a markdown line is to the map.
enum Line<'a> {
    /// Prose, or a list item's words.
    Words(&'a str),
    /// A heading's words: used only when the result states nothing else.
    Heading(&'a str),
    /// A table row, a rule, a code fence, or nothing.
    Skip,
}

fn classify(raw: &str) -> Line<'_> {
    let line = raw.trim();
    if line.is_empty() || line.starts_with("```") || line.starts_with('|') {
        return Line::Skip;
    }
    // A rule or a table's dashes: no letters or digits in it.
    if !line.chars().any(char::is_alphanumeric) {
        return Line::Skip;
    }
    let heading = line.trim_start_matches('#');
    if heading.len() < line.len() && heading.starts_with(' ') {
        return Line::Heading(heading.trim());
    }
    let line = line.trim_start_matches("> ");
    let item = line
        .strip_prefix("- ")
        .or_else(|| line.strip_prefix("* "))
        .or_else(|| line.strip_prefix("+ "))
        .unwrap_or(line);
    Line::Words(item.trim())
}

/// `line` without the marks markdown wraps words in, its spaces collapsed.
fn plain(line: &str) -> String {
    let bare: String = line.chars().filter(|c| !matches!(c, '*' | '`')).collect();
    bare.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// `words` cut to `max` characters at a word's end, "…" after the cut.
fn clip(words: String, max: usize) -> String {
    if words.chars().count() <= max {
        return words;
    }
    let cut: String = words.chars().take(max).collect();
    let end = cut.rfind(' ').filter(|i| *i > max / 2).unwrap_or(cut.len());
    format!("{}…", cut[..end].trim_end_matches([',', ';', ':', '.']))
}

/// The lines of `text` that state something, headings only when nothing
/// else does.
fn stated(text: &str) -> Vec<String> {
    let mut words = Vec::new();
    let mut heading = None;
    for raw in text.lines() {
        match classify(raw) {
            Line::Words(w) => words.push(plain(w)),
            Line::Heading(h) => {
                heading.get_or_insert_with(|| plain(h));
            }
            Line::Skip => {}
        }
    }
    words.retain(|w| !w.is_empty());
    if words.is_empty() {
        words.extend(heading.filter(|h| !h.is_empty()));
    }
    words
}

/// One line of plain words for `text`: the first thing it states.
pub(super) fn brief(text: &str) -> String {
    let first = stated(text).into_iter().next().unwrap_or_default();
    clip(first, BRIEF_MAX)
}

/// A short paragraph of plain words for `text`: what it states, run
/// together, for the lines under a hovered name and a sheet's headline.
pub(super) fn gist(text: &str) -> String {
    clip(stated(text).join(" "), GIST_MAX)
}

#[cfg(test)]
mod tests {
    use super::*;

    const RESULT: &str = "## Zurich flats\n\nThe search ran against **six** portals.\n\n\
        | Listing | Rent |\n|---|---|\n| Wiedikon | 3,480 |\n\n- Two were `new`";

    #[test]
    fn a_result_is_said_in_one_plain_line() {
        assert_eq!(brief(RESULT), "The search ran against six portals.");
        assert_eq!(
            brief("FEDORA_LIVE_OK\n\n(Ran on fedora.)"),
            "FEDORA_LIVE_OK"
        );
        assert_eq!(brief("# Only a heading"), "Only a heading");
        assert_eq!(brief("| a | b |\n|---|---|"), "");
        assert!(!brief(RESULT).contains('\n'));
    }

    #[test]
    fn a_long_line_ends_at_a_word_with_an_ellipsis() {
        let long = "word ".repeat(80);
        let said = brief(&long);
        assert!(said.chars().count() <= BRIEF_MAX + 1);
        assert!(said.ends_with("word…"), "{said}");
    }

    #[test]
    fn the_gist_runs_what_is_stated_together_and_skips_tables() {
        let said = gist(RESULT);
        assert_eq!(said, "The search ran against six portals. Two were new");
        assert!(!said.contains('|'));
    }
}
