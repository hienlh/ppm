//! PPM's own chats in a folder that is no registered project: the agent proxy's workspace (D-d) and a prompt
//! schedule whose folder is not registered (D-b). See `docs/design/sdk-host-turns-b.md` → What the actor needs.
//!
//! Such a chat's `chat_sessions` row has `project` NULL (the column references `projects`, and the reserved name
//! has no project row) plus an `internal_chats` row holding its folder. A NULL project otherwise means the PPM
//! Assistant, so every reader that maps NULL to `__assistant__` maps an `internal_chats` row to `__internal__`
//! instead (`OWNER_SQL`), and no door or per-project reader ever treats it as a project of its own.

/// The reserved owner of these chats. Project registration refuses the name (`basic::projects::reserved`).
pub(crate) const PROJECT: &str = "__internal__";

/// A row's owner as every session-id door resolves it: its project, `__internal__` for an internal chat, else
/// `__assistant__`. Spelled out inline in each query; `owner_expression_is_used_everywhere` checks no reader still
/// maps a NULL project straight to the Assistant.
#[cfg(test)]
pub(crate) const OWNER_SQL: &str =
    "coalesce(project,CASE WHEN id IN (SELECT id FROM internal_chats) THEN '__internal__' ELSE '__assistant__' END)";

/// Writes an internal chat's rows (NULL project + its folder), keeping an existing row as it is.
pub(crate) fn ensure_row(db: &rusqlite::Connection, id: &str, title: &str, folder: &str) -> rusqlite::Result<()> {
    db.execute(
        "INSERT INTO chat_sessions(id,project,title,created) VALUES (?1,NULL,?2,strftime('%Y-%m-%dT%H:%M:%fZ','now')) ON CONFLICT(id) DO NOTHING",
        rusqlite::params![id, title],
    )?;
    // Only a row this module owns (no project, no Assistant session) becomes internal.
    db.execute(
        "INSERT INTO internal_chats(id,folder) SELECT ?1,?2 WHERE EXISTS(SELECT 1 FROM chat_sessions WHERE id=?1 AND project IS NULL)
           AND NOT EXISTS(SELECT 1 FROM assistant_sessions WHERE id=?1) ON CONFLICT(id) DO NOTHING",
        rusqlite::params![id, folder],
    )?;
    Ok(())
}

/// Whether `id` is an internal chat.
pub(crate) fn is_internal(db: &rusqlite::Connection, id: &str) -> rusqlite::Result<bool> {
    db.query_row("SELECT EXISTS(SELECT 1 FROM internal_chats WHERE id=?)", [id], |r| r.get(0))
}

/// The key two folder spellings share: the real path when it exists, no trailing separator, and case-folded where
/// the file system ignores case (`schedules::view::folder_key`).
pub(crate) fn folder_key(path: &str) -> String {
    let trimmed = path.trim_end_matches(['/', '\\']);
    let trimmed = if trimmed.is_empty() { path } else { trimmed };
    let real = std::fs::canonicalize(trimmed)
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_else(|_| trimmed.to_string());
    let key = crate::schedules::view::folder_key(&real);
    if cfg!(any(windows, target_os = "macos")) { key.to_lowercase() } else { key }
}

/// Moves every internal chat whose folder is `folder` into `project`, inside the registration's transaction.
/// Folders inside the PPM directory never move: the proxy's workspace lives there, and its chats are never a
/// project's. Returns the ids moved, so a live actor can be told (`Chats::rehome`).
pub(crate) fn rehome(
    db: &rusqlite::Connection,
    project: &str,
    folder: &str,
    ppm_home: &std::path::Path,
) -> rusqlite::Result<Vec<String>> {
    let key = folder_key(folder);
    let home_key = folder_key(&ppm_home.to_string_lossy());
    if key == home_key || key.starts_with(&format!("{home_key}/")) || key.starts_with(&format!("{home_key}\\")) {
        return Ok(Vec::new());
    }
    let rows: Vec<(String, String)> = db
        .prepare("SELECT id,folder FROM internal_chats")?
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<rusqlite::Result<_>>()?;
    let mut moved = Vec::new();
    for (id, row_folder) in rows {
        if folder_key(&row_folder) != key {
            continue;
        }
        db.execute("UPDATE chat_sessions SET project=?2 WHERE id=?1 AND project IS NULL", rusqlite::params![id, project])?;
        db.execute("DELETE FROM internal_chats WHERE id=?", [&id])?;
        moved.push(id);
    }
    Ok(moved)
}

