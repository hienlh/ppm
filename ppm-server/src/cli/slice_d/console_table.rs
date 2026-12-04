//! `console.table` as Bun 1.3.11 prints it (`jira watch list`, `jira results`): a boxed table, an
//! index column with an empty header, left-aligned cells, one space of padding each side.
//!
//! Widths are what Bun measures: every code point counts on its own (a flag is two letters of one
//! column each, a ZWJ family adds its three faces, a skin-tone modifier is a wide letter), a
//! control, combining, zero-width or format character counts 0, an East Asian wide or emoji
//! presentation character 2, and ANSI colour (CSI) and OSC sequences are not counted. The two
//! range tables below come from asking `Bun.stringWidth` about every code point once; U+20E3 is
//! the one place the table width and `stringWidth` disagree (the table counts it as 0).
//! `table_width_corpus.json` holds strings with the width Bun's own table gave them.
//!
//! Not reproduced: an OSC sequence that is cut short inside a cell (a CSI that is, is: Bun hides the
//! parameters it had), and the line breaking
//! `util.inspect` applies to a long nested value (an object or array cell prints on one line).

use serde_json::Value;

const ZERO: &[(u32, u32)] = &[(0x0, 0x1F), (0x7F, 0x9F), (0xAD, 0xAD), (0x300, 0x36F), (0x600, 0x605), (0x6DD, 0x6DD), (0x70F, 0x70F), (0x8E2, 0x8E2), (0x900, 0x902), (0x93A, 0x93C), (0x93E, 0x94D), (0x951, 0x957), (0x962, 0x963), (0x980, 0x982), (0x9BA, 0x9BC), (0x9BE, 0x9CD), (0x9D1, 0x9D7), (0x9E2, 0x9E3), (0xA00, 0xA02), (0xA3A, 0xA3C), (0xA3E, 0xA4D), (0xA51, 0xA57), (0xA62, 0xA63), (0xA80, 0xA82), (0xABA, 0xABC), (0xABE, 0xACD), (0xAD1, 0xAD7), (0xAE2, 0xAE3), (0xB00, 0xB02), (0xB3A, 0xB3C), (0xB3E, 0xB4D), (0xB51, 0xB57), (0xB62, 0xB63), (0xB80, 0xB82), (0xBBA, 0xBBC), (0xBBE, 0xBCD), (0xBD1, 0xBD7), (0xBE2, 0xBE3), (0xC00, 0xC02), (0xC3A, 0xC3C), (0xC3E, 0xC4D), (0xC51, 0xC57), (0xC62, 0xC63), (0xC80, 0xC82), (0xCBA, 0xCBC), (0xCBE, 0xCCD), (0xCD1, 0xCD7), (0xCE2, 0xCE3), (0xD00, 0xD02), (0xD3A, 0xD3C), (0xD3E, 0xD4D), (0xE31, 0xE31), (0xE34, 0xE3A), (0xE47, 0xE4E), (0xEB1, 0xEB1), (0xEB4, 0xEBC), (0xEC8, 0xECD), (0x1AB0, 0x1AFF), (0x1DC0, 0x1DFF), (0x200B, 0x200F), (0x2060, 0x2064), (0x20D0, 0x20E2), (0x20E4, 0x20FF), (0xFE00, 0xFE0F), (0xFE20, 0xFE2F), (0xFEFF, 0xFEFF), (0xE0000, 0xE007F), (0xE0100, 0xE01EF)];
const WIDE: &[(u32, u32)] = &[(0x1100, 0x115F), (0x20E3, 0x20E3), (0x231A, 0x231B), (0x2329, 0x232A), (0x23E9, 0x23EC), (0x23F0, 0x23F0), (0x23F3, 0x23F3), (0x25FD, 0x25FE), (0x2614, 0x2615), (0x2648, 0x2653), (0x267F, 0x267F), (0x2693, 0x2693), (0x26A1, 0x26A1), (0x26AA, 0x26AB), (0x26BD, 0x26BE), (0x26C4, 0x26C5), (0x26CE, 0x26CE), (0x26D4, 0x26D4), (0x26EA, 0x26EA), (0x26F2, 0x26F3), (0x26F5, 0x26F5), (0x26FA, 0x26FA), (0x26FD, 0x26FD), (0x2705, 0x2705), (0x270A, 0x270B), (0x2728, 0x2728), (0x274C, 0x274C), (0x274E, 0x274E), (0x2753, 0x2755), (0x2757, 0x2757), (0x2795, 0x2797), (0x27B0, 0x27B0), (0x27BF, 0x27BF), (0x2B1B, 0x2B1C), (0x2B50, 0x2B50), (0x2B55, 0x2B55), (0x2E80, 0x2E99), (0x2E9B, 0x2EF3), (0x2F00, 0x2FD5), (0x2FF0, 0x303E), (0x3041, 0x3096), (0x3099, 0x30FF), (0x3105, 0x312F), (0x3131, 0x318E), (0x3190, 0x31E3), (0x31EF, 0x321E), (0x3220, 0x3247), (0x3250, 0x4DBF), (0x4E00, 0xA48C), (0xA490, 0xA4C6), (0xA960, 0xA97C), (0xAC00, 0xD7A3), (0xF900, 0xFAFF), (0xFE10, 0xFE19), (0xFE30, 0xFE52), (0xFE54, 0xFE66), (0xFE68, 0xFE6B), (0xFF01, 0xFF60), (0xFFE0, 0xFFE6), (0x16FE0, 0x16FE4), (0x16FF0, 0x16FF1), (0x17000, 0x187F7), (0x18800, 0x18CD5), (0x18D00, 0x18D08), (0x1AFF0, 0x1AFF3), (0x1AFF5, 0x1AFFB), (0x1AFFD, 0x1AFFE), (0x1B000, 0x1B122), (0x1B132, 0x1B132), (0x1B150, 0x1B152), (0x1B155, 0x1B155), (0x1B164, 0x1B167), (0x1B170, 0x1B2FB), (0x1F004, 0x1F004), (0x1F0CF, 0x1F0CF), (0x1F18E, 0x1F18E), (0x1F191, 0x1F19A), (0x1F200, 0x1F202), (0x1F210, 0x1F23B), (0x1F240, 0x1F248), (0x1F250, 0x1F251), (0x1F260, 0x1F265), (0x1F300, 0x1F320), (0x1F32D, 0x1F335), (0x1F337, 0x1F37C), (0x1F37E, 0x1F393), (0x1F3A0, 0x1F3CA), (0x1F3CF, 0x1F3D3), (0x1F3E0, 0x1F3F0), (0x1F3F4, 0x1F3F4), (0x1F3F8, 0x1F43E), (0x1F440, 0x1F440), (0x1F442, 0x1F4FC), (0x1F4FF, 0x1F53D), (0x1F54B, 0x1F54E), (0x1F550, 0x1F567), (0x1F57A, 0x1F57A), (0x1F595, 0x1F596), (0x1F5A4, 0x1F5A4), (0x1F5FB, 0x1F64F), (0x1F680, 0x1F6C5), (0x1F6CC, 0x1F6CC), (0x1F6D0, 0x1F6D2), (0x1F6D5, 0x1F6D7), (0x1F6DC, 0x1F6DF), (0x1F6EB, 0x1F6EC), (0x1F6F4, 0x1F6FC), (0x1F7E0, 0x1F7EB), (0x1F7F0, 0x1F7F0), (0x1F90C, 0x1F93A), (0x1F93C, 0x1F945), (0x1F947, 0x1F9FF), (0x1FA70, 0x1FA7C), (0x1FA80, 0x1FA88), (0x1FA90, 0x1FABD), (0x1FABF, 0x1FAC5), (0x1FACE, 0x1FADB), (0x1FAE0, 0x1FAE8), (0x1FAF0, 0x1FAF8), (0x20000, 0x2FFFD), (0x30000, 0x3FFFD)];

