//! How a workbook sheet looks, for the preview: cell styles as the browser draws them, and the sheet's
//! layout (column widths, row heights, gridlines, styled empty cells) read from the worksheet part,
//! which calamine does not expose.

use calamine::{BorderStyle, FontStyle, FontWeight, HorizontalAlignment, Style, UnderlineStyle, VerticalAlignment};
use quick_xml::events::{BytesStart, Event};
use serde::Serialize;
use std::io::{BufReader, Read, Seek};

/// Rows and cells the layout pass keeps at most, the same budget as the values.
const MAX_STYLED_EMPTY: usize = 500_000;
const MAX_COLUMNS: usize = 200;
/// The most `<col>` and `<row>` entries kept; a sheet that repeats them past this gets the defaults.
const MAX_LAYOUT_ENTRIES: usize = 16_384;

/// One cell style as the preview draws it. Index 0 of the answer's `styles` is always the empty style.
#[derive(Debug, Clone, Default, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct ViewStyle {
    #[serde(skip_serializing_if = "is_false")]
    pub bold: bool,
    #[serde(skip_serializing_if = "is_false")]
    pub italic: bool,
    #[serde(skip_serializing_if = "is_false")]
    pub underline: bool,
    #[serde(skip_serializing_if = "is_false")]
    pub strike: bool,
    /// Text colour, `#RRGGBB`; absent for black, the sheet's own text colour.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub color: Option<String>,
    /// Fill colour, `#RRGGBB`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fill: Option<String>,
    /// Font size in hundredths of a point, sent as points; absent when it is the workbook's own size.
    #[serde(skip_serializing_if = "Option::is_none", serialize_with = "hundredths")]
    pub font_size: Option<u32>,
    /// `left`, `center`, `right` or `justify`; absent for left, Excel's default for text.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub align: Option<&'static str>,
    /// `top` or `center`; absent for bottom, Excel's default.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub valign: Option<&'static str>,
    #[serde(skip_serializing_if = "is_false")]
    pub wrap: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub indent: Option<u8>,
    /// Borders as CSS (`1px solid #BFBFBF`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub border_top: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub border_right: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub border_bottom: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub border_left: Option<String>,
}

fn is_false(b: &bool) -> bool {
    !*b
}

fn hundredths<S: serde::Serializer>(v: &Option<u32>, s: S) -> Result<S::Ok, S::Error> {
    match v {
        Some(n) => s.serialize_f64(f64::from(*n) / 100.),
        None => s.serialize_none(),
    }
}

/// What a cell holds, for Excel's `General` alignment: numbers and dates right, booleans and errors centred.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(super) enum Kind {
    Text,
    Number,
    Centered,
    Empty,
}

fn css_color(c: &calamine::Color) -> String {
    format!("#{:02X}{:02X}{:02X}", c.red, c.green, c.blue)
}

fn border_css(b: &calamine::Border) -> Option<String> {
    let line = match b.style {
        BorderStyle::None => return None,
        BorderStyle::Thin | BorderStyle::Hair => "1px solid",
        BorderStyle::Dotted => "1px dotted",
        BorderStyle::Dashed | BorderStyle::DashDot | BorderStyle::DashDotDot | BorderStyle::SlantDashDot => "1px dashed",
        BorderStyle::Medium => "2px solid",
        BorderStyle::MediumDashed | BorderStyle::MediumDashDot | BorderStyle::MediumDashDotDot => "2px dashed",
        BorderStyle::Thick => "3px solid",
        BorderStyle::Double => "3px double",
        _ => "1px solid",
    };
    Some(format!("{line} {}", b.color.as_ref().map_or_else(|| "#000000".to_owned(), css_color)))
}

/// The workbook's own font size (its default cell style's), in points.
pub(super) fn base_font_size(styles: &[Style]) -> f64 {
    styles.first().and_then(|s| s.font.as_ref()).and_then(|f| f.size).filter(|s| *s > 0.).unwrap_or(11.)
}

