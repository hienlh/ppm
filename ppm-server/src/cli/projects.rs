//! `ppm projects` CLI command group (`b22b8718:src/cli/commands/projects.ts`,
//! `projects-cmd-edit.ts`, `projects-cmd-request.ts`):
//! `list`, `add`, `remove`, `rename`, `move`, `color`, `icon`, `reorder`, `clone`,
//! `settings get`, `settings set`.

use super::{
    client::{build_multipart_file, in_ai_chat, CliClient, CliContext, ClientError},
    direct,
    print_banner,
};
use crate::{
    assistant::private_paths::{folder_refusal, resolve as lexical_resolve, Places},
    platform, storage,
};
use percent_encoding::{utf8_percent_encode, AsciiSet, NON_ALPHANUMERIC};
use regex::Regex;
use rusqlite::OptionalExtension;
use serde_json::{json, Map, Value};
use std::{
    fs,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::OnceLock,
    time::Duration,
};

const DEFAULT_TIMEOUT: Duration = Duration::from_secs(15);
const CLONE_TIMEOUT: Duration = Duration::from_secs(10 * 60);
const MAX_ICON_BYTES: u64 = 2_000_000;

/// Exact JS `encodeURIComponent` unescaped set: `A-Z a-z 0-9 - _ . ! ~ * ' ( )`.
const ENCODE_URI_COMPONENT: &AsciiSet = &NON_ALPHANUMERIC
    .remove(b'-')
    .remove(b'_')
    .remove(b'.')
    .remove(b'!')
    .remove(b'~')
    .remove(b'*')
    .remove(b'\'')
    .remove(b'(')
    .remove(b')');

fn fail(msg: &str) -> ! {
    eprintln!("Error: {msg}");
    std::process::exit(1);
}

fn project_sub(name: &str, suffix: &str) -> String {
    format!("/{}{suffix}", utf8_percent_encode(name, ENCODE_URI_COMPONENT))
}

fn has_json_flag(args: &[String]) -> bool {
    args.iter().any(|a| a == "--json")
}

fn expand_tilde(raw: &str) -> PathBuf {
    if let Some(home) = platform::user_home_dir() {
        if raw == "~" {
            return home;
        }
        if let Some(rest) = raw.strip_prefix("~/").or_else(|| raw.strip_prefix("~\\")) {
            return home.join(rest);
        }
    }
    PathBuf::from(raw)
}

fn resolve_cli_path(raw: &str) -> PathBuf {
    lexical_resolve(Path::new(raw))
}

/// Advisory folder guard matching TS `refuseFolderFromAiChat` (`projects-cmd-request.ts`).
pub(crate) fn ai_chat_folder_refusal(ppm_dir: &Path, abs: &Path, verb: &str) -> Option<String> {
    if !in_ai_chat() {
        return None;
    }
    ai_chat_folder_refusal_with(abs, &Places::live(ppm_dir), verb)
}

pub(crate) fn ai_chat_folder_refusal_with(
    abs: &Path,
    places: &Places,
    verb: &str,
) -> Option<String> {
    let refusal = folder_refusal(abs, places)?;
    Some(format!(
        "Not {verb}: {refusal} An AI chat does not register such a folder; the user can add it themselves from PPM's project switcher."
    ))
}

/// Matches TS `imageKind` (`projects-cmd-edit.ts`): PNG, JPEG, GIF8, or RIFF..WEBP.
pub(crate) fn detect_image_kind(bytes: &[u8]) -> Option<&'static str> {
    if bytes.len() >= 4 && bytes[0] == 0x89 && &bytes[1..4] == b"PNG" {
        return Some("png");
    }
    if bytes.len() >= 3 && bytes[0] == 0xff && bytes[1] == 0xd8 && bytes[2] == 0xff {
        return Some("jpeg");
    }
    if bytes.len() >= 4 && &bytes[0..4] == b"GIF8" {
        return Some("gif");
    }
    if bytes.len() >= 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        return Some("webp");
    }
    None
}

/// Matches TS `repoNameFromCloneUrl` (`git.service.ts`).
pub(crate) fn repo_name_from_clone_url(url: &str) -> Option<String> {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| Regex::new(r"[/:]([^/:]+?)(?:\.git)?\s*$").unwrap());
    re.captures(url)
        .and_then(|c| c.get(1))
        .map(|m| m.as_str().to_owned())
        .filter(|s| !s.is_empty())
}

/// Matches TS `HEX_COLOR = /^#?[0-9a-fA-F]{6}$/` (`projects-cmd-edit.ts`).
pub(crate) fn parse_project_color(raw: &str) -> Result<Option<String>, String> {
    if raw.eq_ignore_ascii_case("none") {
        return Ok(None);
    }
    let hex = raw.strip_prefix('#').unwrap_or(raw);
    if hex.len() == 6 && hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Ok(Some(format!("#{}", hex.to_ascii_lowercase())));
    }
    Err(format!("\"{raw}\" is not a colour: give #rrggbb, or none"))
}

