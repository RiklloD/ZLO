//! Structured blocks in a reply, drawn by rune-kit's `notes`: a callout
//! (`> [!note]`, `> [!warning]`), and the fenced `facts`, `compare`, `steps`
//! and `size` blocks. The prose around them stays the reply's own Markdown
//! (`chat::visual::prose`), so this only finds the blocks and hands each
//! one, whole, to the kit. `prompts/visuals.md` (in `ironclaw_host_api`)
//! teaches agents the syntax.

/// The fence tags the kit draws as blocks.
const TAGS: &[&str] = &["facts", "compare", "steps", "size"];

#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Piece {
    /// Markdown, drawn as prose.
    Text(String),
    /// One block as written, fence lines or `>` marks included.
    Block(String),
}

/// A cheap test for whether `text` may hold a block: most replies hold
/// none and skip the line scan.
pub(crate) fn holds(text: &str) -> bool {
    text.contains("[!") || TAGS.iter().any(|tag| text.contains(&format!("```{tag}")))
}

fn fence_tag(line: &str) -> Option<&str> {
    line.trim().strip_prefix("```").map(str::trim)
}

fn callout_start(line: &str) -> bool {
    let trimmed = line.trim_start();
    line.len() - trimmed.len() < 4
        && trimmed
            .strip_prefix('>')
            .is_some_and(|rest| rest.trim_start().starts_with("[!"))
}

/// `text` cut into prose and blocks, in order. A block inside another code
/// fence stays code, and a fence that never closes (a reply still
/// streaming) stays prose until it does.
pub(crate) fn split(text: &str) -> Vec<Piece> {
    let lines: Vec<&str> = text.lines().collect();
    let mut out = Vec::new();
    let mut prose: Vec<&str> = Vec::new();
    let flush = |prose: &mut Vec<&str>, out: &mut Vec<Piece>| {
        let joined = prose.join("\n");
        if !joined.trim().is_empty() {
            out.push(Piece::Text(joined));
        }
        prose.clear();
    };
    let mut i = 0;
    while i < lines.len() {
        let line = lines[i];
        if let Some(tag) = fence_tag(line) {
            // The fence's end: the next bare ``` line.
            let close = lines[i + 1..]
                .iter()
                .position(|l| l.trim() == "```")
                .map(|at| i + 1 + at);
            match close {
                Some(close) if TAGS.contains(&tag) => {
                    flush(&mut prose, &mut out);
                    out.push(Piece::Block(lines[i..=close].join("\n")));
                    i = close + 1;
                }
                // Another language's fence: its lines are code, whatever
                // they look like.
                Some(close) => {
                    prose.extend(&lines[i..=close]);
                    i = close + 1;
                }
                None => {
                    prose.extend(&lines[i..]);
                    i = lines.len();
                }
            }
            continue;
        }
        if callout_start(line) {
            let end = lines[i..]
                .iter()
                .position(|l| !l.trim_start().starts_with('>'))
                .map_or(lines.len(), |at| i + at);
            flush(&mut prose, &mut out);
            out.push(Piece::Block(lines[i..end].join("\n")));
            i = end;
            continue;
        }
        prose.push(line);
        i += 1;
    }
    flush(&mut prose, &mut out);
    out
}

/// The prose of `text`, in order, without its blocks: what the find bar
/// searches (`chat::find`).
pub(crate) fn prose_of(text: &str) -> Vec<String> {
    if !holds(text) {
        return vec![text.to_string()];
    }
    split(text)
        .into_iter()
        .filter_map(|piece| match piece {
            Piece::Text(t) => Some(t),
            Piece::Block(_) => None,
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn blocks_are_cut_out_of_the_prose_around_them() {
        let text = "Done.\n\n> [!warning]\n> The migration is one-way.\n\n```steps\n{built} Schema\n{proposed} Backfill\n```\n\nNext I'll backfill.";
        let pieces = split(text);
        assert_eq!(pieces.len(), 4);
        assert_eq!(pieces[0], Piece::Text("Done.\n".into()));
        assert!(
            matches!(&pieces[1], Piece::Block(b) if b.starts_with("> [!warning]") && b.ends_with("one-way."))
        );
        assert!(
            matches!(&pieces[2], Piece::Block(b) if b.starts_with("```steps") && b.ends_with("```"))
        );
        assert!(matches!(&pieces[3], Piece::Text(t) if t.contains("backfill")));
        assert_eq!(prose_of(text).len(), 2);
    }

    #[test]
    fn a_block_inside_code_or_still_streaming_stays_prose() {
        let in_code = "```md\n> [!note]\n> shown as written\n```";
        assert_eq!(split(in_code), vec![Piece::Text(in_code.into())]);
        let open = "Working:\n\n```steps\n{built} One";
        assert_eq!(split(open), vec![Piece::Text(open.into())]);
        assert!(!holds("a plain reply with `code`"));
    }
}
