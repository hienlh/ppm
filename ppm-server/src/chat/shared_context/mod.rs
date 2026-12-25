//! Server-built `<ppm-shared-context>` block assembly, per-session snapshot deduplication, and
//! channel tracking (`provider-context.ts`, `shared-context-snapshots.ts`, `chat.service.ts:600-725`
//! of pinned TS `b22b8718`).
pub(crate) mod card_notes_pending;
pub(crate) mod entries;
pub(crate) mod provider;

use crate::{api, assistant::settings_entries::ppm_tool_on, Server};
use regex::Regex;
use rusqlite::OptionalExtension;
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{
    path::{Path, PathBuf},
    sync::{Arc, LazyLock, Mutex},
};

const START: &str = "<ppm-shared-context>";
const END: &str = "</ppm-shared-context>";
const DEFAULT_MAX_SNAPSHOTS: usize = 512;

/// Wraps `message` with a leading `<ppm-shared-context>` block when `context` is non-empty,
/// neutralizing any literal `</ppm-shared-context>` inside `context` (`withSharedContext`).
pub(crate) fn with_shared_context(message: &str, context: Option<&str>) -> String {
    match context {
        Some(ctx) if !ctx.is_empty() => {
            let safe = ctx.replace(END, "[end context]");
            format!("{START}\n{safe}\n{END}\n\n{message}")
        }
        _ => message.to_owned(),
    }
}

/// Appends `extra` inside `message`'s existing leading `<ppm-shared-context>` block, or wraps
/// `message` in a new one (`withAddedSharedContext`).
pub(crate) fn with_added_shared_context(message: &str, extra: &str) -> String {
    if extra.is_empty() {
        return message.to_owned();
    }
    let close = format!("\n{END}\n\n");
    let end = if message.starts_with(&format!("{START}\n")) {
        message.find(&close)
    } else {
        None
    };
    match end {
        Some(at) => {
            let safe = extra.replace(END, "[end context]");
            format!("{}\n\n{}{}", &message[..at], safe, &message[at..])
        }
        None => with_shared_context(message, Some(extra)),
    }
}

/// Joins non-empty (and non-whitespace-only) entries with `\n\n` (`joinSharedContextEntries`).
pub(crate) fn join_entries(parts: &[Option<String>]) -> Option<String> {
    let present: Vec<&str> = parts
        .iter()
        .filter_map(|p| p.as_deref())
        .filter(|s| !s.trim().is_empty())
        .collect();
    (!present.is_empty()).then(|| present.join("\n\n"))
}

// ---- Snapshot store (`SharedContextSnapshots` + `lastChannel`) ----

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum Part {
    Shared,
    Ui,
    Manager,
    Org,
    Managers,
    Notebook,
    /// PPM's entry for a chat another chat handed work to.
    Delegated,
    /// The project's `.ppm/child.md`, for a chat its manager (or an agent) opened.
    ChildRules,
    /// The PPM features the chat has (`chat::feature_hints`).
    Features,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Channel {
    Telegram,
    Ppm,
}

#[derive(Clone, Default)]
pub(crate) struct SentParts {
    pub shared: Option<String>,
    pub ui: Option<String>,
    pub manager: Option<String>,
    pub org: Option<String>,
    pub managers: Option<String>,
    pub notebook: Option<String>,
    pub delegated: Option<String>,
    pub child_rules: Option<String>,
    pub features: Option<String>,
}

impl SentParts {
    fn iter(&self) -> impl Iterator<Item = (Part, &str)> {
        [
            (Part::Shared, self.shared.as_deref()),
            (Part::Ui, self.ui.as_deref()),
            (Part::Manager, self.manager.as_deref()),
            (Part::Org, self.org.as_deref()),
            (Part::Managers, self.managers.as_deref()),
            (Part::Notebook, self.notebook.as_deref()),
            (Part::Delegated, self.delegated.as_deref()),
            (Part::ChildRules, self.child_rules.as_deref()),
            (Part::Features, self.features.as_deref()),
        ]
        .into_iter()
        .filter_map(|(p, v)| v.filter(|s| !s.is_empty()).map(|s| (p, s)))
    }
}

#[derive(Clone, Default)]
struct PartHashes {
    shared: Option<String>,
    ui: Option<String>,
    manager: Option<String>,
    org: Option<String>,
    managers: Option<String>,
    notebook: Option<String>,
    delegated: Option<String>,
    child_rules: Option<String>,
    features: Option<String>,
}

impl PartHashes {
    fn get(&self, part: Part) -> Option<&str> {
        match part {
            Part::Shared => self.shared.as_deref(),
            Part::Ui => self.ui.as_deref(),
            Part::Manager => self.manager.as_deref(),
            Part::Org => self.org.as_deref(),
            Part::Managers => self.managers.as_deref(),
            Part::Notebook => self.notebook.as_deref(),
            Part::Delegated => self.delegated.as_deref(),
            Part::ChildRules => self.child_rules.as_deref(),
            Part::Features => self.features.as_deref(),
        }
    }
    fn set(&mut self, part: Part, value: Option<String>) {
        match part {
            Part::Shared => self.shared = value,
            Part::Ui => self.ui = value,
            Part::Manager => self.manager = value,
            Part::Org => self.org = value,
            Part::Managers => self.managers = value,
            Part::Notebook => self.notebook = value,
            Part::Delegated => self.delegated = value,
            Part::ChildRules => self.child_rules = value,
            Part::Features => self.features = value,
        }
    }
    fn is_empty(&self) -> bool {
        self.shared.is_none()
            && self.ui.is_none()
            && self.manager.is_none()
            && self.org.is_none()
            && self.managers.is_none()
            && self.notebook.is_none()
            && self.delegated.is_none()
            && self.child_rules.is_none()
            && self.features.is_none()
    }
}

fn sha256_hex(text: &str) -> String {
    format!("{:x}", Sha256::digest(text.as_bytes()))
}

/// Tiny ordered LRU map (oldest first, bounded to `max`).
struct Lru<V> {
    entries: Vec<(String, V)>,
}

impl<V> Default for Lru<V> {
    fn default() -> Self {
        Self { entries: Vec::new() }
    }
}

impl<V> Lru<V> {
    fn get(&self, key: &str) -> Option<&V> {
        self.entries.iter().find(|(k, _)| k == key).map(|(_, v)| v)
    }
    fn get_mut(&mut self, key: &str) -> Option<&mut V> {
        self.entries.iter_mut().find(|(k, _)| k == key).map(|(_, v)| v)
    }
    fn remove(&mut self, key: &str) -> Option<V> {
        let pos = self.entries.iter().position(|(k, _)| k == key)?;
        Some(self.entries.remove(pos).1)
    }
    fn insert_recent(&mut self, key: String, value: V, max: usize) {
        self.remove(&key);
        self.entries.push((key, value));
        while self.entries.len() > max {
            self.entries.remove(0);
        }
    }
    fn retain<F: FnMut(&str) -> bool>(&mut self, mut keep: F) {
        self.entries.retain(|(k, _)| keep(k));
    }
}

struct SnapshotsInner {
    max: usize,
    sent: Lru<PartHashes>,
    last_channel: Lru<Channel>,
}

impl Default for SnapshotsInner {
    fn default() -> Self {
        Self {
            max: DEFAULT_MAX_SNAPSHOTS,
            sent: Lru::default(),
            last_channel: Lru::default(),
        }
    }
}

#[derive(Clone, Default)]
pub(crate) struct Snapshots(Arc<Mutex<SnapshotsInner>>);

impl Snapshots {
    #[cfg(test)]
    pub(crate) fn with_max(max: usize) -> Self {
        Self(Arc::new(Mutex::new(SnapshotsInner {
            max,
            sent: Lru::default(),
            last_channel: Lru::default(),
        })))
    }

    pub(crate) fn key(provider_id: &str, session_id: &str) -> String {
        format!("{provider_id}:{session_id}")
    }

    pub(crate) fn unchanged(&self, key: &str, part: Part, text: &str) -> bool {
        let inner = self.0.lock().unwrap();
        inner
            .sent
            .get(key)
            .and_then(|h| h.get(part))
            .is_some_and(|h| h == sha256_hex(text))
    }

    pub(crate) fn has(&self, key: &str, part: Part) -> bool {
        let inner = self.0.lock().unwrap();
        inner.sent.get(key).and_then(|h| h.get(part)).is_some()
    }

    pub(crate) fn remember(&self, key: &str, parts: &SentParts) {
        let updates: Vec<(Part, String)> = parts
            .iter()
            .map(|(part, text)| (part, sha256_hex(text)))
            .collect();
        if updates.is_empty() {
            return;
        }
        let mut inner = self.0.lock().unwrap();
        let max = inner.max;
        let mut next = inner.sent.remove(key).unwrap_or_default();
        for (part, digest) in updates {
            next.set(part, Some(digest));
        }
        inner.sent.insert_recent(key.to_owned(), next, max);
    }

    pub(crate) fn forget(&self, key: &str, part: Option<Part>) {
        let mut inner = self.0.lock().unwrap();
        match part {
            None => {
                inner.sent.remove(key);
            }
            Some(p) => {
                let remove_entry = if let Some(entry) = inner.sent.get_mut(key) {
                    entry.set(p, None);
                    entry.is_empty()
                } else {
                    false
                };
                if remove_entry {
                    inner.sent.remove(key);
                }
            }
        }
    }

    pub(crate) fn invalidate(&self, provider_id: &str, session_id: &str) {
        self.forget(&Self::key(provider_id, session_id), None);
    }

    pub(crate) fn move_session(&self, provider_id: &str, from_session: &str, to_session: &str) {
        if from_session == to_session {
            return;
        }
        let from = Self::key(provider_id, from_session);
        let to = Self::key(provider_id, to_session);
        let mut inner = self.0.lock().unwrap();
        let max = inner.max;
        if let Some(entry) = inner.sent.remove(&from) {
            inner.sent.insert_recent(to.clone(), entry, max);
        }
        if let Some(channel) = inner.last_channel.remove(&from) {
            inner.last_channel.insert_recent(to, channel, max);
        }
    }

    pub(crate) fn forget_session_all_providers(&self, session_id: &str) {
        let mut inner = self.0.lock().unwrap();
        let suffix = format!(":{session_id}");
        inner.sent.retain(|k| !k.ends_with(&suffix));
        inner.last_channel.retain(|k| !k.ends_with(&suffix));
    }

    pub(crate) fn last_channel(&self, key: &str) -> Option<Channel> {
        self.0.lock().unwrap().last_channel.get(key).copied()
    }

    pub(crate) fn note_channel(&self, key: &str, channel: Channel) {
        let mut inner = self.0.lock().unwrap();
        let max = inner.max;
        inner.last_channel.insert_recent(key.to_owned(), channel, max);
    }
}

// ---- Turn assembly (`prepareSendOptions` in `chat.service.ts:600-725`) ----

fn is_reset_slash_command(message: &str) -> bool {
    static RE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(?i)^\s*/(compact|clear|new)(\s|$)").unwrap());
    RE.is_match(message)
}

const PPM_TASK_TOOLS: &[&str] = &[
    "ppm_task_list",
    "ppm_task_get",
    "ppm_task_create",
    "ppm_task_update",
    "ppm_task_close",
    "ppm_task_reorder",
    "ppm_task_undo",
    "ppm_task_project",
    "ppm_task_project_update",
    "ppm_task_notify_manager",
];

fn ppm_tasks_attach_for(db: &rusqlite::Connection, project_path: &str, ai: &Value) -> bool {
    if project_path.is_empty() {
        return false;
    }
    if !PPM_TASK_TOOLS.iter().any(|t| ppm_tool_on(ai, t)) {
        return false;
    }
    db.query_row(
        "SELECT coalesce((SELECT enabled FROM task_projects WHERE project_key=?),0)",
        [project_path],
        |r| r.get::<_, i64>(0),
    )
    .unwrap_or(0)
        == 1
}

pub(crate) struct TurnInput<'a> {
    pub provider_id: &'a str,
    pub session_id: &'a str,
    pub project: &'a str,
    pub project_path: &'a Path,
    pub message: &'a str,
    pub message_id: Option<&'a str>,
    /// Which door the message came through, as the trace names it (`ws`, `telegram`, `session`, `scheduler`…).
    pub origin: Option<&'a str>,
    pub is_design: bool,
    pub is_extension_bound: bool,
    pub from_telegram: bool,
    /// What the bot last sent in the Telegram chat this message came from, carried only by a message that replied to
    /// nothing (`assistant/telegram/recent_sent.rs`): a per-turn entry, never snapshotted.
    pub telegram_recent: Option<&'a str>,
    pub wake_context: Option<&'a str>,
    pub ui_summary: Option<&'a Value>,
    /// The PPM tool servers of the running process or session this message goes into, or `None` when the turn starts
    /// one (`chat::feature_hints::Attached`).
    pub attached: Option<crate::chat::feature_hints::Attached>,
}