/// How a cell with calamine style `style` holding `kind` is drawn; `color` is a number format's
/// section colour (`[Red]`), which wins over the font's.
pub(super) fn view_style(style: Option<&Style>, kind: Kind, color: Option<&str>, base_size: f64) -> ViewStyle {
    let mut v = ViewStyle::default();
    if let Some(font) = style.and_then(|s| s.font.as_ref()) {
        v.bold = font.weight == FontWeight::Bold;
        v.italic = font.style == FontStyle::Italic;
        v.underline = font.underline != UnderlineStyle::None;
        v.strike = font.strikethrough;
        v.color = font.color.as_ref().filter(|c| !c.is_black()).map(css_color);
        v.font_size = font
            .size
            .filter(|s| *s > 0. && (s - base_size).abs() > 0.01)
            .map(|s| (s.min(409.) * 100.).round() as u32);
    }
    if let Some(c) = color {
        v.color = Some(c.to_owned()).filter(|c| c != "#000000");
    }
    if let Some(fill) = style.and_then(|s| s.fill.as_ref()).filter(|f| f.is_visible()) {
        v.fill = fill.get_color().map(|c| css_color(&c));
    }
    let alignment = style.and_then(|s| s.alignment.as_ref());
    let horizontal = alignment.map_or(HorizontalAlignment::General, |a| a.horizontal);
    v.align = match horizontal {
        HorizontalAlignment::Center | HorizontalAlignment::CenterContinuous => Some("center"),
        HorizontalAlignment::Right => Some("right"),
        HorizontalAlignment::Justify | HorizontalAlignment::Distributed => Some("justify"),
        HorizontalAlignment::General => match kind {
            Kind::Number => Some("right"),
            Kind::Centered => Some("center"),
            Kind::Text | Kind::Empty => None,
        },
        _ => None,
    };
    if let Some(a) = alignment {
        v.valign = match a.vertical {
            VerticalAlignment::Top => Some("top"),
            VerticalAlignment::Center | VerticalAlignment::Justify | VerticalAlignment::Distributed => Some("center"),
            _ => None,
        };
        v.wrap = a.wrap_text;
        v.indent = a.indent.filter(|n| *n > 0).map(|n| n.min(15));
    }
    if let Some(b) = style.and_then(|s| s.borders.as_ref()) {
        v.border_top = border_css(&b.top);
        v.border_right = border_css(&b.right);
        v.border_bottom = border_css(&b.bottom);
        v.border_left = border_css(&b.left);
    }
    v
}

/// A column's stored width (in characters of the default font) as pixels, as Excel draws it at 100%
/// with Calibri 11's 7-pixel digit.
pub(super) fn width_px(chars: f64) -> u32 {
    if !chars.is_finite() || chars <= 0. {
        return 0;
    }
    (((256. * chars.min(255.) + (128. / 7f64).trunc()) / 256.) * 7.).trunc() as u32
}

/// A row height in points as pixels.
pub(super) fn height_px(points: f64) -> u32 {
    if !points.is_finite() || points <= 0. {
        return 0;
    }
    (points.min(409.) * 4. / 3.).round() as u32
}

/// What the worksheet part says about its layout.
#[derive(Debug, Default, PartialEq)]
pub(super) struct Layout {
    /// `(first, last, width in px)` 0-based, from `<col>`; hidden columns are 0 px wide.
    pub cols: Vec<(usize, usize, u32)>,
    pub default_col_px: Option<u32>,
    pub default_row_px: Option<u32>,
    /// `(row, px)` for rows whose height differs from the default; hidden rows are 0 px.
    pub rows: Vec<(usize, u32)>,
    pub gridlines: bool,
    /// `(row, col, style id)` of cells with a style and no value.
    pub styled_empty: Vec<(usize, usize, usize)>,
}

fn attr(e: &BytesStart, name: &str) -> Option<String> {
    e.attributes().with_checks(false).flatten().find_map(|a| {
        let key = a.key.as_ref();
        let local = key.rsplit(':').next().unwrap_or(key);
        (local == name).then(|| quick_xml::escape::unescape(&a.value).map_or_else(|_| a.value.to_string(), |v| v.into_owned()))
    })
}

fn number(e: &BytesStart, name: &str) -> Option<f64> {
    attr(e, name)?.trim().parse().ok()
}

fn truthy(e: &BytesStart, name: &str) -> bool {
    matches!(attr(e, name).as_deref(), Some("1" | "true"))
}

