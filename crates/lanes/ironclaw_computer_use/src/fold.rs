//! Repeated nested rows in a generic-dialect accessibility tree, folded.
//!
//! Some apps expose one control as a chain of identical elements, each the
//! only child of the last: a mail app's search field is 25 nested
//! `- [N] AXTextField = "Search" (Search) [id=Search Bar actions=[confirm]]`
//! rows, each indented one step deeper. They spend the engine's element
//! budget and the model's context on one field. A chain of three or more
//! directly nested rows that are identical apart from indentation and the
//! `[N]` index keeps its outermost and innermost rows (the innermost keeps
//! its `[N]`, so its element token still works), with one line saying how
//! many were folded between them. Only tree rows (lines that start, after
//! their indentation, with `- [N] `) ever fold: JSON or an app's own text
//! that merely looks nested is left as it is.
//!
//! Pure text; only for engines of the generic dialect (never Open Computer
//! Use's results, whose indexes the host reads).

/// The fewest rows a chain must have to be folded (two kept, at least one
/// folded).
const MIN_CHAIN: usize = 3;

/// One line: its indentation (leading spaces/tabs, in bytes) and, for an
/// accessibility tree row (`- [N] ...`), what makes it the same as another
/// row: the row after its `- [N] ` prefix. Any other line (JSON, an app's own
/// text) has no key and is never folded.
struct Row<'a> {
    indent: usize,
    key: Option<&'a str>,
    line: &'a str,
}

fn row(line: &str) -> Row<'_> {
    let body = line.trim_start_matches([' ', '\t']);
    Row {
        indent: line.len() - body.len(),
        key: tree_row_key(body),
        line,
    }
}

/// What follows `- [digits] ` when `body` starts with exactly that (a tree
/// row as generic engines print it); `None` for anything else.
fn tree_row_key(body: &str) -> Option<&str> {
    let rest = body.strip_prefix("- [")?;
    let digits = rest.bytes().take_while(u8::is_ascii_digit).count();
    // `digits` ASCII digits, then `] `: both ASCII, so char boundaries.
    let key = rest.get(digits..)?.strip_prefix("] ")?;
    (digits > 0 && !key.trim().is_empty()).then_some(key)
}

/// `text` with every chain of identical, directly nested rows folded. Text
/// with no such chain comes back unchanged.
pub(crate) fn fold_nested_rows(text: &str) -> String {
    let lines: Vec<&str> = text.split('\n').collect();
    if lines.len() < MIN_CHAIN {
        return text.to_string();
    }
    let rows: Vec<Row<'_>> = lines.iter().map(|line| row(line)).collect();
    let mut out: Vec<String> = Vec::with_capacity(rows.len());
    let mut folded_any = false;
    let mut at = 0;
    while at < rows.len() {
        let end = chain_end(&rows, at);
        if end - at >= MIN_CHAIN {
            let first = &rows[at];
            let last = &rows[end - 1];
            out.push(first.line.to_string());
            let marker_indent = &first.line[..first.indent]; // safety: ASCII indent, a char boundary
            let folded = end - at - 2;
            let rows = if folded == 1 { "row" } else { "rows" };
            out.push(format!(
                "{marker_indent}  … {folded} identical nested {rows} folded …"
            ));
            out.push(last.line.to_string());
            folded_any = true;
            at = end;
        } else {
            out.push(rows[at].line.to_string());
            at += 1;
        }
    }
    if folded_any {
        out.join("\n")
    } else {
        text.to_string()
    }
}

