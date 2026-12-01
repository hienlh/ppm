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

pub(super) fn preview(mut input: &str, options: &Preview) -> Result<Rows, String> {
    let mut line = 1;
    let first = input.split(['\r', '\n']).next().unwrap_or("");
    let mut delimiter = options.delimiter.chars().next();
    if let Some(d) = first
        .strip_prefix("sep=")
        .filter(|v| v.chars().count() == 1 && *v != "\"")
    {
        delimiter = delimiter.or_else(|| d.chars().next());
        input = &input[first.len()..];
        input = input
            .strip_prefix("\r\n")
            .or_else(|| input.strip_prefix(['\r', '\n']))
            .unwrap_or(input);
        line += 1;
    }
    let delimiter = delimiter.unwrap_or_else(|| {
        let sample = input.trim_start_matches(['\r', '\n']);
        let mut best = (',', 0);
        for d in [',', ';', '\t', '|'] {
            if let Ok((fields, _, _)) = record(sample, d, line) {
                if fields.len() > best.1 {
                    best = (d, fields.len());
                }
            }
        }
        best.0
    });
    let mut out = Rows::default();
    let mut skipped = Vec::new();
    let mut count = 0;
    while !input.is_empty() && out.rows.len() < 100 {
        let place = line;
        let (row, rest, next) = record(input, delimiter, line)?;
        input = rest;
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
            out.rows.push(row);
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
