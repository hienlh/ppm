//! A chat that runs in a git worktree of its own (Claude Code's `--worktree`): the CLI creates
//! `<project>/.claude/worktrees/<name>` on a new branch `worktree-<name>`, works there and resumes there every time
//! after, so parallel chats never edit the same checkout. TS `src/shared/session-worktree.ts` and
//! `src/services/session-worktree.service.ts`.
//!
//! The CLI keeps the session's transcript under the worktree's folder, not the project's, so the record in
//! `session_worktrees` is what lets PPM prove the session is still the project's (`agent_transcript::ownership`) and
//! show which branch the chat works on (the footer chip, the chat list).

use rusqlite::{params, Connection, OptionalExtension};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::path::{Component, Path, PathBuf, MAIN_SEPARATOR};

/// What a worktree name may be: one path segment that is also a valid branch-name part (TS `WORKTREE_NAME_RE`,
/// `^[a-z0-9][a-z0-9-]{0,39}$`).
pub(crate) fn name_ok(name: &str) -> bool {
    let b = name.as_bytes();
    (1..=40).contains(&b.len())
        && (b[0].is_ascii_lowercase() || b[0].is_ascii_digit())
        && b.iter().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || *c == b'-')
}

/// The table, created on first use rather than by a numbered migration (TS creates it the same way, so a database
/// either server opened has it and the two share the rows).
pub(crate) fn ensure(db: &Connection) -> rusqlite::Result<()> {
    db.execute_batch(
        "CREATE TABLE IF NOT EXISTS session_worktrees (session_id TEXT PRIMARY KEY, project_path TEXT NOT NULL, path TEXT NOT NULL, branch TEXT NOT NULL, created_at TEXT NOT NULL DEFAULT (datetime('now')))",
    )
}

/// Node's `path.resolve` for an absolute or relative path: `.` and `..` folded, no symlinks followed.
fn resolve(p: &Path) -> PathBuf {
    let abs = if p.is_absolute() { p.to_path_buf() } else { std::env::current_dir().unwrap_or_default().join(p) };
    let mut out = PathBuf::new();
    for comp in abs.components() {
        match comp {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            c => out.push(c.as_os_str()),
        }
    }
    out
}

/// Where Claude Code puts a project's worktrees.
pub(crate) fn worktrees_root(project_path: &str) -> PathBuf {
    resolve(Path::new(project_path)).join(".claude").join("worktrees")
}

/// A path as it is compared: lower-cased on Windows.
pub(crate) fn norm(p: &Path) -> String {
    let s = p.to_string_lossy().into_owned();
    if cfg!(windows) { s.to_lowercase() } else { s }
}

/// TS `isWithin`: `child` is `root` or below it.
pub(crate) fn is_within(child: &Path, root: &Path) -> bool {
    let (c, r) = (norm(child), norm(root));
    c == r || c.starts_with(&format!("{r}{MAIN_SEPARATOR}"))
}

/// The worktree `cwd` names, when it is one of the project's own (`{name, path, branch}`); None otherwise.
pub(crate) fn of_cwd(project_path: &str, cwd: Option<&str>) -> Option<Value> {
    let cwd = Path::new(cwd.filter(|c| !c.is_empty())?);
    if !cwd.is_absolute() {
        return None;
    }
    let root = worktrees_root(project_path);
    let path = resolve(cwd);
    if !norm(&path).starts_with(&format!("{}{}", norm(&root), MAIN_SEPARATOR)) {
        return None;
    }
    let name = path.file_name()?.to_str()?;
    if resolve(&root.join(name)) != path || !name_ok(name) {
        return None;
    }
    Some(json!({"name": name, "path": path.to_string_lossy(), "branch": format!("worktree-{name}")}))
}

/// The frame TS's `broadcast` and its `ready` / `resync` replay send a session's clients.
pub(crate) fn frame(session_id: &str, worktree: &Value) -> Value {
    json!({"type": "session_worktree", "sessionId": session_id, "worktree": worktree})
}

/// What PPM recorded for a chat that runs in a worktree.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Recorded {
    pub path: String,
    pub project_path: String,
}