fn in_ranges(table: &[(u32, u32)], c: u32) -> bool {
    table
        .binary_search_by(|&(from, to)| {
            if c < from {
                std::cmp::Ordering::Greater
            } else if c > to {
                std::cmp::Ordering::Less
            } else {
                std::cmp::Ordering::Equal
            }
        })
        .is_ok()
}

fn char_width(c: char) -> usize {
    let c = u32::from(c);
    if c == 0x20E3 || in_ranges(ZERO, c) {
        0
    } else if in_ranges(WIDE, c) {
        2
    } else {
        1
    }
}

/// The length of the ANSI sequence that starts `rest` (which begins with ESC), or 0 when what
/// follows is not a CSI (`ESC [ params intermediates final?`) or a complete OSC (`ESC ] text BEL|ESC \`).
fn escape_len(rest: &[char]) -> usize {
    match rest.get(1) {
        Some('[') => {
            // Bun takes every parameter and intermediate byte (0x20..=0x3f, so `:` and `<=>` too)
            // and then one final byte (0x40..=0x7e) when there is one: a sequence cut short by
            // something else still hides what it had (measured, see the corpus).
            let mut i = 2;
            while rest.get(i).is_some_and(|c| (' '..='?').contains(c)) {
                i += 1;
            }
            if rest.get(i).is_some_and(|c| ('@'..='~').contains(c)) {
                i += 1;
            }
            i
        }
        Some(']') => {
            let mut i = 2;
            while rest.get(i).is_some_and(|c| !matches!(c, '\u{7}' | '\u{1b}')) {
                i += 1;
            }
            match (rest.get(i), rest.get(i + 1)) {
                (Some('\u{7}'), _) => i + 1,
                (Some('\u{1b}'), Some('\\')) => i + 2,
                _ => 0,
            }
        }
        _ => 0,
    }
}

