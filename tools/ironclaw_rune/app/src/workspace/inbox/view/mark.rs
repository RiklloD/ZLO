//! The profile badge, ported from t3code's project icon (`ProjectMonogram`
//! and its favicon fallback chain): the folder's own logo when it has one
//! (`workspace::profile_icons`), else two letters in a monospace face on a
//! 14 % wash of their colour, the colour one of Tailwind's 18 named hues
//! chosen from the name (the -600 shade on light, -400 on dark).

use rune::{Color, El, SurfaceFit, TextStyle, el, row, text};
use unicode_normalization::UnicodeNormalization;

use zlo_client::inbox::InboxRow;
use zlo_client::session_import::ImportedApp;

use crate::design::Palette;
use crate::state::State;

/// The badge's side (t3code's `size-4`, scaled 1.3x), also the slot rows reserve for it.
pub(in crate::workspace) const MARK_SIZE: f32 = 21.;
/// A logo draws a little smaller (t3code's `size-3.5`).
const LOGO_SIZE: f32 = 18.;

/// Tailwind v4's 18 named colours in t3code's order, as OKLCH
/// (lightness, chroma, hue°): the -600 shade, then the -400.
/// OKLCH: lightness (0–1), chroma, hue in degrees.
type Oklch = (f32, f32, f32);

const COLORS: [(Oklch, Oklch); 18] = [
    ((0.446, 0.030, 256.802), (0.707, 0.022, 261.325)), // gray
    ((0.577, 0.245, 27.325), (0.704, 0.191, 22.216)),   // red
    ((0.646, 0.222, 41.116), (0.750, 0.183, 55.934)),   // orange
    ((0.666, 0.179, 58.318), (0.828, 0.189, 84.429)),   // amber
    ((0.681, 0.162, 75.834), (0.852, 0.199, 91.936)),   // yellow
    ((0.648, 0.200, 131.684), (0.841, 0.238, 128.850)), // lime
    ((0.627, 0.194, 149.214), (0.792, 0.209, 151.711)), // green
    ((0.596, 0.145, 163.225), (0.765, 0.177, 163.223)), // emerald
    ((0.600, 0.118, 184.704), (0.777, 0.152, 181.912)), // teal
    ((0.609, 0.126, 221.723), (0.789, 0.154, 211.530)), // cyan
    ((0.588, 0.158, 241.966), (0.746, 0.160, 232.661)), // sky
    ((0.546, 0.245, 262.881), (0.707, 0.165, 254.624)), // blue
    ((0.511, 0.262, 276.966), (0.673, 0.182, 276.935)), // indigo
    ((0.541, 0.281, 293.009), (0.702, 0.183, 293.541)), // violet
    ((0.558, 0.288, 302.321), (0.714, 0.203, 305.504)), // purple
    ((0.591, 0.293, 322.896), (0.740, 0.238, 322.160)), // fuchsia
    ((0.592, 0.249, 0.584), (0.718, 0.202, 349.761)),   // pink
    ((0.586, 0.253, 17.585), (0.712, 0.194, 13.428)),   // rose
];

/// The badge for `profile_id` on `computer`: its logo, or its letters.
pub(in crate::workspace) fn profile_mark(
    s: &State,
    computer: &str,
    profile_id: &str,
    name: &str,
) -> El {
    mark(s, computer, profile_id, name, MARK_SIZE)
}

/// The same badge, `size` large, for a profile of the computer in use: one
/// profile looks the same wherever it is listed.
pub(crate) fn profile_badge(s: &State, profile_id: &str, name: &str, size: f32) -> El {
    mark(s, &s.onboarding.computer.key(), profile_id, name, size)
}

fn mark(s: &State, computer: &str, profile_id: &str, name: &str, size: f32) -> El {
    let logo = size * LOGO_SIZE / MARK_SIZE;
    match crate::workspace::profile_icons::image(s, computer, profile_id) {
        Some(image) => el().size(size, size).center().a11y_hidden().child(
            el().size(logo, logo)
                .clip_rounded(logo * 0.25)
                .pixels_fit(image.pixels(), SurfaceFit::Fit),
        ),
        None => monogram(&s.palette, name, size),
    }
}

