use super::*;
use super::{workbook_look as look, workbook_numfmt as numfmt};
use calamine::{DataRef, Reader, Xlsx};
use look::{Kind, ViewStyle};
use std::{
    fs::File,
    io::{Read, Seek},
    path::Path as FsPath,
};

pub(super) fn routes() -> Router<Server> {
    Router::new()
        .route("/api/project/{name}/files/xlsx-sheet", get(project))
        .route("/api/fs/xlsx-sheet", get(system_sheet))
}
fn invalid() -> Failure {
    bad("Not a valid .xlsx file.")
}
fn damaged() -> Failure {
    bad("This workbook is damaged.")
}
fn large(msg: &str) -> Failure {
    Failure(StatusCode::PAYLOAD_TOO_LARGE, msg.to_owned())
}
fn date_text(date: &calamine::ExcelDateTime, format: &str) -> String {
    use std::sync::LazyLock;
    static LITERALS: LazyLock<regex::Regex> =
        LazyLock::new(|| regex::Regex::new(r#""[^"]*"|[\\_*].|am/pm|a/p"#).unwrap());
    static BRACKETS: LazyLock<regex::Regex> =
        LazyLock::new(|| regex::Regex::new(r"\[[^\]]*\]").unwrap());
    let lower = format.to_ascii_lowercase();
    let unquoted = LITERALS.replace_all(&lower, "");
    let rest = BRACKETS.replace_all(&unquoted, "");
    let seconds = (date.as_f64() * 86400.0).round() as i64;
    if unquoted.contains("[h]") || unquoted.contains("[hh]") {
        let hours = seconds / 3600;
        return if rest.contains('s') {
            format!("{hours}:{:02}:{:02}", seconds / 60 % 60, seconds % 60)
        } else {
            format!("{hours}:{:02}", seconds / 60 % 60)
        };
    }
    if unquoted.contains("[m]") || unquoted.contains("[mm]") {
        return if rest.contains('s') {
            format!("{}:{:02}", seconds / 60, seconds % 60)
        } else {
            (seconds / 60).to_string()
        };
    }
    if unquoted.contains("[s]") || unquoted.contains("[ss]") {
        return seconds.to_string();
    }
    let Some(time) = date.as_datetime() else {
        return date.as_f64().to_string();
    };
    let clock = format!(
        "{:02}:{:02}:{:02}",
        seconds / 3600 % 24,
        seconds / 60 % 60,
        seconds % 60
    );
    match (rest.contains(['y', 'd']), rest.contains(['h', 's'])) {
        (true, true) => format!("{} {clock}", time.date()),
        (false, true) => clock,
        _ => time.date().to_string(),
    }
}
fn render(mut file: File, q: &Params) -> Reply {
    if file.metadata().map_err(|_| damaged())?.len() > 50 * 1024 * 1024 {
        return Err(large("File too large to preview."));
    }
    let sheet = q
        .get("sheet")
        .filter(|s| !s.is_empty())
        .map(|s| s.trim().parse::<f64>().unwrap_or(f64::NAN))
        .unwrap_or(0.);
    if !sheet.is_finite() || sheet < 0. || sheet.fract() != 0. {
        return Err(bad("Invalid sheet."));
    }
    let sheet = sheet as usize;
    let mut magic = [0; 4];
    let count = file.read(&mut magic).map_err(|_| damaged())?;
    if magic == [0xd0, 0xcf, 0x11, 0xe0] {
        return Err(bad(
            "This workbook is password-protected or in the legacy .xls format.",
        ));
    }
    if count < 2 || &magic[..2] != b"PK" {
        return Err(invalid());
    }
    file.rewind().map_err(|_| damaged())?;
    let mut archive = zip::ZipArchive::new(&mut file).map_err(|_| invalid())?;
    if archive.len() > 5000 {
        return Err(large("Workbook has too many parts."));
    }
    let mut expanded = 0u64;
    for n in 0..archive.len() {
        expanded = expanded.saturating_add(archive.by_index_raw(n).map_err(|_| damaged())?.size());
        if expanded > 200 * 1024 * 1024 {
            return Err(large("Workbook too large to preview."));
        }
    }
    drop(archive);
    // A second handle on the same file for the layout pass, which reads parts calamine does not expose.
    let layout_file = file.try_clone().map_err(|_| damaged())?;
    file.rewind().map_err(|_| damaged())?;
    let mut book = Xlsx::new(file).map_err(|_| invalid())?;
    let sheets = book.sheet_names();
    let chosen = sheets
        .get(sheet)
        .cloned()
        .ok_or_else(|| Failure(StatusCode::NOT_FOUND, "Sheet not found.".into()))?;
    let merges = book.merge_cells_by_sheet_name(&chosen).unwrap_or_default();
    let mut reader = book.worksheet_cells_reader(&chosen).map_err(|_| damaged())?;
    let palette = reader.styles().to_vec();
    let base_size = look::base_font_size(&palette);
    let mut looks = Looks::default();
    let mut rows: Vec<Vec<Option<String>>> = Vec::new();
    // Parallel to `rows`, filled only where a cell has a style or its format changes its text.
    let mut cell_styles: Vec<Vec<u32>> = Vec::new();
    let mut display: Vec<Vec<Option<String>>> = Vec::new();
    let mut styled_empty: Vec<(usize, usize, usize)> = Vec::new();
    let mut occupied = 0usize;
    let mut truncated_rows = false;
    let mut truncated_columns = false;
    while let Some((cell, style_id)) = reader.next_cell_with_style_id().map_err(|_| damaged())? {
        let (row, col) = cell.get_position();
        let (row, col) = (row as usize, col as usize);
        let style = palette.get(style_id);
        let format = style
            .and_then(|style| style.number_format.as_ref())
            .map_or("", |f| f.format_code.as_str());
        let (value, kind, shown) = match cell.get_value() {
            DataRef::Empty => {
                if style_id > 0 && styled_empty.len() < 500_000 {
                    styled_empty.push((row, col, style_id));
                }
                continue;
            }
            DataRef::Bool(b) => (if *b { "TRUE" } else { "FALSE" }.into(), Kind::Centered, None),
            DataRef::Float(n) => (numfmt::general(*n), Kind::Number, numfmt::format_number(*n, format)),
            DataRef::DateTime(d) => (date_text(d, format), Kind::Number, None),
            DataRef::String(x) | DataRef::DateTimeIso(x) | DataRef::DurationIso(x) => (x.clone(), Kind::Text, None),
            DataRef::SharedString(x) => (x.to_string(), Kind::Text, None),
            DataRef::Int(x) => (x.to_string(), Kind::Number, numfmt::format_number(*x as f64, format)),
            DataRef::Error(x) => (x.to_string(), Kind::Centered, None),
        };
        if col >= 200 {
            truncated_columns = true;
            continue;
        }
        let old = rows.get(row).map_or(0, Vec::len);
        let cost = row.saturating_sub(rows.len()) + (col + 1).saturating_sub(old);
        if occupied + cost > 500_000 {
            rows.truncate(row);
            cell_styles.truncate(row);
            display.truncate(row);
            truncated_rows = true;
            break;
        }
        occupied += cost;
        if rows.len() <= row {
            rows.resize_with(row + 1, Vec::new);
        }
        if rows[row].len() <= col {
            rows[row].resize(col + 1, None);
        }
        rows[row][col] = Some(value);
        let id = looks.id(style_id, style, kind, shown.as_ref().and_then(|s| s.color), base_size);
        if id != 0 {
            put(&mut cell_styles, row, col, id, 0);
        }
        if let Some(shown) = shown {
            put(&mut display, row, col, Some(shown.text), None);
        }
    }
    drop(reader);
    let columns = rows.iter().map(Vec::len).max().unwrap_or(0);
    let layout = zip::ZipArchive::new(layout_file)
        .ok()
        .and_then(|mut zip| {
            let part = look::sheet_part(&mut zip, &chosen)?;
            let part = zip.by_name(&part).ok()?;
            Some(look::read_layout(part, rows.len()))
        })
        .unwrap_or_else(|| look::Layout { gridlines: true, ..Default::default() });
    for &(row, col, style_id) in styled_empty.iter().chain(&layout.styled_empty) {
        let holds_value = rows.get(row).and_then(|r| r.get(col)).is_some_and(Option::is_some);
        if row < rows.len() && col < columns && !holds_value {
            let id = looks.id(style_id, palette.get(style_id), Kind::Empty, None, base_size);
            if id != 0 {
                put(&mut cell_styles, row, col, id, 0);
            }
        }
    }
    let merges: Vec<[usize; 4]> = merges
        .iter()
        .filter_map(|d| {
            let (r0, c0) = (d.start.0 as usize, d.start.1 as usize);
            if r0 >= rows.len() || c0 >= columns {
                return None;
            }
            let (r1, c1) = ((d.end.0 as usize).min(rows.len() - 1), (d.end.1 as usize).min(columns - 1));
            (r1 >= r0 && c1 >= c0 && (r1, c1) != (r0, c0)).then_some([r0, c0, r1, c1])
        })
        .take(10_000)
        .collect();
    let col_widths: Vec<Option<u32>> = (0..columns)
        .map(|c| layout.cols.iter().rev().find(|(a, b, _)| (*a..=*b).contains(&c)).map(|x| x.2))
        .collect();
    let row_heights: serde_json::Map<String, Value> =
        layout.rows.iter().filter(|(r, _)| *r < rows.len()).map(|(r, px)| (r.to_string(), json!(px))).collect();
    let cell_styles: Vec<Value> =
        cell_styles.into_iter().map(|r| if r.iter().all(|s| *s == 0) { Value::Null } else { json!(r) }).collect();
    let display: Vec<Value> =
        display.into_iter().map(|r| if r.iter().all(Option::is_none) { Value::Null } else { json!(r) }).collect();
    Ok(api::ok(json!({
        "sheets":sheets,"sheet":sheet,"rows":rows,"columns":columns,"truncatedRows":truncated_rows,"truncatedColumns":truncated_columns,
        "display":display,"styles":looks.styles,"cellStyles":cell_styles,"baseFontSize":base_size,
        "colWidths":col_widths,"defaultColWidth":layout.default_col_px.unwrap_or(64),
        "rowHeights":row_heights,"defaultRowHeight":layout.default_row_px.unwrap_or(20),
        "merges":merges,"gridlines":layout.gridlines,
    })))
}

/// Sets `grid[row][col]`, growing the row (and the grid) with `blank` as needed.
fn put<T: Clone>(grid: &mut Vec<Vec<T>>, row: usize, col: usize, value: T, blank: T) {
    if grid.len() <= row {
        grid.resize_with(row + 1, Vec::new);
    }
    if grid[row].len() <= col {
        grid[row].resize(col + 1, blank);
    }
    grid[row][col] = value;
}

/// The distinct styles a sheet's cells are drawn with; id 0 is the empty style.
struct Looks {
    styles: Vec<ViewStyle>,
    ids: HashMap<ViewStyle, u32>,
    seen: HashMap<(usize, Kind, Option<&'static str>), u32>,
}

impl Default for Looks {
    fn default() -> Self {
        Self { styles: vec![ViewStyle::default()], ids: HashMap::from([(ViewStyle::default(), 0)]), seen: HashMap::new() }
    }
}

impl Looks {
    fn id(&mut self, style_id: usize, style: Option<&calamine::Style>, kind: Kind, color: Option<&'static str>, base: f64) -> u32 {
        if let Some(id) = self.seen.get(&(style_id, kind, color)) {
            return *id;
        }
        let view = look::view_style(style, kind, color, base);
        let next = self.styles.len() as u32;
        let id = *self.ids.entry(view.clone()).or_insert(next);
        if id == next {
            self.styles.push(view);
        }
        self.seen.insert((style_id, kind, color), id);
        id
    }
}
async fn project(
    State(s): State<Server>,
    Path(name): Path<String>,
    Query(q): Query<Params>,
) -> Reply {
    let input = q
        .get("path")
        .filter(|s| !s.is_empty())
        .cloned()
        .ok_or_else(|| bad("Missing query parameter: path"))?;
    in_project(s, name, input.clone(), move |root, _| {
        let file = root.file(&input).map_err(|e| {
            if e.0 == StatusCode::NOT_FOUND {
                Failure(e.0, "File not found".into())
            } else {
                e
            }
        })?;
        render(file, &q)
    })
    .await
}
async fn system_sheet(State(s): State<Server>, Query(q): Query<Params>) -> Reply {
    let input = q
        .get("path")
        .filter(|s| !s.is_empty())
        .cloned()
        .ok_or_else(|| bad("path is required"))?;
    system::with_path(s, input, move |root, path: &FsPath| {
        render(root.file(&path.to_string_lossy())?, &q)
    })
    .await
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn sheet(n: usize) -> Value {
        let mut file = tempfile::tempfile().unwrap();
        file.write_all(include_bytes!("../../../tests/fixtures/styled-workbook.xlsx")).unwrap();
        file.rewind().unwrap();
        let q = Params::from([("sheet".to_owned(), n.to_string())]);
        render(file, &q).unwrap().0["data"].clone()
    }

    fn style_of(data: &Value, row: usize, col: usize) -> Value {
        let id = data["cellStyles"][row][col].as_u64().unwrap_or(0) as usize;
        data["styles"][id].clone()
    }

    #[test]
    fn values_stay_as_they_were_and_formats_add_the_text_excel_shows() {
        let d = sheet(0);
        assert_eq!(d["sheets"], json!(["Invoices & totals", "Notes"]));
        assert_eq!(d["rows"][2][3], "1234.5", "the plain value is unchanged");
        assert_eq!(d["display"][2][3], "£1,234.50");
        assert_eq!(d["rows"][2][1], "2026-08-05");
        assert_eq!(d["display"][2][5], "5.0%");
        assert_eq!(d["display"][2][7], "$1,567.82");
        assert_eq!(d["display"][3][4], "(12.35)");
        assert_eq!(style_of(&d, 3, 4)["color"], "#FF0000");
        assert!(d["display"][6][6].as_str().unwrap().starts_with("-€"));
        assert_eq!(d["display"][14][3], "12,887.70");
        assert_eq!(d["display"][2][0], Value::Null, "text has no display text");
        assert_eq!(d["display"][0], Value::Null);
    }

    #[test]
    fn styles_layout_and_merges() {
        let d = sheet(0);
        let header = style_of(&d, 1, 0);
        assert_eq!(header["fill"], "#1F4E79");
        assert_eq!(header["color"], "#FFFFFF");
        assert_eq!(header["bold"], true);
        assert_eq!(header["align"], "center");
        assert_eq!(header["valign"], "center");
        assert_eq!(header["wrap"], true);
        assert_eq!(header["borderTop"], "1px solid #BFBFBF");
        assert_eq!(style_of(&d, 0, 0)["fontSize"], 16.0);
        assert_eq!(style_of(&d, 2, 3)["align"], "right", "numbers align right under General");
        assert_eq!(style_of(&d, 2, 1)["align"], "right", "so do dates");
        assert_eq!(style_of(&d, 2, 0), json!({}), "plain text has the empty style");
        let total = style_of(&d, 14, 3);
        assert_eq!(total["bold"], true);
        assert_eq!(total["borderTop"], "2px solid #000000");
        assert_eq!(total["borderBottom"], "3px double #000000");
        assert_eq!(style_of(&d, 14, 4)["fill"], "#FFF2CC", "an empty cell keeps its fill");
        let note = style_of(&d, 16, 2);
        assert_eq!((note["italic"].clone(), note["valign"].clone(), note["wrap"].clone()), (json!(true), json!("top"), json!(true)));
        assert_eq!(d["colWidths"][0], 89);
        assert_eq!(d["colWidths"][2], 196);
        assert_eq!(d["colWidths"][8], 0, "a hidden column");
        assert_eq!(d["defaultRowHeight"], 20);
        assert_eq!(d["rowHeights"], json!({"0": 37, "1": 48}));
        assert_eq!(d["merges"], json!([[0, 0, 0, 4], [16, 2, 17, 5]]));
        assert_eq!(d["gridlines"], true);
        assert_eq!(d["baseFontSize"], 11.0);
    }

    #[test]
    fn the_second_sheet_hides_gridlines_and_needs_no_styles() {
        let d = sheet(1);
        assert_eq!(d["rows"], json!([["Plain second sheet", "3.14159"]]));
        assert_eq!(d["gridlines"], false);
        assert_eq!(d["display"], json!([]), "sparse: no row needs a display text");
        assert_eq!(d["colWidths"], json!([null, null]));
        assert_eq!(d["defaultColWidth"], 64);
    }
}
