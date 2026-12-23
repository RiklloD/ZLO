//! A table file on stage as a table: a CSV or TSV the conversation wrote
//! opens with a header that sorts and columns that resize (rune-kit's
//! virtualised `Table`), not as lines of commas.

use std::cmp::Ordering;

use rune::{Align, El};
use rune_kit::{Cell, Kit, SortDir, Table, TableColumn, TableState};

use super::super::{side, side_total};
use crate::state::State;

/// Rows and columns kept: a stage is for reading a result, not for a
/// warehouse export.
const MAX_ROWS: usize = 20_000;
const MAX_COLS: usize = 60;
/// The narrowest a column draws.
const COLUMN_MIN: f32 = 72.;

/// A parsed table file and how the person has it sorted.
pub(super) struct Sheet {
    /// The scoped path it was read from.
    pub path: String,
    header: Vec<String>,
    rows: Vec<Vec<String>>,
    /// Rows in shown order, as indices into `rows`.
    order: Vec<usize>,
    /// Columns whose every cell reads as a number.
    numeric: Vec<bool>,
    /// The file held more rows than the stage keeps.
    pub cut: bool,
    table: TableState,
}

/// Whether `name` is a file the stage shows as a table.
pub(super) fn is_table(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    lower.ends_with(".csv") || lower.ends_with(".tsv")
}

/// A cell as a number, for sorting and setting right: digits with
/// thousands commas, a sign, a decimal point, a trailing percent.
fn number(cell: &str) -> Option<f64> {
    let cell = cell.trim().trim_end_matches('%');
    if cell.is_empty() {
        return None;
    }
    cell.replace(',', "").parse::<f64>().ok()
}

/// Split delimited text into records: quoted fields may hold the
/// delimiter, line breaks and doubled quotes.
fn records(text: &str, cut: char) -> Vec<Vec<String>> {
    let mut out = Vec::new();
    let mut record = Vec::new();
    let mut field = String::new();
    let mut quoted = false;
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '"' if quoted && chars.peek() == Some(&'"') => {
                field.push('"');
                chars.next();
            }
            '"' if quoted => quoted = false,
            '"' if field.is_empty() => quoted = true,
            c if c == cut && !quoted => record.push(std::mem::take(&mut field)),
            '\r' if !quoted => {}
            '\n' if !quoted => {
                record.push(std::mem::take(&mut field));
                // A blank line is not a record.
                if record.iter().any(|f| !f.is_empty()) {
                    out.push(std::mem::take(&mut record));
                } else {
                    record.clear();
                }
                if out.len() > MAX_ROWS {
                    return out;
                }
            }
            c => field.push(c),
        }
    }
    record.push(field);
    if record.iter().any(|f| !f.is_empty()) {
        out.push(record);
    }
    out
}

impl Sheet {
    /// Parse `text` read from `path`. `None` for a file with no rows.
    pub(super) fn parse(path: &str, text: &str) -> Option<Sheet> {
        let cut = if path.to_ascii_lowercase().ends_with(".tsv") {
            '\t'
        } else {
            ','
        };
        let mut all = records(text, cut);
        if all.is_empty() {
            return None;
        }
        let over = all.len() > MAX_ROWS + 1;
        all.truncate(MAX_ROWS + 1);
        let mut header: Vec<String> = all.remove(0);
        header.truncate(MAX_COLS);
        for (ix, name) in header.iter_mut().enumerate() {
            if name.trim().is_empty() {
                *name = format!("Column {}", ix + 1);
            }
        }
        let numeric = (0..header.len())
            .map(|ix| {
                let mut cells = all
                    .iter()
                    .filter_map(|r| r.get(ix))
                    .filter(|c| !c.is_empty());
                let mut any = false;
                cells.all(|c| {
                    any = true;
                    number(c).is_some()
                }) && any
            })
            .collect();
        Some(Sheet {
            path: path.to_string(),
            order: (0..all.len()).collect(),
            header,
            rows: all,
            numeric,
            cut: over,
            table: TableState::new(),
        })
    }

    pub(super) fn len(&self) -> usize {
        self.rows.len()
    }

    fn cell(&self, row: usize, column: usize) -> &str {
        self.order
            .get(row)
            .and_then(|at| self.rows.get(*at))
            .and_then(|r| r.get(column))
            .map_or("", String::as_str)
    }

    /// Order the rows by `column`: numbers as numbers, text without regard
    /// to case, empty cells last either way.
    fn sort(&mut self, column: usize, dir: SortDir) {
        let numeric = self.numeric.get(column).copied().unwrap_or(false);
        let rows = &self.rows;
        let value = |at: usize| rows[at].get(column).map_or("", String::as_str);
        self.order.sort_by(|a, b| {
            let (x, y) = (value(*a), value(*b));
            match (x.is_empty(), y.is_empty()) {
                (true, true) => return a.cmp(b),
                (true, false) => return Ordering::Greater,
                (false, true) => return Ordering::Less,
                _ => {}
            }
            let by = if numeric {
                number(x).partial_cmp(&number(y)).unwrap_or(Ordering::Equal)
            } else {
                x.to_lowercase().cmp(&y.to_lowercase())
            };
            // The file's own order breaks ties, whichever way it sorts.
            dir.apply(by).then(a.cmp(b))
        });
    }
}

