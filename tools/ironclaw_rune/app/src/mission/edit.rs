//! What an agent wants to do to a file, shown to whoever has to allow it:
//! the lines that go, stepped back, and the lines that come, in ink.

use rune::{El, col, el, row, text};

use super::{optics, phrase};
use crate::state::State;

/// Lines shown in the garden, where the question stands under the planets.
pub const FEW: usize = 7;
/// And in a low window.
pub const FEWER: usize = 4;
/// On a page of its own.
pub const MANY: usize = 16;

const PAD: f32 = 9.;
const TAB: &str = "    ";

#[derive(Debug, PartialEq)]
struct Line<'a> {
    comes: bool,
    words: &'a str,
}

/// The first `most` lines of `change`, and how many more there are.
fn lines(change: &str, most: usize) -> (Vec<Line<'_>>, usize) {
    let mut more = 0;
    let mut all = Vec::new();
    for line in change.lines() {
        let words = line.strip_prefix(['+', '-']);
        match words {
            Some(words) => all.push(Line {
                comes: line.starts_with('+'),
                words: words.strip_prefix(' ').unwrap_or(words),
            }),
            // The engine's own "and 11 more lines".
            None => {
                let count = line.split(' ').nth(1).unwrap_or_default();
                more += count.parse().unwrap_or(1);
            }
        }
    }
    // How deep it all stands says nothing here.
    let deep = |x: &Line| x.words.len() - x.words.trim_start_matches([' ', '\t']).len();
    let told = all.iter().filter(|x| !x.words.trim().is_empty());
    let depth = told.map(deep).min().unwrap_or_default();
    for line in &mut all {
        line.words = line.words.get(depth..).unwrap_or_default();
    }
    // One line more is better shown than counted.
    if all.len() + more.min(1) > most {
        more += all.len().saturating_sub(most - 1);
        all.truncate(most - 1);
    }
    (all, more)
}

fn font() -> rune::TextStyle {
    optics::small().mono()
}

fn said(words: &str, ink: rune::Color) -> El {
    // An empty line keeps its height.
    let words = match words {
        "" => " ".to_string(),
        words => words.replace('\t', TAB),
    };
    text(words).font(font()).color(ink)
}

/// How tall [`view`] stands in the garden, where each line is one.
pub fn height(change: &str, most: usize) -> f32 {
    let (all, more) = lines(change, most);
    (all.len() + usize::from(more > 0)) as f32 * font().line_height + 2. * PAD
}

/// `change` on a slip of its own, at most `width` wide.
pub fn view(s: &State, change: &str, width: f32, most: usize) -> El {
    let p = &s.palette;
    let (all, more) = lines(change, most);
    // As wide as its longest line: the code face sets every letter 0.6 em
    // wide.
    let longest = all
        .iter()
        .map(|x| x.words.replace('\t', TAB).chars().count());
    let letters = longest.max().unwrap_or_default().max(24) as f32;
    let set = letters * (font().size * 0.6 + font().tracking) + 9. + 9. + 28. + 4.;
    let each = all.into_iter().map(|line| {
        let (mark, ink) = if line.comes {
            ("+", p.text)
        } else {
            ("\u{2212}", p.text_faint)
        };
        row()
            .w_full()
            .gap(9.)
            .child(text(mark).font(font()).color(p.text_faint).nowrap())
            .child(el().grow(1.).min_w(0.).child(if most > FEW {
                // Where there is room, all of it is read.
                said(line.words, ink).w_full().wrap_anywhere().max_lines(4)
            } else {
                said(line.words, ink).truncate()
            }))
    });
    let rest = match more {
        0 => None,
        1 => Some("and one more line".to_string()),
        n => Some(format!("and {} more lines", phrase::count(n))),
    };
    col()
        .w(set.min(width))
        .px(14.)
        .py(PAD)
        .radius(11.)
        .fill(optics::wash(p))
        .role("group")
        .label("What would change")
        .children(each)
        .children(rest.map(|words| {
            // Under the words, not under the signs before them.
            text(words)
                .font(optics::small().lh(font().line_height))
                .color(p.text_muted)
                .ml(16.)
        }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_change_shows_what_there_is_room_for_and_counts_the_rest() {
        let (all, more) = lines("- old\n+ new\n+ ", 7);
        let said: Vec<_> = all.iter().map(|x| (x.comes, x.words)).collect();
        assert_eq!(said, [(false, "old"), (true, "new"), (true, "")]);
        assert_eq!(more, 0);
        let long = "+ a\n".repeat(40) + "and 11 more lines";
        let (all, more) = lines(&long, 7);
        assert_eq!((all.len(), more), (6, 45));
        assert_eq!(height(&long, 7), height(&"+ a\n".repeat(7), 7));
        let seven = "+ a\n".repeat(7);
        let (all, more) = lines(&seven, 7);
        assert_eq!((all.len(), more), (7, 0), "exactly as many as fit");
        assert_eq!(lines("+ a\nand one more line", 7).1, 1);
        // Shared depth goes, the shape stays.
        let (all, _) = lines("-     if wet:\n+ \n+         return 0", 7);
        let words: Vec<_> = all.iter().map(|x| x.words).collect();
        assert_eq!(words, ["if wet:", "", "    return 0"]);
    }
}
