//! How an environment label is matched when an agent names a linked
//! computer by label.

/// A label as matched: lowercase, whitespace trimmed and collapsed, and
/// typographic quotes and dashes folded to ASCII, so `Lorik's MacBook Pro`
/// names the computer labelled `Lorik’s MacBook Pro`.
pub(crate) fn label_key(label: &str) -> String {
    let folded: String = label
        .chars()
        .map(|c| match c {
            '\u{2018}' | '\u{2019}' | '\u{2032}' => '\'',
            '\u{201C}' | '\u{201D}' => '"',
            '\u{2013}' | '\u{2014}' => '-',
            other => other,
        })
        .collect();
    folded
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}

#[cfg(test)]
mod tests {
    #[test]
    fn labels_match_across_case_spacing_quotes_and_dashes() {
        let stored = super::label_key("Lorik\u{2019}s MacBook Pro");
        assert_eq!(super::label_key("Lorik's MacBook Pro"), stored);
        assert_eq!(super::label_key("lorik's macbook pro"), stored);
        assert_eq!(super::label_key("  Lorik's   MacBook\tPro "), stored);
        assert_eq!(
            super::label_key("Build \u{2014} Box \u{201C}one\u{201D}"),
            super::label_key("build - box \"one\"")
        );
        assert_ne!(super::label_key("Lorik's MacBook Air"), stored);
    }
}
