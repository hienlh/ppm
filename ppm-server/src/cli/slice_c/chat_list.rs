//! `ppm chat list` (`chat-cmd.ts`): the chat sessions PPM can find, newest activity first.
//!
//! The reference asks `chatService.listSessions()` with no folder, which answers Claude's 50 newest transcripts with
//! no project name, so `--project` never matched and no other provider was listed (ppm/192). This lists what the
//! sidebar lists for each registered project (`list_sessions_inner`, every provider), plus the Claude transcripts of
//! folders no project covers, with `-` for their project. Read only; no server is involved.

use super::project_ctx::{open_db_readonly_if_present, read_projects_readonly, table_exists, C_RESET, C_YELLOW};
use super::schedule::slice16;
use crate::{
    cli::{
        client::CliContext,
        slice_d::cmdr::{Cmd, Matches},
    },
    platform::claude_config_dir,
};
use chrono::TimeZone;
use rusqlite::{Connection, OptionalExtension};
use std::{
    collections::HashSet,
    path::{Path, PathBuf},
};

const C_BOLD: &str = "\x1b[1m";
/// The SDK's first page.
const LISTED: usize = 50;

pub(super) fn list_command() -> Cmd {
    Cmd::new("list", "List all chat sessions").opt("-p, --project <name>", "Filter by project name")
}

pub(super) struct Listed {
    pub id: String,
    provider: String,
    title: String,
    /// `-` for a chat no registered project covers.
    project: String,
    at_ms: i64,
    /// The time shown, the one `at_ms` sorts by.
    at: String,
}

impl Listed {
    fn claude(id: String, title: String, at_ms: i64, at: String) -> Self {
        Self { id, provider: "claude".into(), title, project: "-".into(), at_ms, at }
    }

