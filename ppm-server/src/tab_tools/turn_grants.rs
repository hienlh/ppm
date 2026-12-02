//! Which turns of other projects a chat's AI may read with `read_session_turns` (`turn-grant-ledger.ts` of the pinned reference).
//!
//! A grant is written at one moment only: when a person sends a message with turn references from a browser, over the authenticated
//! chat socket, after the references were checked. It is never derived from transcript text — compaction summaries, skill and hook
//! text, task notifications, group-chat peers, schedules and the Assistant all write user-role records anyone could fill with a
//! reference block.
//!
//! One JSON file per chat under `<ppm dir>/session-turn-grants/`, named by the chat's canonical id at the time of writing, written
//! atomically (a temporary file renamed over it, mode 0600), capped at [`MAX_GRANTS`] (the oldest go first) and deleted with the chat.
//! A Codex chat is renamed during its first turn, so a lookup reads the files of every id the chat has been known by.
use super::turn_refs::{self, TurnRef};
use rusqlite::{Connection, OptionalExtension};
use serde_json::{json, Value};
use std::{
    collections::HashSet,
    path::{Path, PathBuf},
};

/// Most grants one chat keeps; the oldest go first.
pub(crate) const MAX_GRANTS: usize = 500;
/// How many earlier ids a lookup follows back from the canonical one.
const MAX_ALIASES: usize = 16;

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Grant {
    pub project: String,
    pub provider: String,
    pub session: String,
    pub turn: String,
    pub granted_at: String,
}

fn dir(home: &Path) -> PathBuf {
    home.join("session-turn-grants")
}

fn file(home: &Path, session: &str) -> PathBuf {
    dir(home).join(format!("{session}.json"))
}

fn read_file(home: &Path, session: &str) -> Vec<Grant> {
    if !turn_refs::session_id_ok(session) {
        return vec![];
    }
    let Ok(text) = std::fs::read_to_string(file(home, session)) else { return vec![] };
    let Ok(parsed) = serde_json::from_str::<Value>(&text) else { return vec![] };
    if parsed["version"] != 1 {
        return vec![];
    }
    parsed["grants"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|g| {
            Some(Grant {
                project: g["projectName"].as_str()?.to_owned(),
                provider: g["providerId"].as_str().filter(|p| matches!(*p, "claude" | "codex"))?.to_owned(),
                session: g["sessionId"].as_str().filter(|s| turn_refs::session_id_ok(s))?.to_owned(),
                turn: g["turnId"].as_str().filter(|t| turn_refs::turn_id_ok(t))?.to_owned(),
                granted_at: g["grantedAt"].as_str()?.to_owned(),
            })
        })
        .collect()
}

/// The id a chat was renamed to (a Codex thread, an Antigravity or Cursor session), or `None` when it never was.
fn migrated_to(db: &Connection, id: &str) -> Option<String> {
    for sql in [
        "SELECT thread_id FROM codex_sessions WHERE id=?1",
        "SELECT acp_id FROM antigravity_sessions WHERE id=?1",
        "SELECT cli_id FROM cursor_sessions WHERE id=?1",
    ] {
        if let Ok(Some(Some(to))) = db.query_row(sql, [id], |r| r.get::<_, Option<String>>(0)).optional() {
            return Some(to);
        }
    }
    None
}

/// The id a chat is known by now (`resolveMigratedSession`).
pub(crate) fn canonical(db: &Connection, id: &str) -> String {
    migrated_to(db, id).unwrap_or_else(|| id.to_owned())
}