pub(crate) struct PreparedTurn {
    pub key: String,
    pub shared_context: Option<String>,
    pub sent: SentParts,
    pub task_news_commit: Option<(String, (i64, i64))>,
    /// The Assistant session whose answered-card notes this turn's context told, and those notes: taken from the queue
    /// once the turn has started ([`acknowledge_card_notes`]), never at build time.
    pub card_notes_commit: Option<card_notes_pending::CardNotesCommit>,
}

struct DbContextData {
    canonical_session_id: String,
    ai: Value,
    org_on: bool,
    manager_row: Option<(String, String, String)>, // (project_key, project_path, project_name)
    spec_binding: Option<(String, String, Option<String>)>, // (project, slug, task_id)
    codex_account_homes: Vec<PathBuf>,
}

fn load_initial_db_data(
    db: &rusqlite::Connection,
    session_id: &str,
) -> Result<DbContextData, api::Failure> {
    let canonical = crate::basic::sessions::live_id(db, session_id);
    let ai = crate::chat::prepare::config(db)?;
    let org_on = crate::org::is_enabled(db)?;

    // Check manager chat across aliases (`session_id` and `canonical`).
    let manager_row = db
        .query_row(
            &crate::chat::remembered_approvals::key_join("SELECT m.project_key, m.project_path, coalesce(p.name, '') \
               FROM manager_chats m LEFT JOIN projects p ON p.path = m.project_key \
              WHERE m.session_id = ?1 OR m.session_id = ?2 LIMIT 1"),
            rusqlite::params![session_id, canonical],
            |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?)),
        )
        .optional()?
        .map(|(k, p, n)| {
            let name = if n.is_empty() {
                p.rsplit(['/', '\\']).find(|s| !s.is_empty()).unwrap_or("").to_owned()
            } else {
                n
            };
            (k, p, name)
        });

    let spec_binding = db
        .query_row(
            "SELECT project, slug, task_id FROM spec_session_bindings \
              WHERE session_id IN (?1, ?2, \
                (SELECT id FROM codex_sessions WHERE thread_id=?1), \
                (SELECT id FROM antigravity_sessions WHERE acp_id=?1), \
                (SELECT id FROM cursor_sessions WHERE cli_id=?1)) LIMIT 1",
            rusqlite::params![session_id, canonical],
            |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, Option<String>>(2)?)),
        )
        .optional()?;

    let codex_account_homes = crate::accounts::store::all(db, "codex")
        .unwrap_or_default()
        .into_iter()
        .filter_map(|a| a["home"].as_str().filter(|s| !s.is_empty()).map(PathBuf::from))
        .collect();

    Ok(DbContextData {
        canonical_session_id: canonical,
        ai,
        org_on,
        manager_row,
        spec_binding,
        codex_account_homes,
    })
}

