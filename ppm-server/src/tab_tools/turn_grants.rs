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
    collections::{BTreeMap, HashMap, HashSet},
    path::{Path, PathBuf},
    sync::{LazyLock, Mutex, MutexGuard},
};

/// What one ledger operation at a time protects, and which chats an already attached socket may no longer write for.
///
/// The reference runs on one thread, so its read–modify–write of a chat's file can never interleave and a frame is admitted or the chat
/// is gone, never both. Here two tabs of one chat (two frames at once) could overwrite each other's grant, a frame admitted before a
/// delete could take the lock after it and write the revoked ledger back, and a tab still attached to a deleted chat keeps sending
/// messages. So every read-modify-write and every delete takes this lock, and a delete is stamped with a sequence number. A socket's
/// [`GrantScope`] (taken when it attaches, held until it closes) remembers the number it began at, and writes nothing for a chat deleted
/// after that: a socket that predates the delete is not proof that the chat was opened again, a socket attached after it is. A stamp is
/// kept for exactly as long as some scope older than it is still live — never by how many other chats were deleted meanwhile — and a
/// delete with no live scope leaves nothing behind.
#[derive(Default)]
struct Ledger {
    /// Deletes so far.
    seq: u64,
    /// Chat id → the number of the delete that removed it, while a scope older than that delete is live.
    revoked: HashMap<String, u64>,
    /// Live scopes by the number they began at.
    frames: BTreeMap<u64, usize>,
}

impl Ledger {
    fn begin(&mut self) -> u64 {
        *self.frames.entry(self.seq).or_default() += 1;
        self.seq
    }

    fn end(&mut self, epoch: u64) {
        if let Some(n) = self.frames.get_mut(&epoch) {
            *n -= 1;
            if *n == 0 {
                self.frames.remove(&epoch);
            }
        }
        self.prune();
    }

    fn revoke(&mut self, id: &str) {
        self.seq += 1;
        if !self.frames.is_empty() {
            self.revoked.insert(id.to_owned(), self.seq);
        }
    }

    /// Whether `id` was deleted after a scope that began at `epoch`.
    fn revoked_since(&self, id: &str, epoch: u64) -> bool {
        self.revoked.get(id).is_some_and(|at| *at > epoch)
    }

    /// Drops the stamps no live scope can still be affected by: a scope is affected only by deletes numbered after its own start.
    fn prune(&mut self) {
        match self.frames.keys().next().copied() {
            Some(oldest) => self.revoked.retain(|_, at| *at > oldest),
            None => self.revoked.clear(),
        }
    }
}

static LEDGER: LazyLock<Mutex<Ledger>> = LazyLock::new(Default::default);

fn ledger() -> MutexGuard<'static, Ledger> {
    LEDGER.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// One chat socket's claim on the ledger, from the moment it attaches until it closes (clones share it; the last one ends it).
#[derive(Clone)]
pub(crate) struct GrantScope(std::sync::Arc<ScopeEpoch>);

struct ScopeEpoch(u64);

impl GrantScope {
    pub(crate) fn begin() -> Self {
        Self(std::sync::Arc::new(ScopeEpoch(ledger().begin())))
    }

    fn epoch(&self) -> u64 {
        self.0 .0
    }
}

impl Drop for ScopeEpoch {
    fn drop(&mut self) {
        ledger().end(self.0);
    }
}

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
                provider: g["providerId"].as_str().filter(|p| matches!(*p, "claude" | "codex"))?.to_owned(), // provider-lint: allow(turn references cover Claude and Codex transcripts only)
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
pub(crate) fn record(db: &Connection, home: &Path, caller: &str, refs: &[TurnRef], scope: &GrantScope) {
    record_after(db, home, caller, refs, scope, || {});
}

/// For the socket's handover test: one grant by `caller`, and whether its ledger file exists.
#[cfg(test)]
pub(crate) fn record_sample(db: &Connection, home: &Path, caller: &str, scope: &GrantScope) {
    let sample = TurnRef { project: "other".into(), provider: "claude".into(), session: "sess-bbbbbbbb".into(), turn: "turn-0001".into(), n: 1, title: "t".into(), prompt: "p".into(), at: "2026-12-01T10:00:00.000Z".into() };
    record(db, home, caller, &[sample], scope);
}

