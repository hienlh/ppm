use super::*;
use calamine::{DataRef, Reader, Xlsx};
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
    file.rewind().map_err(|_| damaged())?;
    let mut book = Xlsx::new(file).map_err(|_| invalid())?;
    let sheets = book.sheet_names();
    let chosen = sheets
        .get(sheet)
        .ok_or_else(|| Failure(StatusCode::NOT_FOUND, "Sheet not found.".into()))?;
    let mut reader = book.worksheet_cells_reader(chosen).map_err(|_| damaged())?;
    let mut rows: Vec<Vec<Option<String>>> = Vec::new();
    let mut occupied = 0usize;
    let mut truncated_rows = false;
    let mut truncated_columns = false;
    while let Some((cell, style_id)) = reader.next_cell_with_style_id().map_err(|_| damaged())? {
        let (row, col) = cell.get_position();
        let (row, col) = (row as usize, col as usize);
        let value = match cell.get_value() {
            DataRef::Empty => continue,
            DataRef::Bool(b) => if *b { "TRUE" } else { "FALSE" }.into(),
            DataRef::Float(n) => format!("{n:.14e}").parse::<f64>().unwrap_or(*n).to_string(),
            DataRef::DateTime(d) => {
                let format = reader
                    .styles()
                    .get(style_id)
                    .and_then(|style| style.number_format.as_ref())
                    .map_or("", |f| f.format_code.as_str());
                date_text(d, format)
            }
            DataRef::String(x) | DataRef::DateTimeIso(x) | DataRef::DurationIso(x) => x.clone(),
            DataRef::SharedString(x) => x.to_string(),
            DataRef::Int(x) => x.to_string(),
            DataRef::Error(x) => x.to_string(),
        };
        if col >= 200 {
            truncated_columns = true;
            continue;
        }
        let old = rows.get(row).map_or(0, Vec::len);
        let cost = row.saturating_sub(rows.len()) + (col + 1).saturating_sub(old);
        if occupied + cost > 500_000 {
            rows.truncate(row);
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
    }
    let columns = rows.iter().map(Vec::len).max().unwrap_or(0);
    Ok(api::ok(
        json!({"sheets":sheets,"sheet":sheet,"rows":rows,"columns":columns,"truncatedRows":truncated_rows,"truncatedColumns":truncated_columns}),
    ))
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