/// Every id the chat has been known by: the canonical one, those that migrated into it, and the one asked about.
fn aliases_of(db: &Connection, id: &str) -> Vec<String> {
    let canonical = canonical(db, id);
    let mut out = vec![canonical];
    for sql in [
        "SELECT id FROM codex_sessions WHERE thread_id=?1",
        "SELECT id FROM antigravity_sessions WHERE acp_id=?1",
        "SELECT id FROM cursor_sessions WHERE cli_id=?1",
    ] {
        let Ok(mut q) = db.prepare(sql) else { continue };
        let Ok(rows) = q.query_map([&out[0]], |r| r.get::<_, String>(0)) else { continue };
        for row in rows.flatten() {
            if out.len() < MAX_ALIASES && !out.contains(&row) {
                out.push(row);
            }
        }
    }
    if !out.iter().any(|o| o == id) {
        out.push(id.to_owned());
    }
    out
}

fn key(db: &Connection, g: &Grant) -> String {
    format!("{}\0{}\0{}", g.provider, canonical(db, &g.session), g.turn)
}

fn iso_now() -> String {
    jiff::Timestamp::now().strftime("%Y-%m-%dT%H:%M:%S%.3fZ").to_string()
}

/// Records the references a person just sent in `caller`'s chat as readable by that chat's AI. Only for a message that came from an
/// authenticated browser and whose references were checked. A failure to write is logged, never raised: the message still goes out.
pub(crate) fn record(db: &Connection, home: &Path, caller: &str, refs: &[TurnRef]) {
    if refs.is_empty() {
        return;
    }
    let owner = canonical(db, caller);
    if !turn_refs::session_id_ok(&owner) {
        return;
    }
    let now = iso_now();
    let mut grants: Vec<(String, Grant)> = read_file(home, &owner).into_iter().map(|g| (key(db, &g), g)).collect();
    for r in refs {
        let grant = Grant { project: r.project.clone(), provider: r.provider.clone(), session: r.session.clone(), turn: r.turn.clone(), granted_at: now.clone() };
        let k = key(db, &grant);
        // Sent again, a reference moves to the newest end.
        grants.retain(|(existing, _)| *existing != k);
        grants.push((k, grant));
    }
    let skip = grants.len().saturating_sub(MAX_GRANTS);
    let list: Vec<Value> = grants
        .iter()
        .skip(skip)
        .map(|(_, g)| json!({"projectName":g.project,"providerId":g.provider,"sessionId":g.session,"turnId":g.turn,"grantedAt":g.granted_at}))
        .collect();
    if let Err(e) = write_atomically(home, &owner, &json!({"version":1,"grants":list}).to_string()) {
        tracing::warn!("could not record turn grants for session={owner}: {e}");
    }
}

fn write_atomically(home: &Path, owner: &str, body: &str) -> std::io::Result<()> {
    use std::{io::Write, os::unix::fs::OpenOptionsExt};
    std::fs::create_dir_all(dir(home))?;
    let path = file(home, owner);
    let tmp = path.with_extension(format!("json.{}.{}.tmp", std::process::id(), jiff::Timestamp::now().as_nanosecond()));
    let mut f = std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(&tmp)?;
    let written = f.write_all(body.as_bytes()).and_then(|()| f.flush());
    drop(f);
    match written.and_then(|()| std::fs::rename(&tmp, &path)) {
        Ok(()) => Ok(()),
        Err(e) => {
            let _ = std::fs::remove_file(&tmp);
            Err(e)
        }
    }
}

/// Every grant the chat holds, under any id it has been known by.
pub(crate) fn grants_for(db: &Connection, home: &Path, caller: &str) -> Vec<Grant> {
    if !turn_refs::session_id_ok(caller) {
        return vec![];
    }
    let mut seen = HashSet::new();
    let mut out = vec![];
    for id in aliases_of(db, caller) {
        for g in read_file(home, &id) {
            if seen.insert(key(db, &g)) {
                out.push(g);
            }
        }
    }
    out
}

/// The grant for exactly this turn. Session ids are compared after any rename; `project` narrows it when the AI named one.
pub(crate) fn find(db: &Connection, home: &Path, caller: &str, project: Option<&str>, session: &str, turn: &str) -> Option<Grant> {
    let target = canonical(db, session);
    grants_for(db, home, caller).into_iter().find(|g| g.turn == turn && canonical(db, &g.session) == target && project.is_none_or(|p| g.project == p))
}