/// Matches TS settings key regex `/^[A-Za-z][\w]*(\.[A-Za-z][\w]*)*$/` (JS ASCII `\w`) and `settingsValue`.
pub(crate) fn build_settings_patch(key: &str, raw_value: &str) -> Result<Value, String> {
    static KEY_RE: OnceLock<Regex> = OnceLock::new();
    let re = KEY_RE
        .get_or_init(|| Regex::new(r"^[A-Za-z][A-Za-z0-9_]*(\.[A-Za-z][A-Za-z0-9_]*)*$").unwrap());
    if !re.is_match(key) {
        return Err(format!("\"{key}\" is not a settings key"));
    }
    let typed: Value =
        serde_json::from_str(raw_value).unwrap_or_else(|_| Value::String(raw_value.to_owned()));
    let mut root = Value::Object(Map::new());
    let parts: Vec<&str> = key.split('.').collect();
    let mut cur = &mut root;
    for part in &parts[..parts.len() - 1] {
        cur[*part] = Value::Object(Map::new());
        cur = cur.get_mut(*part).expect("just inserted");
    }
    cur[parts[parts.len() - 1]] = typed;
    Ok(root)
}

/// Strictly read-only project list from SQLite without initializing or migrating the DB.
fn read_projects_readonly(ctx: &CliContext) -> Result<Vec<(String, String)>, String> {
    match fs::symlink_metadata(&ctx.db_path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(format!("Failed to inspect {}: {e}", ctx.db_path.display())),
        Ok(_) => {}
    }
    let db = storage::open_db_file_readonly(&ctx.home, &ctx.db_file)
        .map_err(|e| format!("Failed to read {}: {e}", ctx.db_path.display()))?;
    let has_table: bool = db
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='projects')",
            [],
            |r| r.get(0),
        )
        .map_err(|e| format!("Failed to read {}: {e}", ctx.db_path.display()))?;
    if !has_table {
        return Ok(Vec::new());
    }
    let mut stmt = db
        .prepare("SELECT name, path FROM projects ORDER BY sort_order, rowid")
        .map_err(|e| format!("Failed to read {}: {e}", ctx.db_path.display()))?;
    let rows = stmt
        .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))
        .map_err(|e| format!("Failed to read {}: {e}", ctx.db_path.display()))?
        .collect::<rusqlite::Result<Vec<_>>>()
        .map_err(|e| format!("Failed to read {}: {e}", ctx.db_path.display()))?;
    Ok(rows)
}

/// Strictly read-only per-project settings lookup matching `files/filters.rs:load_project`.
fn read_project_settings_readonly(ctx: &CliContext, name: &str) -> Result<Value, String> {
    match fs::symlink_metadata(&ctx.db_path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return Err(format!("Project not found: {name}"));
        }
        Err(e) => return Err(format!("Failed to inspect {}: {e}", ctx.db_path.display())),
        Ok(_) => {}
    }
    let db = storage::open_db_file_readonly(&ctx.home, &ctx.db_file)
        .map_err(|e| format!("Failed to read {}: {e}", ctx.db_path.display()))?;
    let has_table = |t: &str| -> Result<bool, String> {
        db.query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name=?1)",
            [t],
            |r| r.get(0),
        )
        .map_err(|e| format!("Failed to read {}: {e}", ctx.db_path.display()))
    };
    if !has_table("projects")? {
        return Err(format!("Project not found: {name}"));
    }
    let stored: Option<Option<String>> = db
        .query_row("SELECT filters FROM projects WHERE name=?1", [name], |r| {
            r.get(0)
        })
        .optional()
        .map_err(|e| format!("Failed to read {}: {e}", ctx.db_path.display()))?;
    let filters = stored.ok_or_else(|| format!("Project not found: {name}"))?;
    let mut result = json!({});
    if let Some(raw) = filters {
        result["files"] = serde_json::from_str(&raw).map_err(|e| e.to_string())?;
    }
    if has_table("project_settings")? {
        let extra: Option<String> = db
            .query_row(
                "SELECT extra FROM project_settings WHERE name=?1",
                [name],
                |r| r.get(0),
            )
            .optional()
            .map_err(|e| format!("Failed to read {}: {e}", ctx.db_path.display()))?;
        if let Some(raw) = extra {
            if let Value::Object(m) = serde_json::from_str(&raw).map_err(|e| e.to_string())? {
                result.as_object_mut().unwrap().extend(m);
            }
        }
    }
    Ok(result)
}