#[cfg(test)]
pub(crate) fn ledger_exists(home: &Path, session: &str) -> bool {
    file(home, session).exists()
}

/// [`record`], with `in_flight` run once the chat is resolved and before the ledger is taken: where a delete can slip in.
fn record_after(db: &Connection, home: &Path, caller: &str, refs: &[TurnRef], scope: &GrantScope, in_flight: impl FnOnce()) {
    if refs.is_empty() {
        return;
    }
    let owner = canonical(db, caller);
    if !turn_refs::session_id_ok(&owner) {
        return;
    }
    let ids = aliases_of(db, &owner);
    in_flight();
    let guard = ledger();
    if std::iter::once(caller).chain(std::iter::once(owner.as_str())).chain(ids.iter().map(String::as_str)).any(|id| guard.revoked_since(id, scope.epoch())) {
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
        log_warn!("ppm-tabs", "could not record turn grants for session={owner}: {e}");
    }
}

fn write_atomically(home: &Path, owner: &str, body: &str) -> std::io::Result<()> {
    use std::io::Write;
    std::fs::create_dir_all(dir(home))?;
    let path = file(home, owner);
    let tmp = path.with_extension(format!("json.{}.{}.tmp", std::process::id(), jiff::Timestamp::now().as_nanosecond()));
    let mut f = crate::storage::platform_win::open_private_create_new(&tmp)?;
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

/// Whether the chat holds any grant for this session, ids compared after any rename.
pub(crate) fn any_for_session(db: &Connection, home: &Path, caller: &str, session: &str) -> bool {
    let target = canonical(db, session);
    grants_for(db, home, caller).iter().any(|g| canonical(db, &g.session) == target)
}

/// Deletes the grants of a deleted chat, under every id it was known by (`ids` is what the deletion reports).
pub(crate) fn delete(home: &Path, ids: &[String]) {
    let mut guard = ledger();
    for id in ids {
        guard.revoke(id);
        if turn_refs::session_id_ok(id) {
            if let Err(e) = std::fs::remove_file(file(home, id)) {
                if e.kind() != std::io::ErrorKind::NotFound {
                    log_warn!("ppm-tabs", "could not delete turn grants for session={id}: {e}");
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

    /// A grant from a socket that attaches, sends one message and closes.
    fn rec(db: &Connection, home: &Path, caller: &str, refs: &[TurnRef]) {
        record(db, home, caller, refs, &GrantScope::begin());
    }

    fn home(name: &str) -> PathBuf {
        let p = std::env::temp_dir().join(format!("tt-grants-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&p);
        std::fs::create_dir_all(&p).unwrap();
        p
    }

    fn turn(session: &str, turn: &str) -> TurnRef {
        TurnRef { project: "other".into(), provider: "claude".into(), session: session.into(), turn: turn.into(), n: 1, title: "t".into(), prompt: "p".into(), at: "2026-12-01T10:00:00.000Z".into() }
    }

    #[test]
    fn messages_arriving_together_each_keep_their_grant() {
        for round in 0..20 {
            let h = home(&format!("race{round}"));
            let threads: Vec<_> = (0..12)
                .map(|n| {
                    let h = h.clone();
                    std::thread::spawn(move || rec(&db(), &h, "chat-aaaaaaaa", &[turn("sess-bbbbbbbb", &format!("turn-{n:04}"))]))
                })
                .collect();
            threads.into_iter().for_each(|t| t.join().unwrap());
            assert_eq!(grants_for(&db(), &h, "chat-aaaaaaaa").len(), 12, "round {round}: a write was lost to another tab's");
        }
    }

    #[test]
    fn a_write_and_a_delete_wait_for_each_other_so_a_revoked_ledger_is_not_written_back() {
        let (c, h) = (db(), home("order"));
        rec(&c, &h, "chat-ordered1", &[turn("sess-bbbbbbbb", "turn-0001")]);
        let path = file(&h, "chat-ordered1");
        let busy = ledger();
        let (h1, h2) = (h.clone(), h.clone());
        let deleting = std::thread::spawn(move || delete(&h1, &["chat-ordered1".to_owned()]));
        let writing = std::thread::spawn(move || rec(&db(), &h2, "chat-ordered2", &[turn("sess-bbbbbbbb", "turn-0002")]));
        std::thread::sleep(std::time::Duration::from_millis(200));
        assert!(path.exists(), "the delete ran while another operation held the ledger");
        assert!(!file(&h, "chat-ordered2").exists(), "the write ran while another operation held the ledger");
        drop(busy);
        deleting.join().unwrap();
        writing.join().unwrap();
        assert!(!path.exists());
        assert!(file(&h, "chat-ordered2").exists());
    }

    #[test]
    fn a_message_in_flight_when_its_chat_is_deleted_writes_nothing() {
        let (c, h) = (db(), home("inflight"));
        let scope = GrantScope::begin();
        let mut hook_ran = false;
        // The socket's frame has resolved its chat and is about to take the ledger; the delete completes first.
        record_after(&c, &h, "chat-barrier1", &[turn("sess-bbbbbbbb", "turn-0001")], &scope, || {
            delete(&h, &["chat-barrier1".to_owned()]);
            hook_ran = true;
        });
        assert!(hook_ran);
        assert!(!file(&h, "chat-barrier1").exists(), "a revoked ledger was written back");
        // The socket is older than the delete for as long as it lives, however many messages it sends.
        record(&c, &h, "chat-barrier1", &[turn("sess-bbbbbbbb", "turn-0002")], &scope);
        assert!(!file(&h, "chat-barrier1").exists());
        // Another chat is unaffected.
        record(&c, &h, "chat-barrier2", &[turn("sess-bbbbbbbb", "turn-0001")], &scope);
        assert!(file(&h, "chat-barrier2").is_file());
    }

    #[test]
    fn a_socket_attached_before_the_delete_cannot_grant_but_one_attached_after_can() {
        let (c, h) = (db(), home("socket"));
        let old = GrantScope::begin();
        record(&c, &h, "chat-socket1", &[turn("sess-bbbbbbbb", "turn-0001")], &old);
        assert!(file(&h, "chat-socket1").is_file(), "before the delete the socket grants as usual");
        delete(&h, &["chat-socket1".to_owned()]);
        assert!(!file(&h, "chat-socket1").exists());
        // A message on the old socket after the delete: it does not prove the chat was opened again.
        record(&c, &h, "chat-socket1", &[turn("sess-bbbbbbbb", "turn-0002")], &old);
        assert!(!file(&h, "chat-socket1").exists(), "an old socket wrote the revoked ledger back");
        // A socket that attached after the delete is a chat opened again.
        record(&c, &h, "chat-socket1", &[turn("sess-bbbbbbbb", "turn-0003")], &GrantScope::begin());
        assert!(file(&h, "chat-socket1").is_file());
        drop(old);
    }

    #[test]
    fn a_socket_on_either_id_of_a_renamed_chat_writes_nothing_once_the_chat_is_deleted() {
        for (n, use_thread) in [false, true].into_iter().enumerate() {
            let (c, h) = (db(), home(&format!("alias{n}")));
            let (ppm_id, thread) = (format!("chat-aliaspp{n}"), format!("thread-alias0{n}"));
            c.execute("INSERT INTO codex_sessions VALUES (?1,?2)", [&ppm_id, &thread]).unwrap();
            let caller = if use_thread { thread.clone() } else { ppm_id.clone() };
            let scope = GrantScope::begin();
            record_after(&c, &h, &caller, &[turn("sess-bbbbbbbb", "turn-0001")], &scope, || delete(&h, &[ppm_id.clone(), thread.clone()]));
            assert!(!file(&h, &ppm_id).exists() && !file(&h, &thread).exists(), "caller {caller}: the ledger came back");
        }
    }

    #[test]
    fn deleting_many_other_chats_while_a_socket_is_attached_does_not_revive_the_ledger() {
        let (c, h) = (db(), home("pressure"));
        let scope = GrantScope::begin();
        let mut hook_ran = false;
        record_after(&c, &h, "chat-pressure1", &[turn("sess-bbbbbbbb", "turn-0001")], &scope, || {
            delete(&h, &["chat-pressure1".to_owned()]);
            // A bulk delete of unrelated chats, far past anything a count-capped memory would hold.
            let others: Vec<String> = (0..20_000).map(|n| format!("chat-bulk{n:06}")).collect();
            delete(&h, &others);
            hook_ran = true;
        });
        assert!(hook_ran);
        assert!(!file(&h, "chat-pressure1").exists(), "unrelated deletes pushed the stamp out");
    }

    #[test]
    fn a_delete_is_remembered_exactly_while_an_older_socket_lives() {
        let mut l = Ledger::default();
        l.revoke("gone");
        assert!(l.revoked.is_empty(), "no live socket: nothing to remember");
        let (first, second) = (l.begin(), l.begin());
        l.revoke("a");
        assert!(l.revoked_since("a", first) && l.revoked_since("a", second));
        let third = l.begin();
        assert!(!l.revoked_since("a", third), "a socket that attached after the delete is not affected");
        l.revoke("b");
        l.end(first);
        l.end(second);
        assert!(l.revoked_since("b", third) && !l.revoked.contains_key("a"), "kept for the socket that is older than it, dropped when none is");
        l.end(third);
        assert!(l.revoked.is_empty() && l.frames.is_empty());
    }

    #[test]
    fn a_recorded_turn_is_found_only_by_its_chat_and_exactly() {
        let (c, h) = (db(), home("exact"));
        rec(&c, &h, "chat-aaaaaaaa", &[turn("sess-bbbbbbbb", "turn-0001")]);
        assert!(find(&c, &h, "chat-aaaaaaaa", None, "sess-bbbbbbbb", "turn-0001").is_some());
        assert!(find(&c, &h, "chat-aaaaaaaa", Some("other"), "sess-bbbbbbbb", "turn-0001").is_some());
        assert!(find(&c, &h, "chat-aaaaaaaa", Some("elsewhere"), "sess-bbbbbbbb", "turn-0001").is_none(), "the project the AI names must be the granted one");
        assert!(find(&c, &h, "chat-aaaaaaaa", None, "sess-bbbbbbbb", "turn-0002").is_none(), "another turn of the same session is not granted");
        assert!(find(&c, &h, "chat-aaaaaaaa", None, "sess-cccccccc", "turn-0001").is_none());
        assert!(find(&c, &h, "chat-dddddddd", None, "sess-bbbbbbbb", "turn-0001").is_none(), "another chat holds nothing");
        #[cfg(unix)]
        {
            let mode = std::fs::metadata(file(&h, "chat-aaaaaaaa")).unwrap().permissions();
            assert_eq!(std::os::unix::fs::PermissionsExt::mode(&mode) & 0o777, 0o600);
        }
    }

    #[test]
    fn the_oldest_grants_go_first_and_a_resent_one_moves_to_the_end() {
        let (c, h) = (db(), home("cap"));
        let refs: Vec<TurnRef> = (0..MAX_GRANTS + 5).map(|n| turn("sess-bbbbbbbb", &format!("turn-{n:05}"))).collect();
        for chunk in refs.chunks(10) {
            rec(&c, &h, "chat-aaaaaaaa", chunk);
        }
        let held = grants_for(&c, &h, "chat-aaaaaaaa");
        assert_eq!(held.len(), MAX_GRANTS);
        assert_eq!(held[0].turn, "turn-00005", "the five oldest were dropped");
        rec(&c, &h, "chat-aaaaaaaa", &[turn("sess-bbbbbbbb", "turn-00005")]);
        let held = grants_for(&c, &h, "chat-aaaaaaaa");
        assert_eq!(held.len(), MAX_GRANTS);
        assert_eq!(held.last().unwrap().turn, "turn-00005");
        assert_eq!(held[0].turn, "turn-00006");
    }

    #[test]
    fn a_renamed_chat_keeps_what_it_was_granted_and_a_renamed_target_is_the_same_session() {
        let (c, h) = (db(), home("rename"));
        // The chat is granted before its first turn renames it to its thread; the referenced session is later asked for by the thread.
        rec(&c, &h, "chat-aaaaaaaa", &[turn("sess-bbbbbbbb", "turn-0001")]);
        c.execute("INSERT INTO codex_sessions VALUES ('chat-aaaaaaaa','thread-eeeeeeee')", []).unwrap();
        c.execute("INSERT INTO codex_sessions VALUES ('sess-bbbbbbbb','thread-ffffffff')", []).unwrap();
        assert!(find(&c, &h, "thread-eeeeeeee", None, "thread-ffffffff", "turn-0001").is_some());
        assert!(find(&c, &h, "chat-aaaaaaaa", None, "sess-bbbbbbbb", "turn-0001").is_some());
        // A grant written under the thread id afterwards lands in the file of the canonical id, and both ids read it.
        rec(&c, &h, "chat-aaaaaaaa", &[turn("sess-bbbbbbbb", "turn-0002")]);
        assert!(file(&h, "thread-eeeeeeee").is_file());
        assert!(find(&c, &h, "chat-aaaaaaaa", None, "sess-bbbbbbbb", "turn-0002").is_some());
    }

    #[test]
    fn deleting_a_chat_deletes_its_grants_under_every_id_and_a_bad_id_touches_nothing() {
        let (c, h) = (db(), home("delete"));
        rec(&c, &h, "chat-deleted1", &[turn("sess-bbbbbbbb", "turn-0001")]);
        c.execute("INSERT INTO codex_sessions VALUES ('chat-deleted1','thread-deleted1')", []).unwrap();
        rec(&c, &h, "chat-deleted1", &[turn("sess-bbbbbbbb", "turn-0002")]);
        assert!(file(&h, "chat-deleted1").is_file() && file(&h, "thread-deleted1").is_file());
        std::fs::write(h.join("keep.json"), "{}").unwrap();
        delete(&h, &["chat-deleted1".into(), "thread-deleted1".into(), "../keep".into()]);
        assert!(!file(&h, "chat-deleted1").exists() && !file(&h, "thread-deleted1").exists());
        assert!(h.join("keep.json").is_file());
        assert!(grants_for(&c, &h, "chat-deleted1").is_empty());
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

    #[test]
    fn a_grant_belongs_to_the_requesting_chat_alone() {
        let (c, h) = (db(), home("requester"));
        rec(&c, &h, "chat-reqxxxx1", &[turn("sess-bbbbbbbb", "turn-0001")]);
        // A chat of the same project, ids that merely start or end like the owner's, a path, and nothing.
        for other in ["chat-reqyyyy1", "chat-reqxxxx", "chat-reqxxxx11", "../chat-reqxxxx1", "chat-reqxxxx1/", ""] {
            assert!(find(&c, &h, other, None, "sess-bbbbbbbb", "turn-0001").is_none(), "{other:?}");
            assert!(grants_for(&c, &h, other).is_empty(), "{other:?}");
            assert!(!any_for_session(&c, &h, other, "sess-bbbbbbbb"), "{other:?}");
        }
        rec(&c, &h, "chat-reqyyyy1", &[turn("sess-cccccccc", "turn-0002")]);
        assert_eq!(grants_for(&c, &h, "chat-reqxxxx1").len(), 1, "another chat's grant is not added to this one's");
        assert!(find(&c, &h, "chat-reqxxxx1", None, "sess-cccccccc", "turn-0002").is_none());
        assert!(find(&c, &h, "chat-reqyyyy1", None, "sess-bbbbbbbb", "turn-0001").is_none());
    }

    #[test]
    fn a_grant_does_not_expire() {
        // The reference keeps a grant until its chat is deleted: no age limit. One written long ago is as good as one written now.
        let (c, h) = (db(), home("no-expiry"));
        write_atomically(&h, "chat-reqxxxx1", r#"{"version":1,"grants":[{"projectName":"other","providerId":"claude","sessionId":"sess-bbbbbbbb","turnId":"turn-0001","grantedAt":"2001-01-01T00:00:00.000Z"}]}"#).unwrap();
        assert!(find(&c, &h, "chat-reqxxxx1", None, "sess-bbbbbbbb", "turn-0001").is_some());
        // Sending the link again moves the grant to the newest end and stamps it anew; nothing else about it changes.
        rec(&c, &h, "chat-reqxxxx1", &[turn("sess-bbbbbbbb", "turn-0001")]);
        let again = find(&c, &h, "chat-reqxxxx1", None, "sess-bbbbbbbb", "turn-0001").unwrap();
        assert_eq!((again.project.as_str(), again.provider.as_str()), ("other", "claude"));
        assert_ne!(again.granted_at, "2001-01-01T00:00:00.000Z");
    }

    #[test]
    fn a_delete_takes_one_chats_grants_and_no_others() {
        // Ids no other test uses: a delete stamps its id in the process-wide ledger, which a record of the same id in a test running beside this one would meet.
        let (c, h) = (db(), home("revocation"));
        rec(&c, &h, "chat-delxxxx1", &[turn("sess-bbbbbbbb", "turn-0001")]);
        rec(&c, &h, "chat-delyyyy1", &[turn("sess-bbbbbbbb", "turn-0001")]);
        delete(&h, &["chat-delxxxx1".to_owned()]);
        assert!(find(&c, &h, "chat-delxxxx1", None, "sess-bbbbbbbb", "turn-0001").is_none());
        assert!(!any_for_session(&c, &h, "chat-delxxxx1", "sess-bbbbbbbb"));
        assert!(find(&c, &h, "chat-delyyyy1", None, "sess-bbbbbbbb", "turn-0001").is_some(), "the other chat's grant stays");
        delete(&h, &["chat-delxxxx1".to_owned(), "chat-neverhad1".to_owned()]);
        assert!(find(&c, &h, "chat-delyyyy1", None, "sess-bbbbbbbb", "turn-0001").is_some(), "deleting again, or an id with no ledger, changes nothing");
    }

    #[test]
    fn a_ledger_entry_that_is_not_a_whole_grant_is_dropped_and_its_neighbours_kept() {
        let (c, h) = (db(), home("shape"));
        let good = r#"{"projectName":"other","providerId":"claude","sessionId":"sess-bbbbbbbb","turnId":"turn-0001","grantedAt":"t"}"#;
        let entries = [
            r#"{"projectName":"other","providerId":"gemini","sessionId":"sess-bbbbbbbb","turnId":"turn-0002","grantedAt":"t"}"#,
            r#"{"projectName":"other","providerId":"claude","sessionId":"../x","turnId":"turn-0003","grantedAt":"t"}"#,
            r#"{"projectName":"other","providerId":"claude","sessionId":"sess-bbbbbbbb","turnId":"not a turn","grantedAt":"t"}"#,
            r#"{"providerId":"claude","sessionId":"sess-bbbbbbbb","turnId":"turn-0004","grantedAt":"t"}"#,
            r#"{"projectName":"other","providerId":"claude","sessionId":"sess-bbbbbbbb","turnId":"turn-0005"}"#,
            "7",
            "null",
        ];
        write_atomically(&h, "chat-reqxxxx1", &format!(r#"{{"version":1,"grants":[{good},{}]}}"#, entries.join(","))).unwrap();
        let held = grants_for(&c, &h, "chat-reqxxxx1");
        assert_eq!(held.iter().map(|g| g.turn.as_str()).collect::<Vec<_>>(), vec!["turn-0001"]);
    }
}
