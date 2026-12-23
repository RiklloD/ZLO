//! A table an agent wrote (`.csv`, `.tsv`), as the Markdown the reader sets:
//! rows and columns to be read, not commas. Which mark parts its cells is
//! found from its first line, and columns of numbers stand to the right.

/// What is set of one: more is for the app that calculates.
const ROWS: usize = 300;
const COLS: usize = 24;

/// `text` as a Markdown table, and whether there is more than it holds.
pub(super) fn markdown(text: &str) -> (String, bool) {
    let text = text.trim_start_matches('\u{feff}');
    let (rows, mut more) = cells(text, mark(text));
    let cols = rows.iter().map(Vec::len).max().unwrap_or(0);
    more |= cols > COLS;
    let cols = cols.min(COLS);
    let Some((head, body)) = rows.split_first().filter(|_| cols > 0) else {
        return (String::new(), false);
    };
    let cell = |row: &[String], n: usize| row.get(n).map(|c| plain(c)).unwrap_or_default();
    let line = |row: &[String]| {
        let cells: Vec<String> = (0..cols).map(|n| cell(row, n)).collect();
        format!("| {} |\n", cells.join(" | "))
    };
    let sides = (0..cols).map(|n| {
        let mut said = body.iter().filter_map(|row| row.get(n));
        let mut said = said.by_ref().filter(|c| !c.trim().is_empty()).peekable();
        let numbers = said.peek().is_some() && said.all(|c| is_number(c));
        if numbers { "---:" } else { "---" }
    });
    let sides = format!("| {} |\n", sides.collect::<Vec<_>>().join(" | "));
    let body: String = body.iter().map(|row| line(row)).collect();
    (format!("{}{sides}{body}", line(head)), more)
}

/// What parts the cells: the mark the first line has most of.
fn mark(text: &str) -> char {
    let first = text.lines().next().unwrap_or_default();
    let count = |mark: &char| first.matches(*mark).count();
    // Of two that are there as often, the first is kept.
    let mut best = ',';
    for mark in ['\t', ';'] {
        if count(&mark) > count(&best) {
            best = mark;
        }
    }
    best
}

/// The cells of its rows, and whether rows were left out. Quoted ones may
/// hold the mark, a line's end, and a quote written twice.
fn cells(text: &str, mark: char) -> (Vec<Vec<String>>, bool) {
    let mut rows: Vec<Vec<String>> = Vec::new();
    let (mut row, mut cell) = (Vec::new(), String::new());
    let mut quoted = false;
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '"' if quoted && chars.peek() == Some(&'"') => {
                chars.next();
                cell.push('"');
            }
            '"' if quoted => quoted = false,
            '"' if cell.trim().is_empty() => {
                cell.clear();
                quoted = true;
            }
            '\r' if !quoted => {}
            '\n' if !quoted => {
                row.push(std::mem::take(&mut cell));
                let done = std::mem::take(&mut row);
                if done.iter().any(|c| !c.trim().is_empty()) {
                    if rows.len() > ROWS {
                        return (rows, true);
                    }
                    rows.push(done);
                }
            }
            c if c == mark && !quoted => row.push(std::mem::take(&mut cell)),
            c => cell.push(c),
        }
    }
    row.push(cell);
    if row.iter().any(|c| !c.trim().is_empty()) {
        if rows.len() > ROWS {
            return (rows, true);
        }
        rows.push(row);
    }
    (rows, false)
}

/// A cell's own words: nothing in them is Markdown, and they are one line.
fn plain(cell: &str) -> String {
    let words = cell.split_whitespace().map(|word| {
        let address = word.starts_with("http://") || word.starts_with("https://");
        let mut out = String::with_capacity(word.len());
        for c in word.chars() {
            // A bracket is left alone: with a stroke before it, it would
            // begin a formula.
            if c == '|' || (!address && "\\`*_~]<>#&$!{}^=:".contains(c)) {
                out.push('\\');
            }
            out.push(c);
        }
        out
    });
    words.collect::<Vec<_>>().join(" ")
}

/// "1,204.50", "-3 %", "€ 12" and "0.4 kg" are numbers; "2025-12-22" and
/// "Bed 4" are not.
fn is_number(cell: &str) -> bool {
    let cell = cell.trim();
    let digits = cell.trim_start_matches(|c: char| "+-\u{2212}€$£ ".contains(c));
    let end = digits
        .find(|c: char| !(c.is_ascii_digit() || ".,'\u{a0}\u{202f}".contains(c)))
        .unwrap_or(digits.len());
    let (number, unit) = digits.split_at(end); // safety: `end` is from `find`
    let unit = unit.trim();
    number.starts_with(|c: char| c.is_ascii_digit())
        && unit.chars().count() <= 3
        && !unit.contains(|c: char| c.is_ascii_digit())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_table_is_rows_and_columns_whatever_parts_its_cells() {
        let want = "| Bed | Lowest |\n| --- | ---: |\n| North, back | -4.5 |\n| 7 a | 3 |\n";
        for text in [
            "Bed,Lowest\n\"North, back\",-4.5\n7 a,3\n",
            "\u{feff}Bed;Lowest\r\n\"North, back\";-4.5\r\n7 a;3",
            "Bed\tLowest\nNorth, back\t-4.5\n\n7 a\t3\n",
        ] {
            assert_eq!(markdown(text), (want.to_string(), false));
        }
        assert_eq!(markdown(""), (String::new(), false));
    }

    #[test]
    fn a_cell_says_what_is_in_it_and_no_more() {
        let quoted = "a,b\n\"She (Ada) said \"\"yes | no\"\"\nthen *left*\",https://a.b/c_d\n";
        let (table, _) = markdown(quoted);
        let row = table.lines().last().unwrap_or_default();
        let words = "She (Ada) said \"yes \\| no\" then \\*left\\*";
        assert_eq!(row, format!("| {words} | https://a.b/c_d |"));
        // A short row is filled up, a long one makes room.
        let (table, _) = markdown("a,b\n1\n1,2,3\n");
        assert!(
            table.lines().all(|l| l.matches('|').count() == 4),
            "{table}"
        );
    }

    #[test]
    fn the_start_of_a_long_one_is_enough() {
        let long: String = (0..2_000).map(|n| format!("{n},x\n")).collect();
        let (table, more) = markdown(&long);
        assert!(more && table.lines().count() == ROWS + 2);
        let exact: String = (0..=ROWS).map(|n| format!("{n},x\n")).collect();
        assert!(!markdown(&exact).1);
        let wide = vec!["1"; 60].join(",");
        assert!(markdown(&wide).1);
    }

    #[test]
    fn numbers_are_told_from_dates_and_names() {
        for yes in [
            "3",
            "1,204.50",
            "-3 %",
            "\u{20ac} 12",
            "0.4 kg",
            "12\u{b0}C",
        ] {
            assert!(is_number(yes), "{yes}");
        }
        for no in ["2025-12-22", "Bed 4", "7 beds in all", "", "-", "4x4"] {
            assert!(!is_number(no), "{no}");
        }
    }
}