/// `B12` as `(11, 1)`.
pub(super) fn cell_ref(r: &str) -> Option<(usize, usize)> {
    let split = r.find(|c: char| c.is_ascii_digit())?;
    let (letters, digits) = r.split_at(split);
    if letters.is_empty() || letters.len() > 3 {
        return None;
    }
    let col = letters.bytes().try_fold(0usize, |n, b| b.is_ascii_alphabetic().then(|| n * 26 + usize::from(b.to_ascii_uppercase() - b'A' + 1)))?;
    let row: usize = digits.parse().ok()?;
    (row >= 1 && col >= 1).then(|| (row - 1, col - 1))
}

/// Reads the layout of one worksheet part, stopping at row `max_rows` (the rows the values kept).
/// A part that is damaged past some point keeps what was read before it.
pub(super) fn read_layout<R: Read>(part: R, max_rows: usize) -> Layout {
    let mut layout = Layout { gridlines: true, ..Layout::default() };
    let mut xml = quick_xml::Reader::from_reader(BufReader::new(part));
    let mut buf = Vec::new();
    let mut next_row = 0usize;
    loop {
        buf.clear();
        let (e, empty) = match xml.read_event_into(&mut buf) {
            Ok(Event::Start(e)) => (e, false),
            Ok(Event::Empty(e)) => (e, true),
            Ok(Event::End(e)) if e.local_name().as_ref() == "sheetData" => break,
            Ok(Event::Eof) | Err(_) => break,
            _ => continue,
        };
        match e.local_name().as_ref() {
            "sheetView" => {
                if matches!(attr(&e, "showGridLines").as_deref(), Some("0" | "false")) {
                    layout.gridlines = false;
                }
            }
            "sheetFormatPr" => {
                layout.default_col_px = number(&e, "defaultColWidth").map(width_px).or_else(|| {
                    // Excel's default: the base width plus 5 px of margins, rounded up to 8 px.
                    number(&e, "baseColWidth").map(|w| ((w.clamp(0., 255.) * 7. + 5.) / 8.).ceil() as u32 * 8)
                });
                layout.default_row_px = number(&e, "defaultRowHeight").map(height_px);
            }
            "col" => {
                let (Some(min), Some(max)) = (number(&e, "min"), number(&e, "max")) else { continue };
                if min < 1. || max < min || min > MAX_COLUMNS as f64 {
                    continue;
                }
                let px = if truthy(&e, "hidden") { 0 } else { number(&e, "width").map_or(u32::MAX, width_px) };
                if px != u32::MAX && layout.cols.len() < MAX_LAYOUT_ENTRIES {
                    layout.cols.push((min as usize - 1, (max as usize).min(MAX_COLUMNS) - 1, px));
                }
            }
            "row" => {
                let row = number(&e, "r").filter(|r| *r >= 1.).map_or(next_row, |r| r as usize - 1);
                if row >= max_rows {
                    break;
                }
                next_row = row + 1;
                let px = if truthy(&e, "hidden") { Some(0) } else { number(&e, "ht").map(height_px) };
                if let Some(px) = px.filter(|px| Some(*px) != layout.default_row_px && layout.rows.len() < MAX_LAYOUT_ENTRIES) {
                    layout.rows.push((row, px));
                }
            }
            "c" if empty && layout.styled_empty.len() < MAX_STYLED_EMPTY => {
                let style = number(&e, "s").map_or(0, |s| s as usize);
                if let (true, Some((row, col))) = (style > 0, attr(&e, "r").as_deref().and_then(cell_ref)) {
                    if col < MAX_COLUMNS {
                        layout.styled_empty.push((row, col, style));
                    }
                }
            }
            _ => {}
        }
    }
    layout
}