/// Records the chat's worktree (once; later reports change nothing).
pub(crate) fn record(db: &Connection, session_id: &str, project_path: &str, wt: &Value) -> rusqlite::Result<()> {
    ensure(db)?;
    db.execute(
        "INSERT OR IGNORE INTO session_worktrees (session_id, project_path, path, branch) VALUES (?, ?, ?, ?)",
        params![session_id, resolve(Path::new(project_path)).to_string_lossy(), wt["path"].as_str().unwrap_or(""), wt["branch"].as_str().unwrap_or("")],
    )?;
    Ok(())
}

fn shape(path: &str, branch: &str) -> Value {
    let name = Path::new(path).file_name().and_then(|n| n.to_str()).unwrap_or("");
    json!({"name": name, "path": path, "branch": branch})
}

/// The chat's worktree and the project it was recorded for (TS `getSessionWorktree`).
pub(crate) fn get(db: &Connection, session_id: &str) -> rusqlite::Result<Option<(Value, Recorded)>> {
    ensure(db)?;
    db.query_row("SELECT project_path, path, branch FROM session_worktrees WHERE session_id = ?", [session_id], |r| {
        let (project_path, path, branch): (String, String, String) = (r.get(0)?, r.get(1)?, r.get(2)?);
        Ok((shape(&path, &branch), Recorded { path, project_path }))
    })
    .optional()
}

/// Each listed session's worktree; a session with none is absent (TS `getSessionWorktrees`).
pub(crate) fn get_many(db: &Connection, ids: &[String]) -> rusqlite::Result<HashMap<String, Value>> {
    let mut out = HashMap::new();
    if ids.is_empty() {
        return Ok(out);
    }
    ensure(db)?;
    let mut st = db.prepare("SELECT path, branch FROM session_worktrees WHERE session_id = ?")?;
    for id in ids {
        if let Some(v) = st.query_row([id], |r| Ok(shape(&r.get::<_, String>(0)?, &r.get::<_, String>(1)?))).optional()? {
            out.insert(id.clone(), v);
        }
    }
    Ok(out)
}

const EXCLUDE_LINE: &str = "/.claude/worktrees/";

