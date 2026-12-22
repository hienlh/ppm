//! `find_references`: where a TypeScript symbol is declared and used, found by the checkout's own TypeScript rather than by text
//! (`docs/deviations.md`; the pinned reference has no such tool). [`folder`] says which checkout and whether it may be read,
//! [`pool`] keeps the processes that answer, and this file turns an answer into the text the AI reads.
mod folder;
mod pool;
pub(crate) use pool::Pool;

use crate::{api::Failure, mcp_http::text_result, Server};
use serde_json::Value;
use std::fmt::Write;

pub(super) const TOOLS: [&str; 1] = ["find_references"];

/// The whole answer; Claude cuts a tool's output not far above it. The note at the end is always inside.
const MAX_ANSWER_CHARS: usize = 40_000;
const MAX_DECLARATION_CHARS: usize = 8_000;
const MAX_USE_CHARS: usize = 24_000;
const NOTE: &str = "Not seen here: uses through a name in a string, a template, SQL, or a value typed `any`. A `ref` line passes the symbol on, so it may be called from past that place. Search with rg too before concluding nothing uses it.";

/// `Class.method` or a name, `#private` ones included.
fn symbol_arg(value: &Value) -> Result<String, String> {
    let symbol = value.as_str().map(str::trim).unwrap_or_default();
    let name = |part: &str| {
        let part = part.strip_prefix('#').unwrap_or(part);
        !part.is_empty() && !part.starts_with(|c: char| c.is_ascii_digit()) && part.chars().all(|c| c.is_alphanumeric() || c == '_' || c == '$')
    };
    if symbol.chars().count() > 200 || !symbol.split('.').all(name) {
        return Err("`symbol` must be a name, or `Class.method`: no parentheses, spaces or path.".into());
    }
    Ok(symbol.to_owned())
}

pub(super) async fn call(s: &Server, ai: &Value, args: &Value) -> Result<Value, Failure> {
    let refused = |why: String| Ok(text_result(&why, true));
    let symbol = match symbol_arg(&args["symbol"]) {
        Ok(v) => v,
        Err(e) => return refused(e),
    };
    let folder = args["folder"].as_str().unwrap_or_default().to_owned();
    let projects = crate::assistant::telegram::path_links::load_project_roots(s.clone())
        .await
        .map_err(|e| Failure(axum::http::StatusCode::INTERNAL_SERVER_ERROR, e))?;
    let checkout = match tokio::task::spawn_blocking(move || folder::checkout_of(&folder, &projects)).await {
        Ok(Ok(c)) => c,
        Ok(Err(e)) => return refused(e),
        Err(e) => return Err(Failure(axum::http::StatusCode::INTERNAL_SERVER_ERROR, e.to_string())),
    };
    let heading = format!("{symbol} in {}", checkout.root.display());
    let block_free_gb = crate::memory_guard::config::memory_guard_settings(ai).block_free_gb;
    let question = pool::Question { root: checkout.root, reads: checkout.reads, symbol, block_free_gb };
    Ok(match s.references.ask(question).await {
        Ok(found) => text_result(&render(&heading, &found), found["declarations"]["total"] == 0),
        Err(why) => text_result(&why, true),
    })
}

fn count(n: &Value, one: &str) -> String {
    let n = n.as_u64().unwrap_or(0);
    format!("{n} {one}{}", if n == 1 { "" } else { "s" })
}

fn rows(section: &Value) -> &[Value] {
    section["rows"].as_array().map(Vec::as_slice).unwrap_or_default()
}

fn place(row: &Value) -> String {
    format!("{}:{}", row["file"].as_str().unwrap_or("?"), row["line"])
}

/// A section's lines while they fit in `room`, and a heading that says how many of all there are.
fn section(out: &mut String, title: &str, total: u64, lines: &[String], room: usize) {
    if total == 0 {
        return;
    }
    let mut used = 0;
    let shown = lines.iter().take_while(|l| { used += l.chars().count() + 1; used <= room }).count();
    let cut = if (shown as u64) < total { format!(" (showing {shown} of {total})") } else { String::new() };
    let _ = write!(out, "\n{title}{cut}\n");
    for line in &lines[..shown] {
        out.push_str(line);
        out.push('\n');
    }
}

fn use_line(row: &Value, several: bool) -> String {
    let mut line = format!("{}  {}", place(row), if row["kind"] == "declaration" { "override" } else { row["kind"].as_str().unwrap_or("ref") });
    if several {
        let of: Vec<String> = row["to"].as_array().into_iter().flatten().map(|n| format!("#{n}")).collect();
        let _ = write!(line, " of {}", of.join(","));
    }
    if let Some(via) = row["via"].as_str() {
        let _ = write!(line, "  through {via}");
    }
    if let Some(within) = row["in"].as_str() {
        let _ = write!(line, "  in {within}");
    }
    let _ = write!(line, "  {}", row["code"].as_str().unwrap_or_default());
    line
}