    /// One row of the sidebar's list, dated by its last activity.
    fn from_row(row: &serde_json::Value, project: &str) -> Option<Self> {
        let text = |key: &str| row[key].as_str().filter(|t| !t.is_empty());
        let at = text("updatedAt").or_else(|| text("createdAt")).unwrap_or_default().to_owned();
        Some(Self {
            id: text("id")?.to_owned(),
            provider: text("providerId").unwrap_or("claude").to_owned(),
            title: text("title").unwrap_or_default().to_owned(),
            project: project.to_owned(),
            at_ms: crate::design_crud::jsdate::parse_ms(&at).unwrap_or(0),
            at,
        })
    }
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

/// Every Claude transcript under the config directory's `projects/`, newest first, one per id. `chat send` and
/// `chat resume` find their chat among these: Claude's only, unlike what `chat list` shows.
pub(super) fn claude_sessions(ctx: &CliContext) -> Vec<Listed> {
    crate::chat::sdk_host::init_cli(open_db_readonly_if_present(ctx).ok().flatten().as_ref(), &ctx.home);
    claude_sessions_outside(ctx, &[])
}

/// [`claude_sessions`] without the chats of the folders `listed` names. `sdk_host::init_cli` has run.
fn claude_sessions_outside(ctx: &CliContext, listed: &[String]) -> Vec<Listed> {
    let all = if crate::chat::sdk_host::enabled() { sdk_listed(listed) } else { disk_listed(listed) };
    with_ppm_titles(ctx, all)
}

/// With the SDK host on: the SDK's `listSessions({ limit: 50 })` itself, titled `customTitle ?? summary ??
/// firstPrompt || "Chat"`. A failed listing lists no Claude chat (TS falls back to the live sessions, none in a CLI).
fn sdk_listed(skip: &[String]) -> Vec<Listed> {
    let listed = match crate::chat::sdk_host::list_sessions(None, LISTED as u64, 0) {
        Ok(listed) => listed,
        Err(e) => {
            eprintln!("[WARN] listSessions failed dir=(all): {e}");
            return Vec::new();
        }
    };
    listed
        .iter()
        .filter(|info| !info["cwd"].as_str().is_some_and(|cwd| skip.iter().any(|p| p == cwd)))
        .filter_map(|info| {
            let id = info["sessionId"].as_str()?.to_owned();
            let title = crate::chat::sdk_host::info_title(info).filter(|t| !t.is_empty()).unwrap_or_else(|| "Chat".into());
            let created_at = crate::chat::sdk_host::info_time(info);
            let at_ms = info["lastModified"].as_f64().unwrap_or(0.0) as i64;
            Some(Listed::claude(id, title, at_ms, created_at))
        })
        .collect()
}

fn disk_listed(skip: &[String]) -> Vec<Listed> {
    let Some(base) = claude_config_dir() else { return Vec::new() };
    let Ok(entries) = std::fs::read_dir(base.join("projects")) else { return Vec::new() };
    let mut all = Vec::new();
    let mut seen = HashSet::new();
    let skip: HashSet<PathBuf> = skip.iter().map(|p| crate::chat::history::project_transcript_dir_in(&base, p)).collect();
    let mut dirs: Vec<_> = entries.flatten().map(|e| e.path()).filter(|p| p.is_dir() && !skip.contains(p)).collect();
    dirs.sort();
    for dir in dirs {
        for (id, title, created_at) in crate::chat::history::list_disk_claude_sessions(&dir) {
            if !seen.insert(id.clone()) {
                continue;
            }
            let at_ms = chrono::DateTime::parse_from_rfc3339(&created_at).map(|t| t.timestamp_millis()).unwrap_or(0);
            all.push(Listed::claude(id, title, at_ms, created_at));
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

/// The ids of one project's chats of a kind PPM keeps in a table of its own, by the id they are listed under.
fn ids_where(db: &Connection, sql: &str, project: &str) -> HashSet<String> {
    db.prepare(sql)
        .and_then(|mut st| st.query_map([project], |r| r.get::<_, String>(0))?.collect())
        .unwrap_or_default()
}

/// What the sidebar lists for each registered project (and the PPM Assistant's), or for `wanted` alone, and the
/// folders that were listed. A project that cannot be read is named on stderr and left to the transcript listing.
fn project_sessions(ctx: &CliContext, db: &Connection, wanted: Option<&str>) -> (Vec<Listed>, Vec<String>) {
    let mut projects = read_projects_readonly(ctx).unwrap_or_else(|e| {
        eprintln!("[WARN] chat list: {e}");
        Vec::new()
    });
    // `chat_project_path` would create the Assistant's folder: a list command only reads one that exists.
    let assistant = crate::api::assistant_work_dir(&ctx.home);
    if Path::new(&assistant).is_dir() {
        projects.push((crate::assistant::sessions::PROJECT.to_owned(), assistant.to_string_lossy().into_owned()));
    }
    projects.retain(|(name, _)| wanted.is_none_or(|w| w == name));

    let (mut all, mut folders, mut foreign) = (Vec::new(), Vec::new(), Vec::new());
    for (name, path) in projects {
        // No limit: the sidebar's order (pinned, then creation) is not this list's.
        let list = match crate::chat::sessions::list_sessions_inner(db, &ctx.home, &name, None, "", usize::MAX, 0, None) {
            Ok(list) => list,
            Err(e) => {
                eprintln!("[WARN] chat list: project {name}: {}", e.1);
                continue;
            }
        };
        // Cursor's listing answers every chat on the machine to whichever project asks.
        let mut cursor: HashSet<String> = crate::cursor::list_project_disk_sessions(&path).into_iter().map(|c| c.0).collect();
        cursor.extend(ids_where(db, "SELECT coalesce(c.cli_id,s.id) FROM chat_sessions s JOIN cursor_sessions c ON c.id=s.id WHERE s.project=?1", &name));
        for row in list["sessions"].as_array().into_iter().flatten() {
            let Some(chat) = Listed::from_row(row, &name) else { continue };
            if chat.provider == "cursor" && !cursor.contains(&chat.id) {
                foreign.push(Listed { project: "-".into(), ..chat });
            } else {
                all.push(chat);
            }
        }
        folders.push(path);
    }
    if wanted.is_none() {
        all.append(&mut foreign);
    }
    (all, folders)
}

/// Newest activity first, one row per id (a chat with a project before the same one without), the first page.
fn newest(mut all: Vec<Listed>) -> Vec<Listed> {
    let mut seen = HashSet::new();
    all.retain(|c| seen.insert(c.id.clone()));
    all.sort_by(|a, b| b.at_ms.cmp(&a.at_ms));
    all.truncate(LISTED);
    all
}

fn listed(ctx: &CliContext, wanted: Option<&str>) -> Vec<Listed> {
    let db = open_db_readonly_if_present(ctx).ok().flatten();
    crate::chat::sdk_host::init_cli(db.as_ref(), &ctx.home);
    let db = db.filter(|db| table_exists(db, "chat_sessions").unwrap_or(false));
    let (mut all, folders) = db.as_ref().map(|db| project_sessions(ctx, db, wanted)).unwrap_or_default();
    if wanted.is_none() {
        // PPM's internal chats are no user's chat: the sidebar skips them, and so does this.
        let internal = db
            .as_ref()
            .map(|db| {
                db.prepare("SELECT id FROM internal_chats")
                    .and_then(|mut st| st.query_map([], |r| r.get::<_, String>(0))?.collect::<rusqlite::Result<HashSet<_>>>())
                    .unwrap_or_default()
            })
            .unwrap_or_default();
        all.extend(claude_sessions_outside(ctx, &folders).into_iter().filter(|c| !internal.contains(&c.id)));
    }
    newest(all)
}

pub(super) async fn run(ctx: CliContext, m: &Matches) {
    let filtered = listed(&ctx, m.value("--project").filter(|p| !p.is_empty()));
    if filtered.is_empty() {
        println!("{C_YELLOW}No sessions found.{C_RESET}");
        return;
    }
    let rows: Vec<Vec<String>> = filtered
        .iter()
        .map(|s| {
            vec![
                format!("{}...", slice16(&s.id, 8)),
                s.provider.clone(),
                if s.title.is_empty() { "(untitled)".to_owned() } else { s.title.clone() },
                s.project.clone(),
                locale_string(&s.at),
            ]
        })
        .collect();
    print_table(&["ID", "Provider", "Title", "Project", "Date"], &rows);
}