/// A row's badge: an imported session shows the app it ran in (T3 Code's
/// icon, else its agent's logo: Claude, OpenAI for Codex), so it reads
/// apart from the threads started here, which show their profile's.
pub(in crate::workspace) fn row_mark(s: &State, computer: &str, row: &InboxRow, name: &str) -> El {
    match imported_logo(row) {
        Some(id) => el()
            .size(MARK_SIZE, MARK_SIZE)
            .center()
            .a11y_hidden()
            .child(crate::design::brands::provider_logo(s, &[id], LOGO_SIZE)),
        None => profile_mark(s, computer, &row.profile_id, name),
    }
}

/// The logo id for an imported row: the app, when it has an icon of its
/// own, else the source (the agent).
pub(in crate::workspace) fn imported_logo(row: &InboxRow) -> Option<&str> {
    let source = row.imported.as_deref()?;
    Some(match row.imported_app {
        Some(ImportedApp::T3Code) => "t3code",
        _ => source,
    })
}

/// "Imported from T3 Code", "Imported from Claude Code in a terminal", ...
pub(in crate::workspace) fn imported_label(row: &InboxRow) -> Option<String> {
    let source = row.imported.as_deref()?;
    let agent = match source {
        "claude_code" => "Claude Code",
        "codex" => "Codex",
        other => other,
    };
    let from = match row.imported_app {
        Some(ImportedApp::T3Code) => "T3 Code".to_string(),
        Some(ImportedApp::Terminal) => format!("{agent} in a terminal"),
        Some(ImportedApp::Desktop) if source == "claude_code" => "the Claude app".into(),
        Some(ImportedApp::Desktop) => format!("the {agent} app"),
        Some(ImportedApp::Editor) => format!("{agent} in an editor"),
        Some(ImportedApp::Sdk) => format!("an app built on {agent}"),
        Some(ImportedApp::Unknown) | None => agent.to_string(),
    };
    Some(format!("Imported from {from}"))
}

/// t3code's monogram: the letters in their colour on a 14 % wash of it,
/// corners at a quarter of the side.
fn monogram(p: &Palette, name: &str, size: f32) -> El {
    let color = profile_color(p, name);
    row()
        .size(size, size)
        .radius(size * 0.25)
        .fill(color.alpha(0.14))
        .center()
        .a11y_hidden()
        .child(
            text(profile_initials(name))
                // t3code's 8.25 px letters are stretched to 12 of the 16 px;
                // Rune draws glyphs unstretched, so a size whose two
                // monospace advances span about the same width.
                .font(TextStyle::new(12.5 * size / MARK_SIZE, 700.).mono())
                .color(color),
        )
}

/// A profile's colour from its name (t3code's `d`): the name, NFKC,
/// trimmed and lowercased (or "project"), hashed over its code points as
/// `h = (h * 31 + c) % 18`.
pub(in crate::workspace) fn profile_color(p: &Palette, name: &str) -> Color {
    let ((dl, dc, dh), (ll, lc, lh)) = COLORS[color_index(name)];
    let (l, c, h) = if p.light { (dl, dc, dh) } else { (ll, lc, lh) };
    let h = h.to_radians();
    Color::from_oklab([l, c * h.cos(), c * h.sin(), 1.])
}

/// The colour a profile's name picks, as its hue in radians and how much
/// of it there is (0 for the one grey, 1 for the rest): what Mission
/// Control's planets are glazed with.
pub(crate) fn profile_hue(name: &str) -> (f32, f32) {
    let index = color_index(name);
    let (_, (_, _, hue)) = COLORS[index];
    (hue.to_radians(), if index == 0 { 0. } else { 1. })
}

fn color_index(name: &str) -> usize {
    let key = name.nfkc().collect::<String>().trim().to_lowercase();
    let key = if key.is_empty() {
        "project".into()
    } else {
        key
    };
    let n = COLORS.len() as u32;
    key.chars().fold(0u32, |h, c| (h * 31 + c as u32) % n) as usize
}