fn parse_git_porcelain_branch_and_dirty(output: &str) -> (String, bool) {
    let mut lines = output.lines();
    let branch = match lines.next() {
        Some(hdr) if hdr.starts_with("## ") => {
            let rest = &hdr[3..];
            if let Some(b) = rest.strip_prefix("No commits yet on ") {
                b.trim().to_owned()
            } else if let Some(b) = rest.strip_prefix("Initial commit on ") {
                b.trim().to_owned()
            } else if rest.starts_with("HEAD (no branch)") {
                "HEAD".to_owned()
            } else {
                let left = rest.split("...").next().unwrap_or("").trim();
                if left.is_empty() {
                    "-".to_owned()
                } else {
                    left.to_owned()
                }
            }
        }
        _ => "-".to_owned(),
    };
    let dirty = lines.any(|l| !l.trim().is_empty());
    (branch, dirty)
}

fn git_branch_and_status(path: &str) -> (String, &'static str) {
    let out = Command::new("git")
        .args(["-C", path, "--no-optional-locks", "status", "--porcelain=v1", "-b"])
        .env("GIT_TERMINAL_PROMPT", "0")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .output();
    match out {
        Ok(o) if o.status.success() => {
            let text = String::from_utf8_lossy(&o.stdout);
            let (branch, dirty) = parse_git_porcelain_branch_and_dirty(&text);
            (branch, if dirty { "dirty" } else { "clean" })
        }
        _ => ("-".to_owned(), "no git"),
    }
}

fn print_table(headers: &[&str], rows: &[Vec<String>]) {
    let mut widths: Vec<usize> = headers.iter().map(|h| h.chars().count()).collect();
    for row in rows {
        for (i, cell) in row.iter().enumerate() {
            if let Some(w) = widths.get_mut(i) {
                *w = (*w).max(cell.chars().count());
            }
        }
    }
    let sep: String = widths
        .iter()
        .map(|w| "-".repeat(w + 2))
        .collect::<Vec<_>>()
        .join("+");
    let header_line: String = headers
        .iter()
        .enumerate()
        .map(|(i, h)| format!(" {:width$} ", h, width = widths[i]))
        .collect::<Vec<_>>()
        .join("|");
    println!("+{sep}+");
    println!("|{header_line}|");
    println!("+{sep}+");
    for row in rows {
        let line: String = row
            .iter()
            .enumerate()
            .map(|(i, cell)| format!(" {:width$} ", cell, width = widths[i]))
            .collect::<Vec<_>>()
            .join("|");
        println!("|{line}|");
    }
    println!("+{sep}+");
}

fn norm_path_for_compare(p: &str) -> String {
    let resolved = resolve_cli_path(p).to_string_lossy().into_owned();
    if cfg!(windows) {
        resolved.to_ascii_lowercase()
    } else {
        resolved
    }
}

async fn project_name_for(client: &mut CliClient, name_or_path: &str) -> Result<String, String> {
    let list: Vec<(String, String)> = match client
        .request("GET", "/projects", None, DEFAULT_TIMEOUT)
        .await
    {
        Ok(v) => v
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|item| {
                Some((
                    item["name"].as_str()?.to_owned(),
                    item["path"].as_str()?.to_owned(),
                ))
            })
            .collect(),
        Err(ClientError::ServerDown(_)) => read_projects_readonly(client.context())?,
        Err(other) => return Err(other.to_string()),
    };

    if list.iter().any(|(n, _)| n == name_or_path) {
        return Ok(name_or_path.to_owned());
    }
    let target = norm_path_for_compare(name_or_path);
    list.into_iter()
        .find(|(_, p)| norm_path_for_compare(p) == target)
        .map(|(n, _)| n)
        .ok_or_else(|| format!("Project not found: {name_or_path}"))
}

fn print_projects_help() {
    println!(
        "Usage: ppm projects [options] [command]\n\n\
         Manage registered projects\n\n\
         Options:\n\
         \x20 -h, --help                    display help for command\n\n\
         Commands:\n\
         \x20 list [options]                List all registered projects\n\
         \x20 add [options] <path>          Add a project to the registry\n\
         \x20 remove <name>                 Remove a project from the registry (by name or folder)\n\
         \x20 rename <name> <newName>       Rename a project\n\
         \x20 move <name> <path>            Point a project at another folder\n\
         \x20 color <name> <color>          Set a project's colour (#rrggbb), or `none` to clear it\n\
         \x20 icon [options] <name> [file]  Set a project's icon (PNG/JPEG/GIF/WebP, <=2 MB) or --clear\n\
         \x20 reorder <names...>            Put projects in this order\n\
         \x20 clone [options] <url> <dir>   Clone a git repo into <dir>/<name> and register it\n\
         \x20 settings                      Per-project settings (file filters)\n\
         \x20 help [command]                display help for command"
    );
}

fn print_settings_help() {
    println!(
        "Usage: ppm projects settings [options] [command]\n\n\
         Per-project settings (file filters)\n\n\
         Options:\n\
         \x20 -h, --help                display help for command\n\n\
         Commands:\n\
         \x20 get [options] <name>      Print a project's settings as JSON\n\
         \x20 set <name> <key> <value>  Set one setting by its dotted key"
    );
}