/// The worksheet part named `sheet` in the workbook, found through `workbook.xml` and its relationships
/// rather than guessed from the sheet's number.
pub(super) fn sheet_part<R: Read + Seek>(zip: &mut zip::ZipArchive<R>, sheet: &str) -> Option<String> {
    let read = |zip: &mut zip::ZipArchive<R>, name: &str| -> Option<String> {
        let mut text = String::new();
        zip.by_name(name).ok()?.take(16 * 1024 * 1024).read_to_string(&mut text).ok()?;
        Some(text)
    };
    let elements = |text: &str, tag: &str| -> Vec<(Option<String>, Option<String>, Option<String>)> {
        let mut out = Vec::new();
        let mut xml = quick_xml::Reader::from_str(text);
        loop {
            match xml.read_event() {
                Ok(Event::Start(e) | Event::Empty(e)) if e.local_name().as_ref() == tag => {
                    out.push((attr(&e, "name").or_else(|| attr(&e, "Type")), attr(&e, "id").or_else(|| attr(&e, "Id")), attr(&e, "Target")));
                }
                Ok(Event::Eof) | Err(_) => break,
                _ => {}
            }
        }
        out
    };
    let root = read(zip, "_rels/.rels")
        .and_then(|rels| {
            elements(&rels, "Relationship")
                .into_iter()
                .find(|(kind, _, _)| kind.as_deref().is_some_and(|k| k.ends_with("/officeDocument")))
                .and_then(|(_, _, target)| target)
        })
        .map(|t| t.trim_start_matches('/').to_owned())
        .unwrap_or_else(|| "xl/workbook.xml".to_owned());
    let (dir, file) = root.rsplit_once('/').map_or(("", root.as_str()), |(d, f)| (d, f));
    let workbook = read(zip, &root)?;
    let id = elements(&workbook, "sheet").into_iter().find(|(name, _, _)| name.as_deref() == Some(sheet))?.1?;
    let rels_path = if dir.is_empty() { format!("_rels/{file}.rels") } else { format!("{dir}/_rels/{file}.rels") };
    let rels = read(zip, &rels_path)?;
    let target = elements(&rels, "Relationship").into_iter().find(|(_, rid, _)| rid.as_deref() == Some(id.as_str()))?.2?;
    Some(match target.strip_prefix('/') {
        Some(absolute) => absolute.to_owned(),
        None if dir.is_empty() => target,
        None => format!("{dir}/{target}"),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn widths_and_heights_as_excel_draws_them() {
        assert_eq!(width_px(9.140625), 64, "the stored width of the 8.43 default");
        assert_eq!(width_px(12.7109375), 89);
        assert_eq!(width_px(0.), 0);
        assert_eq!(height_px(15.), 20);
        assert_eq!(height_px(12.8), 17);
    }

    #[test]
    fn cell_refs() {
        assert_eq!(cell_ref("A1"), Some((0, 0)));
        assert_eq!(cell_ref("AB12"), Some((11, 27)));
        assert_eq!(cell_ref("12"), None);
        assert_eq!(cell_ref("A0"), None);
    }

    #[test]
    fn layout_reads_cols_rows_gridlines_and_styled_empty_cells() {
        let xml = r#"<worksheet><sheetViews><sheetView showGridLines="0"/></sheetViews>
            <sheetFormatPr defaultRowHeight="15" baseColWidth="10"/>
            <cols><col min="1" max="2" width="20" customWidth="1"/><col min="3" max="3" width="9" hidden="1"/><col min="4" max="4"/></cols>
            <sheetData><row r="1" ht="30" customHeight="1"><c r="A1" s="2"/><c r="B1"><v>1</v></c></row>
            <row r="2" ht="15"><c r="C2" s="0"/></row><row hidden="1"/><row r="9" ht="40"/></sheetData></worksheet>"#;
        let layout = read_layout(xml.as_bytes(), 5);
        assert_eq!(layout.cols, vec![(0, 1, 140), (2, 2, 0)]);
        assert_eq!(layout.default_col_px, Some(80));
        assert_eq!(layout.default_row_px, Some(20));
        assert_eq!(layout.rows, vec![(0, 40), (2, 0)], "row 9 is past the rows kept");
        assert!(!layout.gridlines);
        assert_eq!(layout.styled_empty, vec![(0, 0, 2)]);
    }

    #[test]
    fn a_damaged_part_keeps_what_came_before() {
        let layout = read_layout(&b"<worksheet><cols><col min=\"1\" max=\"1\" width=\"10\"/></cols><sheetData><row r=\"1\" ht=\"30\"><c"[..], 10);
        assert_eq!(layout.cols, vec![(0, 0, 70)]);
        assert_eq!(layout.rows, vec![(0, 40)]);
    }

    #[test]
    fn repeated_col_and_row_entries_are_capped() {
        let xml = format!(
            "<worksheet><cols>{}</cols><sheetData>{}</sheetData></worksheet>",
            "<col min=\"1\" max=\"1\" width=\"10\"/>".repeat(20_000),
            "<row r=\"1\" ht=\"30\"/>".repeat(20_000),
        );
        let layout = read_layout(xml.as_bytes(), 5);
        assert_eq!(layout.cols.len(), MAX_LAYOUT_ENTRIES);
        assert_eq!(layout.rows.len(), MAX_LAYOUT_ENTRIES);
    }
}