/// How many columns `text` takes in one of Bun's table cells.
pub(super) fn display_width(text: &str) -> usize {
    let chars: Vec<char> = text.chars().collect();
    let (mut i, mut width) = (0, 0);
    while i < chars.len() {
        if chars[i] == '\u{1b}' {
            let n = escape_len(&chars[i..]);
            if n > 0 {
                i += n;
                continue;
            }
        }
        width += char_width(chars[i]);
        i += 1;
    }
    width
}

/// A table cell: a JSON value, or what a missing property reads as in JavaScript.
pub(super) enum Cell {
    Undefined,
    Json(Value),
}

pub(super) type Row = Vec<(&'static str, Cell)>;

fn inspect_string(s: &str) -> String {
    let quote = if !s.contains('\'') {
        '\''
    } else if !s.contains('"') {
        '"'
    } else if !s.contains('`') {
        '`'
    } else {
        '\''
    };
    let mut out = String::from(quote);
    for c in s.chars() {
        match c {
            '\n' => out.push_str("\\n"),
            '\t' => out.push_str("\\t"),
            '\r' => out.push_str("\\r"),
            '\u{8}' => out.push_str("\\b"),
            '\u{c}' => out.push_str("\\f"),
            '\u{b}' => out.push_str("\\v"),
            '\\' => out.push_str("\\\\"),
            c if c == quote => {
                out.push('\\');
                out.push(c);
            }
            c if u32::from(c) < 0x20 || u32::from(c) == 0x7F => out.push_str(&format!("\\x{:02X}", u32::from(c))),
            c => out.push(c),
        }
    }
    out.push(quote);
    out
}

fn number_text(n: &serde_json::Number) -> String {
    match n.as_f64() {
        Some(f) if f == 0.0 && f.is_sign_negative() => "-0".to_owned(),
        Some(f) => super::js_number_string(f),
        None => n.to_string(),
    }
}

/// `util.inspect` of a value nested in a cell (`depth` counts the levels already opened).
fn inspect(v: &Value, depth: usize) -> String {
    match v {
        Value::Null => "null".to_owned(),
        Value::Bool(b) => b.to_string(),
        Value::Number(n) => number_text(n),
        Value::String(s) => inspect_string(s),
        Value::Array(items) if items.is_empty() => "[]".to_owned(),
        Value::Array(_) if depth > 2 => "[Array]".to_owned(),
        Value::Array(items) => {
            let inner: Vec<String> = items.iter().map(|i| inspect(i, depth + 1)).collect();
            format!("[ {} ]", inner.join(", "))
        }
        Value::Object(map) if map.is_empty() => "{}".to_owned(),
        Value::Object(_) if depth > 2 => "[Object]".to_owned(),
        Value::Object(map) => {
            let inner: Vec<String> = map
                .iter()
                .map(|(k, v)| {
                    let plain = k.chars().next().is_some_and(|c| c.is_ascii_alphabetic() || c == '_' || c == '$')
                        && k.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '$');
                    let key = if plain { k.clone() } else { inspect_string(k) };
                    format!("{key}: {}", inspect(v, depth + 1))
                })
                .collect();
            format!("{{ {} }}", inner.join(", "))
        }
    }
}