/// Deletes the grants of a deleted chat, under every id it was known by (`ids` is what the deletion reports).
pub(crate) fn delete(home: &Path, ids: &[String]) {
    for id in ids {
        if turn_refs::session_id_ok(id) {
            if let Err(e) = std::fs::remove_file(file(home, id)) {
                if e.kind() != std::io::ErrorKind::NotFound {
                    tracing::warn!("could not delete turn grants for session={id}: {e}");
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn db() -> Connection {
        let c = Connection::open_in_memory().unwrap();
        c.execute_batch(
            "CREATE TABLE codex_sessions (id TEXT PRIMARY KEY, thread_id TEXT);
             CREATE TABLE antigravity_sessions (id TEXT PRIMARY KEY, acp_id TEXT);
             CREATE TABLE cursor_sessions (id TEXT PRIMARY KEY, cli_id TEXT);",
        )
        .unwrap();
        c
    }

    fn home(name: &str) -> PathBuf {
        let p = std::env::temp_dir().join(format!("tt-grants-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&p);
        std::fs::create_dir_all(&p).unwrap();
        p
    }

    fn turn(session: &str, turn: &str) -> TurnRef {
        TurnRef { project: "other".into(), provider: "claude".into(), session: session.into(), turn: turn.into(), n: 1 }
    }

    #[test]
    fn a_recorded_turn_is_found_only_by_its_chat_and_exactly() {
        let (c, h) = (db(), home("exact"));
        record(&c, &h, "chat-aaaaaaaa", &[turn("sess-bbbbbbbb", "turn-0001")]);
        assert!(find(&c, &h, "chat-aaaaaaaa", None, "sess-bbbbbbbb", "turn-0001").is_some());
        assert!(find(&c, &h, "chat-aaaaaaaa", Some("other"), "sess-bbbbbbbb", "turn-0001").is_some());
        assert!(find(&c, &h, "chat-aaaaaaaa", Some("elsewhere"), "sess-bbbbbbbb", "turn-0001").is_none(), "the project the AI names must be the granted one");
        assert!(find(&c, &h, "chat-aaaaaaaa", None, "sess-bbbbbbbb", "turn-0002").is_none(), "another turn of the same session is not granted");
        assert!(find(&c, &h, "chat-aaaaaaaa", None, "sess-cccccccc", "turn-0001").is_none());
        assert!(find(&c, &h, "chat-dddddddd", None, "sess-bbbbbbbb", "turn-0001").is_none(), "another chat holds nothing");
        let mode = std::fs::metadata(file(&h, "chat-aaaaaaaa")).unwrap().permissions();
        assert_eq!(std::os::unix::fs::PermissionsExt::mode(&mode) & 0o777, 0o600);
    }

    #[test]
    fn the_oldest_grants_go_first_and_a_resent_one_moves_to_the_end() {
        let (c, h) = (db(), home("cap"));
        let refs: Vec<TurnRef> = (0..MAX_GRANTS + 5).map(|n| turn("sess-bbbbbbbb", &format!("turn-{n:05}"))).collect();
        for chunk in refs.chunks(10) {
            record(&c, &h, "chat-aaaaaaaa", chunk);
        }
        let held = grants_for(&c, &h, "chat-aaaaaaaa");
        assert_eq!(held.len(), MAX_GRANTS);
        assert_eq!(held[0].turn, "turn-00005", "the five oldest were dropped");
        record(&c, &h, "chat-aaaaaaaa", &[turn("sess-bbbbbbbb", "turn-00005")]);
        let held = grants_for(&c, &h, "chat-aaaaaaaa");
        assert_eq!(held.len(), MAX_GRANTS);
        assert_eq!(held.last().unwrap().turn, "turn-00005");
        assert_eq!(held[0].turn, "turn-00006");
    }

    #[test]
    fn a_renamed_chat_keeps_what_it_was_granted_and_a_renamed_target_is_the_same_session() {
        let (c, h) = (db(), home("rename"));
        // The chat is granted before its first turn renames it to its thread; the referenced session is later asked for by the thread.
        record(&c, &h, "chat-aaaaaaaa", &[turn("sess-bbbbbbbb", "turn-0001")]);
        c.execute("INSERT INTO codex_sessions VALUES ('chat-aaaaaaaa','thread-eeeeeeee')", []).unwrap();
        c.execute("INSERT INTO codex_sessions VALUES ('sess-bbbbbbbb','thread-ffffffff')", []).unwrap();
        assert!(find(&c, &h, "thread-eeeeeeee", None, "thread-ffffffff", "turn-0001").is_some());
        assert!(find(&c, &h, "chat-aaaaaaaa", None, "sess-bbbbbbbb", "turn-0001").is_some());
        // A grant written under the thread id afterwards lands in the file of the canonical id, and both ids read it.
        record(&c, &h, "chat-aaaaaaaa", &[turn("sess-bbbbbbbb", "turn-0002")]);
        assert!(file(&h, "thread-eeeeeeee").is_file());
        assert!(find(&c, &h, "chat-aaaaaaaa", None, "sess-bbbbbbbb", "turn-0002").is_some());
    }

    #[test]
    fn deleting_a_chat_deletes_its_grants_under_every_id_and_a_bad_id_touches_nothing() {
        let (c, h) = (db(), home("delete"));
        record(&c, &h, "chat-aaaaaaaa", &[turn("sess-bbbbbbbb", "turn-0001")]);
        c.execute("INSERT INTO codex_sessions VALUES ('chat-aaaaaaaa','thread-eeeeeeee')", []).unwrap();
        record(&c, &h, "chat-aaaaaaaa", &[turn("sess-bbbbbbbb", "turn-0002")]);
        assert!(file(&h, "chat-aaaaaaaa").is_file() && file(&h, "thread-eeeeeeee").is_file());
        std::fs::write(h.join("keep.json"), "{}").unwrap();
        delete(&h, &["chat-aaaaaaaa".into(), "thread-eeeeeeee".into(), "../keep".into()]);
        assert!(!file(&h, "chat-aaaaaaaa").exists() && !file(&h, "thread-eeeeeeee").exists());
        assert!(h.join("keep.json").is_file());
        assert!(grants_for(&c, &h, "chat-aaaaaaaa").is_empty());
    }

    #[test]
    fn an_unreadable_or_foreign_file_grants_nothing() {
        let (c, h) = (db(), home("bad"));
        std::fs::create_dir_all(dir(&h)).unwrap();
        std::fs::write(file(&h, "chat-aaaaaaaa"), "not json").unwrap();
        assert!(grants_for(&c, &h, "chat-aaaaaaaa").is_empty());
        std::fs::write(file(&h, "chat-aaaaaaaa"), r#"{"version":2,"grants":[{"projectName":"p","providerId":"claude","sessionId":"sess-bbbbbbbb","turnId":"turn-0001","grantedAt":"x"}]}"#).unwrap();
        assert!(grants_for(&c, &h, "chat-aaaaaaaa").is_empty(), "another version is not read");
        std::fs::write(file(&h, "chat-aaaaaaaa"), r#"{"version":1,"grants":[{"projectName":"p","providerId":"gemini","sessionId":"sess-bbbbbbbb","turnId":"turn-0001","grantedAt":"x"},{"projectName":"p","providerId":"claude","sessionId":"sess-bbbbbbbb","turnId":"turn-0001","grantedAt":"x"}]}"#).unwrap();
        assert_eq!(grants_for(&c, &h, "chat-aaaaaaaa").len(), 1, "an entry of an unknown provider is dropped");
    }
}