/// What was not searched, said even when nothing was found: silence there would read as "no uses".
fn gaps(found: &Value) -> String {
    let mut out = String::new();
    for via in found["through"].as_array().into_iter().flatten() {
        let name = via["name"].as_str().unwrap_or_default();
        let _ = write!(out, "Uses marked `through {name}` go through that declared type's property.");
        out.push_str(&match via["others"].as_u64().unwrap_or(0) {
            0 => "\n".to_owned(),
            1 => " 1 other place gives it a function too, so some of them may call that one.\n".to_owned(),
            n => format!(" {n} other places give it a function too, so some of them may call those.\n"),
        });
    }
    let handed = &found["handedOn"];
    if handed["total"].as_u64().unwrap_or(0) > 0 {
        let at: Vec<String> = rows(handed).iter().map(|r| format!("{} ({})", place(r), r["as"].as_str().unwrap_or_default())).collect();
        let more = handed["total"].as_u64().unwrap_or(0) as usize - at.len();
        let _ = writeln!(out, "Handed on at {}{}: callers past these places are not listed.", at.join(", "), if more > 0 { format!(" and {more} more") } else { String::new() });
    }
    let mocks = &found["mocks"];
    if mocks["total"].as_u64().unwrap_or(0) > 0 {
        let at: Vec<String> = rows(mocks).iter().map(place).collect();
        let _ = writeln!(out, "Also a key in {}, not counted as a declaration: {}.", count(&mocks["total"], "test mock"), at.join(", "));
    }
    let list = |v: &Value| v.as_array().into_iter().flatten().filter_map(Value::as_str).collect::<Vec<_>>().join(", ");
    let skipped = &found["skipped"];
    if skipped["total"].as_u64().unwrap_or(0) > 0 {
        let _ = writeln!(out, "Folders not searched ({}): {}.", skipped["total"], list(&skipped["rows"]));
    }
    if found["js"].as_u64().unwrap_or(0) > 0 {
        let _ = writeln!(out, "Not searched: {} no tsconfig takes in.", count(&found["js"], "JavaScript file"));
    }
    if !list(&found["built"]).is_empty() {
        let _ = writeln!(out, "Imported as built files, so uses through them may be missing: {}.", list(&found["built"]));
    }
    if found["outside"].as_u64().unwrap_or(0) > 0 {
        let _ = writeln!(out, "Searched too: {} no tsconfig lists.", count(&found["outside"], "file"));
    }
    out
}

fn render(heading: &str, found: &Value) -> String {
    let (declared, uses, tests) = (&found["declarations"], &found["uses"], &found["tests"]);
    let total = |v: &Value| v["total"].as_u64().unwrap_or(0);
    let mut out = heading.to_owned();
    if total(declared) == 0 {
        // On the first line, which is all a failed call's card shows.
        let holders = found["holders"].as_array().cloned().unwrap_or_default();
        if holders.is_empty() {
            out.push_str(": no declaration of this name was found, which is not the same as no uses: check the spelling, or that the code is in this checkout.\n");
        } else {
            out.push_str(": found, but it does not declare that member itself; ask for the class or type it comes from:\n");
            for h in &holders {
                let _ = writeln!(out, "{}  {}", place(h), h["code"].as_str().unwrap_or_default());
            }
        }
    } else if found["tooMany"] == true {
        let _ = writeln!(out, "\n{}: too many to look up at once. Ask again as `Class.method`.", count(&declared["total"], "declaration"));
    } else {
        let _ = writeln!(
            out,
            "\n{}, {} in {} ({}), {} in {}",
            count(&declared["total"], "declaration"),
            count(&uses["total"], "use"),
            count(&uses["inFiles"], "file"),
            count(&uses["calls"], "call"),
            count(&tests["total"], "use"),
            count(&tests["inFiles"], "test file"),
        );
    }
    let mut end = gaps(found);
    if !end.is_empty() {
        end.insert(0, '\n');
    }
    let _ = write!(end, "\n{NOTE}");

    let several = total(declared) > 1;
    let lines: Vec<String> = rows(declared)
        .iter()
        .enumerate()
        .map(|(i, d)| {
            let number = if several { format!("#{}  ", i + 1) } else { String::new() };
            let of = d["of"].as_str().map(|o| format!(" of {o}")).unwrap_or_default();
            let signatures = d["signatures"].as_u64().map(|n| format!(", {n} signatures")).unwrap_or_default();
            format!("{number}{}  {}{of}{signatures}  {}", place(d), d["kind"].as_str().unwrap_or_default(), d["code"].as_str().unwrap_or_default())
        })
        .collect();
    section(&mut out, "Declarations", total(declared), &lines, MAX_DECLARATION_CHARS);
    let lines: Vec<String> = rows(uses).iter().map(|r| use_line(r, several)).collect();
    section(&mut out, "Uses outside tests", total(uses), &lines, MAX_USE_CHARS);
    let lines: Vec<String> = rows(tests).iter().map(|r| use_line(r, several)).collect();
    let left = MAX_ANSWER_CHARS.saturating_sub(out.chars().count() + end.chars().count() + 100);
    section(&mut out, "Test files", total(tests), &lines, left);
    out + &end
}

#[cfg(test)]
#[path = "tests.rs"]
mod tests;
