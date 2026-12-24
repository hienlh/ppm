//! What the Assistant's tools may point at: a registered project by its name. The Assistant's own virtual project is never a
//! target, and a name that is merely a path inside a project is not a name (`assistant-project-scope.ts`).
use rusqlite::{Connection, OptionalExtension};
use serde_json::Value;
use std::path::{Path, PathBuf};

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

/// Whether the thread's rollout records `project_path` as its folder. PPM runs Codex chats in its account homes
/// (`<ppm dir>/codex-accounts/<id>/sessions`), so they are looked at first, then the default folder — the lookup
/// `read_session_turns` and the chat history use. The default folder alone missed every chat PPM started.
fn has_codex_rollout(ppm_home: &Path, session_id: &str, project_path: &str) -> bool {
    crate::tab_tools::codex_turns::owned_rollout(ppm_home, crate::tab_tools::codex_turns::default_sessions_root(), project_path, session_id).is_some()
}

/// Resolves `session_id` (and optional `provider_id`) and proves it belongs to `project` via its
/// provider transcript/rollout, matching TS `resolveAssistantSessionTarget`. `ppm_home` is the server's PPM folder.
pub(crate) fn resolve_session_target(
    db: &Connection,
    ppm_home: &Path,
    project: &Listed,
    session_id: &Value,
    provider_id: Option<&Value>,
) -> Result<SessionTarget, String> {
    resolve_session_target_in(db, ppm_home, project, session_id, provider_id, None)
}

pub(crate) fn resolve_session_target_in(
    db: &Connection,
    ppm_home: &Path,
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
    let recorded = crate::basic::sessions::chat_provider(db, id);
    // provider-lint: allow(TS assistant-project-scope.ts:95-97: a recorded claude or codex chat is looked for there only; any other recorded provider tries both, as TS does)
    let candidates: Vec<&'static str> = match (explicit_provider, recorded) {
        (Some(p), _) => vec![p],
        (None, Some("codex")) => vec!["codex"],
        (None, Some("claude")) => vec!["claude"],
        (None, _) => vec!["claude", "codex"],
    };
    for cand in candidates {
        let ok = match cand {
            "claude" => match claude_root {
                Some(r) => claude_transcript_path_in(r, id, &project.path).is_some(),
                None => has_claude_transcript(id, &project.path),
            },
            "codex" => has_codex_rollout(ppm_home, id, &project.path),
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

    /// PPM runs a Codex chat on one of its accounts, so the rollout is under `<ppm dir>/codex-accounts/<id>/sessions`,
    /// never in `~/.codex`. `chat_read_messages` and `ui_read_tab` refused every such chat as "not a chat of project".
    #[test]
    fn a_codex_chat_run_on_a_ppm_account_is_a_chat_of_its_project() {
        let tmp = tempfile::tempdir().unwrap();
        let ppm_home = tmp.path().join("ppm");
        let project_dir = tmp.path().join("work").join("nxsys");
        std::fs::create_dir_all(&project_dir).unwrap();
        let project = Listed { name: "Nxsys".into(), path: project_dir.to_string_lossy().into_owned() };
        let thread = "01a2794d-5199-78a3-9503-3ca6abb86931";
        let rollout = ppm_home.join(format!("codex-accounts/acct-1/sessions/2026/12/15/rollout-2026-12-15T17-44-00-{thread}.jsonl"));
        std::fs::create_dir_all(rollout.parent().unwrap()).unwrap();
        let meta = json!({"type":"session_meta","payload":{"id":thread,"session_id":thread,"cwd":project.path}});
        std::fs::write(&rollout, format!("{meta}\n")).unwrap();
        let db = Connection::open_in_memory().unwrap();
        db.execute_batch(
            "CREATE TABLE codex_sessions(id TEXT PRIMARY KEY, thread_id TEXT);
             CREATE TABLE assistant_sessions(id TEXT PRIMARY KEY);
             CREATE TABLE internal_chats(id TEXT PRIMARY KEY);",
        )
        .unwrap();
        let none = tmp.path().join("no-claude");
        // Named as Codex (the Assistant passes providerId "codex"), and unnamed.
        for provider in [Some(json!("codex")), None] {
            let target = resolve_session_target_in(&db, &ppm_home, &project, &json!(thread), provider.as_ref(), Some(&none)).unwrap();
            assert_eq!(target, SessionTarget { session_id: thread.into(), provider_id: "codex" });
        }
        // Its own folder still decides: another project does not own it.
        let other = Listed { name: "Other".into(), path: tmp.path().join("work").join("other").to_string_lossy().into_owned() };
        std::fs::create_dir_all(&other.path).unwrap();
        assert_eq!(
            resolve_session_target_in(&db, &ppm_home, &other, &json!(thread), Some(&json!("codex")), Some(&none)).unwrap_err(),
            format!("Session {thread} is not a chat of project \"Other\".")
        );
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
