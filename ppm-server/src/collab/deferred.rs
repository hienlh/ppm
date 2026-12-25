//! Deferred approvals (TS `src/services/deferred-approvals/`, `src/shared/deferred-approvals.ts`): a card that only PPM's
//! own screen can allow (a script schedule runs code unattended, so its whole script must be read in PPM) never holds
//! the asking AI's tool call. The tool answers "pending" at once and goes on; the card waits in the chat, in the PPM
//! Assistant and on Telegram (as a notice that links to it) for up to a day, and whatever the user decides comes back to
//! the chat later as a message from PPM (`deferred_live.rs`).
//!
//! Holding the call was what stopped a manager chat for an hour on 03/12/2026: a model reads nothing until its tool call
//! returns, so every message sent to it sat queued while the user, on Telegram, could not allow the card from there.
//!
//! The cards are kept in a small JSON file beside the database they belong to (`deferred-approvals.json` beside the
//! default database, `deferred-approvals.<profile>.json` beside `ppm.<profile>.db`), written whole and atomically on every
//! change: a dev server never sees a card production's chats proposed, and no schema change is taken.
//!
//! Every outside effect goes through [`Env`], so the rules are tested without a server.

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{
    collections::{HashMap, HashSet},
    future::Future,
    io::Write,
    path::{Path, PathBuf},
    pin::Pin,
    sync::{Arc, Mutex},
};

/// How long a deferred card waits for the user: it holds nothing, so it may wait a day.
pub(crate) const TTL_MS: i64 = 24 * 60 * 60_000;
/// Deferred cards one chat may have waiting at once; one more is refused until one is answered.
pub(crate) const MAX_PER_CHAT: usize = 3;
/// Decided cards are kept this long, so a late press is told the card was already answered. A record younger than this
/// is never cleared, which is how a cleared record is told from a lost one.
pub(crate) const KEEP_DECIDED_MS: i64 = 7 * 24 * 60 * 60_000;
/// Deferred card ids are UUIDs with this prefix, so a request id names its kind of card.
pub(crate) const ID_PREFIX: &str = "deferred-";
/// Broadcast on `/ws/global` when a chat's deferred cards change; the chat re-reads its list.
pub(crate) const CHANGED_EVENT: &str = "deferred-approvals:changed";

/// TS `isDeferredApprovalId`: `deferred-` and a lower-case hyphenated UUID.
pub(crate) fn is_deferred_id(id: &str) -> bool {
    let Some(rest) = id.strip_prefix(ID_PREFIX) else { return false };
    let groups: Vec<&str> = rest.split('-').collect();
    groups.len() == 5
        && groups.iter().zip([8, 4, 4, 4, 12]).all(|(g, n)| g.len() == n && g.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)))
}

/// How a card ended; `Waiting` until then.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum Status {
    Waiting,
    Executing,
    Allowed,
    Denied,
    Expired,
    Stale,
    Failed,
}
impl Status {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Waiting => "waiting",
            Self::Executing => "executing",
            Self::Allowed => "allowed",
            Self::Denied => "denied",
            Self::Expired => "expired",
            Self::Stale => "stale",
            Self::Failed => "failed",
        }
    }
}

/// One deferred card as stored. `payload` is what its kind's executor needs, as plain JSON.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Record {
    pub id: String,
    pub session_id: String,
    pub project_name: String,
    #[serde(default)]
    pub project_path: String,
    #[serde(default)]
    pub provider_id: String,
    pub kind: String,
    pub input: Value,
    #[serde(default)]
    pub payload: Value,
    /// Same request asked again while this one waits: answered with this card, not a new one.
    #[serde(default)]
    pub dedupe_key: String,
    /// SHA-256 of the card as shown and the request it runs, taken when the card was made and checked again before
    /// it runs: a damaged file or a careless edit of one field runs nothing.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub content_hash: Option<String>,
    pub status: Status,
    pub created_at: i64,
    pub expires_at: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub decided_at: Option<i64>,
    /// One line on how it ended, as told to the chat.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub outcome: Option<String>,
}

/// A card as the chat and the Assistant show it (TS `DeferredApprovalView`).
pub(crate) fn view(r: &Record) -> Value {
    json!({
        "id": r.id, "sessionId": r.session_id, "projectName": r.project_name, "kind": r.kind, "input": r.input,
        "createdAt": r.created_at, "expiresAt": r.expires_at,
    })
}

/// What the user is shown and what runs, as one hash: the card's kind, its summary and its payload.
pub(crate) fn content_hash(kind: &str, input: &Value, payload: &Value) -> String {
    let text = serde_json::to_string(&json!({"kind": kind, "input": input, "payload": payload})).unwrap_or_default();
    crate::schedules::proposals::sha256_of(text.as_bytes())
}

/// The file beside the database `db_file` (a file name such as `ppm-rs.db` or `ppm.dev.db`) in `dir`.
pub(crate) fn file_for(dir: &Path, db_file: &str) -> PathBuf {
    let stem = db_file.strip_suffix(".db").unwrap_or(db_file);
    let profile = match stem {
        "ppm" | "ppm-rs" => "",
        other => other.strip_prefix("ppm.").unwrap_or(other),
    };
    dir.join(if profile.is_empty() { "deferred-approvals.json".to_owned() } else { format!("deferred-approvals.{profile}.json") })
}