pub(crate) async fn cmd_projects(ctx: CliContext, args: &[String]) {
    let Some(sub) = args.first().map(String::as_str) else {
        print_projects_help();
        return;
    };
    let rest = &args[1..];
    match sub {
        "-h" | "--help" | "help" => {
            print_projects_help();
            return;
        }
        "list" => {
            if super::leaf_help::help_requested("projects list", rest) {
                println!(
                    "Usage: ppm projects list [options]\n\n\
                     List all registered projects\n\n\
                     Options:\n\
                     \x20 --json      Output as JSON\n\
                     \x20 -h, --help  display help for command"
                );
                return;
            }
            let mut json_mode = false;
            for tok in rest {
                match tok.as_str() {
                    "--json" => json_mode = true,
                    other => fail(&format!("unknown option '{other}'")),
                }
            }
            if !json_mode {
                print_banner();
            }
            let list = match read_projects_readonly(&ctx) {
                Ok(l) => l,
                Err(e) => fail(&e),
            };
            if json_mode {
                let items: Vec<Value> = list
                    .into_iter()
                    .map(|(name, path)| json!({ "name": name, "path": path }))
                    .collect();
                println!(
                    "{}",
                    serde_json::to_string_pretty(&items).unwrap_or_else(|_| "[]".into())
                );
                return;
            }
            if list.is_empty() {
                println!("No projects registered. Run: ppm init");
                return;
            }
            let rows: Vec<Vec<String>> = list
                .into_iter()
                .map(|(name, path)| {
                    let (branch, status) = git_branch_and_status(&path);
                    vec![name, path, branch, status.to_owned()]
                })
                .collect();
            print_table(&["Name", "Path", "Branch", "Status"], &rows);
        }
        "add" => {
            if super::leaf_help::help_requested("projects add", rest) {
                println!(
                    "Usage: ppm projects add [options] <path>\n\n\
                     Add a project to the registry, through the running PPM when one holds the database\n\n\
                     Options:\n\
                     \x20 -n, --name <name>  Project name (defaults to folder name)\n\
                     \x20 -h, --help         display help for command"
                );
                return;
            }
            let mut name_opt: Option<String> = None;
            let mut positionals: Vec<String> = Vec::new();
            let mut i = 0;
            while i < rest.len() {
                match rest[i].as_str() {
                    "-n" | "--name" => {
                        let Some(val) = rest.get(i + 1) else {
                            fail(&format!("option '{}' argument missing", rest[i]));
                        };
                        name_opt = Some(val.clone());
                        i += 2;
                    }
                    other if other.starts_with("--name=") => {
                        name_opt = Some(other["--name=".len()..].to_owned());
                        i += 1;
                    }
                    other if other.starts_with('-') && other != "-" => {
                        fail(&format!("unknown option '{other}'"));
                    }
                    _ => {
                        positionals.push(rest[i].clone());
                        i += 1;
                    }
                }
            }
            let Some(project_path) = positionals.first() else {
                fail("missing required argument 'path'");
            };
            if positionals.len() > 1 {
                fail(&format!("too many arguments: '{}'", positionals[1]));
            }
            print_banner();
            let abs = resolve_cli_path(project_path);
            if let Some(why) = ai_chat_folder_refusal(&ctx.home, &abs, "added") {
                fail(&why);
            }
            let mut body = json!({ "path": abs.to_string_lossy() });
            if let Some(n) = name_opt {
                body["name"] = json!(n);
            }
            let mut client = CliClient::new(ctx);
            match direct::request_with_fallback(
                &mut client,
                "POST",
                "/projects",
                Some(body),
                DEFAULT_TIMEOUT,
            )
            .await
            {
                Ok(entry) => {
                    let n = entry["name"].as_str().unwrap_or("");
                    let p = entry["path"].as_str().unwrap_or("");
                    println!("Added project: {n} → {p}");
                }
                Err(e) => fail(&e.to_string()),
            }
        }
        "remove" => {
            if super::leaf_help::help_requested("projects remove", rest) {
                println!(
                    "Usage: ppm projects remove <name>\n\n\
                     Remove a project from the registry (by name or folder); its files stay on disk\n\n\
                     Options:\n\
                     \x20 -h, --help  display help for command"
                );
                return;
            }
            if rest.is_empty() {
                fail("missing required argument 'name'");
            }
            if rest.len() > 1 {
                fail(&format!("too many arguments: '{}'", rest[1]));
            }
            print_banner();
            let mut client = CliClient::new(ctx);
            let name = match project_name_for(&mut client, &rest[0]).await {
                Ok(n) => n,
                Err(e) => fail(&e),
            };
            let sub_path = format!("/projects{}", project_sub(&name, ""));
            match direct::request_with_fallback(
                &mut client,
                "DELETE",
                &sub_path,
                None,
                DEFAULT_TIMEOUT,
            )
            .await
            {
                Ok(_) => println!("Removed project: {name}"),
                Err(e) => fail(&e.to_string()),
            }
        }
        "rename" => {
            if super::leaf_help::help_requested("projects rename", rest) {
                println!(
                    "Usage: ppm projects rename <name> <newName>\n\n\
                     Rename a project; its chats and settings stay with it\n\n\
                     Options:\n\
                     \x20 -h, --help  display help for command"
                );
                return;
            }
            if rest.len() < 2 {
                fail("missing required arguments '<name> <newName>'");
            }
            if rest.len() > 2 {
                fail(&format!("too many arguments: '{}'", rest[2]));
            }
            print_banner();
            let (name, new_name) = (&rest[0], &rest[1]);
            let mut client = CliClient::new(ctx);
            let sub_path = format!("/projects{}", project_sub(name, ""));
            match direct::request_with_fallback(
                &mut client,
                "PATCH",
                &sub_path,
                Some(json!({ "name": new_name })),
                DEFAULT_TIMEOUT,
            )
            .await
            {
                Ok(p) => {
                    let final_name = p["name"].as_str().unwrap_or(new_name);
                    println!("Renamed: {name} → {final_name}");
                }
                Err(e) => fail(&e.to_string()),
            }
        }
        "move" => {
            if super::leaf_help::help_requested("projects move", rest) {
                println!(
                    "Usage: ppm projects move <name> <path>\n\n\
                     Point a project at another folder; the old folder is left as it is\n\n\
                     Options:\n\
                     \x20 -h, --help  display help for command"
                );
                return;
            }
            if rest.len() < 2 {
                fail("missing required arguments '<name> <path>'");
            }
            if rest.len() > 2 {
                fail(&format!("too many arguments: '{}'", rest[2]));
            }
            print_banner();
            let (name, new_path) = (&rest[0], &rest[1]);
            let abs = resolve_cli_path(new_path);
            if let Some(why) = ai_chat_folder_refusal(&ctx.home, &abs, "moved") {
                fail(&why);
            }
            let mut client = CliClient::new(ctx);
            let sub_path = format!("/projects{}", project_sub(name, ""));
            match direct::request_with_fallback(
                &mut client,
                "PATCH",
                &sub_path,
                Some(json!({ "path": abs.to_string_lossy() })),
                DEFAULT_TIMEOUT,
            )
            .await
            {
                Ok(p) => {
                    let pn = p["name"].as_str().unwrap_or(name);
                    let pp = p["path"].as_str().unwrap_or("");
                    println!("Moved: {pn} → {pp}");
                }
                Err(e) => fail(&e.to_string()),
            }
        }
        "color" => {
            if super::leaf_help::help_requested("projects color", rest) {
                println!(
                    "Usage: ppm projects color <name> <color>\n\n\
                     Set a project's colour (#rrggbb), or `none` to clear it\n\n\
                     Options:\n\
                     \x20 -h, --help  display help for command"
                );
                return;
            }
            if rest.len() < 2 {
                fail("missing required arguments '<name> <color>'");
            }
            if rest.len() > 2 {
                fail(&format!("too many arguments: '{}'", rest[2]));
            }
            print_banner();
            let (name, raw_color) = (&rest[0], &rest[1]);
            let value = match parse_project_color(raw_color) {
                Ok(v) => v,
                Err(e) => fail(&e),
            };
            let mut client = CliClient::new(ctx);
            let sub_path = format!("/projects{}", project_sub(name, "/color"));
            let body = match &value {
                Some(c) => json!({ "color": c }),
                None => json!({ "color": Value::Null }),
            };
            match direct::request_with_fallback(
                &mut client,
                "PATCH",
                &sub_path,
                Some(body),
                DEFAULT_TIMEOUT,
            )
            .await
            {
                Ok(_) => println!("Colour: {name} → {}", value.as_deref().unwrap_or("none")),
                Err(e) => fail(&e.to_string()),
            }
        }
        "icon" => {
            if super::leaf_help::help_requested("projects icon", rest) {
                println!(
                    "Usage: ppm projects icon [options] <name> [file]\n\n\
                     Set a project's icon from a PNG, JPEG, GIF or WebP file (2 MB at most), or --clear it\n\n\
                     Options:\n\
                     \x20 --clear     Remove the project's icon\n\
                     \x20 -h, --help  display help for command"
                );
                return;
            }
            let mut clear = false;
            let mut positionals: Vec<String> = Vec::new();
            for tok in rest {
                match tok.as_str() {
                    "--clear" => clear = true,
                    other if other.starts_with('-') && other != "-" => {
                        fail(&format!("unknown option '{other}'"));
                    }
                    _ => positionals.push(tok.clone()),
                }
            }
            let Some(name) = positionals.first() else {
                fail("missing required argument 'name'");
            };
            let file_opt = positionals.get(1);
            if positionals.len() > 2 {
                fail(&format!("too many arguments: '{}'", positionals[2]));
            }
            print_banner();
            let mut client = CliClient::new(ctx);
            let sub_path = format!("/projects{}", project_sub(name, "/image"));
            if clear {
                if file_opt.is_some() {
                    fail("Give a file or --clear, not both");
                }
                match direct::request_with_fallback(
                    &mut client,
                    "DELETE",
                    &sub_path,
                    None,
                    DEFAULT_TIMEOUT,
                )
                .await
                {
                    Ok(_) => println!("Icon cleared: {name}"),
                    Err(e) => fail(&e.to_string()),
                }
                return;
            }
            let Some(file) = file_opt else {
                fail("Give an image file, or --clear");
            };
            let abs = resolve_cli_path(file);
            let meta = match fs::metadata(&abs) {
                Ok(m) if m.is_file() => m,
                _ => fail(&format!("No file at {}", abs.display())),
            };
            let base = Path::new(file)
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or(file);
            if meta.len() > MAX_ICON_BYTES {
                fail(&format!("{base} is larger than 2 MB"));
            }
            let bytes = match fs::read(&abs) {
                Ok(b) => b,
                Err(e) => fail(&format!("Failed to read {}: {e}", abs.display())),
            };
            let Some(kind) = detect_image_kind(&bytes) else {
                fail(&format!("{base} is not a PNG, JPEG, GIF or WebP image"));
            };
            let mime = format!("image/{kind}");
            let (ct, payload) = build_multipart_file("file", base, &mime, &bytes);
            match direct::request_raw_with_fallback(
                &mut client,
                "POST",
                &sub_path,
                Some(&ct),
                Some(&payload),
                DEFAULT_TIMEOUT,
            )
            .await
            {
                Ok(_) => println!("Icon set: {name}"),
                Err(e) => fail(&e.to_string()),
            }
        }
        "reorder" => {
            if super::leaf_help::help_requested("projects reorder", rest) {
                println!(
                    "Usage: ppm projects reorder <names...>\n\n\
                     Put projects in this order; projects not named keep their order after them\n\n\
                     Options:\n\
                     \x20 -h, --help  display help for command"
                );
                return;
            }
            if rest.is_empty() {
                fail("missing required argument 'names'");
            }
            print_banner();
            let mut client = CliClient::new(ctx);
            match direct::request_with_fallback(
                &mut client,
                "PATCH",
                "/projects/reorder",
                Some(json!({ "order": rest })),
                DEFAULT_TIMEOUT,
            )
            .await
            {
                Ok(r) => {
                    let count = r["reordered"].as_u64().unwrap_or(0);
                    println!("Reordered: {count} projects");
                }
                Err(e) => fail(&e.to_string()),
            }
        }
        "clone" => {
            if super::leaf_help::help_requested("projects clone", rest) {
                println!(
                    "Usage: ppm projects clone [options] <url> <dir>\n\n\
                     Clone a git repository into <dir>/<name> and register it as a project\n\n\
                     Options:\n\
                     \x20 -n, --name <name>  Folder and project name (defaults to the repository's name)\n\
                     \x20 -h, --help         display help for command"
                );
                return;
            }
            let mut name_opt: Option<String> = None;
            let mut positionals: Vec<String> = Vec::new();
            let mut i = 0;
            while i < rest.len() {
                match rest[i].as_str() {
                    "-n" | "--name" => {
                        let Some(val) = rest.get(i + 1) else {
                            fail(&format!("option '{}' argument missing", rest[i]));
                        };
                        name_opt = Some(val.clone());
                        i += 2;
                    }
                    other if other.starts_with("--name=") => {
                        name_opt = Some(other["--name=".len()..].to_owned());
                        i += 1;
                    }
                    other if other.starts_with('-') && other != "-" => {
                        fail(&format!("unknown option '{other}'"));
                    }
                    _ => {
                        positionals.push(rest[i].clone());
                        i += 1;
                    }
                }
            }
            if positionals.len() < 2 {
                fail("missing required arguments '<url> <dir>'");
            }
            if positionals.len() > 2 {
                fail(&format!("too many arguments: '{}'", positionals[2]));
            }
            print_banner();
            let (url, dir) = (&positionals[0], &positionals[1]);
            let parent = lexical_resolve(&expand_tilde(dir));
            let folder = name_opt
                .clone()
                .filter(|s| !s.is_empty())
                .or_else(|| repo_name_from_clone_url(url))
                .unwrap_or_else(|| {
                    fail("Cannot tell the repository's name from the URL; pass --name")
                });
            let dest = parent.join(&folder);
            if let Some(why) = ai_chat_folder_refusal(&ctx.home, &dest, "cloned") {
                fail(&why);
            }
            let mut body = json!({
                "url": url,
                "targetDir": parent.to_string_lossy(),
            });
            if let Some(n) = name_opt {
                body["name"] = json!(n);
            }
            let mut client = CliClient::new(ctx);
            match direct::request_with_fallback(
                &mut client,
                "POST",
                "/projects/git/clone",
                Some(body),
                CLONE_TIMEOUT,
            )
            .await
            {
                Ok(r) => {
                    let pname = r["project"]["name"].as_str().unwrap_or(&folder);
                    let ppath = r["path"].as_str().unwrap_or("");
                    println!("Cloned: {pname} → {ppath}");
                }
                Err(e) => fail(&e.to_string()),
            }
        }
        "settings" => {
            cmd_projects_settings(ctx, rest).await;
        }
        other => {
            eprintln!("error: unknown command '{other}'");
            std::process::exit(1);
        }
    }
}