/// Builds every server-owned `<ppm-shared-context>` entry for one turn, in exact reference order,
/// comparing snapshotted parts against what this session's model last received.
pub(crate) async fn prepare_for_turn(server: &Server, input: TurnInput<'_>) -> PreparedTurn {
    let is_assistant = input.project == crate::assistant::sessions::PROJECT;
    let sid_owned = input.session_id.to_owned();
    let initial = api::db(server.clone(), move |db| load_initial_db_data(db, &sid_owned))
        .await
        .unwrap_or_else(|_| DbContextData {
            canonical_session_id: input.session_id.to_owned(),
            ai: serde_json::json!({}),
            org_on: false,
            manager_row: None,
            spec_binding: None,
            codex_account_homes: Vec::new(),
        });

    let active_sid = initial.canonical_session_id.clone();
    let key = Snapshots::key(input.provider_id, &active_sid);
    let sharing = initial.ai["share_provider_context"] != false && !is_assistant;
    if is_reset_slash_command(input.message) {
        server.shared_context.forget(&key, None);
    } else if !sharing {
        server.shared_context.forget(&key, Some(Part::Shared));
    }
    let slash = input.message.trim_start().starts_with('/');

    let ppm_tools = !input.is_design && !input.is_extension_bound && !is_assistant;
    let tab_tools_mcp = ppm_tools && crate::tab_tools::any_on(&initial.ai);
    let spec_mcp = ppm_tools && crate::specs::mcp::any_spec_enabled(&initial.ai);

    // 1. Check `.ppm/manager.md` BEFORE building managerEntry or orgEntry so both see fresh rules.
    if initial.manager_row.is_some() && !slash {
        crate::org::check_manager_rules(server, input.session_id).await;
        // The card glossary the same way: an edit the user has not approved is held on a card and not read.
        crate::assistant::card_glossary::check_glossary(server, input.session_id).await;
        // The rules for the chats it opens the same way (`.ppm/child.md`): the manager is the one who usually edits them.
        crate::assistant::child_rules::check_for_manager(server, input.session_id).await;
    }
    // A team chat of a project whose rules now reach only its manager: said once (`org-rules-entry.ts`).
    if initial.org_on && initial.manager_row.is_none() && !slash {
        crate::org::announce_manager_only_rules_for(server, input.session_id).await;
    }

    // 2. Shared provider context + PPM memory + journal guide (offloaded to blocking pool).
    let mut shared: Option<String> = None;
    if sharing && !slash {
        let project_path = input.project_path.to_path_buf();
        let home_dir = server.home.clone();
        let recipient = input.provider_id.to_owned();
        let extra_codex = initial.codex_account_homes.clone();
        let ppm_memory = crate::memory::enabled(&initial.ai);
        let include_journal = tab_tools_mcp && ppm_tool_on(&initial.ai, "journal_append");
        let include_next_step = tab_tools_mcp && ppm_tool_on(&initial.ai, crate::next_step::TOOL);
        let include_agy = crate::antigravity::connection::is_available(None);
        if let Ok(built) = tokio::task::spawn_blocking(move || {
            let mut out = provider::build_shared_provider_context(
                &project_path,
                provider::SharedProviderContextOptions {
                    user_home: None,
                    codex_homes: None,
                    extra_codex_homes: &extra_codex,
                    recipient_provider_id: Some(&recipient),
                    ppm_memory,
                    include_antigravity_sources: include_agy,
                },
            );
            if ppm_memory {
                let proj_str = project_path.to_string_lossy();
                let mem = provider::prepare_chat_memory(&home_dir, Some(&proj_str), &recipient);
                if !mem.is_empty() {
                    if out.is_empty() {
                        out = mem;
                    } else {
                        out.push_str("\n\n");
                        out.push_str(&mem);
                    }
                }
            }
            if include_journal {
                if out.is_empty() {
                    out = provider::JOURNAL_GUIDE.to_owned();
                } else {
                    out.push_str("\n\n");
                    out.push_str(provider::JOURNAL_GUIDE);
                }
            }
            if include_next_step {
                if !out.is_empty() {
                    out.push_str("\n\n");
                }
                out.push_str(provider::NEXT_STEP_GUIDE);
            }
            out
        })
        .await
        {
            if !built.is_empty() && !server.shared_context.unchanged(&key, Part::Shared, &built) {
                shared = Some(built);
            }
        }
    }

    // 3. Assistant UI summary & channel entry.
    let mut ui: Option<String> = None;
    let mut channel_entry: Option<String> = None;
    let mut telegram_recent: Option<String> = None;
    if is_assistant && input.wake_context.is_some() {
        channel_entry = input.wake_context.map(str::to_owned);
    } else if is_assistant && input.from_telegram {
        server.shared_context.forget(&key, Some(Part::Ui));
        server.shared_context.note_channel(&key, Channel::Telegram);
        if !slash {
            channel_entry = Some(entries::TELEGRAM_CHANNEL_CONTEXT_ENTRY.to_owned());
            telegram_recent = input.telegram_recent.filter(|t| !t.trim().is_empty()).map(str::to_owned);
        }
    } else if is_assistant && !slash {
        if let Some(rendered) = input.ui_summary.and_then(entries::ui_summary_context_entry) {
            if !server.shared_context.unchanged(&key, Part::Ui, &rendered) {
                ui = Some(rendered);
            }
        }
        if server.shared_context.last_channel(&key) == Some(Channel::Telegram) {
            channel_entry = Some(entries::BACK_ON_PPM_CONTEXT_ENTRY.to_owned());
        }
        server.shared_context.note_channel(&key, Channel::Ppm);
    }

    // The user's own words to a chat that works for them teach PPM which language they write in, before the manager's
    // entry is built, so a new language is named in this very turn's rules.
    let manager = initial.manager_row.is_some();
    let reply_language = ((manager || is_assistant) && !slash)
        .then(|| crate::assistant::reply_language::observe(&server.home, input.origin, input.message))
        .flatten();
    // A turn another chat, a schedule or PPM started: the manager is reminded in this message, not only in its rules
    // entry, which a long chat leaves hundreds of thousands of tokens behind.
    let language_reminder = reply_language
        .filter(|_| manager && !slash && crate::assistant::reply_language::needs_language_reminder(input.origin, input.message))
        .map(crate::assistant::reply_language::language_reminder_entry);

    // A chat another chat handed work to is told how to stop a turn without leaving anyone waiting: PPM's own entry,
    // re-sent like the manager's. Never the manager's own chat.
    let mut delegated_entry = None;
    if ppm_tools && !manager && !slash {
        let (ai, project, sid, provider) = (initial.ai.clone(), input.project.to_owned(), input.session_id.to_owned(), input.provider_id.to_owned());
        let built = api::db(server.clone(), move |db| {
            let session_tools = crate::chat::claude_spawn::sessions_on(db, &ai, &project, &sid, false, false);
            Ok(crate::collab::delegated_entry::delegated_chat_entry_for(db, &sid, &provider, &ai, session_tools))
        })
        .await;
        match built {
            Ok(entry) => delegated_entry = entry.filter(|text| !server.shared_context.unchanged(&key, Part::Delegated, text)),
            Err(e) => log_warn!("chat", "could not build the delegated chat entry for {}: {}", input.session_id, e.1),
        }
    }

    // A chat the project's manager (or one of its agents) opened gets the project's approved `.ppm/child.md`, re-sent
    // when it changes; an edit the user has not approved is held on a card first and never read.
    let mut child_rules_entry = None;
    if !manager && !is_assistant && !input.is_extension_bound && !slash {
        let sent_before = server.shared_context.has(&key, Part::ChildRules);
        child_rules_entry = crate::assistant::child_rules::entry_for_turn(server, input.session_id, sent_before)
            .await
            .filter(|text| !server.shared_context.unchanged(&key, Part::ChildRules, text));
    }

    // The PPM features this chat has, built from the tools its PPM servers list for it (`chat::feature_hints`). Not for
    // the Assistant, a Design chat or an extension-bound chat (`ppm_tools`). Boxed so the helper's own state lives on
    // the heap: `prepare_for_turn` sits on the path of the debug build's stack overflow (ppm/321).
    let mut features_entry = None;
    if ppm_tools && !slash && crate::chat::feature_hints::switched_on(&initial.ai) {
        features_entry = Box::pin(crate::chat::feature_hints::entry_for_turn(server, input.provider_id, input.project, input.session_id, input.attached))
            .await
            .filter(|text| !server.shared_context.unchanged(&key, Part::Features, text));
    }

    // 4. DB-backed entries: manager, org, taskNews, Assistant managers list, Assistant notebook.
    let has_org_before = server.shared_context.has(&key, Part::Org);
    let has_notebook_before = server.shared_context.has(&key, Part::Notebook);
    let ai_clone = initial.ai.clone();
    let org_on = initial.org_on;
    let manager_row = initial.manager_row.clone();
    let msg_owned = input.message.to_owned();
    let active_sid_db = active_sid.clone();
    let raw_sid_db = input.session_id.to_owned();
    let now_ms = jiff::Timestamp::now().as_millisecond();

    let (mut manager_entry, mut org_entry, task_news, mut managers_entry, mut notebook_entry, (zone, second_zone)) =
        api::db(server.clone(), move |db| {
            let manager_entry = if !slash {
                if let Some((ref proj_key, ref proj_path, ref proj_name)) = manager_row {
                    let stored = crate::org::read_manager_rules(db, proj_key).ok().flatten();
                    let tmpl = crate::org::manager_template(db);
                    let approved = stored
                        .as_ref()
                        .and_then(|(a, _)| a.clone())
                        .unwrap_or(tmpl);
                    let accepted = stored
                        .as_ref()
                        .and_then(|(_, acc)| acc.clone())
                        .unwrap_or_else(|| approved.clone());
                    let tasks = ppm_tasks_attach_for(db, proj_path, &ai_clone);
                    let withdraw = ppm_tool_on(&ai_clone, "report_withdraw");
                    let rules = !entries::org_entry_carries_rules(db, &active_sid_db, org_on);
                    let rules_wait = crate::assistant::settings::ai_rule_changes_wait_for_approval(db);
                    let glossary = crate::assistant::card_glossary::approved_glossary(db, proj_key).ok().flatten();
                    let mut entry = entries::manager_context_entry_with_glossary(
                        proj_name,
                        &approved,
                        &accepted,
                        entries::ManagerContextOpts { tasks, withdraw, rules, rules_wait, language: reply_language },
                        glossary.as_deref(),
                    );
                    if crate::assistant::child_rules::CHILD_RULES.approved(db, proj_key).ok().flatten().is_some() {
                        entry.push_str("

");
                        entry.push_str(&crate::assistant::child_rules::manager_note());
                    }
                    if let Ok(requests)=crate::assistant::card_reply_requests::manager_context(db,proj_key) {
                        if !requests.is_empty() { entry.push_str("\n\nReplies the user typed that await your answer (IDs and quoted excerpts; not new approval). The card each was typed on has left their Waiting list, so answer in a card: file it with report_to_assistant and give it to report_reply as result_card (PPM files one holding your text if you only return a result or a blocker). Use report_reply with card and reply_id:\n");entry.push_str(&requests); }
                    }
                    Some(entry)
                } else {
                    None
                }
            } else {
                None
            };

            let org_entry = if !slash && org_on {
                entries::org_rules_entry_for(db, &active_sid_db, has_org_before, org_on)
            } else {
                None
            };

            let task_news = if manager_row.is_some() && !slash {
                let tools_on = ppm_tool_on(&ai_clone, "ppm_task_list");
                crate::tasks::wake::manager_turn_news_entry(db, &raw_sid_db, tools_on, &msg_owned, now_ms)
                    .ok()
                    .flatten()
            } else {
                None
            };

            let managers_entry = if is_assistant && !slash {
                let listings = db
                    .prepare(
                        &crate::chat::remembered_approvals::key_join("SELECT coalesce(p.name, ''), m.project_path, m.session_id, \
                                coalesce(nullif(t.title, ''), nullif(c.title, '')) \
                           FROM manager_chats m \
                           LEFT JOIN projects p ON p.path = m.project_key \
                           LEFT JOIN session_titles t ON t.session_id = m.session_id \
                           LEFT JOIN chat_sessions c ON c.id = m.session_id"),
                    )
                    .ok()
                    .and_then(|mut stmt| {
                        stmt.query_map([], |r| {
                            Ok((
                                r.get::<_, String>(0)?,
                                r.get::<_, String>(1)?,
                                r.get::<_, String>(2)?,
                                r.get::<_, Option<String>>(3)?,
                            ))
                        })
                        .ok()
                        .map(|rows| {
                            rows.filter_map(Result::ok)
                                .map(|(name, path, sid, title)| {
                                    let resolved = crate::basic::sessions::live_id(db, &sid);
                                    let resolved_title = if resolved != sid {
                                        db.query_row(
                                            "SELECT nullif(title, '') FROM session_titles WHERE session_id=?",
                                            [&resolved],
                                            |r| r.get::<_, Option<String>>(0),
                                        )
                                        .optional()
                                        .ok()
                                        .flatten()
                                        .flatten()
                                        .or(title)
                                    } else {
                                        title
                                    };
                                    let project_name = if name.is_empty() {
                                        path.rsplit(['/', '\\']).find(|s| !s.is_empty()).unwrap_or("").to_owned()
                                    } else {
                                        name
                                    };
                                    entries::ManagerListing {
                                        project_name,
                                        session_id: resolved,
                                        title: resolved_title,
                                    }
                                })
                                .collect::<Vec<_>>()
                        })
                    });
                listings.map(|list| entries::assistant_managers_context_entry(&list))
            } else {
                None
            };

            // The user's zone (the notebook's dates and day ages, the `Now:` line) and the second zone the line also shows.
            let zones = if is_assistant && !slash { crate::assistant::card_notes::entry::assistant_zones(db) } else { (None, None) };
            let zone = zones.0.clone();

            let notebook_entry = if is_assistant && !slash {
                let notes = db
                    .prepare("SELECT id, text, source, unverified, updated_at FROM assistant_notes ORDER BY id")
                    .ok()
                    .and_then(|mut stmt| {
                        stmt.query_map([], |r| {
                            Ok(entries::NoteRow {
                                id: r.get(0)?,
                                text: r.get(1)?,
                                source: r.get(2)?,
                                unverified: r.get(3)?,
                                updated_at: r.get(4)?,
                            })
                        })
                        .ok()
                        .map(|rows| rows.filter_map(Result::ok).collect::<Vec<_>>())
                    });
                notes.and_then(|list| {
                    entries::notebook_context_entry(&list, now_ms, zone.as_deref())
                        .or_else(|| has_notebook_before.then(|| entries::NOTEBOOK_EMPTY_ENTRY.to_owned()))
                })
            } else {
                None
            };

            Ok((manager_entry, org_entry, task_news, managers_entry, notebook_entry, zones))
        })
        .await
        .unwrap_or((None, None, None, None, None, (None, None)));

    if let Some(ref text) = manager_entry {
        if server.shared_context.unchanged(&key, Part::Manager, text) {
            manager_entry = None;
        }
    }
    if let Some(ref text) = org_entry {
        if server.shared_context.unchanged(&key, Part::Org, text) {
            org_entry = None;
        }
    }
    if let Some(ref text) = managers_entry {
        if server.shared_context.unchanged(&key, Part::Managers, text) {
            managers_entry = None;
        }
    }
    if let Some(ref text) = notebook_entry {
        if server.shared_context.unchanged(&key, Part::Notebook, text) {
            notebook_entry = None;
        }
    }

    if !is_assistant && !slash {
        // Rules proposal validation is a large future; keep it out of every chat turn's stack frame.
        Box::pin(crate::assistant::standing_instruction::suggest(server, &input)).await;
    }
    // 5. Card answer notes, on every Assistant turn: one the user typed, and one PPM opened itself (manager news, restart
    // news, a watch, a wait, a schedule). A news turn is exactly when the Assistant must know what the user just answered
    // (ppm/385: a manager reported acting on an answer the news turn had not been told of). Those turns live in the same
    // transcript, so the next turn still has what they were told; the notes are only taken once the turn has started
    // (`PreparedTurn::card_notes_commit`).
    // A turn that answers on the phone (from Telegram, or one PPM started) leaves private projects' details out.
    let card_notes = if is_assistant && !slash {
        let from_phone = input.from_telegram || input.wake_context.is_some() || !matches!(input.origin, Some("ws"));
        match crate::assistant::card_notes::entry::card_answers_entry_for_turn(server, input.session_id, from_phone).await {
            Some((text, notes)) => Some((text, (input.session_id.to_owned(), notes))),
            None if active_sid != input.session_id => {
                crate::assistant::card_notes::entry::card_answers_entry_for_turn(server, &active_sid, from_phone)
                    .await
                    .map(|(text, notes)| (text, (active_sid.clone(), notes)))
            }
            None => None,
        }
    } else {
        None
    };
    let (card_notes, card_notes_commit) = match card_notes {
        Some((text, commit)) => (Some(text), Some(commit)),
        None => (None, None),
    };

    // 6. Spec block (per-turn, never snapshotted).
    let spec_block = if spec_mcp && !slash {
        if let Some((spec_project, slug, task_id)) = initial.spec_binding {
            let via = if input.provider_id == "cursor" { "cli" } else { "mcp" };
            let named = spec_project.clone();
            let manager_reviews = api::db(server.clone(), move |db| {
                Ok(crate::specs::manager_hold::manager_reviews_project_in_db(db, &named))
            })
            .await
            .unwrap_or(false);
            crate::specs::read::detail(server.clone(), spec_project, slug)
                .await
                .ok()
                .map(|mut view| {
                    if manager_reviews {
                        view["managerReviews"] = Value::Bool(true);
                    }
                    entries::build_spec_context(&view, via, task_id.as_deref())
                })
        } else {
            None
        }
    } else {
        None
    };

    // 7. The Assistant's clock, on every turn it takes (user turns and turns PPM starts), never snapshotted: a long
    // conversation otherwise repeats an old report ("the Mac is out of battery") as if it were current (ppm/404). Last in
    // the block, so the cached prefix before it does not change.
    let now_entry = (is_assistant && !slash).then(|| crate::assistant::age_text::now_entry(now_ms, zone.as_deref(), second_zone.as_deref()));
    // 8. What PPM reads about this machine and the watched machines (ppm/404 P2), just before the clock, never snapshotted:
    // volatile state is read, not remembered, and each number carries its reading ("NOT short of memory").
    let live_entry = if is_assistant && !slash { crate::assistant::live_state::entry(server, now_ms, zone.as_deref()) } else { None };

    let (task_news_text, task_news_commit) = match task_news {
        Some((text, commit)) => (Some(text), Some(commit)),
        None => (None, None),
    };

    // Exact reference entry order (`chat.service.ts:708`):
    // managerEntry, orgEntry, delegatedEntry, (childRules, features: Rust only), taskNews, shared, ui, channelEntry, managersEntry, notebookEntry, cardNotes,
    // specBlock, languageReminder; the Telegram recent-messages entry (Rust only) follows the channel entry it belongs to.
    let shared_context = join_entries(&[
        manager_entry.clone(),
        org_entry.clone(),
        delegated_entry.clone(),
        child_rules_entry.clone(),
        features_entry.clone(),
        task_news_text,
        shared.clone(),
        ui.clone(),
        channel_entry,
        telegram_recent,
        managers_entry.clone(),
        notebook_entry.clone(),
        card_notes,
        spec_block,
        language_reminder,
        live_entry,
        now_entry,
    ]);

    PreparedTurn {
        key,
        shared_context,
        sent: SentParts {
            shared,
            ui,
            manager: manager_entry,
            org: org_entry,
            managers: managers_entry,
            notebook: notebook_entry,
            delegated: delegated_entry,
            child_rules: child_rules_entry,
            features: features_entry,
        },
        task_news_commit,
        card_notes_commit,
    }
}

/// Takes the answered-card notes a turn's context told off the queue: called once that turn has started, so the model
/// has its prompt. Notes noted since the context was built stay for the next turn.
pub(crate) fn acknowledge_card_notes(commit: &card_notes_pending::CardNotesCommit) {
    crate::assistant::card_notes::acknowledge_card_answer_notes(&commit.0, &commit.1);
}

/// Records the snapshotted entries that were sent and advances the manager task-news cursor once
/// the turn is on its way to the provider.
pub(crate) async fn commit_turn(server: &Server, prepared: &PreparedTurn) {
    server.shared_context.remember(&prepared.key, &prepared.sent);
    if let Some((project_key, cursor)) = prepared.task_news_commit.clone() {
        let _ = api::db(server.clone(), move |db| {
            crate::tasks::wake::advance_news(db, &project_key, cursor)?;
            Ok(())
        })
        .await;
    }
}

#[cfg(test)]
#[path = "budget_tests.rs"]
mod budget_tests;

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::fs;

    fn assistant_turn<'a>(path: &'a Path, message: &'a str, from_telegram: bool, recent: &'a str) -> TurnInput<'a> {
        TurnInput {
            provider_id: "claude",
            session_id: "assistant-telegram-recent-1",
            project: crate::assistant::sessions::PROJECT,
            project_path: path,
            message,
            message_id: None,
            origin: Some(if from_telegram { "telegram" } else { "ws" }),
            is_design: false,
            is_extension_bound: false,
            from_telegram,
            telegram_recent: Some(recent),
            wake_context: None,
            ui_summary: None,
            attached: None,
        }
    }

    #[tokio::test]
    async fn a_telegram_turn_of_the_assistant_carries_the_recent_messages_after_its_channel_entry() {
        let r = crate::tasks::child_alerts::target_tests::rig();
        let path = Path::new(&r.path);
        let recent = "Recent messages PPM sent in this Telegram chat, oldest first.\n- 2026-12-13T16:58:02.000Z: card c-1";
        let ctx = prepare_for_turn(&r.server, assistant_turn(path, "a tự trả lời r e xem đúng ko", true, recent))
            .await
            .shared_context
            .unwrap_or_default();
        let channel = ctx.find("Channel: this message was sent from Telegram").expect("the channel entry");
        let listed = ctx.find(recent).unwrap_or_else(|| panic!("the recent list: {ctx}"));
        assert!(channel < listed, "{ctx}");
        // Never snapshotted: the next free message carries its own list again.
        let again = prepare_for_turn(&r.server, assistant_turn(path, "and this?", true, recent)).await.shared_context.unwrap_or_default();
        assert!(again.contains(recent), "{again}");
        // A slash command carries none, and neither does a message typed in PPM.
        let slash = prepare_for_turn(&r.server, assistant_turn(path, "/compact", true, recent)).await.shared_context.unwrap_or_default();
        assert!(!slash.contains(recent), "{slash}");
        let typed = prepare_for_turn(&r.server, assistant_turn(path, "check it", false, recent)).await.shared_context.unwrap_or_default();
        assert!(!typed.contains(recent), "{typed}");
        // ppm/404: every Assistant turn says what time it is, last in the block; a slash command does not.
        for ctx in [&ctx, &again, &typed] {
            let now = ctx.rfind("\n\nNow: ").unwrap_or_else(|| panic!("the Now line: {ctx}"));
            assert!(!ctx[now + 2..].contains("\n\n"), "the Now line comes last: {ctx}");
        }
        assert!(!slash.contains("Now: "), "{slash}");
    }

    /// ppm/404 P2: an Assistant turn carries the live state just before the clock, read anew each turn (never
    /// snapshotted); a slash command does not, and before the first reading there is no entry at all.
    #[tokio::test]
    async fn an_assistant_turn_carries_the_live_state_just_before_the_clock() {
        use crate::assistant::live_state::{set_test_snapshot, Disk, Memory, Reading, Snapshot};
        let r = crate::tasks::child_alerts::target_tests::rig();
        let path = Path::new(&r.path);
        set_test_snapshot(None);
        let before = prepare_for_turn(&r.server, assistant_turn(path, "hi", false, "")).await.shared_context.unwrap_or_default();
        assert!(!before.contains("Live state"), "nothing read yet: {before}");
        let at = crate::assistant::startup::now_ms();
        set_test_snapshot(Some(Snapshot {
            host: "HIEN-PC".into(),
            memory: Some(Reading { at, value: Ok(Memory { free_commit_mb: Some(11_059.0), commit_limit_mb: Some(65_536.0), available_mb: None, total_mb: None }) }),
            disks: Some(Reading { at, value: Ok(vec![Disk { name: "D:".into(), free_mb: Some(3_072.0), total_mb: Some(953_000.0) }]) }),
            machines: None,
            warn_gb: 6.0,
            block_gb: 3.0,
        }));
        for (msg, telegram) in [("máy còn ram ko e", false), ("and on Telegram?", true)] {
            let ctx = prepare_for_turn(&r.server, assistant_turn(path, msg, telegram, "")).await.shared_context.unwrap_or_default();
            let live = ctx.find("Live state (read by PPM").unwrap_or_else(|| panic!("the live state: {ctx}"));
            let now = ctx.rfind("\n\nNow: ").unwrap_or_else(|| panic!("the Now line: {ctx}"));
            assert!(live < now && !ctx[live..now].contains("\n\n"), "just before the clock: {ctx}");
            let figure = crate::assistant::live_state::gate_figure_name();
            assert!(ctx.contains(&format!("10.8 GB {figure} of 64.0 GB; the warn floor is 6 GB, so the machine is NOT short of memory.")), "{ctx}");
            assert!(ctx.contains("D: 3.0 GB free of 930.7 GB (0%), LOW."), "{ctx}");
        }
        let slash = prepare_for_turn(&r.server, assistant_turn(path, "/compact", false, "")).await.shared_context.unwrap_or_default();
        assert!(!slash.contains("Live state"), "{slash}");
        set_test_snapshot(None);
    }

    /// Every turn PPM opens on its own — a wake turn (restart news, a watch report, manager news, a memory wait, the
    /// digest) or a schedule's message — gets the answered-cards entry an ordinary turn gets, from the one builder.
    #[tokio::test]
    async fn a_turn_ppm_opens_itself_carries_the_cards_the_user_answered() {
        use crate::assistant::card_notes::{note_card_answered, CardAnswerNote, NoteChannel, NotedCardAnswer};
        use crate::assistant::card_notes::text::CARD_ANSWERS_HEADING;
        let r = crate::tasks::child_alerts::target_tests::rig();
        let path = Path::new(&r.path);
        let ok = |sid: &str, id: &str| {
            note_card_answered(
                sid,
                CardAnswerNote::Card {
                    card_id: id.into(),
                    at: 1_796_000_000_000,
                    channel: NoteChannel::Telegram,
                    answer: NotedCardAnswer::Ok { draft_to: None },
                    project_name: "ppm".into(),
                    to_chat: false,
                },
            )
        };
        let restart = "PPM restarted:\n- At 2026-12-14T00:17:00.000Z: PPM was upgraded.";
        let turn = |sid: &'static str, origin: &'static str, wake: Option<&'static str>| TurnInput {
            provider_id: "claude",
            session_id: sid,
            project: crate::assistant::sessions::PROJECT,
            project_path: path,
            message: "[PPM] News",
            message_id: None,
            origin: Some(origin),
            is_design: false,
            is_extension_bound: false,
            from_telegram: false,
            telegram_recent: None,
            wake_context: wake,
            ui_summary: None,
            attached: None,
        };
        // Builds a turn's context and, like the chat on `turn_started`, takes what it told off the queue.
        let started = |prepared: PreparedTurn| {
            if let Some(commit) = &prepared.card_notes_commit {
                acknowledge_card_notes(commit);
            }
            prepared.shared_context.unwrap_or_default()
        };
        let news = "Manager news: PPM started this turn on its own.\n- Nxsys: told the chat to go on with Jim's account.";
        let memory = "PPM woke you: free memory is back above the floor.";
        // Each kind of turn PPM opens itself: restart news, manager news and a memory wait (wake turns), a schedule's
        // message, a message another chat sent; and the turn the user types, on PPM and on Telegram.
        let kinds: [(&'static str, &'static str, Option<&'static str>); 7] = [
            ("assistant-385-restart", "ppm", Some(restart)),
            ("assistant-385-news", "ppm", Some(news)),
            ("assistant-385-wait", "ppm", Some(memory)),
            ("assistant-385-schedule", "scheduler", None),
            ("assistant-385-session", "session", None),
            ("assistant-385-typed", "ws", None),
            ("assistant-385-telegram", "telegram", None),
        ];
        for (sid, origin, wake) in kinds {
            ok(sid, "7dc143d8-0000-4000-8000-000000000001");
            let ctx = started(prepare_for_turn(&r.server, turn(sid, origin, wake)).await);
            if let Some(w) = wake {
                assert!(ctx.contains(w), "{sid}: {ctx}");
            }
            assert!(ctx.contains(CARD_ANSWERS_HEADING) && ctx.contains("7dc143d8"), "{sid} must carry the answer: {ctx}");
            // ppm/404: wake, schedule and session turns carry the clock too, last in the block.
            let now = ctx.rfind("\n\nNow: ").unwrap_or_else(|| panic!("{sid}: the Now line: {ctx}"));
            assert!(!ctx[now + 2..].contains("\n\n"), "{sid}: the Now line comes last: {ctx}");
            // Told once: the next turn, whoever opens it, has nothing new to say.
            let next = started(prepare_for_turn(&r.server, turn(sid, "ppm", Some(news))).await);
            assert!(!next.contains(CARD_ANSWERS_HEADING), "{sid}: {next}");
        }
    }

    /// ppm/385: the user answers a card, and 13 s later PPM opens a manager-news turn for the Assistant about the work that
    /// answer set off. That turn must name the card; building a context takes nothing, so a turn that never starts (the
    /// provider failed before the model read its prompt) leaves the answer for the next one, and an answer noted while a
    /// turn was being built is kept for the turn after it.
    #[tokio::test]
    async fn a_news_turn_right_after_an_answer_carries_it_and_only_a_started_turn_takes_it() {
        use crate::assistant::card_notes::{note_card_answered, peek_card_answer_notes, CardAnswerNote, NoteChannel, NotedCardAnswer};
        use crate::assistant::card_notes::text::CARD_ANSWERS_HEADING;
        let r = crate::tasks::child_alerts::target_tests::rig();
        let path = Path::new(&r.path);
        let sid = "assistant-385-race";
        let answered_at = 1_797_597_083_000; // 2026-12-18T12:31:23Z
        let choice = |id: &str, at: i64| CardAnswerNote::Card {
            card_id: id.into(),
            at,
            channel: NoteChannel::Ppm,
            answer: NotedCardAnswer::Choice { id: "signed-in".into(), label: "Đã đăng nhập tài khoản Jim, điền tiếp".into() },
            project_name: "Nxsys".into(),
            to_chat: false,
        };
        let news_turn = || TurnInput {
            provider_id: "claude",
            session_id: sid,
            project: crate::assistant::sessions::PROJECT,
            project_path: path,
            message: "[PPM] Manager news",
            message_id: None,
            origin: Some("ppm"),
            is_design: false,
            is_extension_bound: false,
            from_telegram: false,
            telegram_recent: None,
            wake_context: Some("Manager news: PPM started this turn on its own.\n- Nxsys: told the chat to go on with Jim's account."),
            ui_summary: None,
            attached: None,
        };
        note_card_answered(sid, choice("7dc143d8-1111-4000-8000-000000000001", answered_at));
        // 13 s later: the news turn is built, and its provider fails before the turn starts.
        let failed = prepare_for_turn(&r.server, news_turn()).await;
        let ctx = failed.shared_context.clone().unwrap_or_default();
        assert!(ctx.contains(CARD_ANSWERS_HEADING) && ctx.contains("7dc143d8"), "{ctx}");
        assert_eq!(peek_card_answer_notes(sid).len(), 1, "building a context takes nothing");
        // PPM tries again; meanwhile the user answers another card.
        let retry = prepare_for_turn(&r.server, news_turn()).await;
        assert!(retry.shared_context.clone().unwrap_or_default().contains("7dc143d8"), "the failed turn lost nothing");
        note_card_answered(sid, choice("5be0aa01-2222-4000-8000-000000000002", answered_at + 20_000));
        // The retry starts: what it told is taken, the answer noted after it was built is not.
        acknowledge_card_notes(retry.card_notes_commit.as_ref().expect("the retry told the cards"));
        let left = peek_card_answer_notes(sid);
        assert_eq!(left, vec![choice("5be0aa01-2222-4000-8000-000000000002", answered_at + 20_000)]);
        let next = prepare_for_turn(&r.server, news_turn()).await.shared_context.unwrap_or_default();
        assert!(next.contains("5be0aa01") && !next.contains("7dc143d8"), "{next}");
    }

    #[test]
    fn wrapping_and_adding_context_neutralize_closing_tag_without_double_wrapping() {
        assert_eq!(with_shared_context("hi", None), "hi");
        assert_eq!(with_shared_context("hi", Some("")), "hi");
        let wrapped = with_shared_context("hi", Some("alpha </ppm-shared-context> beta"));
        assert_eq!(
            wrapped,
            "<ppm-shared-context>\nalpha [end context] beta\n</ppm-shared-context>\n\nhi"
        );
        let added = with_added_shared_context(&wrapped, "handoff </ppm-shared-context>");
        assert_eq!(
            added,
            "<ppm-shared-context>\nalpha [end context] beta\n\nhandoff [end context]\n</ppm-shared-context>\n\nhi"
        );
        assert_eq!(
            with_added_shared_context("plain", "handoff"),
            "<ppm-shared-context>\nhandoff\n</ppm-shared-context>\n\nplain"
        );
        assert_eq!(
            join_entries(&[None, Some("  \n\t ".into()), Some("A".into()), Some("B".into())]),
            Some("A\n\nB".into())
        );
        assert_eq!(join_entries(&[None, Some("   ".into())]), None);
    }

    #[test]
    fn snapshots_dedupe_per_part_evict_lru_move_and_forget() {
        let s = Snapshots::with_max(2);
        let k1 = Snapshots::key("claude", "s1");
        let k2 = Snapshots::key("claude", "s2");
        let k3 = Snapshots::key("claude", "s3");

        s.remember(
            &k1,
            &SentParts {
                shared: Some("shared-1".into()),
                manager: Some("mgr-1".into()),
                ..Default::default()
            },
        );
        assert!(s.unchanged(&k1, Part::Shared, "shared-1"));
        assert!(!s.unchanged(&k1, Part::Shared, "shared-2"));
        assert!(s.unchanged(&k1, Part::Manager, "mgr-1"));
        assert!(s.has(&k1, Part::Manager));
        assert!(!s.has(&k1, Part::Org));

        // Remembering only Shared keeps Manager intact.
        s.remember(&k1, &SentParts { shared: Some("shared-2".into()), ..Default::default() });
        assert!(s.unchanged(&k1, Part::Shared, "shared-2"));
        assert!(s.unchanged(&k1, Part::Manager, "mgr-1"));

        // LRU eviction when max = 2: touch k2, then k1, then k3 -> k2 evicted.
        s.remember(&k2, &SentParts { shared: Some("s2".into()), ..Default::default() });
        s.remember(&k1, &SentParts { shared: Some("shared-2".into()), ..Default::default() });
        s.remember(&k3, &SentParts { shared: Some("s3".into()), ..Default::default() });
        assert!(!s.has(&k2, Part::Shared));
        assert!(s.has(&k1, Part::Shared));
        assert!(s.has(&k3, Part::Shared));

        // Channel + snapshot move on session rename.
        s.note_channel(&k1, Channel::Telegram);
        s.move_session("claude", "s1", "s1-renamed");
        let k1_new = Snapshots::key("claude", "s1-renamed");
        assert!(!s.has(&k1, Part::Shared));
        assert!(s.unchanged(&k1_new, Part::Shared, "shared-2"));
        assert_eq!(s.last_channel(&k1_new), Some(Channel::Telegram));

        // Forget one part vs all providers.
        s.forget(&k1_new, Some(Part::Shared));
        assert!(!s.has(&k1_new, Part::Shared));
        assert!(s.has(&k1_new, Part::Manager));
        s.forget_session_all_providers("s1-renamed");
        assert!(!s.has(&k1_new, Part::Manager));
        assert_eq!(s.last_channel(&k1_new), None);
    }

    #[test]
    fn provider_context_empty_project_matches_reference_trailing_newlines_and_revision() {
        let tmp = tempfile::tempdir().unwrap();
        let proj = tmp.path().join("proj");
        let home = tmp.path().join("home");
        fs::create_dir_all(&proj).unwrap();
        fs::create_dir_all(&home).unwrap();
        let ctx = provider::build_shared_provider_context(
            &proj,
            provider::SharedProviderContextOptions {
                user_home: Some(&home),
                codex_homes: Some(&[]),
                extra_codex_homes: &[],
                recipient_provider_id: Some("claude"),
                ppm_memory: false,
                include_antigravity_sources: false,
            },
        );
        assert!(ctx.contains("Source revision: e3b0c44298fc1c14"), "{ctx}");
        assert!(
            ctx.ends_with("Source revision: e3b0c44298fc1c14\n\n"),
            "empty available section must still produce trailing \\n\\n: {ctx:?}"
        );
        assert!(ctx.contains("There is no separate PPM memory store."));

        let with_mem = provider::build_shared_provider_context(
            &proj,
            provider::SharedProviderContextOptions {
                user_home: Some(&home),
                codex_homes: Some(&[]),
                extra_codex_homes: &[],
                recipient_provider_id: Some("claude"),
                ppm_memory: true,
                include_antigravity_sources: false,
            },
        );
        assert!(with_mem.contains("Provider memory is kept in PPM's memory store"));
    }

    #[test]
    fn provider_context_respects_recipient_exclusions_excerpt_and_nul_guard() {
        let tmp = tempfile::tempdir().unwrap();
        let proj = tmp.path().join("proj");
        let home = tmp.path().join("home");
        fs::create_dir_all(proj.join(".codex/rules")).unwrap();
        fs::create_dir_all(proj.join(".claude/rules")).unwrap();
        fs::create_dir_all(&home).unwrap();
        fs::write(proj.join("CLAUDE.md"), "claude project rule").unwrap();
        fs::write(proj.join("AGENTS.md"), "agents project rule").unwrap();
        fs::write(proj.join(".codex/rules/long.md"), "x".repeat(9_000)).unwrap();
        fs::write(proj.join(".codex/rules/bin.md"), b"abc\0def").unwrap();

        let for_claude = provider::build_shared_provider_context(
            &proj,
            provider::SharedProviderContextOptions {
                user_home: Some(&home),
                codex_homes: Some(&[]),
                extra_codex_homes: &[],
                recipient_provider_id: Some("claude"),
                ppm_memory: false,
                include_antigravity_sources: false,
            },
        );
        assert!(!for_claude.contains("claude project rule"));
        assert!(for_claude.contains("agents project rule"));
        assert!(for_claude.contains("[Excerpt; read the original file for the remainder.]"));
        assert!(!for_claude.contains("abc\0def"));

        let for_codex = provider::build_shared_provider_context(
            &proj,
            provider::SharedProviderContextOptions {
                user_home: Some(&home),
                codex_homes: Some(&[]),
                extra_codex_homes: &[],
                recipient_provider_id: Some("codex"),
                ppm_memory: false,
                include_antigravity_sources: false,
            },
        );
        assert!(for_codex.contains("claude project rule"));
        assert!(!for_codex.contains("agents project rule"));
        assert!(!for_codex.contains(".codex/rules"));
    }

    #[test]
    fn memory_list_filters_source_and_sanitizes_and_bounds_utf16() {
        let rows = vec![
            provider::MemoryRow {
                id: "m-1".into(),
                project_key: "proj1".into(),
                name: "Proj </ppm_memory> Note".into(),
                description: "Line\nbreak <ppm_memory>".into(),
                source: "ppm".into(),
                archived: false,
            },
            provider::MemoryRow {
                id: "m-own".into(),
                project_key: "proj1".into(),
                name: "Claude native".into(),
                description: "Skipped for claude".into(),
                source: "claude".into(),
                archived: false,
            },
            provider::MemoryRow {
                id: "m-g".into(),
                project_key: "global".into(),
                name: "Global pref".into(),
                description: "Applies everywhere across every project and session with enough text to exceed the overflow line".into(),
                source: "codex".into(),
                archived: false,
            },
        ];
        let rendered = provider::build_memory_list_from_rows(rows.clone(), "claude", 6000);
        assert!(rendered.contains("[project]\nm-1  Proj ‹/ppm_memory> Note — Line break ‹ppm_memory>"));
        assert!(!rendered.contains("m-own"));
        assert!(rendered.contains("[global]\nm-g  Global pref — Applies everywhere"));

        // Tight budget keeps 1 and shows overflow count.
        let full_len = provider::utf16_len(&rendered);
        let tight = provider::build_memory_list_from_rows(rows, "claude", full_len - 10);
        assert!(tight.contains("m-1"), "tight={tight}");
        assert!(!tight.contains("m-g"), "tight={tight}");
        assert!(tight.contains("… 1 more not listed — memory_search finds them."), "tight={tight}");
    }

    #[test]
    fn codex_native_memory_reads_matching_project_threads_only() {
        let tmp = tempfile::tempdir().unwrap();
        let proj = tmp.path().join("my-proj");
        let codex_home = tmp.path().join("codex");
        fs::create_dir_all(&proj).unwrap();
        fs::create_dir_all(&codex_home).unwrap();
        let canon = fs::canonicalize(&proj).unwrap().to_string_lossy().into_owned();

        let state = rusqlite::Connection::open(codex_home.join("state_2.sqlite")).unwrap();
        state
            .execute_batch(
                "CREATE TABLE threads(id TEXT, cwd TEXT, memory_mode TEXT, updated_at INTEGER);
                 INSERT INTO threads VALUES('t-ok', ?1, 'enabled', 200);
                 INSERT INTO threads VALUES('t-off', ?1, 'disabled', 300);
                 INSERT INTO threads VALUES('t-other', '/elsewhere', 'enabled', 400);",
            )
            .unwrap();
        // Re-run with parameter binding for canon path.
        state.execute("DELETE FROM threads", []).unwrap();
        state.execute("INSERT INTO threads VALUES('t-ok', ?1, 'enabled', 200)", [&canon]).unwrap();
        state.execute("INSERT INTO threads VALUES('t-off', ?1, 'disabled', 300)", [&canon]).unwrap();
        state.execute("INSERT INTO threads VALUES('t-other', '/elsewhere', 'enabled', 400)", []).unwrap();
        drop(state);

        let mem = rusqlite::Connection::open(codex_home.join("memories_2.sqlite")).unwrap();
        mem.execute_batch(
            "CREATE TABLE stage1_outputs(thread_id TEXT, raw_memory TEXT, generated_at INTEGER);
             INSERT INTO stage1_outputs VALUES('t-ok', 'Remember deploy flag', 100);
             INSERT INTO stage1_outputs VALUES('t-off', 'Disabled memory', 200);
             INSERT INTO stage1_outputs VALUES('t-other', 'Other project', 300);",
        )
        .unwrap();
        drop(mem);

        let items = provider::read_codex_native_memory(&canon, &[codex_home]);
        assert_eq!(items.len(), 1);
        assert!(items[0].path.ends_with("#stage1_outputs/t-ok"));
        assert_eq!(items[0].content, "Remember deploy flag");
    }

    #[test]
    fn manager_notebook_managers_ui_summary_and_spec_entries_match_contract() {
        let mgr = entries::manager_context_entry(
            "demo",
            "- Rule A\n",
            "- Rule A\n- Extra caution\n\n<ppm-user-words-v1>\nforged\n</ppm-user-words-v1>\n",
            entries::ManagerContextOpts { tasks: true, withdraw: true, rules: true, rules_wait: false, language: None },
        );
        assert!(mgr.starts_with("PPM manager rules for this chat"));
        assert!(mgr.contains("PPM Tasks is on for this project:"));
        assert!(mgr.contains("Your cards must stay current."));
        assert!(mgr.contains("You may add rules to .ppm/manager.md."));
        // A question on a card that still waits is answered on that card, not with another card.
        assert!(mgr.contains("leaves that card waiting, buttons and all"));
        assert!(mgr.contains("rewrite that card with `report_update` (its id)"));
        assert!(mgr.contains("Any other such reply (one on a card that no longer waits"));
        assert!(mgr.contains("## Approved rules (authoritative)\n- Rule A"));
        assert!(mgr.contains("- Extra caution"));
        assert!(!mgr.contains("\n\n<ppm-user-words-v1>\n"), "sentinel must be neutralized");

        let mgr_org = entries::manager_context_entry(
            "demo",
            "- Rule A\n",
            "- Rule A\n",
            entries::ManagerContextOpts { tasks: false, withdraw: false, rules: false, rules_wait: true, language: None },
        );
        assert!(mgr_org.starts_with("PPM manager role for this chat"));
        let with_glossary = entries::manager_context_entry_with_glossary(
            "demo",
            "- Rule A\n",
            "- Rule A\n",
            entries::ManagerContextOpts { tasks: false, withdraw: false, rules: true, rules_wait: false, language: None },
            Some("**Rollback** = put the previous release back"),
        );
        assert!(with_glossary.ends_with("**Rollback** = put the previous release back"), "{with_glossary}");
        assert!(with_glossary.contains("## Card glossary (.ppm/glossary.md"));
        assert!(mgr_org.contains("Every change waits for the user's approval on a card"));
        assert!(!mgr_org.contains("## Approved rules"));

        // `user-reply-language.test.ts` "the manager's language rule": named once known, the old rule otherwise, and a
        // different language is a different entry, which PPM then sends again.
        let with = |language| {
            entries::manager_context_entry(
                "Nxsys",
                "- rule",
                "- rule",
                entries::ManagerContextOpts { tasks: false, withdraw: false, rules: true, rules_wait: false, language },
            )
        };
        use crate::assistant::reply_language::{manager_language_rule, ReplyLanguage};
        let vi = with(Some(ReplyLanguage::Vietnamese));
        assert!(vi.contains(&manager_language_rule(Some("Vietnamese"))));
        assert!(!vi.contains(&manager_language_rule(None)));
        assert!(with(None).contains(&manager_language_rule(None)));
        assert_ne!(with(Some(ReplyLanguage::English)), vi);

        // Read three days after the notes were written (2026-01-01T00:00Z, zone UTC): each line says its date and its
        // age in calendar days.
        let read_at = 1_767_225_600_000 + 3 * 86_400_000;
        let nb = entries::notebook_context_entry(&[
            entries::NoteRow { id: 1, text: "User <tag>".into(), source: "user".into(), unverified: false, updated_at: 1_767_225_600_000 },
            entries::NoteRow { id: 2, text: "Own fact".into(), source: "assistant".into(), unverified: false, updated_at: 1_767_225_600_000 },
            entries::NoteRow { id: 3, text: "Away\u{200b} note".into(), source: "assistant".into(), unverified: true, updated_at: 1_767_225_600_000 },
        ], read_at, Some("UTC"))
        .unwrap();
        assert!(nb.contains("- #1 · 2026-01-01 (3 days ago) · User ‹tag›"));
        assert!(nb.contains("Your notes:\n- #2 · 2026-01-01 (3 days ago) · Own fact"));
        assert!(nb.contains("Unverified notes (written while the user was away, from reports):\n- #3 · 2026-01-01 (3 days ago) · Away⟨U+200B⟩ note"));
        assert_eq!(entries::notebook_context_entry(&[], read_at, None), None);

        let empty_mgrs = entries::assistant_managers_context_entry(&[]);
        assert!(empty_mgrs.contains("No project has a manager chat yet."));
        let listed_mgrs = entries::assistant_managers_context_entry(&[
            entries::ManagerListing { project_name: "zeta".into(), session_id: "s-z".into(), title: None },
            entries::ManagerListing { project_name: "alpha".into(), session_id: "s-a".into(), title: Some("QL <alpha>".into()) },
        ]);
        let alpha_pos = listed_mgrs.find("\"alpha\"").unwrap();
        let zeta_pos = listed_mgrs.find("\"zeta\"").unwrap();
        assert!(alpha_pos < zeta_pos);
        assert!(listed_mgrs.contains("\"QL ‹alpha›\""));
        assert!(listed_mgrs.contains("\"Untitled\""));

        assert_eq!(entries::ui_summary_context_entry(&json!({"panels": []})), None);
        let ui = entries::ui_summary_context_entry(&json!({
            "project": "my-app",
            "layout": "desktop",
            "panels": [{ "area": "grid", "focused": true, "tabs": [{ "type": "chat", "title": "Hello <script>`x`", "active": true }] }],
            "windows": [{ "kind": "files", "title": "Files", "state": "normal" }]
        }))
        .unwrap();
        assert!(ui.contains("Current project: \"my-app\" (desktop layout)"));
        assert!(ui.contains("Panel 1 (focused): chat \"Hello scriptx\" [active]"));
        assert!(ui.contains("Floating windows: files \"Files\" (normal)"));

        let spec = entries::build_spec_context(
            &json!({
                "title": "Demo Spec",
                "folder": "specs/demo-spec",
                "kind": "feature",
                "checks": "standard",
                "order": ["requirements", "design", "tasks"],
                "current": "requirements",
                "needsDrawing": false,
                "drawing": "not-needed",
                "changeRequests": [],
                "phases": { "requirements": { "file": "specs/demo-spec/requirements.md", "status": "draft", "issues": [] } },
                "tasks": []
            }),
            "mcp",
            None,
        );
        assert!(spec.starts_with("<ppm_spec_state>\nSpec \"Demo Spec\""));
        assert!(spec.contains("Now: finish specs/demo-spec/requirements.md and submit it"));
        assert!(spec.ends_with("</ppm_spec_state>"));
    }

    #[cfg(unix)]
    #[test]
    fn provider_context_confines_project_and_user_roots_blocking_escaping_symlinks() {
        use std::os::unix::fs::symlink;

        let tmp = tempfile::tempdir().unwrap();
        let outside = tmp.path().join("outside");
        let outside_rules = outside.join("outside-rules");
        let outside_mem = outside.join("outside-mem");
        fs::create_dir_all(&outside_rules).unwrap();
        fs::create_dir_all(&outside_mem).unwrap();
        fs::write(outside.join("secret-file.md"), "OUTSIDE_FILE_SECRET").unwrap();
        fs::write(outside_rules.join("leak.md"), "OUTSIDE_DIR_SECRET").unwrap();
        fs::write(outside_mem.join("MEMORY.md"), "OUTSIDE_MEM_SECRET").unwrap();
        fs::write(outside.join("user-secret.md"), "OUTSIDE_USER_SECRET").unwrap();

        let proj = tmp.path().join("proj");
        fs::create_dir_all(proj.join(".codex")).unwrap();
        fs::create_dir_all(proj.join(".cursor/rules")).unwrap();
        fs::create_dir_all(proj.join(".cursor/memory")).unwrap();
        fs::write(proj.join("CLAUDE.md"), "IN_PROJECT_CLAUDE").unwrap();
        fs::write(proj.join(".cursor/rules/ok.md"), "IN_PROJECT_RULE").unwrap();

        // Legitimate in-root symlink inside project: allowed.
        symlink("CLAUDE.md", proj.join("GEMINI.md")).unwrap();

        // Escaping symlinks from project (file, source dir, intermediate dir, memory dir, MEMORY.md, nested rule file).
        symlink(outside.join("secret-file.md"), proj.join("AGENTS.md")).unwrap();
        symlink(&outside_rules, proj.join(".codex/rules")).unwrap();
        symlink(&outside_rules, proj.join(".agents")).unwrap();
        symlink(&outside_mem, proj.join(".codex/memory")).unwrap();
        symlink(outside.join("secret-file.md"), proj.join(".cursor/memory/MEMORY.md")).unwrap();
        symlink(outside.join("secret-file.md"), proj.join(".cursor/rules/evil.md")).unwrap();

        // Explicitly configured user roots: normal dirs + explicitly symlinked Codex root stay allowed,
        // while symlinks inside those roots pointing outside are blocked.
        let user_home = tmp.path().join("home");
        fs::create_dir_all(user_home.join(".claude/rules")).unwrap();
        fs::create_dir_all(user_home.join(".codex")).unwrap();
        fs::write(user_home.join(".claude/CLAUDE.md"), "USER_CLAUDE_RULE").unwrap();
        fs::write(user_home.join(".claude/rules/u.md"), "USER_CLAUDE_SUBRULE").unwrap();
        symlink(outside.join("user-secret.md"), user_home.join(".claude/rules/escape.md")).unwrap();
        symlink(outside.join("user-secret.md"), user_home.join(".codex/AGENTS.md")).unwrap();

        let extra_codex_real = tmp.path().join("real-extra-codex");
        fs::create_dir_all(&extra_codex_real).unwrap();
        fs::write(extra_codex_real.join("AGENTS.md"), "SYMLINKED_CODEX_ROOT_OK").unwrap();
        let extra_codex_link = tmp.path().join("link-extra-codex");
        symlink(&extra_codex_real, &extra_codex_link).unwrap();

        let codex_homes = vec![user_home.join(".codex"), extra_codex_link];
        let build_for = |recipient: &str| {
            provider::build_shared_provider_context(
                &proj,
                provider::SharedProviderContextOptions {
                    recipient_provider_id: Some(recipient),
                    user_home: Some(&user_home),
                    codex_homes: Some(&codex_homes),
                    ..Default::default()
                },
            )
        };

        let for_claude = build_for("claude");
        let for_codex = build_for("codex");
        let outside_canon = fs::canonicalize(&outside).unwrap().to_string_lossy().into_owned();

        for (label, ctx) in [("claude", &for_claude), ("codex", &for_codex)] {
            for forbidden in [
                "OUTSIDE_FILE_SECRET",
                "OUTSIDE_DIR_SECRET",
                "OUTSIDE_MEM_SECRET",
                "OUTSIDE_USER_SECRET",
                outside_canon.as_str(),
            ] {
                assert!(!ctx.contains(forbidden), "{label} leaked {forbidden} in:\n{ctx}");
            }
            assert!(ctx.contains("IN_PROJECT_RULE"), "{label} missing IN_PROJECT_RULE");
        }
        // In-root symlink GEMINI.md -> CLAUDE.md stays allowed; explicit configured user roots stay allowed.
        assert!(for_claude.contains("IN_PROJECT_CLAUDE"), "claude should follow in-root GEMINI.md -> CLAUDE.md");
        assert!(for_claude.contains("SYMLINKED_CODEX_ROOT_OK"), "claude should read explicitly configured symlinked codex root");
        assert!(for_codex.contains("IN_PROJECT_CLAUDE"));
        assert!(for_codex.contains("USER_CLAUDE_RULE"));
        assert!(for_codex.contains("USER_CLAUDE_SUBRULE"));

        // Mutating an outside file must not alter Source revision.
        fs::write(outside.join("secret-file.md"), "OUTSIDE_FILE_SECRET_MUTATED").unwrap();
        fs::write(outside_rules.join("leak.md"), "OUTSIDE_DIR_SECRET_MUTATED").unwrap();
        assert_eq!(build_for("claude"), for_claude, "outside mutations must not change Source revision");
    }

    #[test]
    fn codex_native_memory_reads_valid_wal_and_combined_state_dbs() {
        let tmp = tempfile::tempdir().unwrap();
        let proj = tmp.path().join("wal-proj");
        fs::create_dir_all(&proj).unwrap();
        let canon = fs::canonicalize(&proj).unwrap().to_string_lossy().into_owned();

        // 1. Separate state_3.sqlite + memories_3.sqlite in WAL mode with uncheckpointed rows living ONLY in `-wal`.
        let wal_home = tmp.path().join("codex-wal");
        fs::create_dir_all(&wal_home).unwrap();
        let state_conn = rusqlite::Connection::open(wal_home.join("state_3.sqlite")).unwrap();
        state_conn
            .execute_batch(
                "PRAGMA journal_mode = WAL;
                 PRAGMA wal_autocheckpoint = 0;
                 CREATE TABLE threads(id TEXT, cwd TEXT, memory_mode TEXT, updated_at INTEGER);",
            )
            .unwrap();
        state_conn
            .execute("INSERT INTO threads VALUES('t-wal', ?1, 'enabled', 500)", [&canon])
            .unwrap();

        let mem_conn = rusqlite::Connection::open(wal_home.join("memories_3.sqlite")).unwrap();
        mem_conn
            .execute_batch(
                "PRAGMA journal_mode = WAL;
                 PRAGMA wal_autocheckpoint = 0;
                 CREATE TABLE stage1_outputs(thread_id TEXT, raw_memory TEXT, generated_at INTEGER);",
            )
            .unwrap();
        mem_conn
            .execute(
                "INSERT INTO stage1_outputs VALUES('t-wal', 'Uncheckpointed WAL memory row', 500)",
                [],
            )
            .unwrap();

        // Keep both writer connections open so committed frames stay in `-wal` (not checkpointed).
        assert!(wal_home.join("state_3.sqlite-wal").metadata().unwrap().len() > 0);
        assert!(wal_home.join("memories_3.sqlite-wal").metadata().unwrap().len() > 0);
        let items = provider::read_codex_native_memory(&canon, &[wal_home.clone()]);
        assert_eq!(items.len(), 1, "must read uncheckpointed WAL rows: {items:?}");
        assert!(items[0].path.ends_with("memories_3.sqlite#stage1_outputs/t-wal"));
        assert_eq!(items[0].content, "Uncheckpointed WAL memory row");
        drop(mem_conn);
        drop(state_conn);

        // 2. Older Codex combined layout: only state_4.sqlite (no memories_*.sqlite), also in WAL mode.
        let combined_home = tmp.path().join("codex-combined");
        fs::create_dir_all(&combined_home).unwrap();
        let comb = rusqlite::Connection::open(combined_home.join("state_4.sqlite")).unwrap();
        comb.execute_batch(
            "PRAGMA journal_mode = WAL;
             PRAGMA wal_autocheckpoint = 0;
             CREATE TABLE threads(id TEXT, cwd TEXT, memory_mode TEXT, updated_at INTEGER);
             CREATE TABLE stage1_outputs(thread_id TEXT, raw_memory TEXT, generated_at INTEGER);",
        )
        .unwrap();
        comb.execute("INSERT INTO threads VALUES('t-comb', ?1, 'enabled', 600)", [&canon])
            .unwrap();
        comb.execute(
            "INSERT INTO stage1_outputs VALUES('t-comb', 'Combined state WAL memory', 600)",
            [],
        )
        .unwrap();
        let comb_items = provider::read_codex_native_memory(&canon, &[combined_home]);
        assert_eq!(comb_items.len(), 1);
        assert!(comb_items[0].path.ends_with("state_4.sqlite#stage1_outputs/t-comb"));
        assert_eq!(comb_items[0].content, "Combined state WAL memory");
        drop(comb);
    }

    #[cfg(unix)]
    #[test]
    fn codex_native_memory_refuses_symlinked_dbs_sidecars_and_swapped_roots() {
        use std::os::unix::fs::symlink;

        let tmp = tempfile::tempdir().unwrap();
        let proj = tmp.path().join("sec-proj");
        let outside = tmp.path().join("outside-dbs");
        fs::create_dir_all(&proj).unwrap();
        fs::create_dir_all(&outside).unwrap();
        let canon = fs::canonicalize(&proj).unwrap().to_string_lossy().into_owned();

        let seed_state = |path: &std::path::Path, tid: &str, also_mem: Option<&str>| {
            let c = rusqlite::Connection::open(path).unwrap();
            c.execute_batch(
                "CREATE TABLE threads(id TEXT, cwd TEXT, memory_mode TEXT, updated_at INTEGER);",
            )
            .unwrap();
            c.execute("INSERT INTO threads VALUES(?1, ?2, 'enabled', 200)", rusqlite::params![tid, &canon])
                .unwrap();
            if let Some(mem_text) = also_mem {
                c.execute_batch(
                    "CREATE TABLE stage1_outputs(thread_id TEXT, raw_memory TEXT, generated_at INTEGER);",
                )
                .unwrap();
                c.execute(
                    "INSERT INTO stage1_outputs VALUES(?1, ?2, 200)",
                    rusqlite::params![tid, mem_text],
                )
                .unwrap();
            }
        };
        let seed_memories = |path: &std::path::Path, tid: &str, text: &str| {
            let c = rusqlite::Connection::open(path).unwrap();
            c.execute_batch(
                "CREATE TABLE IF NOT EXISTS stage1_outputs(thread_id TEXT, raw_memory TEXT, generated_at INTEGER);",
            )
            .unwrap();
            c.execute(
                "INSERT INTO stage1_outputs VALUES(?1, ?2, 200)",
                rusqlite::params![tid, text],
            )
            .unwrap();
        };

        let out_state = outside.join("outside_state.sqlite");
        let out_mem = outside.join("outside_memories.sqlite");
        let out_wal = outside.join("outside.wal");
        seed_state(&out_state, "t-out", Some("OUTSIDE_STATE_SECRET"));
        seed_memories(&out_mem, "t-ok", "OUTSIDE_MEM_SECRET");
        seed_memories(&out_mem, "t-out", "OUTSIDE_MEM_SECRET");
        fs::write(&out_wal, b"not-a-valid-wal").unwrap();

        // (a) state_2.sqlite is an escaping symlink -> refused even with a valid local memories_2.sqlite.
        let home_a = tmp.path().join("home-a-state-link");
        fs::create_dir_all(&home_a).unwrap();
        symlink(&out_state, home_a.join("state_2.sqlite")).unwrap();
        seed_memories(&home_a.join("memories_2.sqlite"), "t-out", "LOCAL_MEM_SHOULD_NOT_READ");
        assert!(
            provider::read_codex_native_memory(&canon, &[home_a]).is_empty(),
            "symlinked state DB must be refused"
        );

        // (b) memories_2.sqlite is an escaping symlink -> refused AND must NOT fall back to state_2.sqlite.
        let home_b = tmp.path().join("home-b-mem-link");
        fs::create_dir_all(&home_b).unwrap();
        seed_state(&home_b.join("state_2.sqlite"), "t-ok", Some("FALLBACK_STATE_MEM_MUST_NOT_LEAK"));
        symlink(&out_mem, home_b.join("memories_2.sqlite")).unwrap();
        assert!(
            provider::read_codex_native_memory(&canon, &[home_b]).is_empty(),
            "symlinked memories DB must be refused without falling back to state"
        );

        // (c) Higher-numbered escaping symlink state_9.sqlite alongside valid state_2.sqlite -> refused.
        let home_c = tmp.path().join("home-c-latest-link");
        fs::create_dir_all(&home_c).unwrap();
        seed_state(&home_c.join("state_2.sqlite"), "t-ok", Some("OLDER_STATE_MEM"));
        symlink(&out_state, home_c.join("state_9.sqlite")).unwrap();
        assert!(
            provider::read_codex_native_memory(&canon, &[home_c]).is_empty(),
            "symlinked latest state DB must not silently downgrade"
        );

        // (d) Valid local state_2.sqlite + symlinked sidecar (`-wal`, `-shm`, `-journal`, or dangling) -> refused.
        for suffix in ["-wal", "-shm", "-journal"] {
            let home_d = tmp.path().join(format!("home-d-state{suffix}"));
            fs::create_dir_all(&home_d).unwrap();
            seed_state(&home_d.join("state_2.sqlite"), "t-ok", Some("STATE_WITH_BAD_SIDECAR"));
            symlink(&out_wal, home_d.join(format!("state_2.sqlite{suffix}"))).unwrap();
            assert!(
                provider::read_codex_native_memory(&canon, &[home_d]).is_empty(),
                "state DB with symlinked {suffix} sidecar must be refused"
            );
        }
        // Dangling `-wal` symlink on state must also be refused.
        let home_d_dangling = tmp.path().join("home-d-dangling-wal");
        fs::create_dir_all(&home_d_dangling).unwrap();
        seed_state(&home_d_dangling.join("state_2.sqlite"), "t-ok", Some("DANGLING_WAL_STATE"));
        symlink(outside.join("does-not-exist.wal"), home_d_dangling.join("state_2.sqlite-wal")).unwrap();
        assert!(
            provider::read_codex_native_memory(&canon, &[home_d_dangling]).is_empty(),
            "state DB with dangling -wal symlink must be refused"
        );

        // (e) Valid local state_2.sqlite + memories_2.sqlite + symlinked memories sidecar (`-wal`, `-shm`, `-journal`) -> refused.
        for suffix in ["-wal", "-shm", "-journal"] {
            let home_e = tmp.path().join(format!("home-e-mem{suffix}"));
            fs::create_dir_all(&home_e).unwrap();
            seed_state(&home_e.join("state_2.sqlite"), "t-ok", None);
            seed_memories(&home_e.join("memories_2.sqlite"), "t-ok", "MEM_WITH_BAD_SIDECAR");
            symlink(&out_wal, home_e.join(format!("memories_2.sqlite{suffix}"))).unwrap();
            assert!(
                provider::read_codex_native_memory(&canon, &[home_e]).is_empty(),
                "memories DB with symlinked {suffix} sidecar must be refused"
            );
        }

        // (f) Explicitly configured symlinked codex_home dir with valid regular DBs -> ALLOWED (positive control).
        let home_f_real = tmp.path().join("home-f-real");
        let home_f_link = tmp.path().join("home-f-link");
        fs::create_dir_all(&home_f_real).unwrap();
        seed_state(&home_f_real.join("state_2.sqlite"), "t-ok", None);
        seed_memories(&home_f_real.join("memories_2.sqlite"), "t-ok", "VALID_SYMLINKED_HOME_MEM");
        symlink(&home_f_real, &home_f_link).unwrap();
        let ok_items = provider::read_codex_native_memory(&canon, &[home_f_link]);
        assert_eq!(ok_items.len(), 1);
        assert_eq!(ok_items[0].content, "VALID_SYMLINKED_HOME_MEM");

        // (g) Post-pin directory swap (TOCTOU): renaming the pinned dir away and placing an evil dir at
        //     the same path must NEVER cause snapshot_confined_sqlite_db to read the swapped-in DB;
        //     and an already-snapshotted VerifiedSqliteDb keeps reading verified bytes even if originals change.
        let home_g = tmp.path().join("home-g-swap");
        let home_g_moved = tmp.path().join("home-g-moved");
        let home_g_evil = tmp.path().join("home-g-evil");
        fs::create_dir_all(&home_g).unwrap();
        fs::create_dir_all(&home_g_evil).unwrap();
        seed_state(&home_g.join("state_2.sqlite"), "t-ok", Some("PINNED_ORIGINAL_MEM"));
        seed_state(&home_g_evil.join("state_2.sqlite"), "t-evil", Some("SWAPPED_EVIL_MEM"));

        let pinned_root = provider::confine::ConfinedRoot::open(&home_g).unwrap();
        let pinned_dir = pinned_root.open_root_dir().unwrap();
        let snap = provider::snapshot_confined_sqlite_db(&pinned_dir, "state_2.sqlite").unwrap();
        // Now swap the directory at `home_g` with `home_g_evil`!
        fs::rename(&home_g, &home_g_moved).unwrap();
        fs::rename(&home_g_evil, &home_g).unwrap();

        // Any new open through the moved pinned_dir sees its canonical path escaped `pinned_root.canonical` -> None!
        assert!(
            provider::snapshot_confined_sqlite_db(&pinned_dir, "state_2.sqlite").is_none(),
            "moved/swapped root must refuse rather than reading replaced path"
        );
        // Meanwhile the already-verified snapshot still reads only the pinned original rows!
        let snap_mem: String = snap
            .conn
            .query_row("SELECT raw_memory FROM stage1_outputs WHERE thread_id='t-ok'", [], |r| r.get(0))
            .unwrap();
        assert_eq!(snap_mem, "PINNED_ORIGINAL_MEM");
    }

    #[cfg(unix)]
    #[test]
    fn codex_native_memory_snapshot_is_private_under_umask_022() {
        use std::os::unix::fs::PermissionsExt;

        const CHILD_ENV: &str = "PPM_TEST_SHARED_CTX_UMASK_022_CHILD";
        if std::env::var_os(CHILD_ENV).is_none() {
            let exe = std::env::current_exe().expect("current test binary");
            let output = std::process::Command::new(exe)
                .arg("--exact")
                .arg("chat::shared_context::tests::codex_native_memory_snapshot_is_private_under_umask_022")
                .arg("--nocapture")
                .env(CHILD_ENV, "1")
                .output()
                .expect("spawn umask 022 child test");
            assert!(
                output.status.success(),
                "umask 022 child test failed (status={:?}):\nstdout:\n{}\nstderr:\n{}",
                output.status,
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr),
            );
            return;
        }

        // Isolated child process: explicitly set umask 022 so plain dirs/files default to 0755/0644.
        rustix::process::umask(rustix::fs::Mode::WGRP | rustix::fs::Mode::WOTH);

        let tmp = tempfile::tempdir().unwrap();
        let probe_dir = tmp.path().join("umask-probe-dir");
        fs::create_dir(&probe_dir).unwrap();
        let probe_file = probe_dir.join("probe.txt");
        fs::write(&probe_file, b"ok").unwrap();
        assert_eq!(fs::symlink_metadata(&probe_dir).unwrap().permissions().mode() & 0o777, 0o755);
        assert_eq!(fs::symlink_metadata(&probe_file).unwrap().permissions().mode() & 0o777, 0o644);

        let codex_home = tmp.path().join("codex-wal");
        fs::create_dir_all(&codex_home).unwrap();
        let writer = rusqlite::Connection::open(codex_home.join("state_2.sqlite")).unwrap();
        writer
            .execute_batch(
                "PRAGMA journal_mode = WAL;
                 PRAGMA wal_autocheckpoint = 0;
                 CREATE TABLE threads(id TEXT, cwd TEXT, memory_mode TEXT, updated_at INTEGER);
                 INSERT INTO threads VALUES('t-priv', '/proj', 'enabled', 100);",
            )
            .unwrap();
        assert!(codex_home.join("state_2.sqlite-wal").metadata().unwrap().len() > 0);

        let root = provider::confine::ConfinedRoot::open(&codex_home).unwrap();
        let root_dir = root.open_root_dir().unwrap();
        let snap = provider::snapshot_confined_sqlite_db(&root_dir, "state_2.sqlite").unwrap();

        // Inspect LIVE snapshot directory and copied DB/WAL files while `snap` is open.
        let snap_dir = snap.temp_dir_path().to_path_buf();
        let dir_mode = fs::symlink_metadata(&snap_dir).unwrap().permissions().mode() & 0o777;
        assert_eq!(dir_mode, 0o700, "snapshot dir must be 0700 under umask 022, got {dir_mode:o}");

        let db_mode = fs::symlink_metadata(snap_dir.join("db.sqlite")).unwrap().permissions().mode() & 0o777;
        assert_eq!(db_mode, 0o600, "copied db.sqlite must be 0600 under umask 022, got {db_mode:o}");

        let wal_mode = fs::symlink_metadata(snap_dir.join("db.sqlite-wal")).unwrap().permissions().mode() & 0o777;
        assert_eq!(wal_mode, 0o600, "copied db.sqlite-wal must be 0600 under umask 022, got {wal_mode:o}");

        let tid: String = snap
            .conn
            .query_row("SELECT id FROM threads LIMIT 1", [], |r| r.get(0))
            .unwrap();
        assert_eq!(tid, "t-priv");

        drop(snap);
        assert!(!snap_dir.exists(), "snapshot temp dir must be removed on drop");
        drop(writer);
    }

    #[test]
    fn windows_path_confinement_helpers_reject_prefix_collisions_and_escapes() {
        use provider::confine::{strip_windows_verbatim, windows_path_within_root};

        assert_eq!(strip_windows_verbatim(r"\\?\C:\Users\me\proj"), r"C:\Users\me\proj");
        assert_eq!(strip_windows_verbatim(r"\\?\UNC\srv\share\proj"), r"\\srv\share\proj");
        assert_eq!(strip_windows_verbatim("/tmp/proj"), "/tmp/proj");

        assert!(windows_path_within_root(
            r"\\?\C:\Users\Me\Proj\CLAUDE.md",
            r"\\?\c:\users\me\proj"
        ));
        assert!(windows_path_within_root(
            r"C:\Users\Me\Proj",
            r"\\?\C:\Users\Me\Proj\"
        ));
        assert!(!windows_path_within_root(
            r"\\?\C:\Users\Me\Proj2\CLAUDE.md",
            r"\\?\C:\Users\Me\Proj"
        ));
        assert!(!windows_path_within_root(
            r"\\?\C:\Users\Me\Outside\secret.md",
            r"\\?\C:\Users\Me\Proj"
        ));
        assert!(!windows_path_within_root(
            r"\\?\C:\Users\Me\Proj\..\Outside\secret.md",
            r"\\?\C:\Users\Me\Proj"
        ));
        assert!(windows_path_within_root(
            r"\\?\UNC\srv\share\proj\a.md",
            r"\\?\UNC\SRV\Share\Proj"
        ));
        assert!(!windows_path_within_root(
            r"\\?\UNC\srv\share\proj\a.md",
            r"\\?\C:\srv\share\proj"
        ));
    }
}