/// Where the records live.
pub(crate) trait Store: Send + Sync {
    /// Errs only when the records could not be read this time (a read error other than a missing file); a file read
    /// whole that holds no usable list is not an error, its cards are gone.
    fn load(&self) -> Result<Vec<Record>, String>;
    /// Errs when the records could not be written: a caller that must not go on unsaved stops.
    fn save(&self, records: &[Record]) -> Result<(), String>;
}

/// Records in memory only (tests).
#[cfg(test)]
#[derive(Default)]
pub(crate) struct MemoryStore(pub Mutex<Vec<Record>>);
#[cfg(test)]
impl Store for MemoryStore {
    fn load(&self) -> Result<Vec<Record>, String> {
        Ok(self.0.lock().unwrap().clone())
    }
    fn save(&self, records: &[Record]) -> Result<(), String> {
        *self.0.lock().unwrap() = records.to_vec();
        Ok(())
    }
}

/// Records in `path`. A missing file is no cards. A file that is read but cannot be parsed whole is set aside as
/// `<file>.corrupt-<ms>` (never overwritten, so its cards can still be recovered by hand) and read as empty rather than
/// failing a tool call. A file that cannot be read at all is an error, and nothing is set aside. Writes go to a temp file that
/// is flushed to disk before it replaces the old one, so a power cut leaves the old file or the new one, never an empty one.
pub(crate) struct FileStore(pub PathBuf);
impl FileStore {
    fn set_aside(&self, why: &str, rename: bool) {
        let aside = PathBuf::from(format!("{}.corrupt-{}", self.0.display(), crate::notifications::now_ms()));
        let done = if rename { std::fs::rename(&self.0, &aside) } else { std::fs::copy(&self.0, &aside).map(|_| ()) };
        match done {
            Ok(()) => plog!(Warn, "deferred-approvals", "", "{} {why}; kept as {}", self.0.display(), aside.display()),
            Err(e) => plog!(Warn, "deferred-approvals", "", "{} {why}, and could not be set aside: {e}", self.0.display()),
        }
    }
}
impl Store for FileStore {
    fn load(&self) -> Result<Vec<Record>, String> {
        let text = match std::fs::read_to_string(&self.0) {
            Ok(text) => text,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(e) => return Err(format!("{} could not be read: {e}", self.0.display())),
        };
        let parsed: Value = match serde_json::from_str(&text) {
            Ok(v) => v,
            Err(e) => {
                self.set_aside(&format!("unreadable ({e}), starting empty"), true);
                return Ok(Vec::new());
            }
        };
        let Some(list) = parsed["records"].as_array() else {
            self.set_aside("holds no list of cards, starting empty", true);
            return Ok(Vec::new());
        };
        let records: Vec<Record> = list.iter().filter_map(|v| serde_json::from_value(v.clone()).ok()).collect();
        if records.len() < list.len() {
            self.set_aside(&format!("had {} unreadable card(s), which are dropped", list.len() - records.len()), false);
        }
        Ok(records)
    }
    fn save(&self, records: &[Record]) -> Result<(), String> {
        let dir = self.0.parent().ok_or("no folder")?;
        std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
        let tmp = PathBuf::from(format!("{}.{}.tmp", self.0.display(), std::process::id()));
        let body = serde_json::to_vec(&json!({"version": 1, "records": records})).map_err(|e| e.to_string())?;
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create(true).truncate(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
        let written = options.open(&tmp).and_then(|mut f| {
            f.write_all(&body)?;
            f.sync_all()
        });
        if let Err(e) = written.and_then(|()| std::fs::rename(&tmp, &self.0)) {
            let _ = std::fs::remove_file(&tmp);
            return Err(e.to_string());
        }
        Ok(())
    }
}

pub(crate) type BoxFut<T> = Pin<Box<dyn Future<Output = T> + Send>>;

/// How an allowed card was carried out.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Execution {
    pub status: Status,
    pub message: String,
}

/// Everything a deferred card does outside its own records.
pub(crate) trait Env: Send + Sync + 'static {
    fn store(&self) -> &dyn Store;
    fn now(&self) -> i64;
    /// The chat's id as it is known now (a chat renamed by its provider follows its new id).
    fn canonical(&self, session_id: &str) -> String;
    /// Carries out an allowed card. Re-checks everything the card was built on; never panics.
    fn execute(&self, r: Record) -> BoxFut<Execution>;
    /// A card appeared: devices showing the chat, the Assistant and Telegram hear of it.
    fn shown(&self, r: &Record);
    /// A card left (`approved` false for a denial, an expiry or a stale/failed run).
    fn resolved(&self, r: &Record, approved: bool, reason: &str);
    /// Tells the chat how its card ended, as a message from PPM.
    fn tell(&self, r: Record, text: String) -> BoxFut<Result<(), String>>;
}