fn cell_text(cell: &Cell) -> String {
    match cell {
        Cell::Undefined => "undefined".to_owned(),
        Cell::Json(Value::String(s)) => s.clone(),
        Cell::Json(v) => inspect(v, 0),
    }
}

/// The lines `console.table(rows)` prints for an array of objects: the columns are the keys in the
/// order they are first seen, a row without a key leaves its cell empty.
pub(super) fn format_table(rows: &[Row]) -> Vec<String> {
    let mut columns: Vec<&'static str> = Vec::new();
    for row in rows {
        for (key, _) in row {
            if !columns.contains(key) {
                columns.push(key);
            }
        }
    }
    let index: Vec<String> = (0..rows.len()).map(|i| i.to_string()).collect();
    let mut grid: Vec<Vec<String>> = vec![index];
    for key in &columns {
        grid.push(
            rows.iter()
                .map(|row| row.iter().find(|(k, _)| k == key).map_or_else(String::new, |(_, c)| cell_text(c)))
                .collect(),
        );
    }
    let headers: Vec<&str> = std::iter::once("").chain(columns.iter().copied()).collect();
    let widths: Vec<usize> = grid
        .iter()
        .zip(&headers)
        .map(|(col, h)| col.iter().map(|c| display_width(c)).fold(display_width(h), usize::max))
        .collect();
    let rule = |left: &str, mid: &str, right: &str| {
        let bars: Vec<String> = widths.iter().map(|w| "─".repeat(w + 2)).collect();
        format!("{left}{}{right}", bars.join(mid))
    };
    let line = |cells: Vec<&str>| {
        let padded: Vec<String> = cells
            .iter()
            .zip(&widths)
            .map(|(c, w)| format!(" {c}{} ", " ".repeat(w.saturating_sub(display_width(c)))))
            .collect();
        format!("│{}│", padded.join("│"))
    };
    let mut out = vec![rule("┌", "┬", "┐"), line(headers), rule("├", "┼", "┤")];
    for r in 0..rows.len() {
        out.push(line(grid.iter().map(|col| col[r].as_str()).collect()));
    }
    out.push(rule("└", "┴", "┘"));
    out
}