/// Two letters for a profile (t3code's `l`): the first letter of the
/// first word, then the first digit after it in that word, else the last
/// word's first letter, else the first word's last letter ("Web2" → "W2",
/// "Business analytics" → "BA", "Luft" → "LT"); one Han, kana or Hangul
/// character stands alone; no letters at all → "PR".
pub(in crate::workspace) fn profile_initials(name: &str) -> String {
    let normalized: String = name.nfkc().collect();
    let words: Vec<Vec<char>> = normalized
        .trim()
        .split(|c: char| !(c.is_alphabetic() || c.is_numeric()))
        .filter(|w| !w.is_empty())
        .map(|w| w.chars().collect())
        .collect();
    let Some(first) = words.first() else {
        return "PR".into();
    };
    let lead = first[0];
    if is_cjk(lead) {
        return lead.to_string();
    }
    let second = first[1..]
        .iter()
        .copied()
        .find(|c| c.is_numeric())
        .or_else(|| match words.last() {
            Some(last) if words.len() > 1 => last.first().copied(),
            _ => first.last().copied(),
        })
        .unwrap_or(lead);
    format!("{lead}{second}")
        .to_uppercase()
        .chars()
        .take(2)
        .collect()
}

/// Han, Hiragana, Katakana or Hangul (t3code's script test on the first
/// character).
fn is_cjk(c: char) -> bool {
    matches!(c as u32,
        0x2E80..=0x2FDF      // CJK and Kangxi radicals
        | 0x3005..=0x3007    // 々 〆 〇
        | 0x3021..=0x3029    // Hangzhou numerals
        | 0x3038..=0x303B
        | 0x3040..=0x30FF    // Hiragana, Katakana
        | 0x3130..=0x318F    // Hangul compatibility jamo
        | 0x31F0..=0x31FF    // Katakana phonetic extensions
        | 0x3400..=0x4DBF    // CJK extension A
        | 0x4E00..=0x9FFF    // CJK unified
        | 0xA960..=0xA97F    // Hangul jamo extended A
        | 0xAC00..=0xD7FF    // Hangul syllables, jamo extended B
        | 0xF900..=0xFAFF    // CJK compatibility
        | 0xFF66..=0xFF9F    // halfwidth Katakana
        | 0xFFA0..=0xFFDC    // halfwidth Hangul
        | 0x1100..=0x11FF    // Hangul jamo
        | 0x1B000..=0x1B16F  // kana supplement / extended
        | 0x20000..=0x3134F  // CJK extensions B–G
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn letters_follow_t3codes_rule() {
        assert_eq!(profile_initials("Business analytics"), "BA");
        assert_eq!(profile_initials("IronClaw Builder"), "IB");
        assert_eq!(profile_initials("Luft"), "LT");
        assert_eq!(profile_initials("Default"), "DT");
        assert_eq!(profile_initials("Web2 auto-battler"), "W2");
        assert_eq!(profile_initials("Avallon Case Study"), "AS");
        assert_eq!(profile_initials("x"), "XX");
        assert_eq!(profile_initials("  —  "), "PR");
        assert_eq!(profile_initials("東京 project"), "東");
        assert_eq!(profile_initials("ｗｅｂ"), "WB", "NFKC folds fullwidth");
    }

    #[test]
    fn colour_hashes_the_trimmed_lowercased_name() {
        // t3code: h = (h*31 + codepoint) % 18 over "luft".
        let expect = "luft".chars().fold(0u32, |h, c| (h * 31 + c as u32) % 18) as usize;
        assert_eq!(color_index("  Luft "), expect);
        assert_eq!(color_index("LUFT"), expect);
        let project = "project"
            .chars()
            .fold(0u32, |h, c| (h * 31 + c as u32) % 18) as usize;
        assert_eq!(color_index("   "), project);
    }

    #[test]
    fn imported_rows_name_and_show_their_app() {
        let mut row = crate::workspace::fixtures::row(
            "t1",
            "T",
            "default",
            zlo_client::inbox::InboxState::Settled,
            5,
        );
        assert_eq!((imported_logo(&row), imported_label(&row)), (None, None));
        row.imported = Some("claude_code".into());
        assert_eq!(imported_logo(&row), Some("claude_code"));
        assert_eq!(
            imported_label(&row).as_deref(),
            Some("Imported from Claude Code")
        );
        row.imported_app = Some(ImportedApp::T3Code);
        assert_eq!(imported_logo(&row), Some("t3code"));
        assert_eq!(
            imported_label(&row).as_deref(),
            Some("Imported from T3 Code")
        );
        row.imported = Some("codex".into());
        row.imported_app = Some(ImportedApp::Desktop);
        assert_eq!(imported_logo(&row), Some("codex"));
        assert_eq!(
            imported_label(&row).as_deref(),
            Some("Imported from the Codex app")
        );
    }
}
