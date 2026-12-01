use super::{request::Preview, text::Text};
use std::io::Read;

fn shown(c: Option<char>) -> String {
    c.map(|x| format!("\"{x}\""))
        .unwrap_or_else(|| "the end of the file".into())
}
fn space(c: char) -> bool {
    matches!(c, ' ' | '\t' | '\n' | '\r')
}
fn peek<R: Read>(s: &mut Text<R>) -> Result<Option<char>, String> {
    while s.peek()?.is_some_and(space) {
        s.next()?;
    }
    s.peek()
}
fn value<R: Read>(s: &mut Text<R>, keep: bool) -> Result<String, String> {
    let first = peek(s)?;
    if matches!(first, None | Some(',' | ':' | '}' | ']')) {
        return Err(format!("Expected a value, found {}", shown(first)));
    }
    let container = matches!(first, Some('{' | '['));
    let bare = !container && first != Some('"');
    let (mut quoted, mut escaped, mut depth, mut units) = (false, false, 0i32, 0usize);
    let mut result = String::new();
    loop {
        let Some(c) = s.peek()? else {
            if bare {
                break;
            }
            return Err("The file ends in the middle of a value: is it cut short?".into());
        };
        if bare && (space(c) || matches!(c, ',' | '}' | ']')) {
            break;
        }
        s.next()?;
        if keep {
            units += c.len_utf16();
            if units > 32 << 20 {
                return Err("A value in the file is longer than 32 MiB: is the file cut short, or not JSON?".into());
            }
            result.push(c);
        }
        if bare {
            continue;
        }
        if quoted {
            if escaped {
                escaped = false;
            } else if c == '\\' {
                escaped = true;
            } else if c == '"' {
                quoted = false;
                if !container {
                    break;
                }
            }
        } else if c == '"' {
            quoted = true;
        } else if matches!(c, '{' | '[') {
            depth += 1;
        } else if matches!(c, '}' | ']') {
            depth -= 1;
            if depth == 0 {
                break;
            }
        }
    }
    Ok(result)
}
fn key<R: Read>(s: &mut Text<R>) -> Result<String, String> {
    let c = peek(s)?;
    if c != Some('"') {
        return Err(format!("Expected a key, found {}", shown(c)));
    }
    let k = serde_json::from_str(&value(s, true)?).map_err(|e| e.to_string())?;
    let c = peek(s)?;
    if c != Some(':') {
        return Err(format!(
            "Expected \":\" after the key \"{k}\", found {}",
            shown(c)
        ));
    }
    s.next()?;
    Ok(k)
}

pub(super) fn scan<R: Read>(
    s: &mut Text<R>,
    opt: &Preview,
    limit: Option<usize>,
    mut row: impl FnMut(usize, Option<String>, &str) -> Result<(), String>,
) -> Result<(), String> {
    let mut objects = 0;
    if opt.format == "jsonl" {
        let mut first = true;
        for place in 1.. {
            let mut line = String::new();
            let mut units = 0;
            while let Some(c) = s.next()? {
                if c == '\n' {
                    break;
                }
                units += c.len_utf16();
                if units > 32 << 20 {
                    return Err(format!("Line {place} is longer than 32 MiB"));
                }
                line.push(c);
            }
            let raw = line.trim();
            if !raw.is_empty() {
                let header = first
                    && serde_json::from_str::<serde_json::Value>(raw)
                        .ok()
                        .is_some_and(|v| v["__isStreamHeader"] == true);
                first = false;
                if !header {
                    row(place, None, raw)?;
                    if raw.starts_with('{') {
                        objects += 1;
                        if Some(objects) == limit {
                            break;
                        }
                    }
                }
            }
            if s.peek()?.is_none() {
                break;
            }
        }
        return Ok(());
    }
    let label = if opt.root_field.is_empty() {
        "The file".into()
    } else {
        let root = opt.root_field;
        if peek(s)? != Some('{') {
            return Err(format!("The file is not a JSON object, so it has no \"{root}\" key: leave Root field empty"));
        }
        s.next()?;
        loop {
            if peek(s)? == Some('}') {
                return Err(format!("The file has no \"{root}\" key at its top level"));
            }
            if key(s)? == root {
                break;
            }
            value(s, false)?;
            let c = peek(s)?;
            if c == Some('}') {
                return Err(format!("The file has no \"{root}\" key at its top level"));
            }
            if c != Some(',') {
                return Err(format!(
                    "Expected \",\" or \"}}\" in the outermost object, found {}",
                    shown(c)
                ));
            }
            s.next()?;
        }
        format!("\"{root}\"")
    };
    let c = peek(s)?;
    if c.is_none() {
        return Err("The file is empty".into());
    }
    let (open, close, kind) = if opt.object {
        ('{', '}', "object")
    } else {
        ('[', ']', "array")
    };
    if c != Some(open) {
        if opt.object && c == Some('[') {
            return Err(format!(
                "{label} is a JSON array, not an object: choose Array style"
            ));
        }
        if !opt.object && c == Some('{') {
            return Err(format!(
                "{label} is a JSON object, not an array: choose Object style{}",
                if opt.root_field.is_empty() {
                    ", or name the Root field the rows are under"
                } else {
                    ""
                }
            ));
        }
        return Err(format!("{label} is not a JSON {kind}"));
    }
    s.next()?;
    if peek(s)? != Some(close) {
        for place in 1.. {
            let k = if opt.object { Some(key(s)?) } else { None };
            let raw = value(s, true)?;
            row(place, k, &raw)?;
            if raw.starts_with('{') {
                objects += 1;
                if Some(objects) == limit {
                    return Ok(());
                }
            }
            let c = peek(s)?;
            if c == Some(close) {
                break;
            }
            if c != Some(',') {
                return Err(format!(
                    "Expected \",\" or {} after item {place}, found {}",
                    shown(Some(close)),
                    shown(c)
                ));
            }
            s.next()?;
        }
    }
    s.next()?;
    if opt.root_field.is_empty() && peek(s)?.is_some() {
        return Err(format!(
            "The file goes on after its JSON {kind} ends: is it JSON Lines?"
        ));
    }
    Ok(())
}
