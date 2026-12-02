//! Literal-prefix pre-filter for [`crate::LeakDetector`].
//!
//! Most leak patterns begin with a fixed literal (`sk-`, `gsk_`, `-----BEGIN`).
//! One Aho-Corasick pass finds which of those literals occur, so only the
//! regexes that can possibly match run; patterns without a usable literal
//! always run. Everything that depends only on the pattern set is computed
//! once at construction, never per scan.

use aho_corasick::AhoCorasick;

/// Selects the candidate patterns worth running for a given input.
#[derive(Clone)]
pub(crate) struct LeakPrefilter {
    matcher: Option<AhoCorasick>,
    /// Per matcher pattern: every pattern index whose prefix overlaps it —
    /// a short prefix shadowing a longer one (`sk-` vs `sk-ant-api`) or one
    /// prefix shared by several patterns (`-----BEGIN` for PEM and SSH).
    overlapping: Vec<Vec<usize>>,
    /// Pattern indices with no literal prefix; always scanned.
    unprefixed: Vec<usize>,
}

impl LeakPrefilter {
    pub(crate) fn new<'a>(regexes: impl ExactSizeIterator<Item = &'a str>) -> Self {
        let pattern_count = regexes.len();
        let prefixes: Vec<(String, usize)> = regexes
            .enumerate()
            .filter_map(|(idx, regex)| extract_literal_prefix(regex).map(|prefix| (prefix, idx)))
            .collect();
        let matcher = if prefixes.is_empty() {
            None
        } else {
            AhoCorasick::builder()
                .ascii_case_insensitive(false)
                .build(prefixes.iter().map(|(prefix, _)| prefix.as_str()))
                .ok()
        };
        let overlapping = prefixes
            .iter()
            .map(|(found, _)| {
                let mut group = Vec::new();
                for (other, idx) in &prefixes {
                    if (other.starts_with(found.as_str()) || found.starts_with(other.as_str()))
                        && !group.contains(idx)
                    {
                        group.push(*idx);
                    }
                }
                group
            })
            .collect();
        let unprefixed = (0..pattern_count)
            .filter(|idx| !prefixes.iter().any(|(_, i)| i == idx))
            .collect();
        Self {
            matcher,
            overlapping,
            unprefixed,
        }
    }

    /// Pattern indices to run against `content`, each at most once. Without
    /// a matcher (no prefixes, or it failed to build) every pattern runs.
    pub(crate) fn candidates(&self, content: &str, pattern_count: usize) -> Vec<usize> {
        let Some(matcher) = self.matcher.as_ref() else {
            return (0..pattern_count).collect();
        };
        let mut indices = Vec::new();
        let mut seen = vec![false; pattern_count];
        let found = matcher
            .find_iter(content)
            .filter_map(|mat| self.overlapping.get(mat.pattern().as_usize()))
            .flatten();
        for &idx in found.chain(&self.unprefixed) {
            if let Some(slot) = seen.get_mut(idx)
                && !*slot
            {
                *slot = true;
                indices.push(idx);
            }
        }
        indices
    }
}

/// Extract a literal prefix (at least 3 bytes) from a regex pattern.
///
/// A leading word boundary is zero-width: the literal after it is still a
/// required substring, so it feeds the pre-filter while the regex itself keeps
/// enforcing the boundary.
pub(crate) fn extract_literal_prefix(pattern: &str) -> Option<String> {
    let pattern = pattern.strip_prefix(r"\b").unwrap_or(pattern);
    let prefix: String = pattern
        .chars()
        .take_while(|ch| {
            !matches!(
                ch,
                '[' | '(' | '.' | '*' | '+' | '?' | '{' | '|' | '^' | '$' | '\\'
            )
        })
        .collect();
    (prefix.len() >= 3).then_some(prefix)
}

#[cfg(test)]
mod tests {
    use super::{LeakPrefilter, extract_literal_prefix};
    use crate::LeakDetector;

    #[test]
    fn word_boundary_anchored_patterns_use_the_prefilter_and_still_match() {
        assert_eq!(
            extract_literal_prefix(r"\bgsk_[A-Za-z0-9]{30,}").as_deref(),
            Some("gsk_")
        );
        assert_eq!(extract_literal_prefix(r"\b\d{8,12}:AA"), None);
        assert_eq!(extract_literal_prefix(r"(?i)secret"), None);

        let prefilter = LeakPrefilter::new([r"\bgsk_\w+", r"\bsk-or-v1-\w+", r"\d+"].into_iter());
        assert_eq!(prefilter.unprefixed, vec![2]);
        assert_eq!(prefilter.candidates("nothing here", 3), vec![2]);
        assert_eq!(prefilter.candidates("x gsk_abc", 3), vec![0, 2]);

        let detector = LeakDetector::new();
        assert!(
            !detector
                .scan(&format!("key gsk_{}", "A".repeat(40)))
                .matches
                .is_empty()
        );
        assert!(
            !detector
                .scan(&format!("key sk-or-v1-{}", "a".repeat(48)))
                .matches
                .is_empty()
        );
        // The boundary is still enforced by the regex itself.
        assert!(
            detector
                .scan(&format!("xgsk_{}", "A".repeat(40)))
                .matches
                .iter()
                .all(|found| found.pattern_name != "groq_api_key")
        );
    }

    #[test]
    fn overlapping_and_duplicate_prefixes_select_every_sharing_pattern() {
        let prefilter = LeakPrefilter::new(
            [
                r"sk-\w+",
                r"sk-ant-api\w+",
                r"-----BEGIN [A]",
                r"-----BEGIN [B]",
            ]
            .into_iter(),
        );
        assert_eq!(prefilter.candidates("sk-ant-api03", 4), vec![0, 1]);
        assert_eq!(prefilter.candidates("-----BEGIN B", 4), vec![2, 3]);
    }
}