pub(super) fn print_table(rows: &[Row]) {
    for line in format_table(rows) {
        println!("{line}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn row(cells: Vec<(&'static str, Value)>) -> Row {
        cells.into_iter().map(|(k, v)| (k, Cell::Json(v))).collect()
    }

    #[test]
    fn widths_match_what_bun_measured() {
        let corpus: Vec<(String, usize)> = serde_json::from_str(include_str!("table_width_corpus.json")).unwrap();
        assert!(corpus.len() > 300);
        for (text, want) in corpus {
            assert_eq!(display_width(&text), want, "for {text:?}");
        }
    }

    #[test]
    fn a_watcher_table_is_what_bun_prints() {
        // Captured from Bun 1.3.11: console.table of two watchers (a quote, wide and emoji text).
        let rows = vec![
            row(vec![
                ("id", json!(1)), ("config", json!(2)), ("name", json!("a 'q' b")), ("jql", json!("project = X")),
                ("mode", json!("debug")), ("intervalMs", json!(120000)), ("enabled", json!(true)),
            ]),
            row(vec![
                ("id", json!(22)), ("config", json!(2)), ("name", json!("é😀日本")), ("jql", json!("")),
                ("mode", json!("notify")), ("intervalMs", json!(5)), ("enabled", json!(false)),
            ]),
        ];
        assert_eq!(
            format_table(&rows).join("\n"),
            "┌───┬────┬────────┬─────────┬─────────────┬────────┬────────────┬─────────┐\n\
             │   │ id │ config │ name    │ jql         │ mode   │ intervalMs │ enabled │\n\
             ├───┼────┼────────┼─────────┼─────────────┼────────┼────────────┼─────────┤\n\
             │ 0 │ 1  │ 2      │ a 'q' b │ project = X │ debug  │ 120000     │ true    │\n\
             │ 1 │ 22 │ 2      │ é😀日本 │             │ notify │ 5          │ false   │\n\
             └───┴────┴────────┴─────────┴─────────────┴────────┴────────────┴─────────┘"
        );
    }

    #[test]
    fn a_colon_separated_colour_sequence_takes_no_columns() {
        // Captured from Bun 1.3.11: a watcher named with a truecolor SGR (`38:2:r:g:b`) and a reset.
        let rows = vec![row(vec![
            ("id", json!(1)), ("config", json!(2)), ("name", json!("\u{1b}[38:2:1:2:3mX\u{1b}[0m")), ("jql", json!("p")),
            ("mode", json!("notify")), ("intervalMs", json!(5)), ("enabled", json!(true)),
        ])];
        assert_eq!(
            format_table(&rows).join("\n"),
            "┌───┬────┬────────┬──────┬─────┬────────┬────────────┬─────────┐\n\
             │   │ id │ config │ name │ jql │ mode   │ intervalMs │ enabled │\n\
             ├───┼────┼────────┼──────┼─────┼────────┼────────────┼─────────┤\n\
             │ 0 │ 1  │ 2      │ \u{1b}[38:2:1:2:3mX\u{1b}[0m    │ p   │ notify │ 5          │ true    │\n\
             └───┴────┴────────┴──────┴─────┴────────┴────────────┴─────────┘"
        );
    }

    #[test]
    fn null_and_undefined_print_as_javascript_names_them() {
        let rows: Vec<Row> = vec![
            vec![("id", Cell::Json(json!(1))), ("summary", Cell::Json(json!("x".repeat(50)))), ("source", Cell::Json(Value::Null))],
            vec![("id", Cell::Json(json!(2))), ("summary", Cell::Undefined), ("source", Cell::Json(json!("manual")))],
        ];
        let lines = format_table(&rows);
        assert_eq!(lines[3], format!("│ 0 │ 1  │ {} │ null   │", "x".repeat(50)));
        assert_eq!(lines[4], format!("│ 1 │ 2  │ undefined{} │ manual │", " ".repeat(41)));
    }

    #[test]
    fn a_missing_key_is_an_empty_cell_and_numbers_print_like_javascript() {
        let rows = vec![
            row(vec![("a", json!(-0.0)), ("b", json!(1e21))]),
            row(vec![("b", json!(1.5))]),
        ];
        assert_eq!(
            format_table(&rows).join("\n"),
            "┌───┬────┬───────┐\n│   │ a  │ b     │\n├───┼────┼───────┤\n│ 0 │ -0 │ 1e+21 │\n│ 1 │    │ 1.5   │\n└───┴────┴───────┘"
        );
    }

    #[test]
    fn nested_values_print_the_way_inspect_shows_them() {
        assert_eq!(inspect(&json!({"x": 1, "y": "it's", "z": [1, 2], "k-1": null}), 0), "{ x: 1, y: \"it's\", z: [ 1, 2 ], 'k-1': null }");
        assert_eq!(inspect(&json!([]), 0), "[]");
        assert_eq!(inspect(&json!({"a": {"b": {"c": {"d": 1}}}}), 0), "{ a: { b: { c: [Object] } } }");
    }
}
