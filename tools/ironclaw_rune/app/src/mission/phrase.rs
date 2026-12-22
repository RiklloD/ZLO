//! Setting words: how wide a line of Nova's type comes out, the width that
//! breaks it well, and what a refusal is in plain words.

use rune::TextStyle;
use zlo_client::ClientError;
use zlo_client::mission::AttentionItem;

/// Host Grotesk's advances in hundredths of an em, from space to `~`. Every
/// weight shares them (the static instances keep one set of widths).
const ADVANCE: [u8; 95] = [
    31, 28, 35, 80, 65, 86, 71, 20, 38, 38, 46, 59, 22, 49, 22, 47, 65, 65, 65, 65, 65, 65, 65, 65,
    65, 65, 22, 22, 59, 59, 59, 50, 89, 67, 60, 70, 68, 54, 52, 73, 68, 23, 40, 63, 52, 86, 69, 76,
    59, 79, 64, 61, 59, 63, 71, 101, 64, 64, 54, 38, 47, 38, 59, 67, 40, 56, 60, 55, 60, 56, 33,
    62, 57, 21, 21, 53, 21, 90, 57, 58, 60, 60, 38, 50, 36, 54, 55, 81, 57, 59, 46, 38, 23, 38, 59,
];

/// How wide `words` come out on one line set in `font`. Near enough to break lines by; Rune measures the real
/// ones when it draws.
pub(super) fn width(words: &str, font: &TextStyle) -> f32 {
    words
        .chars()
        .map(|c| {
            let em = (c as usize)
                .checked_sub(32)
                .and_then(|i| ADVANCE.get(i))
                // Accents are as wide as their letter, near enough; what is
                // not Latin (CJK, emoji) is about square.
                .map_or(if (c as u32) < 0x2000 { 58. } else { 100. }, |a| {
                    f32::from(*a)
                });
            em * font.size / 100. + font.tracking
        })
        .sum()
}

/// How many lines `words` take in `measure` points.
pub(super) fn lines(words: &str, font: &TextStyle, measure: f32) -> usize {
    let space = width(" ", font);
    words
        .split('\n')
        .map(|line| {
            let (mut n, mut at) = (1usize, 0f32);
            for word in line.split(' ') {
                let w = width(word, font);
                let next = if at > 0. { at + space + w } else { w };
                if next > measure && at > 0. {
                    n += 1;
                    at = w;
                } else {
                    at = next;
                }
                // A word longer than the line breaks inside itself.
                if at > measure {
                    n += (at / measure) as usize;
                    at %= measure;
                }
            }
            n
        })
        .sum()
}

/// The width that sets `words` in as few lines as `measure` allows with the
/// lines about equally long, so none ends on a word alone. Rune wraps
/// greedily and has no balanced wrapping, so the width does it.
pub(super) fn balanced(words: &str, font: &TextStyle, measure: f32) -> f32 {
    let n = lines(words, font, measure);
    if n == 1 {
        return measure;
    }
    let (mut low, mut high) = (measure / n as f32 * 0.8, measure);
    while high - low > 4. {
        let mid = (low + high) / 2.;
        if lines(words, font, mid) <= n {
            high = mid;
        } else {
            low = mid;
        }
    }
    // A little over: the real widths are a hair off these.
    (high * 1.025).min(measure)
}

/// Why something did not go through, as Nova says it: no codes, no field
/// names, no "HTTP".
pub(super) fn refusal(e: &ClientError) -> String {
    let words = match e {
        ClientError::Network(_) => "ZLO's engine isn't answering.",
        ClientError::NoToken(_) => "ZLO's engine is still starting.",
        // These are written for people already.
        ClientError::Refused { message, .. } => return sentence(message),
        ClientError::Config(_) | ClientError::Decode(_) => {
            "ZLO's engine and this app don't understand each other. One of them needs an update."
        }
        ClientError::Api { status, .. } => match status {
            401 | 403 => {
                "ZLO's engine no longer accepts this app. Connect to it again in Settings."
            }
            404 | 410 => "That isn't there any more.",
            409 => "Something else already settled that.",
            429 => "Too much at once. It needs a moment.",
            400..=499 => "ZLO's engine turned it down.",
            _ => "ZLO's engine ran into a problem.",
        },
    };
    words.to_string()
}

