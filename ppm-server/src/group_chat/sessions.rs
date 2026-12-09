//! A group's member chats (TS `group-chat.service.ts` `ensureSessions`, `archiveMembers`, and `transcript-archive.ts`).
//! Each member speaks in a chat of the group's project, named `[group:<group>] <member>`. A chat is reused while it is alive in
//! this process; after a restart, or for a new member, the old one is archived and a new one made. Group and member delete
//! archive too. See `docs/design/sdk-host-turns-b.md` → Per path → D-a.
use crate::{api, Server};
use rusqlite::params;
use serde_json::Value;
use std::path::{Path, PathBuf};

/// `safeSegment`: a group name reduced to one path segment that cannot leave the archive root.
pub(super) fn safe_segment(name: &str) -> String {
    let cleaned: String = name.replace(['/', '\\'], "_").replace("..", "_").chars().filter(|c| (*c as u32) >= 0x20).collect();
    let cleaned = cleaned.trim();
    if cleaned.is_empty() { "group".into() } else { cleaned.into() }
}

/// Where a group's archived transcripts live: `<ppm home>/teams/<safe group name>/transcripts`.
pub(super) fn archive_dir(home: &Path, group: &str) -> PathBuf {
    home.join("teams").join(safe_segment(group)).join("transcripts")
}

/// The Claude projects root (`CLAUDE_PROJECTS_DIR`, else the config dir's `projects`).
pub(super) fn claude_projects_root() -> Option<PathBuf> {
    std::env::var_os("CLAUDE_PROJECTS_DIR")
        .map(PathBuf::from)
        .or_else(|| crate::platform::claude_config_dir().map(|d| d.join("projects")))
}

#[cfg(test)]
static TEST_ROOTS: std::sync::Mutex<Vec<(PathBuf, PathBuf)>> = std::sync::Mutex::new(Vec::new());

/// A test's Claude projects root, for the server whose PPM directory is `home`.
#[cfg(test)]
pub(super) fn set_test_root(home: &Path, root: &Path) {
    TEST_ROOTS.lock().unwrap().push((home.to_path_buf(), root.to_path_buf()));
}

fn projects_root_for(home: &Path) -> Option<PathBuf> {
    #[cfg(test)]
    if let Some((_, root)) = TEST_ROOTS.lock().unwrap().iter().rev().find(|(h, _)| h == home) {
        return Some(root.clone());
    }
    let _ = home;
    claude_projects_root()
}

/// `findJsonl`: `<session>.jsonl` in any project folder under `root`.
fn find_jsonl(root: &Path, session: &str) -> Option<PathBuf> {
    let name = format!("{session}.jsonl");
    std::fs::read_dir(root).ok()?.flatten().find_map(|d| {
        let dir = d.file_name();
        let dir = dir.to_string_lossy();
        if dir.contains("..") || dir.contains(['/', '\\']) {
            return None;
        }
        let path = d.path().join(&name);
        path.is_file().then_some(path)
    })
}

/// What archiving one session did; `Kept` names why the chat was left in place.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Archived {
    NoTranscript,
    Copied(PathBuf),
    Kept(String),
}

/// `archiveAndDelete`, the copy half: copy the transcript into the group's archive and check the copy is there.
pub(super) fn copy_transcript(root: Option<&Path>, home: &Path, group: &str, session: &str) -> Archived {
    let Some(src) = root.and_then(|r| find_jsonl(r, session)) else { return Archived::NoTranscript };
    let dir = archive_dir(home, group);
    let dest = dir.join(format!("{session}.jsonl"));
    if let Err(e) = std::fs::create_dir_all(&dir).and_then(|()| std::fs::copy(&src, &dest).map(|_| ())) {
        return Archived::Kept(e.to_string());
    }
    if !dest.is_file() {
        return Archived::Kept("copy verification failed".into());
    }
    Archived::Copied(dest)
}

/// Archives a member's chat and, once the copy is checked, removes it through the chat delete. Best-effort: a failure keeps
/// the chat and is logged, never failing the caller.
pub(super) async fn archive_session(s: &Server, group: &Value, session: &str) {
    s.group_runs.forget_alive(session);
    let root = projects_root_for(&s.home);
    let name = group["name"].as_str().unwrap_or("");
    match copy_transcript(root.as_deref(), &s.home, name, session) {
        Archived::NoTranscript => {}
        Archived::Kept(reason) => log_warn!("group-chat", "WARN archive failed session={session} reason={reason}"),
        Archived::Copied(_) => {
            let project = group["projectName"].as_str().unwrap_or("");
            let path = group["projectPath"].as_str().unwrap_or("");
            if let Err(e) = crate::basic::sessions::delete_owned_chat(s, project, path, session).await {
                log_warn!("group-chat", "WARN archived session={session} was not deleted: {}", e.1);
            }
        }
    }
}

