//! How an environment label is matched when an agent names a linked
//! computer by label.

use ironclaw_product_contracts::peer::PeerLinkSummary;

use crate::error::OrchestratorError;

type Result<T> = std::result::Result<T, OrchestratorError>;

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

/// Find the link named by `raw`: id first, then exact label, then unique
/// normalized label. Refuses ambiguous normalized matches.
pub(crate) fn resolve_in_links(links: &[PeerLinkSummary], raw: &str) -> Result<PeerLinkSummary> {
    if let Some(exact) = links
        .iter()
        .find(|l| l.environment_id == raw)
        .or_else(|| links.iter().find(|l| l.label == raw))
    {
        return Ok(exact.clone());
    }
    let wanted = label_key(raw);
    let matches: Vec<&PeerLinkSummary> = links
        .iter()
        .filter(|l| label_key(&l.label) == wanted)
        .collect();
    match matches.as_slice() {
        [one] => Ok((*one).clone()),
        many if many.len() > 1 => {
            let choices: Vec<String> = many
                .iter()
                .map(|l| format!("{} ({})", l.label, l.environment_id))
                .collect();
            Err(OrchestratorError::request(
                "ambiguous_environment",
                format!(
                    "Multiple linked environments match {raw:?}: {}. Pass the environment id.",
                    choices.join(", ")
                ),
            ))
        }
        _ => {
            let names: Vec<&str> = links.iter().map(|l| l.label.as_str()).collect();
            Err(OrchestratorError::request(
                "not_linked",
                if names.is_empty() {
                    format!(
                        "No linked environment named {raw:?}. Ask the person to link it \
                         (t3_environment_link)."
                    )
                } else {
                    format!(
                        "No linked environment named {raw:?}. Linked: {}. Or ask the person \
                         to link it (t3_environment_link).",
                        names.join(", ")
                    )
                },
            ))
        }
    }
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
