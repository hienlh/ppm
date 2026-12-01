use super::{Preview, Rows};
use serde_json::Value;
use std::collections::HashSet;

fn record<'a>(
    input: &'a str,
    delimiter: char,
    line: usize,
) -> Result<(Vec<Value>, &'a str, usize), String> {
    let mut fields = Vec::new();
    let mut field = String::new();
    let (mut quoted, mut inside) = (false, false);
    let mut chars = input.char_indices().peekable();
    let mut next_line = line;
    let mut width = 0;
    while let Some((at, c)) = chars.next() {
        width += c.len_utf16();
        if width > 32 << 20 {
            return Err(format!(
                "Line {line} starts a row longer than 32 MiB: does a quoted field never end?"
            ));
        }
        if inside {
            if c == '"' {
                if chars.next_if(|(_, next)| *next == '"').is_some() {
                    field.push('"');
                } else {
                    inside = false;
                }
            } else {
                field.push(c);
                if c == '\r' {
                    next_line += 1;
                    if chars.next_if(|(_, next)| *next == '\n').is_some() {
                        field.push('\n');
                    }
                } else if c == '\n' {
                    next_line += 1;
                }
            }
        } else if c == delimiter || matches!(c, '\n' | '\r') {
            fields.push(if quoted || !field.is_empty() {
                Value::String(std::mem::take(&mut field))
            } else {
                Value::Null
            });
            quoted = false;
            if c != delimiter {
                let mut end = at + c.len_utf8();
                if c == '\r' && chars.next_if(|(_, next)| *next == '\n').is_some() {
                    end += 1;
                }
                return Ok((fields, &input[end..], next_line + 1));
            }
        } else if c == '"' && field.is_empty() && !quoted {
            quoted = true;
            inside = true;
        } else {
            field.push(c);
        }
    }
    if inside {
        return Err(format!("Line {line} opens a quoted field that never ends"));
    }
    fields.push(if quoted || !field.is_empty() {
        Value::String(field)
    } else {
        Value::Null
    });
    Ok((fields, "", next_line + 1))
}

// Keep only the active logical record, including any line breaks in quoted fields.
fn logical_record<R: std::io::Read>(
    input: &mut super::text::Text<R>,
    delimiter: Option<char>,
    line: usize,
) -> Result<String, String> {
    let mut text = String::new();
    let (mut inside, mut start, mut units) = (false, true, 0);
    while let Some(c) = input.next()? {
        units += c.len_utf16();
        if units > 32 << 20 {
            return Err(format!(
                "Line {line} starts a row longer than 32 MiB: does a quoted field never end?"
            ));
        }
        text.push(c);
        if inside {
            if c == '"' {
                if input.peek()? == Some('"') {
                    input.next()?;
                    text.push('"');
                    units += 1;
                } else {
                    inside = false;
                }
            }
        } else if matches!(c, '\r' | '\n') {
            if c == '\r' && input.peek()? == Some('\n') {
                input.next()?;
                text.push('\n');
            }
            break;
        } else if c == '"' && start {
            inside = true;
            start = false;
        } else {
            start = delimiter.map_or(matches!(c, ',' | ';' | '\t' | '|'), |d| d == c);
        }
    }
    Ok(text)
}
pub(super) fn preview<R: std::io::Read>(
    input: &mut super::text::Text<R>,
    options: &Preview,
) -> Result<Rows, String> {
    let mut rows = Vec::new();
    let mut result = read(input, options, |_, row| {
        rows.push(row);
        Ok(rows.len() < 100)
    })?;
    result.rows = rows;
    Ok(result)
}

pub(super) fn read<R: std::io::Read>(
    input: &mut super::text::Text<R>,
    options: &Preview,
    mut visit: impl FnMut(&[String], Vec<Value>) -> Result<bool, String>,
) -> Result<Rows, String> {
    let mut line = 1;
    let mut delimiter = options.delimiter.chars().next();
    let mut first = logical_record(input, delimiter, line)?;
    if let Some(d) = first
        .trim_end_matches(['\r', '\n'])
        .strip_prefix("sep=")
        .filter(|v| v.chars().count() == 1 && *v != "\"")
    {
        delimiter = delimiter.or_else(|| d.chars().next());
        line += 1;
        first = logical_record(input, delimiter, line)?;
    }
    while !first.is_empty() && first.trim_end_matches(['\r', '\n']).is_empty() {
        line += 1;
        first = logical_record(input, delimiter, line)?;
    }
    let delimiter = delimiter.unwrap_or_else(|| {
        let mut best = (',', 0);
        for d in [',', ';', '\t', '|'] {
            if let Ok((fields, _, _)) = record(&first, d, line) {
                if fields.len() > best.1 {
                    best = (d, fields.len());
                }
            }
        }
        best.0
    });
    let mut first = Some(first);
    let mut out = Rows::default();
    let mut skipped = Vec::new();
    let mut count = 0;
    loop {
        let text = match first.take() {
            Some(text) => text,
            None => logical_record(input, Some(delimiter), line)?,
        };
        if text.is_empty() {
            break;
        }
        let place = line;
        let (row, _, next) = record(&text, delimiter, line)?;
        line = next;
        let blank = row.len() == 1 && row[0].is_null();
        if out.columns.is_empty() {
            if blank {
                continue;
            }
            let mut names = HashSet::new();
            for (index, value) in row.iter().enumerate() {
                let base = if options.header {
                    value.as_str().unwrap_or("").trim()
                } else {
                    ""
                };
                let base = if base.is_empty() {
                    format!("col{}", index + 1)
                } else {
                    base.to_owned()
                };
                let mut name = base.clone();
                for n in 1.. {
                    if names.insert(name.clone()) {
                        break;
                    }
                    name = format!("{base}_{n}");
                }
                out.columns.push(name);
            }
            if options.header {
                continue;
            }
        }
        if row.len() == out.columns.len() {
            if !visit(&out.columns, row)? { break; }
        } else if !blank {
            count += 1;
            if skipped.len() < 10 {
                skipped.push(place.to_string());
            }
        }
    }
    if count > 0 {
        let mut places = skipped.join(", ");
        if count > 10 {
            places.push_str(&format!(" and {} more", count - 10));
        }
        let s = if count == 1 { "" } else { "s" };
        out.warnings.push(format!(
            "Skipped {count} row{s} without the {} fields of the first row: line{s} {places}",
            out.columns.len()
        ));
    }
    Ok(out)
}
