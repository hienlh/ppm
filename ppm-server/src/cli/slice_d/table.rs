//! `printTable` of `cli-table.ts` (`b22b8718`): a plain boxed table, one header row, then one line
//! per row. Widths and padding count UTF-16 code units (`String.length`, `padEnd`), so a name with
//! an emoji is one unit wider than `chars().count()` says.

use crate::basic::appearance::utf16_len;
use serde_json::Value;

pub(super) fn format_table(headers: &[&str], rows: &[Vec<String>]) -> Vec<String> {
    let widths: Vec<usize> = headers
        .iter()
        .enumerate()
        .map(|(i, h)| rows.iter().map(|r| r.get(i).map_or(0, |c| utf16_len(c))).fold(utf16_len(h), usize::max))
        .collect();
    let sep = format!("+{}+", widths.iter().map(|w| "-".repeat(w + 2)).collect::<Vec<_>>().join("+"));
    let line = |cells: &[&str]| -> String {
        let padded: Vec<String> = widths
            .iter()
            .enumerate()
            .map(|(i, w)| {
                let cell = cells.get(i).copied().unwrap_or("");
                format!(" {cell}{} ", " ".repeat(w.saturating_sub(utf16_len(cell))))
            })
            .collect();
        format!("|{}|", padded.join("|"))
    };
    let mut out = vec![sep.clone(), line(headers), sep.clone()];
    for row in rows {
        let cells: Vec<&str> = row.iter().map(String::as_str).collect();
        out.push(line(&cells));
    }
    out.push(sep);
    out
}

pub(super) fn print_table(headers: &[&str], rows: &[Vec<String>]) {
    for line in format_table(headers, rows) {
        println!("{line}");
    }
}

/// A table cell from a JSON field: `(cell ?? "")` for a missing or null value, the text itself for
/// a string. (A number or object has no `padEnd`, so `printTable` throws on one; the routes only
/// answer strings in these columns.)
pub(super) fn cell(v: Option<&Value>) -> String {
    match v {
        None | Some(Value::Null) => String::new(),
        Some(Value::String(s)) => s.clone(),
        Some(other) => super::js_value_string(other),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_table_is_boxed_and_pads_by_utf16_units() {
        let rows = vec![vec!["a".to_owned(), "😀".to_owned()], vec!["long name".to_owned(), "x".to_owned()]];
        assert_eq!(
            format_table(&["Name", "Mark"], &rows),
            [
                "+-----------+------+",
                "| Name      | Mark |",
                "+-----------+------+",
                "| a         | 😀   |",
                "| long name | x    |",
                "+-----------+------+",
            ]
        );
    }

    #[test]
    fn a_short_row_is_padded_with_empty_cells() {
        assert_eq!(
            format_table(&["A", "B"], &[vec!["1".to_owned()]]),
            ["+---+---+", "| A | B |", "+---+---+", "| 1 |   |", "+---+---+"]
        );
    }

    #[test]
    fn a_missing_or_null_cell_is_empty() {
        assert_eq!(cell(None), "");
        assert_eq!(cell(Some(&Value::Null)), "");
        assert_eq!(cell(Some(&serde_json::json!("x"))), "x");
    }
}
