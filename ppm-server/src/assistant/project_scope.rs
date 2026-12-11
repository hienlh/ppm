//! What the Assistant's tools may point at: a registered project by its name. The Assistant's own virtual project is never a
//! target, and a name that is merely a path inside a project is not a name (`assistant-project-scope.ts`).
use rusqlite::{Connection, OptionalExtension};
use serde_json::Value;
use std::{
    fs::File,
    io::{BufRead, BufReader, Read},
    path::{Path, PathBuf},
};

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Listed {
    pub name: String,
    pub path: String,
}
impl Listed {
    pub(crate) fn from_json(v: &Value) -> Option<Self> {
        Some(Self { name: v["name"].as_str()?.to_owned(), path: v["path"].as_str()?.to_owned() })
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct SessionTarget {
    pub session_id: String,
    pub provider_id: &'static str,
}

pub(crate) fn valid_session_id(id: &str) -> bool {
    (8..=64).contains(&id.len())
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

/// `<CLAUDE_CONFIG_DIR or ~/.claude>/projects`. Windows has no `HOME` (a PPM started by Task Scheduler sees only
/// `USERPROFILE`), so this goes through `claude_config_dir`, which falls back to it.
fn claude_projects_root() -> Option<PathBuf> {
    crate::platform::claude_config_dir().map(|base| base.join("projects"))
}

fn encode_claude_slug_ts(path: &str) -> String {
    path.chars()
        .map(|c| if matches!(c, '/' | '\\' | ':' | '.') { '-' } else { c })
        .collect()
}

fn encode_claude_slug_rs(path: &str) -> String {
    path.chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect()
}

fn realpath_contained(file: &Path, root: &Path) -> bool {
    let Ok(real) = std::fs::canonicalize(file) else { return false };
    let Ok(real_root) = std::fs::canonicalize(root) else { return false };
    real == real_root || real.starts_with(&real_root)
}

pub(crate) fn claude_transcript_path_in(root: &Path, session_id: &str, project_path: &str) -> Option<PathBuf> {
    let mut paths = vec![project_path.to_owned()];
    if let Ok(canon) = std::fs::canonicalize(project_path) {
        let s = canon.to_string_lossy().into_owned();
        if !paths.contains(&s) {
            paths.push(s);
        }
    }
    for p in paths {
        for slug in [encode_claude_slug_ts(&p), encode_claude_slug_rs(&p)] {
            let file = root.join(slug).join(format!("{session_id}.jsonl"));
            if file.is_file() && realpath_contained(&file, root) {
                return Some(file);
            }
        }
    }
    None
}

pub(crate) fn claude_transcript_path(session_id: &str, project_path: &str) -> Option<PathBuf> {
    let root = claude_projects_root()?;
    claude_transcript_path_in(&root, session_id, project_path)
}

pub(crate) fn has_claude_transcript(session_id: &str, project_path: &str) -> bool {
    claude_transcript_path(session_id, project_path).is_some()
}

fn has_codex_rollout(session_id: &str, project_path: &str) -> bool {
    let Some(file_path) = crate::chat::rollout::find(session_id) else {
        return false;
    };
    let Ok(file) = File::open(&file_path) else { return false };
    let mut line = String::new();
    if BufReader::new(file.take(1024 * 1024)).read_line(&mut line).is_err() {
        return false;
    }
    let Ok(first) = serde_json::from_str::<Value>(&line) else { return false };
    if first["type"] != "session_meta" || first["payload"]["id"].as_str() != Some(session_id) {
        return false;
    }
    let Some(cwd) = first["payload"]["cwd"].as_str() else { return false };
    if cwd == project_path {
        return true;
    }
    match (std::fs::canonicalize(cwd), std::fs::canonicalize(project_path)) {
        (Ok(a), Ok(b)) => a == b,
        _ => false,
    }
}

/// Resolves `session_id` (and optional `provider_id`) and proves it belongs to `project` via its
/// provider transcript/rollout, matching TS `resolveAssistantSessionTarget`.
pub(crate) fn resolve_session_target(
    db: &Connection,
    project: &Listed,
    session_id: &Value,
    provider_id: Option<&Value>,
) -> Result<SessionTarget, String> {
    resolve_session_target_in(db, project, session_id, provider_id, None)
}

pub(crate) fn resolve_session_target_in(
    db: &Connection,
    project: &Listed,
    session_id: &Value,
    provider_id: Option<&Value>,
    claude_root: Option<&Path>,
) -> Result<SessionTarget, String> {
    let Some(raw_id) = session_id.as_str().filter(|s| valid_session_id(s)) else {
        return Err("`sessionId` is not a valid session id; take one from chat_list_sessions or chat_search.".into());
    };
    let explicit_provider: Option<&'static str> = match provider_id {
        None | Some(Value::Null) => None,
        Some(v) => match v.as_str() {
            Some("claude") => Some("claude"),
            Some("codex") => Some("codex"),
            _ => return Err("`providerId` must be \"claude\" or \"codex\".".into()),
        },
    };
    let migrated: Option<String> = db
        .query_row(
            "SELECT thread_id FROM codex_sessions WHERE id = ?1 AND thread_id IS NOT NULL",
            [raw_id],
            |r| r.get(0),
        )
        .optional()
        .map_err(|e| e.to_string())?;
    let id = migrated.as_deref().unwrap_or(raw_id);
    let is_assistant: bool = db
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM assistant_sessions a LEFT JOIN codex_sessions c ON c.id=a.id WHERE a.id IN (?1,?2) OR c.thread_id IN (?1,?2))",
            rusqlite::params![raw_id, id],
            |r| r.get(0),
        )
        .map_err(|e| e.to_string())?;
    if is_assistant {
        return Err("That is a PPM Assistant chat, not one of the project's chats.".into());
    }
    // PPM's own chats in a folder that is no project (`chat::internal`) belong to no project.
    let internal: bool = db
        .query_row("SELECT EXISTS(SELECT 1 FROM internal_chats WHERE id IN (?1,?2))", rusqlite::params![raw_id, id], |r| r.get(0))
        .map_err(|e| e.to_string())?;
    if internal {
        return Err(format!("Session {raw_id} is not a chat of project \"{}\".", project.name));
    }
    let recorded_codex: bool = db
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM codex_sessions WHERE id = ?1 OR thread_id = ?1)",
            [id],
            |r| r.get(0),
        )
        .map_err(|e| e.to_string())?;
    let candidates: Vec<&'static str> = match explicit_provider {
        Some(p) => vec![p],
        None if recorded_codex => vec!["codex"],
        None => vec!["claude", "codex"],
    };
    for cand in candidates {
        let ok = match cand {
            "claude" => match claude_root {
                Some(r) => claude_transcript_path_in(r, id, &project.path).is_some(),
                None => has_claude_transcript(id, &project.path),
            },
            "codex" => has_codex_rollout(id, &project.path),
            _ => false,
        };
        if ok {
            return Ok(SessionTarget {
                session_id: id.to_owned(),
                provider_id: cand,
            });
        }
    }
    Err(format!("Session {raw_id} is not a chat of project \"{}\".", project.name))
}