/// Keeps the project's worktrees out of its own Source Control: a line in the repository's `info/exclude`, which is
/// local to this clone and never committed. Best effort — a project that is not a repository, or a git that cannot be
/// run, is left as it is.
pub(crate) async fn exclude_from_git(project_path: &str) {
    let out = tokio::process::Command::new("git")
        .args(["-C", project_path, "rev-parse", "--path-format=absolute", "--git-common-dir"])
        .env("GIT_TERMINAL_PROMPT", "0")
        .stdin(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .kill_on_drop(true)
        .output()
        .await;
    let Ok(out) = out else { return };
    let common = String::from_utf8_lossy(&out.stdout).trim().to_owned();
    if !out.status.success() || common.is_empty() {
        return;
    }
    let _ = tokio::task::spawn_blocking(move || append_exclude(&Path::new(&common).join("info").join("exclude"))).await;
}

fn append_exclude(file: &Path) {
    let current = std::fs::read_to_string(file).unwrap_or_default();
    if current.split('\n').map(|l| l.trim_end_matches('\r')).any(|l| l == EXCLUDE_LINE) {
        return;
    }
    let sep = if !current.is_empty() && !current.ends_with('\n') { "\n" } else { "" };
    use std::io::Write;
    let _ = std::fs::OpenOptions::new()
        .append(true)
        .create(true)
        .open(file)
        .and_then(|mut f| f.write_all(format!("{sep}{EXCLUDE_LINE}\n").as_bytes()));
}

/// The transcript of a chat that ran in one of the project's worktrees: `<projects>/<slug(project)>--claude-worktrees-<name>/<id>.jsonl`.
/// The TS reference reads such a chat through the SDK, which also looks in the project's git worktrees; this finds it by
/// the folder name Claude Code gives a worktree under `.claude/worktrees/`. `primary` is the project's own folder.
pub(crate) fn transcript_in_worktrees(primary: &Path, id: &str) -> Option<PathBuf> {
    let (parent, slug) = (primary.parent()?, primary.file_name()?.to_str()?);
    let prefix = format!("{slug}--claude-worktrees-");
    std::fs::read_dir(parent)
        .ok()?
        .filter_map(Result::ok)
        .filter(|e| e.file_name().to_str().is_some_and(|n| n.starts_with(&prefix) && name_ok(&n[prefix.len()..])))
        .map(|e| e.path().join(format!("{id}.jsonl")))
        .find(|f| f.symlink_metadata().is_ok_and(|m| m.is_file()))
}

#[cfg(test)]
mod tests {
    use super::*;

    const PROJECT: &str = "/workspace/project-a";

    #[test]
    fn names_a_worktree_directly_under_the_projects_claude_worktrees_and_nothing_else() {
        assert_eq!(
            of_cwd(PROJECT, Some("/workspace/project-a/.claude/worktrees/chat-1")),
            Some(json!({"name": "chat-1", "path": "/workspace/project-a/.claude/worktrees/chat-1", "branch": "worktree-chat-1"}))
        );
        for cwd in [
            Some(PROJECT),
            Some("/workspace/project-a/.claude/worktrees/chat-1/src"),
            Some("/workspace/project-b/.claude/worktrees/chat-1"),
            Some("/workspace/project-a/.claude/worktrees/../../etc"),
            Some("/workspace/project-a/.claude/worktrees/Chat-1"),
            Some("relative/.claude/worktrees/chat-1"),
            Some(""),
            None,
        ] {
            assert_eq!(of_cwd(PROJECT, cwd), None, "{cwd:?}");
        }
    }

    #[test]
    fn a_name_is_one_branch_safe_segment() {
        for ok in ["a", "chat-261120-0905-8000", &"a".repeat(40), "0"] {
            assert!(name_ok(ok), "{ok}");
        }
        for bad in ["", "../x", "-a", "A", "a_b", "a b", &"a".repeat(41), "a/b", "a\n"] {
            assert!(!name_ok(bad), "{bad:?}");
        }
    }

    fn db() -> Connection {
        let db = Connection::open_in_memory().unwrap();
        ensure(&db).unwrap();
        db
    }

    #[test]
    fn keeps_the_first_worktree_reported_and_lists_it_by_session() {
        let db = db();
        let wt = of_cwd(PROJECT, Some("/workspace/project-a/.claude/worktrees/chat-1")).unwrap();
        record(&db, "s1", PROJECT, &wt).unwrap();
        record(&db, "s1", PROJECT, &of_cwd(PROJECT, Some("/workspace/project-a/.claude/worktrees/other")).unwrap()).unwrap();
        let (got, rec) = get(&db, "s1").unwrap().unwrap();
        assert_eq!(got, wt);
        assert_eq!(rec, Recorded { path: "/workspace/project-a/.claude/worktrees/chat-1".into(), project_path: PROJECT.into() });
        assert_eq!(get(&db, "x").unwrap(), None);
        let many = get_many(&db, &["s1".into(), "x".into()]).unwrap();
        assert_eq!(many.len(), 1);
        assert_eq!(many["s1"], wt);
        assert!(get_many(&db, &[]).unwrap().is_empty());
    }

    #[test]
    fn finds_a_transcript_under_a_worktrees_folder_of_this_project_only() {
        let root = tempfile::tempdir().unwrap();
        let primary = root.path().join("-workspace-project-a");
        let wt_dir = root.path().join("-workspace-project-a--claude-worktrees-chat-1");
        let other = root.path().join("-workspace-project-ab--claude-worktrees-chat-1");
        for d in [&wt_dir, &other] {
            std::fs::create_dir_all(d).unwrap();
        }
        let id = "aaaaaaaa-1111-2222-3333-444444444444";
        std::fs::write(other.join(format!("{id}.jsonl")), "{}\n").unwrap();
        assert_eq!(transcript_in_worktrees(&primary, id), None);
        std::fs::write(wt_dir.join(format!("{id}.jsonl")), "{}\n").unwrap();
        assert_eq!(transcript_in_worktrees(&primary, id), Some(wt_dir.join(format!("{id}.jsonl"))));
    }

    #[test]
    fn the_exclude_line_is_added_once() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("exclude");
        std::fs::write(&file, "# x\n*.log").unwrap();
        append_exclude(&file);
        append_exclude(&file);
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "# x\n*.log\n/.claude/worktrees/\n");
    }
}
