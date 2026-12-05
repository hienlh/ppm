//! `ppm chat list` (`chat-cmd.ts`): the chat sessions PPM can find, newest activity first.
//!
//! The reference asks `chatService.listSessions()` with no folder, which is each provider's own
//! listing: Claude's is the SDK's `listSessions({ limit: 50 })` over every project folder on disk
//! (no project name — those sessions carry none, so `--project` never matches them), and the others
//! list only what their provider process holds in memory, which a CLI that just started has none
//! of. So this lists the 50 most recently written Claude transcripts of every folder under the
//! Claude config directory, titled the way the project routes title them.

use super::project_ctx::{open_db_readonly_if_present, table_exists, C_RESET, C_YELLOW};
use super::schedule::slice16;
use crate::{
    cli::{
        client::CliContext,
        slice_d::cmdr::{Cmd, Matches},
    },
    platform::claude_config_dir,
};
use chrono::TimeZone;
use rusqlite::OptionalExtension;
use std::collections::HashSet;

const C_BOLD: &str = "\x1b[1m";
/// The SDK's first page.
const LISTED: usize = 50;

pub(super) fn list_command() -> Cmd {
    Cmd::new("list", "List all chat sessions").opt("-p, --project <name>", "Filter by project name")
}

pub(super) struct Listed {
    pub id: String,
    title: String,
    at_ms: i64,
    created_at: String,
}

/// `new Date(iso).toLocaleString()` in en-US (`12/4/2026, 9:55:00 AM`), in the machine's time zone.
fn locale_string(iso: &str) -> String {
    match chrono::DateTime::parse_from_rfc3339(iso) {
        Ok(t) => chrono::Local
            .from_utc_datetime(&t.naive_utc())
            .format("%-m/%-d/%Y, %-I:%M:%S %p")
            .to_string(),
        Err(_) => "Invalid Date".into(),
    }
}

/// Every Claude transcript under the config directory's `projects/`, newest first, one per id.
pub(super) fn claude_sessions(ctx: &CliContext) -> Vec<Listed> {
    crate::chat::sdk_host::init_cli(open_db_readonly_if_present(ctx).ok().flatten().as_ref(), &ctx.home);
    let all = if crate::chat::sdk_host::enabled() { sdk_listed() } else { disk_listed() };
    with_ppm_titles(ctx, all)
}

/// With the SDK host on: the SDK's `listSessions({ limit: 50 })` itself, titled `customTitle ?? summary ??
/// firstPrompt || "Chat"`. A failed listing lists no Claude chat (TS falls back to the live sessions, none in a CLI).
fn sdk_listed() -> Vec<Listed> {
    let listed = match crate::chat::sdk_host::list_sessions(None, LISTED as u64, 0) {
        Ok(listed) => listed,
        Err(e) => {
            eprintln!("[WARN] listSessions failed dir=(all): {e}");
            return Vec::new();
        }
    };
    listed
        .iter()
        .filter_map(|info| {
            let id = info["sessionId"].as_str()?.to_owned();
            let title = crate::chat::sdk_host::info_title(info).filter(|t| !t.is_empty()).unwrap_or_else(|| "Chat".into());
            let created_at = crate::chat::sdk_host::info_time(info);
            let at_ms = info["lastModified"].as_f64().unwrap_or(0.0) as i64;
            Some(Listed { id, title, at_ms, created_at })
        })
        .collect()
}

fn disk_listed() -> Vec<Listed> {
    let Some(base) = claude_config_dir() else { return Vec::new() };
    let Ok(entries) = std::fs::read_dir(base.join("projects")) else { return Vec::new() };
    let mut all = Vec::new();
    let mut seen = HashSet::new();
    let mut dirs: Vec<_> = entries.flatten().map(|e| e.path()).filter(|p| p.is_dir()).collect();
    dirs.sort();
    for dir in dirs {
        for (id, title, created_at) in crate::chat::history::list_disk_claude_sessions(&dir) {
            if !seen.insert(id.clone()) {
                continue;
            }
            let at_ms = chrono::DateTime::parse_from_rfc3339(&created_at).map(|t| t.timestamp_millis()).unwrap_or(0);
            all.push(Listed { id, title, at_ms, created_at });
        }
    }
    all.sort_by(|a, b| b.at_ms.cmp(&a.at_ms));
    all.truncate(LISTED);
    all
}

fn with_ppm_titles(ctx: &CliContext, mut all: Vec<Listed>) -> Vec<Listed> {
    // A title set in PPM outranks the transcript's own (`getSessionTitles(ids)`, then `??`).
    if let Ok(Some(db)) = open_db_readonly_if_present(ctx) {
        if table_exists(&db, "session_titles").unwrap_or(false) {
            for s in &mut all {
                let set: Option<String> = db
                    .query_row("SELECT title FROM session_titles WHERE session_id=?1", [&s.id], |r| r.get(0))
                    .optional()
                    .unwrap_or(None);
                if let Some(title) = set {
                    s.title = title;
                }
            }
        }
    }
    all
}

fn pad_end(s: &str, width: usize) -> String {
    format!("{s}{}", " ".repeat(width.saturating_sub(s.encode_utf16().count())))
}

/// `printTable` of `chat-cmd.ts`: a bold header, cells padded by UTF-16 length.
fn print_table(headers: &[&str], rows: &[Vec<String>]) {
    let widths: Vec<usize> = headers
        .iter()
        .enumerate()
        .map(|(i, h)| rows.iter().map(|r| r[i].encode_utf16().count()).fold(h.encode_utf16().count(), usize::max))
        .collect();
    let sep = widths.iter().map(|w| "-".repeat(w + 2)).collect::<Vec<_>>().join("+");
    let line = |cells: Vec<&str>| {
        cells.iter().enumerate().map(|(i, c)| format!(" {} ", pad_end(c, widths[i]))).collect::<Vec<_>>().join("|")
    };
    println!("+{sep}+");
    println!("|{C_BOLD}{}{C_RESET}|", line(headers.to_vec()));
    println!("+{sep}+");
    for row in rows {
        println!("|{}|", line(row.iter().map(String::as_str).collect()));
    }
    println!("+{sep}+");
}

pub(super) async fn run(ctx: CliContext, m: &Matches) {
    // A listed session has no project name, so a project filter keeps none of them.
    let filtered: Vec<Listed> = if m.value("--project").is_some_and(|p| !p.is_empty()) { Vec::new() } else { claude_sessions(&ctx) };
    if filtered.is_empty() {
        println!("{C_YELLOW}No sessions found.{C_RESET}");
        return;
    }
    let rows: Vec<Vec<String>> = filtered
        .iter()
        .map(|s| {
            vec![
                format!("{}...", slice16(&s.id, 8)),
                "claude".to_owned(),
                if s.title.is_empty() { "(untitled)".to_owned() } else { s.title.clone() },
                "-".to_owned(),
                locale_string(&s.created_at),
            ]
        })
        .collect();
    print_table(&["ID", "Provider", "Title", "Project", "Date"], &rows);
}