/// The registered project named `name`; anything else is refused with a reason the agent can act on.
pub(crate) fn resolve_in<'a>(name: &Value, list: &'a [Listed]) -> Result<&'a Listed, String> {
    let Some(name) = name.as_str().filter(|n| !n.trim().is_empty()) else {
        return Err("`project` is required: the name of a registered project (see projects_list).".into());
    };
    if name == super::ASSISTANT_PROJECT {
        return Err("The Assistant's own chats are not a project. Name one of the user's projects (see projects_list).".into());
    }
    list.iter().find(|p| p.name == name).ok_or_else(|| format!("No registered project is named \"{}\". Call projects_list for the names.", name.chars().take(100).collect::<String>()))
}

/// Why `name` is not a registered project the tools may route to, or None.
pub(crate) fn registered_problem(db: &Connection, name: &str) -> Option<String> {
    let list: Vec<Listed> = db
        .prepare("SELECT name,path FROM projects ORDER BY sort_order,rowid")
        .and_then(|mut st| st.query_map([], |r| Ok(Listed { name: r.get(0)?, path: r.get(1)? }))?.collect())
        .ok()?;
    resolve_in(&Value::String(name.to_owned()), &list).err()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// Windows has no `HOME`: a PPM started by Task Scheduler sees only `USERPROFILE`, and the Claude projects folder
    /// must still be found there, or no chat of any project is one (`chat_read_messages` refused the manager chat).
    #[test]
    fn the_claude_folder_is_found_from_userprofile_when_there_is_no_home() {
        use std::ffi::OsStr;
        let found = crate::platform::resolve_claude_config_dir(None, None, Some(OsStr::new("C:\\Users\\PC")));
        assert_eq!(found, Some(PathBuf::from("C:\\Users\\PC").join(".claude")));
        assert_eq!(crate::platform::resolve_claude_config_dir(None, Some(OsStr::new("")), Some(OsStr::new("/u"))), Some(PathBuf::from("/u/.claude")));
    }

    /// A Windows project path names its transcripts' folder `C--Users-PC-ppm`, as Claude Code writes it.
    #[test]
    fn a_windows_project_path_finds_its_transcript() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("C--Users-PC-ppm");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("7f12d5c2-5a3f-4e56-b7fe-161770508ed7.jsonl"), "{}\n").unwrap();
        assert!(claude_transcript_path_in(root.path(), "7f12d5c2-5a3f-4e56-b7fe-161770508ed7", "C:\\Users\\PC\\ppm").is_some());
        assert!(claude_transcript_path_in(root.path(), "7f12d5c2-5a3f-4e56-b7fe-161770508ed7", "C:\\Users\\PC\\other").is_none());
    }

    fn list() -> Vec<Listed> {
        vec![Listed { name: "app".into(), path: "/w/app".into() }, Listed { name: "__assistant__".into(), path: "/x".into() }]
    }

    #[test]
    fn only_a_registered_project_by_its_exact_name() {
        let l = list();
        assert_eq!(resolve_in(&json!("app"), &l).unwrap().path, "/w/app");
        assert!(resolve_in(&json!(""), &l).unwrap_err().starts_with("`project` is required"));
        assert!(resolve_in(&json!("  "), &l).is_err());
        assert!(resolve_in(&json!(5), &l).is_err());
        assert!(resolve_in(&json!("__assistant__"), &l).unwrap_err().starts_with("The Assistant's own chats"));
        assert_eq!(resolve_in(&json!("/w/app"), &l).unwrap_err(), "No registered project is named \"/w/app\". Call projects_list for the names.");
        assert!(resolve_in(&json!("App"), &l).is_err());
        let long = "x".repeat(300);
        assert_eq!(resolve_in(&json!(long), &l).unwrap_err().len(), "No registered project is named \"\". Call projects_list for the names.".len() + 100);
    }
}