/// `ensureSessions`: every member gets a chat alive in this process before the burst runs. Answers the roster with each
/// member's `sessionId` filled in.
pub(super) async fn ensure_sessions(s: &Server, group: &Value, roster: &[Value]) -> Result<Vec<Value>, api::Failure> {
    let mut out = Vec::with_capacity(roster.len());
    for member in roster {
        let mut member = member.clone();
        let current = member["sessionId"].as_str().filter(|v| !v.is_empty()).map(str::to_owned);
        let session = match current {
            Some(id) if s.group_runs.is_alive(&id) => id,
            old => {
                if let Some(old) = old {
                    archive_session(s, group, &old).await;
                }
                let title = format!("[group:{}] {}", group["name"].as_str().unwrap_or(""), member["name"].as_str().unwrap_or(""));
                let project = group["projectName"].as_str().unwrap_or("").to_owned();
                let mid = member["id"].as_str().unwrap_or("").to_owned();
                let id = api::db(s.clone(), move |db| {
                    let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
                    let (id, _) = crate::chat::sessions::insert_session(&tx, &project, &title, false)?;
                    tx.execute("UPDATE chat_group_members SET session_id=? WHERE id=?", params![id, mid])?;
                    tx.commit()?;
                    Ok(id)
                })
                .await?;
                s.group_runs.mark_alive(&id);
                id
            }
        };
        if member["role"] == "leader" {
            let (gid, sid) = (group["id"].as_str().unwrap_or("").to_owned(), session.clone());
            api::db(s.clone(), move |db| {
                db.execute("UPDATE chat_groups SET leader_session_id=? WHERE id=?", params![sid, gid])?;
                Ok(())
            })
            .await?;
        }
        member["sessionId"] = Value::String(session);
        out.push(member);
    }
    Ok(out)
}

/// The burst's router chat (`[group:<group>] router`), made at its start and deleted at its end with no archive.
pub(super) async fn make_router(s: &Server, group: &Value) -> Result<String, api::Failure> {
    let title = format!("[group:{}] router", group["name"].as_str().unwrap_or(""));
    let project = group["projectName"].as_str().unwrap_or("").to_owned();
    api::db(s.clone(), move |db| Ok(crate::chat::sessions::insert_session(db, &project, &title, false)?.0)).await
}

pub(super) async fn delete_router(s: &Server, group: &Value, session: &str) {
    let project = group["projectName"].as_str().unwrap_or("");
    let path = group["projectPath"].as_str().unwrap_or("");
    if let Err(e) = crate::basic::sessions::delete_owned_chat(s, project, path, session).await {
        log_warn!("group-chat", "WARN router session cleanup failed session={session}: {}", e.1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn safe_segment_keeps_one_segment() {
        assert_eq!(safe_segment("team/a\\b"), "team_a_b");
        assert_eq!(safe_segment("../../etc"), "____etc");
        assert_eq!(safe_segment("  \u{1}  "), "group");
        assert_eq!(safe_segment(" Team "), "Team");
        let home = Path::new("/h");
        assert!(archive_dir(home, "../../x").starts_with("/h/teams"));
        assert_eq!(archive_dir(home, "../../x").components().count(), Path::new("/h/teams/x/transcripts").components().count());
    }

    #[test]
    fn copy_transcript_copies_and_checks_or_does_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("projects");
        let home = dir.path().join("home");
        std::fs::create_dir_all(root.join("-p-a")).unwrap();
        std::fs::write(root.join("-p-a").join("s1.jsonl"), "{}\n").unwrap();
        // No transcript: nothing done.
        assert_eq!(copy_transcript(Some(&root), &home, "G", "s2"), Archived::NoTranscript);
        assert!(!home.join("teams").exists());
        // Found: copied under the group's safe name; the source is left for the chat delete.
        let Archived::Copied(dest) = copy_transcript(Some(&root), &home, "G/x", "s1") else { panic!() };
        assert_eq!(dest, home.join("teams/G_x/transcripts/s1.jsonl"));
        assert_eq!(std::fs::read_to_string(&dest).unwrap(), "{}\n");
        assert!(root.join("-p-a/s1.jsonl").exists());
        // A copy that cannot be written keeps the chat and says why.
        let blocked = dir.path().join("blocked");
        std::fs::write(&blocked, "").unwrap();
        assert!(matches!(copy_transcript(Some(&root), &blocked, "G", "s1"), Archived::Kept(_)));
    }
}