thread_local! {
    /// A table state for the getters when no sheet is open (rune-kit's
    /// getters must return a reference). Its handlers only fire while a
    /// table shows, so it is never touched; the leak is one empty state.
    static SPARE: &'static TableState = Box::leak(Box::new(TableState::new()));
}

fn sheet(s: &State) -> Option<&Sheet> {
    side(s)?.outputs.sheet.as_ref()
}

/// The staged table, filling the stage.
pub(super) fn view(s: &State, k: &Kit, sheet_now: &Sheet, width: f32) -> El {
    let mut table = Table::new(
        |s: &State| match sheet(s) {
            Some(sheet) => &sheet.table,
            None => SPARE.with(|t| *t),
        },
        |s: &mut State| match side_total(s).outputs.sheet.as_mut() {
            Some(sheet) => &mut sheet.table,
            None => Box::leak(Box::new(TableState::new())),
        },
        |s: &State| sheet(s).map_or(0, Sheet::len),
        |s: &State, row| {
            sheet(s)
                .and_then(|sheet| sheet.order.get(row))
                .map_or_else(|| row.to_string(), usize::to_string)
                .into()
        },
    )
    .name("Table")
    .zebra(true)
    // Sideways only when the columns cannot share the stage.
    .scroll_wide(sheet_now.header.len() as f32 * COLUMN_MIN > width);
    for (ix, name) in sheet_now.header.iter().enumerate() {
        let mut column = TableColumn::new(ix.to_string(), name.clone())
            .flex(1.)
            .min(COLUMN_MIN)
            .sortable();
        if sheet_now.numeric.get(ix).copied().unwrap_or(false) {
            column = column.align(Align::End);
        }
        table = table.column(column);
    }
    table
        .cell(|s: &State, row, column| {
            let column = column.parse::<usize>().unwrap_or(0);
            Cell::text(sheet(s).map_or("", |sheet| sheet.cell(row, column)))
        })
        .on_sort(|s: &mut State, column, dir, _| {
            if let (Some(sheet), Ok(column)) = (
                side_total(s).outputs.sheet.as_mut(),
                column.parse::<usize>(),
            ) {
                sheet.sort(column, dir);
            }
        })
        .build(s, k)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quoted_fields_keep_their_commas_breaks_and_quotes() {
        let rows = records(
            "name,note\n\"Lee, A\",\"said \"\"hi\"\"\nthere\"\r\n\nB,\n",
            ',',
        );
        assert_eq!(
            rows,
            [
                vec!["name".to_string(), "note".to_string()],
                vec!["Lee, A".to_string(), "said \"hi\"\nthere".to_string()],
                vec!["B".to_string(), String::new()],
            ]
        );
    }

    #[test]
    fn a_column_of_numbers_sorts_as_numbers_and_empties_stay_last() {
        let mut sheet = Sheet::parse(
            "/workspace/a.csv",
            "week,users,rate\nw3,\"1,200\",61%\nw1,90,\nw2,455,38%\n",
        )
        .expect("a sheet");
        assert_eq!(sheet.numeric, [false, true, true]);
        sheet.sort(1, SortDir::Descending);
        let users: Vec<&str> = (0..sheet.len()).map(|r| sheet.cell(r, 1)).collect();
        assert_eq!(users, ["1,200", "455", "90"]);
        sheet.sort(2, SortDir::Ascending);
        let weeks: Vec<&str> = (0..sheet.len()).map(|r| sheet.cell(r, 0)).collect();
        assert_eq!(weeks, ["w2", "w3", "w1"], "the empty rate comes last");
        sheet.sort(0, SortDir::Ascending);
        let weeks: Vec<&str> = (0..sheet.len()).map(|r| sheet.cell(r, 0)).collect();
        assert_eq!(weeks, ["w1", "w2", "w3"]);
    }

    #[test]
    fn a_tab_file_splits_on_tabs_and_unnamed_columns_get_names() {
        let sheet = Sheet::parse("/workspace/a.tsv", "a\t\n1\tx,y\n").expect("a sheet");
        assert_eq!(sheet.header, ["a", "Column 2"]);
        assert_eq!(sheet.cell(0, 1), "x,y");
        assert!(Sheet::parse("/workspace/a.csv", "\n\n").is_none());
        assert!(is_table("Export.CSV") && !is_table("notes.md"));
    }
}
