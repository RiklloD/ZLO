//! What changed in a file the agent rewrote: a line diff between the text
//! the stage showed before and the text it shows now. Only for files seen
//! twice in one session (the gateway keeps no history), which is when the
//! question "what did it just change?" comes up.

/// Longest texts compared line by line: past this the table is too large,
/// and the whole file counts as rewritten.
const MAX_CELLS: usize = 4_000_000;
/// Unchanged lines kept around a change.
const CONTEXT: usize = 2;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Op {
    Same,
    Added,
    Removed,
}

/// One row of the diff as drawn.
#[derive(Clone, PartialEq, Eq, Debug)]
pub(super) enum Row {
    Line(Op, String),
    /// Unchanged lines left out between two changes.
    Skipped(usize),
}

/// Every line of `new` and every line dropped from `old`, in reading order.
fn lines<'a>(old: &'a str, new: &'a str) -> Vec<(Op, &'a str)> {
    let (a, b): (Vec<&str>, Vec<&str>) = (old.lines().collect(), new.lines().collect());
    // The same start and end need no table.
    let head = a.iter().zip(&b).take_while(|(x, y)| x == y).count();
    let tail = a[head..]
        .iter()
        .rev()
        .zip(b[head..].iter().rev())
        .take_while(|(x, y)| x == y)
        .count();
    let (am, bm) = (&a[head..a.len() - tail], &b[head..b.len() - tail]);
    let mut out: Vec<(Op, &str)> = a[..head].iter().map(|l| (Op::Same, *l)).collect();
    if am.len().saturating_mul(bm.len()) > MAX_CELLS {
        out.extend(am.iter().map(|l| (Op::Removed, *l)));
        out.extend(bm.iter().map(|l| (Op::Added, *l)));
    } else {
        // Longest common subsequence, filled from the end so the walk
        // below reads forward.
        let width = bm.len() + 1;
        let mut table = vec![0u32; (am.len() + 1) * width];
        for i in (0..am.len()).rev() {
            for j in (0..bm.len()).rev() {
                table[i * width + j] = if am[i] == bm[j] {
                    table[(i + 1) * width + j + 1] + 1
                } else {
                    table[(i + 1) * width + j].max(table[i * width + j + 1])
                };
            }
        }
        let (mut i, mut j) = (0, 0);
        while i < am.len() && j < bm.len() {
            if am[i] == bm[j] {
                out.push((Op::Same, am[i]));
                i += 1;
                j += 1;
            } else if table[(i + 1) * width + j] >= table[i * width + j + 1] {
                out.push((Op::Removed, am[i]));
                i += 1;
            } else {
                out.push((Op::Added, bm[j]));
                j += 1;
            }
        }
        out.extend(am[i..].iter().map(|l| (Op::Removed, *l)));
        out.extend(bm[j..].iter().map(|l| (Op::Added, *l)));
    }
    out.extend(a[a.len() - tail..].iter().map(|l| (Op::Same, *l)));
    out
}

/// Lines added and removed between `old` and `new`.
pub(super) fn count(old: &str, new: &str) -> (usize, usize) {
    lines(old, new)
        .iter()
        .fold((0, 0), |(added, removed), (op, _)| match op {
            Op::Added => (added + 1, removed),
            Op::Removed => (added, removed + 1),
            Op::Same => (added, removed),
        })
}

/// The diff as drawn: the changes with a little of what surrounds them,
/// long unchanged stretches folded to a count.
pub(super) fn rows(old: &str, new: &str) -> Vec<Row> {
    let all = lines(old, new);
    // An unchanged line shows when a change is within reach of it.
    let changed: Vec<usize> = all
        .iter()
        .enumerate()
        .filter(|(_, (op, _))| *op != Op::Same)
        .map(|(ix, _)| ix)
        .collect();
    let near = |ix: usize| {
        let at = changed.partition_point(|c| *c < ix);
        changed.get(at).is_some_and(|c| c - ix <= CONTEXT)
            || at
                .checked_sub(1)
                .and_then(|before| changed.get(before))
                .is_some_and(|c| ix - c <= CONTEXT)
    };
    let mut out = Vec::new();
    let mut skipped = 0;
    for (ix, (op, text)) in all.iter().enumerate() {
        if *op == Op::Same && !near(ix) {
            skipped += 1;
            continue;
        }
        if skipped > 0 {
            out.push(Row::Skipped(skipped));
            skipped = 0;
        }
        out.push(Row::Line(*op, (*text).to_string()));
    }
    if skipped > 0 {
        out.push(Row::Skipped(skipped));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_rewrite_counts_its_added_and_removed_lines() {
        let old = "# Report\n\nSign-ups rose 12%.\n\n## Next\nShip it.\n";
        let new = "# Report\n\nSign-ups rose 18%.\nChurn fell.\n\n## Next\nShip it.\n";
        assert_eq!(count(old, new), (2, 1));
        assert_eq!(count(old, old), (0, 0));
        assert_eq!(count("", "a\nb\n"), (2, 0));
    }

    #[test]
    fn the_diff_shows_changes_in_place_and_folds_the_rest() {
        let old: String = (1..=20).map(|n| format!("line {n}\n")).collect();
        let new = old.replace("line 10\n", "line ten\n");
        let rows = rows(&old, &new);
        assert_eq!(
            rows,
            [
                Row::Skipped(7),
                Row::Line(Op::Same, "line 8".into()),
                Row::Line(Op::Same, "line 9".into()),
                Row::Line(Op::Removed, "line 10".into()),
                Row::Line(Op::Added, "line ten".into()),
                Row::Line(Op::Same, "line 11".into()),
                Row::Line(Op::Same, "line 12".into()),
                Row::Skipped(8),
            ]
        );
    }

    #[test]
    fn two_far_changes_fold_what_lies_between() {
        let old: String = (1..=30).map(|n| format!("l{n}\n")).collect();
        let new = old.replace("l2\n", "L2\n").replace("l25\n", "");
        let rows = rows(&old, &new);
        assert!(rows.contains(&Row::Line(Op::Added, "L2".into())));
        assert!(rows.contains(&Row::Line(Op::Removed, "l25".into())));
        assert!(
            rows.iter().any(|r| matches!(r, Row::Skipped(n) if *n > 10)),
            "the unchanged middle is folded: {rows:?}"
        );
    }
}