/// One past the last row of the chain starting at `start`: rows that are
/// each the next line, one level deeper than the row before, and identical
/// to it. A chain whose middle rows have other children (a row after the
/// innermost one that is neither the innermost's own child nor outside the
/// outermost) is not folded, so no row is ever shown under the wrong parent.
fn chain_end(rows: &[Row<'_>], start: usize) -> usize {
    let first = &rows[start];
    if first.key.is_none() {
        return start + 1;
    }
    let mut end = start + 1;
    while end < rows.len() && rows[end].indent > rows[end - 1].indent && rows[end].key == first.key
    {
        end += 1;
    }
    if end - start < MIN_CHAIN {
        return start + 1;
    }
    let innermost = rows[end - 1].indent;
    // The first row after the innermost one's own children.
    let after = rows[end..]
        .iter()
        .find(|row| row.indent <= innermost && !row.line.trim().is_empty());
    match after {
        Some(row) if row.indent > first.indent => start + 1,
        _ => end,
    }
}

#[cfg(test)]
mod tests {
    use super::fold_nested_rows;

    /// Only `- [N] ` tree rows fold: indented JSON (nested arrays whose
    /// lines look alike) and an app's own text never do.
    #[test]
    fn json_and_app_text_with_nested_brackets_are_never_folded() {
        let json = "{\n  \"a\": [\n    [1] [x],\n      [2] [x],\n        [3] [x],\n          [4] [x]\n  ]\n}";
        assert_eq!(fold_nested_rows(json), json);
        let near = "- [1]x AXGroup\n  - [2]x AXGroup\n    - [3]x AXGroup\n      - [4]x AXGroup";
        assert_eq!(fold_nested_rows(near), near, "no space after the index");
        let unnumbered = "- [] AXGroup\n  - [] AXGroup\n    - [] AXGroup";
        assert_eq!(fold_nested_rows(unnumbered), unnumbered);
        let quoted = "* [1] AXGroup\n  * [2] AXGroup\n    * [3] AXGroup";
        assert_eq!(fold_nested_rows(quoted), quoted, "not a `- ` row");
    }

    const SEARCH: &str = "AXTextField = \"Search\" (Search) [id=Search Bar actions=[confirm]]";

    /// A mail app's search field: 25 nested identical rows.
    fn mail_search() -> String {
        let mut lines = vec!["- [0] AXWindow \"Inbox\"".to_string()];
        for depth in 0..25 {
            lines.push(format!(
                "{}- [{}] {SEARCH}",
                "  ".repeat(depth + 1),
                depth + 1
            ));
        }
        lines.push("  - [26] AXButton \"New Email\" [actions=[press]]".to_string());
        lines.join("\n")
    }

    #[test]
    fn a_mail_apps_25_nested_search_rows_fold_to_the_outermost_and_innermost() {
        let folded = fold_nested_rows(&mail_search());
        let lines: Vec<&str> = folded.lines().collect();
        assert_eq!(
            lines,
            [
                "- [0] AXWindow \"Inbox\"",
                &format!("  - [1] {SEARCH}"),
                "    … 23 identical nested rows folded …",
                &format!("{}- [25] {SEARCH}", "  ".repeat(25)),
                "  - [26] AXButton \"New Email\" [actions=[press]]",
            ]
        );
        assert!(folded.contains("[25]"), "the innermost keeps its index");
    }

    #[test]
    fn rows_with_different_labels_are_not_folded() {
        let text = "- [1] AXGroup \"a\"\n  - [2] AXGroup \"b\"\n    - [3] AXGroup \"c\"";
        assert_eq!(fold_nested_rows(text), text);
    }

    #[test]
    fn identical_siblings_are_not_folded() {
        let text = format!("- [1] {SEARCH}\n- [2] {SEARCH}\n- [3] {SEARCH}\n- [4] {SEARCH}");
        assert_eq!(fold_nested_rows(&text), text);
    }

    #[test]
    fn two_nested_rows_are_left_as_they_are() {
        let text = format!("- [1] {SEARCH}\n  - [2] {SEARCH}");
        assert_eq!(fold_nested_rows(&text), text);
    }

    #[test]
    fn a_chain_whose_middle_rows_have_other_children_is_not_folded() {
        let text = format!(
            "- [1] {SEARCH}\n  - [2] {SEARCH}\n    - [3] {SEARCH}\n  - [4] AXButton \"Clear\""
        );
        assert_eq!(fold_nested_rows(&text), text);
    }

    #[test]
    fn the_innermost_rows_own_children_stay_under_it() {
        let text = format!(
            "- [1] {SEARCH}\n  - [2] {SEARCH}\n    - [3] {SEARCH}\n      - [4] AXButton \"Go\"\n- [5] AXButton \"Next\""
        );
        assert_eq!(
            fold_nested_rows(&text),
            format!(
                "- [1] {SEARCH}\n  … 1 identical nested row folded …\n    - [3] {SEARCH}\n      - [4] AXButton \"Go\"\n- [5] AXButton \"Next\""
            )
        );
    }

    #[test]
    fn text_without_rows_is_unchanged() {
        assert_eq!(fold_nested_rows("OK"), "OK");
        assert_eq!(fold_nested_rows(""), "");
        let multi = "line one\nline two\nline three";
        assert_eq!(fold_nested_rows(multi), multi);
    }
}