async fn cmd_projects_settings(ctx: CliContext, args: &[String]) {
    let Some(sub) = args.first().map(String::as_str) else {
        print_settings_help();
        return;
    };
    let rest = &args[1..];
    match sub {
        "-h" | "--help" | "help" => {
            print_settings_help();
        }
        "get" => {
            if super::leaf_help::help_requested("projects settings get", rest) {
                println!(
                    "Usage: ppm projects settings get [options] <name>\n\n\
                     Print a project's settings as JSON\n\n\
                     Options:\n\
                     \x20 --json      Print the JSON alone, with no banner\n\
                     \x20 -h, --help  display help for command"
                );
                return;
            }
            let json_mode = has_json_flag(rest);
            let mut positionals: Vec<String> = Vec::new();
            for tok in rest {
                match tok.as_str() {
                    "--json" => {}
                    other if other.starts_with('-') && other != "-" => {
                        fail(&format!("unknown option '{other}'"));
                    }
                    _ => positionals.push(tok.clone()),
                }
            }
            let Some(name) = positionals.first() else {
                fail("missing required argument 'name'");
            };
            if positionals.len() > 1 {
                fail(&format!("too many arguments: '{}'", positionals[1]));
            }
            if !json_mode {
                print_banner();
            }
            let mut client = CliClient::new(ctx);
            let sub_path = format!("/projects{}", project_sub(name, "/settings"));
            let data = match client.request("GET", &sub_path, None, DEFAULT_TIMEOUT).await {
                Ok(v) => v,
                Err(ClientError::ServerDown(_)) => {
                    match read_project_settings_readonly(client.context(), name) {
                        Ok(v) => v,
                        Err(e) => fail(&e),
                    }
                }
                Err(other) => fail(&other.to_string()),
            };
            println!(
                "{}",
                serde_json::to_string_pretty(&data).unwrap_or_else(|_| "{}".into())
            );
        }
        "set" => {
            if super::leaf_help::help_requested("projects settings set", rest) {
                println!(
                    "Usage: ppm projects settings set <name> <key> <value>\n\n\
                     Set one setting by its dotted key (e.g. files.useIgnoreFiles false, files.filesExclude '[\"dist\"]')\n\n\
                     Options:\n\
                     \x20 -h, --help  display help for command"
                );
                return;
            }
            if rest.len() < 3 {
                fail("missing required arguments '<name> <key> <value>'");
            }
            if rest.len() > 3 {
                fail(&format!("too many arguments: '{}'", rest[3]));
            }
            print_banner();
            let (name, key, raw_value) = (&rest[0], &rest[1], &rest[2]);
            let patch = match build_settings_patch(key, raw_value) {
                Ok(p) => p,
                Err(e) => fail(&e),
            };
            let mut client = CliClient::new(ctx);
            let sub_path = format!("/projects{}", project_sub(name, "/settings"));
            match direct::request_with_fallback(
                &mut client,
                "PATCH",
                &sub_path,
                Some(patch),
                DEFAULT_TIMEOUT,
            )
            .await
            {
                Ok(updated) => {
                    println!("Updated: {name} {key}");
                    println!(
                        "{}",
                        serde_json::to_string_pretty(&updated).unwrap_or_else(|_| "{}".into())
                    );
                }
                Err(e) => fail(&e.to_string()),
            }
        }
        other => {
            eprintln!("error: unknown command '{other}'");
            std::process::exit(1);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    #[test]
    fn detect_image_kind_recognizes_all_four_formats_and_rejects_others() {
        assert_eq!(detect_image_kind(&[0x89, b'P', b'N', b'G', 0x0d, 0x0a]), Some("png"));
        assert_eq!(detect_image_kind(&[0xff, 0xd8, 0xff, 0xe0]), Some("jpeg"));
        assert_eq!(detect_image_kind(b"GIF89a\x01\x00"), Some("gif"));
        assert_eq!(detect_image_kind(b"RIFF\x10\x00\x00\x00WEBP"), Some("webp"));
        assert_eq!(detect_image_kind(b"<svg></svg>"), None);
        assert_eq!(detect_image_kind(b"RIFF\x10\x00\x00\x00WAVE"), None);
    }

    #[test]
    fn parse_project_color_normalizes_hex_and_none() {
        assert_eq!(parse_project_color("none").unwrap(), None);
        assert_eq!(parse_project_color("NONE").unwrap(), None);
        assert_eq!(parse_project_color("#AABBCC").unwrap(), Some("#aabbcc".into()));
        assert_eq!(parse_project_color("12abEF").unwrap(), Some("#12abef".into()));
        assert!(parse_project_color("#123").is_err());
        assert!(parse_project_color("red").is_err());
    }

    #[test]
    fn repo_name_from_clone_url_handles_https_ssh_and_local_paths() {
        assert_eq!(
            repo_name_from_clone_url("https://github.com/org/my-app.git").as_deref(),
            Some("my-app")
        );
        assert_eq!(
            repo_name_from_clone_url("git@github.com:org/demo.git").as_deref(),
            Some("demo")
        );
        assert_eq!(
            repo_name_from_clone_url("/tmp/bare-repo.git").as_deref(),
            Some("bare-repo")
        );
        assert_eq!(repo_name_from_clone_url("bare-without-slash"), None);
    }

    #[test]
    fn build_settings_patch_validates_key_and_coerces_json_or_string() {
        let p = build_settings_patch("files.useIgnoreFiles", "false").unwrap();
        assert_eq!(p, json!({ "files": { "useIgnoreFiles": false } }));

        let p2 = build_settings_patch("files.filesExclude", r#"["dist","build"]"#).unwrap();
        assert_eq!(p2, json!({ "files": { "filesExclude": ["dist", "build"] } }));

        let p3 = build_settings_patch("custom.label", "plain text").unwrap();
        assert_eq!(p3, json!({ "custom": { "label": "plain text" } }));

        let p4 = build_settings_patch("files.exclude_2.item_0", "true").unwrap();
        assert_eq!(p4, json!({ "files": { "exclude_2": { "item_0": true } } }));

        assert!(build_settings_patch("123bad", "true").is_err());
        assert!(build_settings_patch("files..bad", "true").is_err());
        assert!(build_settings_patch("files.a-b", "true").is_err());
        assert!(build_settings_patch("files.aé", "true").is_err());
        assert!(build_settings_patch("files.a_é", "true").is_err());
    }

    #[test]
    fn ai_chat_folder_refusal_blocks_ssh_and_ppm_dir_and_allows_project_dir() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("home");
        let ppm_dir = home.join(".ppm");
        let ssh_dir = home.join(".ssh");
        let project_dir = home.join("work/app");
        fs::create_dir_all(&ppm_dir).unwrap();
        fs::create_dir_all(&ssh_dir).unwrap();
        fs::create_dir_all(&project_dir).unwrap();

        let places = Places {
            home: home.clone(),
            ppm_dir: ppm_dir.clone(),
            backups: vec![home.join(".ppm-backups")],
            env: HashMap::new(),
        };
        let r_ssh = ai_chat_folder_refusal_with(&ssh_dir, &places, "added").unwrap();
        assert!(r_ssh.starts_with("Not added:") && r_ssh.contains("An AI chat does not register"));
        let r_ppm = ai_chat_folder_refusal_with(&ppm_dir, &places, "moved").unwrap();
        assert!(r_ppm.starts_with("Not moved:"));
        assert!(ai_chat_folder_refusal_with(&project_dir, &places, "added").is_none());
    }

    #[test]
    fn parse_git_porcelain_handles_branches_unborn_and_dirty() {
        assert_eq!(
            parse_git_porcelain_branch_and_dirty("## main...origin/main\n"),
            ("main".into(), false)
        );
        assert_eq!(
            parse_git_porcelain_branch_and_dirty("## No commits yet on dev\n?? a.txt\n"),
            ("dev".into(), true)
        );
        assert_eq!(
            parse_git_porcelain_branch_and_dirty("## HEAD (no branch)\n M file.rs\n"),
            ("HEAD".into(), true)
        );
    }

    #[test]
    fn readonly_project_lookups_never_create_or_mutate_db() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("ppm-home");
        fs::create_dir_all(&home).unwrap();
        let ctx = CliContext {
            home: home.clone(),
            profile: None,
            db_file: "ppm-rs.db".into(),
            db_path: home.join("ppm-rs.db"),
            strict_instance: None,
        };
        // Non-existent DB: list returns empty, settings get returns Project not found, no file created.
        assert!(read_projects_readonly(&ctx).unwrap().is_empty());
        assert!(read_project_settings_readonly(&ctx, "missing")
            .unwrap_err()
            .contains("Project not found: missing"));
        assert!(!ctx.db_path.exists());
    }
}