/// A server with project `demo` and one of its chats, an internal chat of the unregistered folder `loose` (a prompt
/// schedule's), and one of the proxy's workspace inside the PPM directory.
#[cfg(test)]
pub(crate) mod fixture {
    pub(crate) struct Fixture {
        pub tmp: tempfile::TempDir,
        pub server: crate::Server,
        pub proj: std::path::PathBuf,
        pub loose: std::path::PathBuf,
        pub project_chat: String,
        pub schedule_chat: String,
        pub proxy_chat: String,
    }

    impl Fixture {
        pub(crate) fn db(&self) -> crate::storage::Db {
            crate::storage::open_known(&self.server.home, Some(self.server.db_id)).unwrap()
        }
        pub(crate) fn internal(&self) -> [&str; 2] {
            [&self.schedule_chat, &self.proxy_chat]
        }
    }

    pub(crate) fn new() -> Fixture {
        let tmp = tempfile::tempdir().unwrap();
        let proj = tmp.path().join("demo");
        let loose = tmp.path().join("loose");
        std::fs::create_dir_all(&proj).unwrap();
        std::fs::create_dir_all(&loose).unwrap();
        let server = crate::test_server(tmp.path().join("ppm-home"));
        let workspace = server.home.join("agent-proxy");
        std::fs::create_dir_all(&workspace).unwrap();
        let db = crate::storage::open_known(&server.home, Some(server.db_id)).unwrap();
        db.execute("INSERT INTO projects(name,path,sort_order) VALUES('demo',?1,0)", [proj.to_string_lossy()]).unwrap();
        let project_chat = crate::chat::sessions::insert_session(&db, "demo", "Mine", false).unwrap().0;
        let (schedule_chat, proxy_chat) = (uuid::Uuid::new_v4().to_string(), uuid::Uuid::new_v4().to_string());
        super::ensure_row(&db, &schedule_chat, "Schedule: nightly", &loose.to_string_lossy()).unwrap();
        super::ensure_row(&db, &proxy_chat, "Agent proxy", &workspace.to_string_lossy()).unwrap();
        Fixture { tmp, server, proj, loose, project_chat, schedule_chat, proxy_chat }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ensure_row_marks_only_a_chat_of_no_project() {
        let f = fixture::new();
        let db = f.db();
        assert!(is_internal(&db, &f.schedule_chat).unwrap() && is_internal(&db, &f.proxy_chat).unwrap());
        let owner: Option<String> = db.query_row("SELECT project FROM chat_sessions WHERE id=?1", [&f.schedule_chat], |r| r.get(0)).unwrap();
        assert_eq!(owner, None);
        // A project's chat, or the Assistant's, never becomes internal.
        ensure_row(&db, &f.project_chat, "x", "/elsewhere").unwrap();
        assert!(!is_internal(&db, &f.project_chat).unwrap());
        let assistant = uuid::Uuid::new_v4().to_string();
        db.execute("INSERT INTO chat_sessions(id,project,title,created) VALUES(?1,NULL,'a','now')", [&assistant]).unwrap();
        db.execute("INSERT INTO assistant_sessions VALUES(?1,'claude','a','now')", [&assistant]).unwrap();
        ensure_row(&db, &assistant, "x", "/elsewhere").unwrap();
        assert!(!is_internal(&db, &assistant).unwrap());
    }

    #[test]
    fn rehome_matches_the_folder_however_spelled_and_never_moves_a_chat_of_the_ppm_dir() {
        let f = fixture::new();
        let db = f.db();
        let home = f.server.home.as_path();
        // A folder inside the PPM directory (the proxy's workspace) never moves, nor does the directory itself (nit 3).
        assert!(rehome(&db, "ws", &home.join("agent-proxy").to_string_lossy(), home).unwrap().is_empty());
        assert!(rehome(&db, "ws", &format!("{}/", home.display()), home).unwrap().is_empty());
        assert!(is_internal(&db, &f.proxy_chat).unwrap());
        // Another folder moves nothing.
        assert!(rehome(&db, "demo2", &f.proj.to_string_lossy(), home).unwrap().is_empty());
        // Through a symlink and a trailing slash, the schedule's folder is the same one (nit 1).
        let link = f.tmp.path().join("via-link");
        #[cfg(unix)]
        std::os::unix::fs::symlink(&f.loose, &link).unwrap();
        #[cfg(windows)]
        std::os::windows::fs::symlink_dir(&f.loose, &link).unwrap();
        db.execute("INSERT INTO projects(name,path,sort_order) VALUES('loose',?1,1)", [format!("{}/", link.display())]).unwrap();
        let moved = rehome(&db, "loose", &format!("{}/", link.display()), home).unwrap();
        assert_eq!(moved, [f.schedule_chat.clone()]);
        let owner: Option<String> = db.query_row("SELECT project FROM chat_sessions WHERE id=?1", [&f.schedule_chat], |r| r.get(0)).unwrap();
        assert_eq!(owner.as_deref(), Some("loose"));
        assert!(!is_internal(&db, &f.schedule_chat).unwrap());
        // The project then lists the old `Schedule: …` chat.
        let base = f.tmp.path().join("claude-base");
        let registered = crate::api::chat_project_path(&db, home, "loose").unwrap();
        let dir = crate::chat::history::project_transcript_dir_in(&base, &registered);
        std::fs::create_dir_all(&dir).unwrap();
        let line = serde_json::json!({"type":"user","sessionId":f.schedule_chat,"message":{"role":"user","content":"write the report"}});
        std::fs::write(dir.join(format!("{}.jsonl", f.schedule_chat)), format!("{line}\n")).unwrap();
        let listed = crate::chat::sessions::list_sessions_inner(&db, home, "loose", None, "", 100, 0, Some(&base)).unwrap();
        assert!(listed.to_string().contains(&f.schedule_chat), "{listed}");
    }

    #[test]
    fn folder_key_folds_case_only_where_the_file_system_does() {
        assert_eq!(folder_key("/no/such/Dir/"), folder_key("/no/such/Dir"));
        assert_eq!(folder_key("/no/such/Dir") == folder_key("/no/such/dir"), cfg!(any(windows, target_os = "macos")));
    }

    /// No reader maps a NULL project straight to the Assistant any more: an internal chat would read as the Assistant's.
    #[test]
    fn owner_expression_is_used_everywhere() {
        let src = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let old = regex::Regex::new(r"(?i)(coalesce|ifnull)\(\s*(s\.)?project\s*,\s*'__assistant__'\s*\)").unwrap();
        let mut stack = vec![src.clone()];
        let (mut stale, mut uses) = (Vec::new(), 0);
        while let Some(dir) = stack.pop() {
            for entry in std::fs::read_dir(&dir).unwrap().flatten() {
                let path = entry.path();
                if path.is_dir() {
                    stack.push(path);
                } else if path.extension().is_some_and(|e| e == "rs") {
                    let text = std::fs::read_to_string(&path).unwrap();
                    if old.is_match(&text) {
                        stale.push(path.strip_prefix(&src).unwrap().display().to_string());
                    }
                    uses += text.matches(OWNER_SQL).count() + text.matches(&OWNER_SQL.replace("(project,", "(s.project,").replace("WHEN id", "WHEN s.id")).count();
                }
            }
        }
        assert!(stale.is_empty(), "NULL read as the Assistant: {stale:?}");
        assert!(uses >= 15, "{uses}");
    }
}