/// Why the garden itself could not be read.
pub(super) fn unreadable(e: &ClientError) -> String {
    match e {
        ClientError::Api { status: 404, .. } => {
            "The engine running here is older than Mission Control. It needs an update.".into()
        }
        e => refusal(e),
    }
}

/// Whether trying the same thing again could go better.
pub(super) fn worth_retrying(e: &ClientError) -> bool {
    !matches!(
        e,
        ClientError::Api {
            status: 401 | 403 | 404 | 409 | 410,
            ..
        } | ClientError::Refused { .. }
    )
}

/// An error the chat already turned to text ("Missing field (x) (HTTP
/// 400)"), in plain words. What was written for a person stays as it is.
pub(super) fn plain(error: &str) -> String {
    if error.contains("(HTTP ") {
        return if error.contains("(HTTP 5") {
            "ZLO's engine ran into a problem.".into()
        } else if error.contains("(HTTP 429") {
            "Too much at once. It needs a moment.".into()
        } else {
            "ZLO's engine turned it down.".into()
        };
    }
    if error.starts_with("cannot reach") {
        return "ZLO's engine isn't answering.".into();
    }
    if error.starts_with("unexpected response") {
        return "ZLO's engine and this app don't understand each other. One of them needs an update."
            .into();
    }
    sentence(error)
}

/// Whether an answer stopped because no AI account could give it: what is to
/// be done about it is on Settings > Providers.
pub(super) fn no_account(error: &str) -> bool {
    use ironclaw_host_api::failure::summary::reborn_failure_summary_for_category as says;
    ["model_not_configured", "model_credentials_unavailable"]
        .iter()
        .any(|category| error.contains(says(Some(category))))
        // What ZLO of before 2026-12-22 says.
        || error.contains("no model is configured")
        || error.contains("credentials or provider")
}

/// Why an answer of Nova's stopped. The engine writes these for a thread
/// with a model picker; Nova has none.
pub(super) fn stopped(error: &str) -> String {
    if no_account(error) {
        return "I can't answer yet: no AI account that works for me is signed in on this computer."
            .into();
    }
    let why = error
        .strip_prefix("Run failed")
        .map_or(error, |rest| rest.trim_start_matches([':', ' ']));
    if why.is_empty() {
        return "My answer stopped before it was done.".into();
    }
    plain(why)
}

/// `words` as a sentence: it starts with a capital and ends with a stop.
fn sentence(words: &str) -> String {
    let mut out = capital(words.trim());
    if out.is_empty() {
        return "That didn't go through.".into();
    }
    if !out.ends_with(['.', '!', '?', '…']) {
        out.push('.');
    }
    out
}

/// `words` with a capital first letter.
pub(super) fn capital(words: &str) -> String {
    let mut chars = words.chars();
    chars
        .next()
        .map(|first| first.to_uppercase().chain(chars).collect())
        .unwrap_or_default()
}

/// What `n` approvals like `first` ask together: "Run these three
/// commands?".
pub(super) fn all_of(first: &AttentionItem, n: usize) -> String {
    let n = count(n);
    let Some(ask) = &first.approval else {
        let tool = first.tool_name.as_deref().unwrap_or("this");
        return format!("Allow {tool} {n} times?");
    };
    let one = ask.question.trim_end_matches('?');
    match one.split_once(" this ") {
        Some((verb, "address")) => format!("{verb} these {n} addresses?"),
        Some((verb, thing)) => format!("{verb} these {n} {thing}s?"),
        None => format!("{one} {n} times?"),
    }
}

/// A small number as a word: "two results", not "2 results".
pub(super) fn count(n: usize) -> String {
    const WORDS: [&str; 10] = [
        "no", "one", "two", "three", "four", "five", "six", "seven", "eight", "nine",
    ];
    WORDS
        .get(n)
        .map_or_else(|| n.to_string(), |w| (*w).to_string())
}