/// A new card's request (TS `NewDeferredApproval`).
pub(crate) struct NewCard {
    pub session_id: String,
    pub project_name: String,
    pub project_path: String,
    pub provider_id: String,
    pub kind: String,
    pub input: Value,
    pub payload: Value,
    pub dedupe_key: String,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Proposed {
    Made { id: String, existing: bool, expires_at: i64 },
    Refused(String),
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Answered {
    Done { status: Status, message: String },
    /// 404 for an unknown card, 409 for one already decided or being carried out, 503 when it could not be recorded.
    Refused { status: u16, error: String },
}

#[derive(Default)]
struct State {
    records: Vec<Record>,
    loaded: bool,
    /// Why the records could not be read at load. Until the next start nothing is written over the file (it may still
    /// hold every card), and no card is reported as gone.
    unreadable: Option<String>,
    timers: HashMap<String, tokio::task::AbortHandle>,
    /// Cards being carried out: a second press while the first runs is refused.
    in_flight: HashSet<String>,
}

/// The deferred cards of one database (TS `createDeferredApprovals`). Cheap to clone.
#[derive(Clone, Default)]
pub(crate) struct Deferred(Arc<Mutex<State>>);

const EXPIRED: &str = "Nobody answered the card within a day, so nothing was done.";
const STOPPED_MIDWAY: &str = "PPM stopped while carrying this out after the user allowed it, so it may or may not have been created. Check the project's schedules (session_schedule_list) before proposing it again.";
const DENIED: &str = "The user denied it, so nothing was done. Do not propose it again unless they ask for it.";
const CHANGED: &str = "The stored card no longer matches what was shown when it was made, so nothing was done. Propose it again if it is still wanted.";

impl Deferred {
    fn with<T>(&self, env: &dyn Env, f: impl FnOnce(&mut State) -> T) -> T {
        let mut state = self.0.lock().unwrap();
        if !state.loaded {
            state.loaded = true;
            match env.store().load() {
                Ok(records) => state.records = records,
                Err(e) => {
                    plog!(Warn, "deferred-approvals", "", "deferred cards not read, so none is closed or saved until the next start: {e}");
                    state.unreadable = Some(e);
                }
            }
        }
        f(&mut state)
    }

    /// Drops decided cards past their keep time and writes the rest; errs only with `strict`.
    fn persist(state: &mut State, env: &dyn Env, strict: bool) -> Result<(), String> {
        let now = env.now();
        state.records.retain(|r| r.status == Status::Waiting || now - r.decided_at.unwrap_or(r.created_at) < KEEP_DECIDED_MS);
        let saved = match &state.unreadable {
            // Writing what this run holds would replace a file it could not read, and every card in it.
            Some(why) => Err(format!("the cards file was not read ({why})")),
            None => env.store().save(&state.records),
        };
        match saved {
            Err(e) if strict => Err(e),
            Err(e) => {
                plog!(Warn, "deferred-approvals", "", "deferred cards not saved: {e}");
                Ok(())
            }
            Ok(()) => Ok(()),
        }
    }

    fn arm(&self, state: &mut State, env: &Arc<dyn Env>, r: &Record) {
        if let Some(old) = state.timers.remove(&r.id) {
            old.abort();
        }
        let wait = (r.expires_at - env.now()).max(0) as u64;
        let (this, env2, id) = (self.clone(), env.clone(), r.id.clone());
        let task = tokio::spawn(async move {
            tokio::time::sleep(std::time::Duration::from_millis(wait)).await;
            this.0.lock().unwrap().timers.remove(&id);
            this.expire(&env2, &id).await;
        });
        state.timers.insert(r.id.clone(), task.abort_handle());
    }

    /// Ends a waiting card: records how, persists, and takes it off every screen. Returns the record as ended.
    fn settle(state: &mut State, env: &dyn Env, id: &str, status: Status, outcome: &str) -> Option<Record> {
        let now = env.now();
        let r = state.records.iter_mut().find(|r| r.id == id)?;
        r.status = status;
        r.decided_at = Some(now);
        r.outcome = Some(outcome.to_owned());
        let ended = r.clone();
        if let Some(t) = state.timers.remove(id) {
            t.abort();
        }
        let _ = Self::persist(state, env, false);
        Some(ended)
    }

    async fn tell(env: &dyn Env, r: Record, text: &str) {
        let id = r.id.clone();
        if let Err(e) = env.tell(r, text.to_owned()).await {
            plog!(Warn, "deferred-approvals", "", "card {id}: the chat could not be told how it ended: {e}");
        }
    }

    async fn expire(&self, env: &Arc<dyn Env>, id: &str) {
        let ended = self.with(env.as_ref(), |state| {
            let waiting = state.records.iter().any(|r| r.id == id && r.status == Status::Waiting);
            if !waiting || state.in_flight.contains(id) {
                return None;
            }
            Self::settle(state, env.as_ref(), id, Status::Expired, EXPIRED)
        });
        let Some(r) = ended else { return };
        env.resolved(&r, false, "expired");
        plog!(Info, "deferred-approvals", "", "card {id} ({}) of session {} expired", r.kind, r.session_id);
        Self::tell(env.as_ref(), r, EXPIRED).await;
    }

    /// Loads what a previous run left: waiting cards are armed again, overdue ones expire now. One the server stopped in
    /// the middle of carrying out is never run again: whether it got as far as saving is not known, so the chat is told
    /// to check.
    pub(crate) fn start(&self, env: Arc<dyn Env>) {
        let stopped = self.with(env.as_ref(), |state| {
            let waiting: Vec<Record> = state.records.iter().filter(|r| r.status == Status::Waiting).cloned().collect();
            for r in &waiting {
                self.arm(state, &env, r);
            }
            let midway: Vec<String> =
                state.records.iter().filter(|r| r.status == Status::Executing).map(|r| r.id.clone()).collect();
            midway.iter().filter_map(|id| Self::settle(state, env.as_ref(), id, Status::Failed, STOPPED_MIDWAY)).collect::<Vec<_>>()
        });
        for r in stopped {
            env.resolved(&r, false, "failed");
            let env = env.clone();
            tokio::spawn(async move { Self::tell(env.as_ref(), r, STOPPED_MIDWAY).await });
        }
    }

    /// A new card, or the one already waiting for the same request. Refused past [`MAX_PER_CHAT`] waiting cards.
    pub(crate) fn propose(&self, env: Arc<dyn Env>, new: NewCard) -> Proposed {
        let session_id = env.canonical(&new.session_id);
        let made = self.with(env.as_ref(), |state| {
            let waiting: Vec<&Record> = state
                .records
                .iter()
                .filter(|r| r.status == Status::Waiting && env.canonical(&r.session_id) == session_id)
                .collect();
            if let Some(same) = waiting.iter().find(|r| r.dedupe_key == new.dedupe_key && r.kind == new.kind) {
                return Err(Proposed::Made { id: same.id.clone(), existing: true, expires_at: same.expires_at });
            }
            if waiting.len() >= MAX_PER_CHAT {
                return Err(Proposed::Refused(format!(
                    "{} of this chat's proposals already wait for the user in PPM; nothing new is proposed until one of them is answered. PPM tells you in a message when that happens.",
                    waiting.len()
                )));
            }
            let now = env.now();
            let r = Record {
                id: format!("{ID_PREFIX}{}", uuid::Uuid::new_v4()),
                content_hash: Some(content_hash(&new.kind, &new.input, &new.payload)),
                session_id: session_id.clone(),
                project_name: new.project_name,
                project_path: new.project_path,
                provider_id: new.provider_id,
                kind: new.kind,
                input: new.input,
                payload: new.payload,
                dedupe_key: new.dedupe_key,
                status: Status::Waiting,
                created_at: now,
                expires_at: now + TTL_MS,
                decided_at: None,
                outcome: None,
            };
            state.records.push(r.clone());
            let _ = Self::persist(state, env.as_ref(), false);
            self.arm(state, &env, &r);
            Ok(r)
        });
        match made {
            Err(answer) => answer,
            Ok(r) => {
                env.shown(&r);
                plog!(Info, "deferred-approvals", "", "card {} ({}) deferred for session {} in project \"{}\"", r.id, r.kind, r.session_id, r.project_name);
                Proposed::Made { id: r.id, existing: false, expires_at: r.expires_at }
            }
        }
    }

    /// The user's answer, given in PPM. The chat hears the outcome either way.
    pub(crate) async fn answer(&self, env: Arc<dyn Env>, id: &str, approved: bool) -> Answered {
        enum Next {
            Refuse(u16, String),
            Expire,
            Told(Record, Status, &'static str),
            Run(Record),
        }
        let next = self.with(env.as_ref(), |state| {
            let Some(r) = state.records.iter().find(|r| r.id == id).cloned() else {
                return Next::Refuse(404, "This card is not known: it may be from before a reset.".into());
            };
            if r.status != Status::Waiting || state.in_flight.contains(id) {
                let what = if matches!(r.status, Status::Waiting | Status::Executing) { "being carried out" } else { r.status.as_str() };
                return Next::Refuse(409, format!("This card was already {what}."));
            }
            // Past its deadline but not yet expired (the timer is late after a sleep or a stalled runtime): it expires
            // now, and the press runs nothing.
            if env.now() >= r.expires_at {
                return Next::Expire;
            }
            if !approved {
                let ended = Self::settle(state, env.as_ref(), id, Status::Denied, DENIED).unwrap();
                return Next::Told(ended, Status::Denied, DENIED);
            }
            // What runs must be what was shown: a card whose stored request changed since it was made runs nothing.
            if r.content_hash.as_deref() != Some(content_hash(&r.kind, &r.input, &r.payload).as_str()) {
                plog!(Warn, "deferred-approvals", "", "card {id} ({}) of session {} not run: its stored content changed after it was shown", r.kind, r.session_id);
                let ended = Self::settle(state, env.as_ref(), id, Status::Failed, CHANGED).unwrap();
                return Next::Told(ended, Status::Failed, CHANGED);
            }
            // Saved before it runs: a server dying half-way must not leave a card that can be allowed again. If that
            // cannot be saved, it does not run at all.
            let at = state.records.iter().position(|r| r.id == id).unwrap();
            state.records[at].status = Status::Executing;
            if let Err(e) = Self::persist(state, env.as_ref(), true) {
                state.records[at].status = Status::Waiting;
                plog!(Warn, "deferred-approvals", "", "card {id} ({}) not run: could not record that it is being carried out: {e}", r.kind);
                return Next::Refuse(503, "PPM could not record that it is carrying this card out, so it did not run it. Try again in a moment.".into());
            }
            state.in_flight.insert(id.to_owned());
            Next::Run(state.records[at].clone())
        });
        match next {
            Next::Refuse(status, error) => Answered::Refused { status, error },
            Next::Expire => {
                self.expire(&env, id).await;
                Answered::Refused { status: 409, error: "This card expired before it was answered, so nothing was done.".into() }
            }
            Next::Told(r, status, text) => {
                env.resolved(&r, false, status.as_str());
                plog!(Info, "deferred-approvals", "", "card {id} ({}) of session {} {}", r.kind, r.session_id, status.as_str());
                Self::tell(env.as_ref(), r, text).await;
                if status == Status::Denied {
                    Answered::Done { status, message: text.into() }
                } else {
                    Answered::Refused { status: 409, error: text.into() }
                }
            }
            Next::Run(r) => {
                let done = env.execute(r).await;
                let ended = self.with(env.as_ref(), |state| {
                    state.in_flight.remove(id);
                    Self::settle(state, env.as_ref(), id, done.status, &done.message)
                });
                if let Some(r) = ended {
                    env.resolved(&r, done.status == Status::Allowed, done.status.as_str());
                    plog!(Info, "deferred-approvals", "", "card {id} ({}) of session {} {}", r.kind, r.session_id, done.status.as_str());
                    Self::tell(env.as_ref(), r, &done.message).await;
                }
                Answered::Done { status: done.status, message: done.message }
            }
        }
    }

    /// Whether the store knows card `id`, and whether it still waits: `Ok(None)` once its record is gone (cleared a week
    /// after it was decided, the file lost, restored from a copy without it, or set aside as unparsable), `Err` when the
    /// store could not be read, which says nothing about the card.
    pub(crate) fn known(&self, env: &dyn Env, id: &str) -> Result<Option<bool>, String> {
        self.with(env, |state| match &state.unreadable {
            Some(why) => Err(why.clone()),
            None => Ok(state.records.iter().find(|r| r.id == id).map(|r| r.status == Status::Waiting)),
        })
    }
    /// The waiting card's record, or None once it no longer waits.
    pub(crate) fn waiting_record(&self, env: &dyn Env, id: &str) -> Option<Record> {
        self.with(env, |state| state.records.iter().find(|r| r.id == id && r.status == Status::Waiting).cloned())
    }
    /// The waiting card, or None once it no longer waits.
    #[cfg(test)]
    pub(crate) fn waiting(&self, env: &dyn Env, id: &str) -> Option<Value> {
        self.with(env, |state| state.records.iter().find(|r| r.id == id && r.status == Status::Waiting).map(view))
    }
    /// A chat's waiting cards, oldest first.
    #[cfg(test)]
    pub(crate) fn list_for_session(&self, env: &dyn Env, session_id: &str) -> Vec<Value> {
        let id = env.canonical(session_id);
        self.with(env, |state| {
            state.records.iter().filter(|r| r.status == Status::Waiting && env.canonical(&r.session_id) == id).map(view).collect()
        })
    }
    /// The waiting cards of a chat known by any of `ids` (its original id and its provider's), oldest first.
    pub(crate) fn list_for_ids(&self, env: &dyn Env, ids: &[String]) -> Vec<Value> {
        let canon: Vec<String> = ids.iter().map(|i| env.canonical(i)).collect();
        self.with(env, |state| {
            state
                .records
                .iter()
                .filter(|r| r.status == Status::Waiting && (ids.contains(&r.session_id) || canon.contains(&env.canonical(&r.session_id))))
                .map(view)
                .collect()
        })
    }
    /// Every waiting card.
    #[cfg(test)]
    pub(crate) fn list_waiting(&self, env: &dyn Env) -> Vec<Value> {
        self.with(env, |state| state.records.iter().filter(|r| r.status == Status::Waiting).map(view).collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicI64, AtomicUsize, Ordering};

    struct Fake {
        store: Box<dyn Store>,
        now: AtomicI64,
        told: Mutex<Vec<String>>,
        resolved: Mutex<Vec<(String, bool, String)>>,
        ran: AtomicUsize,
        gate: Mutex<Option<tokio::sync::oneshot::Receiver<()>>>,
    }
    impl Fake {
        fn new(store: Box<dyn Store>, now: i64) -> Arc<Self> {
            Arc::new(Self { store, now: AtomicI64::new(now), told: Default::default(), resolved: Default::default(), ran: AtomicUsize::new(0), gate: Default::default() })
        }
        fn told(&self) -> Vec<String> {
            self.told.lock().unwrap().clone()
        }
    }
    impl Env for Fake {
        fn store(&self) -> &dyn Store {
            self.store.as_ref()
        }
        fn now(&self) -> i64 {
            self.now.load(Ordering::SeqCst)
        }
        fn canonical(&self, id: &str) -> String {
            if id == "old-id" { "chat-1".into() } else { id.into() }
        }
        fn execute(&self, _r: Record) -> BoxFut<Execution> {
            self.ran.fetch_add(1, Ordering::SeqCst);
            let gate = self.gate.lock().unwrap().take();
            Box::pin(async move {
                if let Some(g) = gate {
                    let _ = g.await;
                }
                Execution { status: Status::Allowed, message: "done".into() }
            })
        }
        fn shown(&self, _r: &Record) {}
        fn resolved(&self, r: &Record, approved: bool, reason: &str) {
            self.resolved.lock().unwrap().push((r.id.clone(), approved, reason.into()));
        }
        fn tell(&self, _r: Record, text: String) -> BoxFut<Result<(), String>> {
            self.told.lock().unwrap().push(text);
            Box::pin(async { Ok(()) })
        }
    }

    fn card(session: &str, key: &str) -> NewCard {
        NewCard {
            session_id: session.into(),
            project_name: "p".into(),
            project_path: "/p".into(),
            provider_id: "claude".into(),
            kind: "create_script".into(),
            input: json!({"kind": "schedule", "action": "create_script", "summary": {"headline": "Create \"Watch\""}}),
            payload: json!({"proposal": {"script": "shown();", "inputs": []}, "providerId": "claude"}),
            dedupe_key: key.into(),
        }
    }
    fn made(p: Proposed) -> String {
        match p {
            Proposed::Made { id, .. } => id,
            other => panic!("not made: {other:?}"),
        }
    }
    const T0: i64 = 1_796_371_200_000;

    #[test]
    fn ids_and_files_are_named_as_ts_names_them() {
        assert!(is_deferred_id("deferred-0f1e2d3c-4b5a-4987-a654-3210fedcba98"));
        for bad in ["deferred-0F1E2D3C-4b5a-4987-a654-3210fedcba98", "0f1e2d3c-4b5a-4987-a654-3210fedcba98", "deferred-x", "deferred-0f1e2d3c-4b5a-4987-a654-3210fedcba9"] {
            assert!(!is_deferred_id(bad), "{bad}");
        }
        let d = Path::new("/h/.ppm-rs");
        assert_eq!(file_for(d, "ppm-rs.db"), d.join("deferred-approvals.json"));
        assert_eq!(file_for(d, "ppm.db"), d.join("deferred-approvals.json"));
        assert_eq!(file_for(d, "ppm.dev.db"), d.join("deferred-approvals.dev.json"));
    }

    #[tokio::test]
    async fn the_same_request_reuses_its_card_and_a_fourth_waiting_one_is_refused() {
        let env = Fake::new(Box::new(MemoryStore::default()), T0);
        let d = Deferred::default();
        let first = made(d.propose(env.clone(), card("chat-1", "a")));
        // The same request again, even under the chat's old id: the card waiting already.
        assert_eq!(d.propose(env.clone(), card("old-id", "a")), Proposed::Made { id: first.clone(), existing: true, expires_at: T0 + TTL_MS });
        made(d.propose(env.clone(), card("chat-1", "b")));
        made(d.propose(env.clone(), card("chat-1", "c")));
        let Proposed::Refused(why) = d.propose(env.clone(), card("chat-1", "d")) else { panic!("a fourth card was made") };
        assert!(why.starts_with("3 of this chat's proposals already wait"), "{why}");
        // Another chat is not held back by this one's cards.
        made(d.propose(env.clone(), card("chat-2", "d")));
        assert_eq!(d.list_for_session(env.as_ref(), "chat-1").len(), 3);
        assert_eq!(d.list_waiting(env.as_ref()).len(), 4);
    }

    #[tokio::test]
    async fn a_waiting_card_waits_again_after_a_restart_and_one_whose_day_ran_out_expires_at_start() {
        let dir = tempfile::tempdir().unwrap();
        let file = file_for(dir.path(), "ppm-rs.db");
        let before = Fake::new(Box::new(FileStore(file.clone())), T0);
        let d = Deferred::default();
        d.start(before.clone());
        let id = made(d.propose(before.clone(), card("chat-1", "a")));
        assert!(is_deferred_id(&id));

        // Started again an hour later: still waiting.
        let later = Fake::new(Box::new(FileStore(file.clone())), T0 + 3_600_000);
        let d2 = Deferred::default();
        d2.start(later.clone());
        assert_eq!(d2.list_for_session(later.as_ref(), "chat-1")[0]["id"], id);

        // Started again after its day: it expires at once and the chat is told.
        let after = Fake::new(Box::new(FileStore(file.clone())), T0 + TTL_MS + 60_000);
        let d3 = Deferred::default();
        d3.start(after.clone());
        for _ in 0..50 {
            if !after.told().is_empty() {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
        assert_eq!(after.told(), vec![EXPIRED.to_string()]);
        assert!(d3.list_for_session(after.as_ref(), "chat-1").is_empty());
        assert_eq!(after.resolved.lock().unwrap()[0], (id.clone(), false, "expired".into()));
        assert!(matches!(d3.answer(after.clone(), &id, true).await, Answered::Refused { status: 409, .. }));
    }

    #[tokio::test]
    async fn allow_runs_it_once_deny_runs_nothing_and_an_unknown_card_is_404() {
        let env = Fake::new(Box::new(MemoryStore::default()), T0);
        let d = Deferred::default();
        let id = made(d.propose(env.clone(), card("chat-1", "a")));
        assert_eq!(d.answer(env.clone(), &id, true).await, Answered::Done { status: Status::Allowed, message: "done".into() });
        assert_eq!(env.ran.load(Ordering::SeqCst), 1);
        assert_eq!(env.told(), vec!["done".to_string()]);
        // Answered already: a second press is refused and runs nothing.
        assert!(matches!(d.answer(env.clone(), &id, true).await, Answered::Refused { status: 409, ref error } if error.contains("already allowed")));
        assert_eq!(env.ran.load(Ordering::SeqCst), 1);

        let denied = made(d.propose(env.clone(), card("chat-1", "b")));
        assert_eq!(d.answer(env.clone(), &denied, false).await, Answered::Done { status: Status::Denied, message: DENIED.into() });
        assert_eq!(env.ran.load(Ordering::SeqCst), 1);
        assert_eq!(env.told().last().unwrap(), DENIED);
        assert!(d.waiting(env.as_ref(), &denied).is_none());

        assert!(matches!(d.answer(env.clone(), "deferred-00000000-0000-4000-8000-000000000000", true).await, Answered::Refused { status: 404, .. }));
    }

    #[tokio::test]
    async fn a_second_answer_while_the_first_is_carried_out_is_refused() {
        let env = Fake::new(Box::new(MemoryStore::default()), T0);
        let (release, gate) = tokio::sync::oneshot::channel();
        *env.gate.lock().unwrap() = Some(gate);
        let d = Deferred::default();
        let id = made(d.propose(env.clone(), card("chat-1", "a")));
        let (d2, env2, id2) = (d.clone(), env.clone(), id.clone());
        let first = tokio::spawn(async move { d2.answer(env2, &id2, true).await });
        while env.ran.load(Ordering::SeqCst) == 0 {
            tokio::task::yield_now().await;
        }
        assert!(matches!(d.answer(env.clone(), &id, false).await, Answered::Refused { status: 409, ref error } if error.contains("being carried out")));
        release.send(()).unwrap();
        assert_eq!(first.await.unwrap(), Answered::Done { status: Status::Allowed, message: "done".into() });
    }

    #[tokio::test]
    async fn a_card_whose_stored_request_changed_runs_nothing_and_one_read_back_unchanged_still_runs() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("deferred-approvals.json");
        let first = Fake::new(Box::new(FileStore(file.clone())), T0);
        let d = Deferred::default();
        let changed = made(d.propose(first.clone(), card("chat-1", "a")));
        let unchanged = made(d.propose(first.clone(), card("chat-1", "b")));
        // Edited on disk while PPM was down: what would run is no longer what the user read.
        let mut saved: Value = serde_json::from_str(&std::fs::read_to_string(&file).unwrap()).unwrap();
        saved["records"][0]["payload"]["proposal"]["script"] = json!("somethingElse();");
        std::fs::write(&file, saved.to_string()).unwrap();

        let after = Fake::new(Box::new(FileStore(file.clone())), T0 + 1);
        let d2 = Deferred::default();
        d2.start(after.clone());
        assert!(matches!(d2.answer(after.clone(), &changed, true).await, Answered::Refused { status: 409, ref error } if error.contains("no longer matches")));
        assert_eq!(after.ran.load(Ordering::SeqCst), 0);
        assert_eq!(after.told(), vec![CHANGED.to_string()]);
        // The hash survives the round trip through the file.
        assert_eq!(d2.answer(after.clone(), &unchanged, true).await, Answered::Done { status: Status::Allowed, message: "done".into() });
    }

    struct FailingExecuting {
        inner: MemoryStore,
        fail: Arc<std::sync::atomic::AtomicBool>,
    }
    impl Store for FailingExecuting {
        fn load(&self) -> Result<Vec<Record>, String> {
            self.inner.load()
        }
        fn save(&self, records: &[Record]) -> Result<(), String> {
            if self.fail.load(Ordering::SeqCst) && records.iter().any(|r| r.status == Status::Executing) {
                return Err("disk full".into());
            }
            self.inner.save(records)
        }
    }

    #[tokio::test]
    async fn a_card_whose_run_cannot_be_recorded_first_is_not_run_and_can_be_allowed_again() {
        let fail = Arc::new(std::sync::atomic::AtomicBool::new(true));
        let env = Fake::new(Box::new(FailingExecuting { inner: MemoryStore::default(), fail: fail.clone() }), T0);
        let d = Deferred::default();
        let id = made(d.propose(env.clone(), card("chat-1", "a")));
        assert!(matches!(d.answer(env.clone(), &id, true).await, Answered::Refused { status: 503, .. }));
        assert_eq!(env.ran.load(Ordering::SeqCst), 0);
        assert!(d.waiting(env.as_ref(), &id).is_some());
        fail.store(false, Ordering::SeqCst);
        assert_eq!(d.answer(env.clone(), &id, true).await, Answered::Done { status: Status::Allowed, message: "done".into() });
        assert_eq!(env.ran.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn a_press_after_the_deadline_expires_the_card_and_runs_nothing() {
        let env = Fake::new(Box::new(MemoryStore::default()), T0);
        let d = Deferred::default();
        let id = made(d.propose(env.clone(), card("chat-1", "a")));
        env.now.store(T0 + TTL_MS, Ordering::SeqCst);
        assert!(matches!(d.answer(env.clone(), &id, true).await, Answered::Refused { status: 409, ref error } if error.contains("expired")));
        assert_eq!(env.ran.load(Ordering::SeqCst), 0);
        assert_eq!(env.told(), vec![EXPIRED.to_string()]);
    }

    #[tokio::test]
    async fn a_card_left_executing_by_a_stopped_server_is_never_run_again() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("deferred-approvals.json");
        let env = Fake::new(Box::new(FileStore(file.clone())), T0);
        let d = Deferred::default();
        let id = made(d.propose(env.clone(), card("chat-1", "a")));
        let mut saved: Value = serde_json::from_str(&std::fs::read_to_string(&file).unwrap()).unwrap();
        saved["records"][0]["status"] = json!("executing");
        std::fs::write(&file, saved.to_string()).unwrap();

        let after = Fake::new(Box::new(FileStore(file.clone())), T0 + 1);
        let d2 = Deferred::default();
        d2.start(after.clone());
        for _ in 0..50 {
            if !after.told().is_empty() {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
        assert_eq!(after.told(), vec![STOPPED_MIDWAY.to_string()]);
        assert!(matches!(d2.answer(after.clone(), &id, true).await, Answered::Refused { status: 409, .. }));
        assert_eq!(after.ran.load(Ordering::SeqCst), 0);
    }

    /// Reads fail while `fail` is set; every write is counted.
    struct Flaky {
        inner: Arc<MemoryStore>,
        fail: bool,
        saves: Arc<AtomicUsize>,
    }
    impl Store for Flaky {
        fn load(&self) -> Result<Vec<Record>, String> {
            if self.fail { Err("Input/output error (os error 5)".into()) } else { self.inner.load() }
        }
        fn save(&self, records: &[Record]) -> Result<(), String> {
            self.saves.fetch_add(1, Ordering::SeqCst);
            self.inner.save(records)
        }
    }

    #[tokio::test]
    async fn a_store_that_cannot_be_read_calls_no_card_gone_and_is_not_written_over() {
        let inner = Arc::new(MemoryStore::default());
        let saves = Arc::new(AtomicUsize::new(0));
        let first = Fake::new(Box::new(Flaky { inner: inner.clone(), fail: false, saves: saves.clone() }), T0);
        let id = made(Deferred::default().propose(first.clone(), card("chat-1", "a")));

        // The next start cannot read the file: no card is known either way, and nothing this run does replaces it.
        let blind = Fake::new(Box::new(Flaky { inner: inner.clone(), fail: true, saves: saves.clone() }), T0 + 1_000);
        let d = Deferred::default();
        d.start(blind.clone());
        assert!(d.known(blind.as_ref(), &id).unwrap_err().contains("os error 5"));
        assert!(d.known(blind.as_ref(), "deferred-never-made").is_err());
        let before = saves.load(Ordering::SeqCst);
        made(d.propose(blind.clone(), card("chat-2", "b")));
        assert_eq!(saves.load(Ordering::SeqCst), before, "a run that could not read the file never writes it");
        assert_eq!(inner.load().unwrap().len(), 1);

        // The start after that reads it again, and the card still waits.
        let back = Fake::new(Box::new(Flaky { inner: inner.clone(), fail: false, saves }), T0 + 2_000);
        let d = Deferred::default();
        d.start(back.clone());
        assert_eq!(d.known(back.as_ref(), &id), Ok(Some(true)));
        assert_eq!(d.known(back.as_ref(), "deferred-never-made"), Ok(None));
    }

    #[test]
    fn a_missing_file_is_no_cards_and_one_that_cannot_be_read_is_an_error() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(FileStore(dir.path().join("deferred-approvals.json")).load().unwrap().len(), 0);
        // A folder where the file should be cannot be read (EISDIR): an error, and nothing is set aside.
        let folder = dir.path().join("deferred-approvals.dev.json");
        std::fs::create_dir(&folder).unwrap();
        assert!(FileStore(folder.clone()).load().is_err());
        assert!(folder.is_dir());
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
    }

    #[test]
    fn an_unreadable_file_is_set_aside_and_read_as_empty() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("deferred-approvals.json");
        std::fs::write(&file, "{not json").unwrap();
        assert!(FileStore(file.clone()).load().unwrap().is_empty());
        assert!(!file.exists());
        let aside: Vec<_> = std::fs::read_dir(dir.path()).unwrap().filter_map(|e| e.ok()).map(|e| e.file_name().to_string_lossy().into_owned()).collect();
        assert!(aside.iter().any(|n| n.starts_with("deferred-approvals.json.corrupt-")), "{aside:?}");
    }
}
