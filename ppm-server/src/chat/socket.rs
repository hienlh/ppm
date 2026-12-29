//! Live chats: one `Handle` per open chat, its turn loop, and the sockets attached to it.
//!
//! Lock order, the same for the whole crate, outermost first:
//! 0. the card follow-up trackers: `assistant::card_followup_tracker`'s state, then `task_words_followup`'s followed list.
//!    They are only entered from lifecycle listener tasks and from async sends, never under a lock below, so they may read
//!    the chats (canonical id, turn id, idle) while held;
//! 1. a chat handle's `state`, then its `preview` or `cards` (never those two together);
//! 2. the Assistant wake queue's state (`assistant::wake`);
//! 3. the chats map (`Chats.0`), then the `TurnDeleteGate`'s inner lock.
//!
//! A lock is only taken while holding locks above it. Two rules follow. The map is never held while a handle's lock is
//! taken: copy the handles out (`Chats::entries`) and drop the map first, or re-check a snapshot under the map
//! (`Chats::stable_entries`) when the map must stay held for what comes next. And nothing that reads the wake queue or the
//! chats (`canon`, `reporting`, `done_suppressed`, a `Chats` lookup) runs under a chat's state or the wake queue's state where it
//! can be looked up before or after: `emit` samples the done suppressors before it takes the chat's state.
use crate::{accounts::CliLogin, api, claude::Connection, Server};
use axum::{
    extract::{
        ws::{Message, WebSocket, WebSocketUpgrade},
        Path, Query, State,
    },
    http::StatusCode,
    response::{IntoResponse, Response},
};
use serde_json::{json, Value};
use std::{
    collections::HashMap,
    io,
    path::PathBuf,
    sync::{Arc, Mutex},
};
use tokio::sync::{broadcast, mpsc};
use super::approval_queue::{Cards, ClaimOutcome, Closing, DeclineGuard, DispatchGuard, PersistWriter, ResolvedCard};

const PPM_APPROVAL_SUPERSEDED: &str = "The user sent a message instead of approving, so nothing ran.";
const SUPERSEDED_PROVIDER_REASON: &str = "The user sent another message instead of answering; not run.";
/// What `taken` holds after a turn the actor opens without a message (prefix + a fresh uuid): never a message id, since
/// every id an internal reader sends is a bare uuid, so no reader takes that turn for its own.
pub(crate) const TAKEN_WITHOUT_MESSAGE: &str = "turn-without-message:";

async fn load_assistant_policy_inputs(
    server: &Server,
) -> io::Result<(crate::assistant::shell_decision::PolicySwitches, Vec<PathBuf>)> {
    api::db(server.clone(), |db| {
        let cfg = crate::assistant::settings::current(db)?;
        let switches = crate::assistant::shell_decision::PolicySwitches::from_settings(&cfg);
        let mut stmt = db.prepare("SELECT path FROM projects")?;
        let roots = stmt
            .query_map([], |r| r.get::<_, String>(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?
            .into_iter()
            .map(PathBuf::from)
            .collect();
        Ok((switches, roots))
    })
    .await
    .map_err(|e| io::Error::other(e.1))
}

fn record_assistant_auto_allow(
    server: &Server,
    session_id: &str,
    turn_id: Option<&str>,
    origin: &str,
    provider_id: &str,
    tool: &str,
    via: &str,
    reason: &str,
    tool_use_id: Option<&str>,
) {
    let mut payload = json!({
        "type": "assistant_auto_allowed",
        "tool": tool,
        "via": via,
        "reason": reason,
    });
    if let Some(uid) = tool_use_id.filter(|s| !s.is_empty()) {
        payload["toolUseId"] = json!(uid);
    }
    crate::session_trace::record_server_event(
        server,
        session_id,
        turn_id,
        "server",
        origin,
        Some(provider_id),
        "assistant_auto_allowed",
        &payload,
    );
}

async fn decide_assistant_claude(
    server: &Server,
    session_id: &str,
    turn_id: &str,
    origin: crate::assistant::full_mode::TurnOrigin,
    session_cwd: &std::path::Path,
    tool_name: &str,
    input: &Value,
    hook_cwd: Option<&str>,
    tool_use_id: Option<&str>,
) -> io::Result<crate::assistant::shell_decision::AssistantDecision> {
    use crate::assistant::{
        private_paths::Places,
        shell_decision::{assistant_claude_decision, AssistantDecision},
        tool_policy::PolicyContext,
    };
    let (switches, project_roots) = load_assistant_policy_inputs(server).await?;
    let cwd = hook_cwd
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| session_cwd.to_owned());
    // Files the user sent this session from Telegram, readable unasked; read per call.
    let canonical = server.chats.assistant_canonical(session_id);
    let ctx = PolicyContext { granted_files: server.sent_file_grants.for_sessions(&[session_id, &canonical]),
        cwd: Some(cwd),
        project_roots,
        places: Places::live_for_cli(&server.home, true),
        install_root: crate::assistant::tool_policy::InstallRoot::Discover,
        platform: None,
    };
    // Off the async threads: a PowerShell command waits on PowerShell's own parser (up to ~1.5 s).
    let decision = {
        let (tool, input, user_started) = (tool_name.to_owned(), input.clone(), origin.is_user());
        tokio::task::spawn_blocking(move || assistant_claude_decision(&tool, &input, &ctx, switches, user_started))
            .await
            .unwrap_or_else(|e| AssistantDecision::Ask(format!("the read-only check failed: {e}")))
    };
    match &decision {
        AssistantDecision::AllowReadonly(reason) => {
            record_assistant_auto_allow(
                server,
                session_id,
                Some(turn_id),
                origin.channel(),
                "claude",
                tool_name,
                "readonly",
                reason,
                tool_use_id,
            );
        }
        AssistantDecision::AllowActOnOwn(reason) => {
            record_assistant_auto_allow(
                server,
                session_id,
                Some(turn_id),
                origin.channel(),
                "claude",
                tool_name,
                "act_on_own",
                reason,
                tool_use_id,
            );
        }
        AssistantDecision::AllowPolicy | AssistantDecision::Ask(_) => {}
    }
    Ok(decision)
}

const DELETE_IN_PROGRESS: u8 = 0;
const DELETE_COMMITTED: u8 = 1;
const DELETE_ABORTED: u8 = 2;

struct DeleteSlot {
    status: std::sync::atomic::AtomicU8,
}

impl DeleteSlot {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            status: std::sync::atomic::AtomicU8::new(DELETE_IN_PROGRESS),
        })
    }
    fn status(&self) -> u8 {
        self.status.load(std::sync::atomic::Ordering::Acquire)
    }
    fn finish(&self, committed: bool) {
        self.status.store(
            if committed {
                DELETE_COMMITTED
            } else {
                DELETE_ABORTED
            },
            std::sync::atomic::Ordering::Release,
        );
    }
}

#[derive(Default)]
struct GateInner {
    /// Sessions currently inside an Assistant `chat_delete` critical section.
    /// Any turn trying to start on a listed id blocks until the delete finishes.
    deleting: HashMap<String, Arc<DeleteSlot>>,
    /// Sessions currently executing a turn (active count per id).
    active_turns: HashMap<String, usize>,
    /// Monotonic count of committed Assistant deletes (same live-scope ledger pattern as
    /// `turn_grants::Ledger`: delete stamps live for exactly as long as any older open/handle
    /// scope is alive — never dropped by a wall-clock TTL or entry cap).
    delete_seq: u64,
    /// Session id → `delete_seq` of its deletion, retained while any scope older than that exists.
    revoked: HashMap<String, u64>,
    /// Live open/handle scopes grouped by the `delete_seq` they began at.
    scopes: std::collections::BTreeMap<u64, usize>,
}

impl GateInner {
    fn begin_scope(&mut self) -> u64 {
        *self.scopes.entry(self.delete_seq).or_default() += 1;
        self.delete_seq
    }

    fn end_scope(&mut self, epoch: u64) {
        if let Some(count) = self.scopes.get_mut(&epoch) {
            *count -= 1;
            if *count == 0 {
                self.scopes.remove(&epoch);
            }
        }
        self.prune_revoked();
    }

    fn revoke_all(&mut self, ids: &[String]) {
        self.delete_seq += 1;
        if !self.scopes.is_empty() {
            for id in ids {
                self.revoked.insert(id.clone(), self.delete_seq);
            }
        }
    }

    fn revoked_since(&self, id: &str, epoch: u64) -> bool {
        self.revoked.get(id).is_some_and(|at| *at > epoch)
    }

    fn prune_revoked(&mut self) {
        match self.scopes.keys().next().copied() {
            Some(oldest) => self.revoked.retain(|_, at| *at > oldest),
            None => self.revoked.clear(),
        }
    }
}

#[derive(Default)]
struct TurnDeleteGate {
    inner: Mutex<GateInner>,
    notify: tokio::sync::Notify,
}

/// Lifetime claim held by an in-flight `open_session` and then by the resulting `Handle` (and its
/// attached sockets / `run` task). Any chat deleted after this scope began stays revoked for this
/// scope until the last clone drops — never expiring on a timer or entry cap.
#[derive(Clone)]
pub(crate) struct DeleteScope(Arc<DeleteScopeInner>);

struct DeleteScopeInner {
    gate: Arc<TurnDeleteGate>,
    epoch: u64,
}

impl DeleteScope {
    pub(crate) fn epoch(&self) -> u64 {
        self.0.epoch
    }
}

impl Drop for DeleteScopeInner {
    fn drop(&mut self) {
        self.gate.inner.lock().unwrap().end_scope(self.epoch);
    }
}

/// Active turn guard held for the full execution of a turn so Assistant `chat_delete`
/// cannot race past turn start.
pub(crate) struct TurnGuard {
    gate: Arc<TurnDeleteGate>,
    ids: Vec<String>,
}

impl Drop for TurnGuard {
    fn drop(&mut self) {
        {
            let mut inner = self.gate.inner.lock().unwrap();
            for id in &self.ids {
                if let Some(count) = inner.active_turns.get_mut(id) {
                    *count = count.saturating_sub(1);
                    if *count == 0 {
                        inner.active_turns.remove(id);
                    }
                }
            }
        }
        self.gate.notify.notify_waiters();
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum BeginDeleteError {
    StartedWhileWaiting,
    AlreadyDeleting,
}

/// Session-scoped delete lock held by Assistant `chat_delete` across pre-cancel guard check,
/// optional cancel wait, `unread_order.enter().await`, and the final `BEGIN IMMEDIATE` delete.
pub(crate) struct AssistantDeleteLock {
    chats: Chats,
    aliases: Vec<String>,
    slot: Arc<DeleteSlot>,
    finished: bool,
    pub(crate) was_live_running: bool,
}

impl AssistantDeleteLock {
    pub(crate) fn aliases(&self) -> &[String] {
        &self.aliases
    }
    pub(crate) fn mark_deleted(mut self, extra_deleted_ids: &[String]) {
        let mut all: Vec<String> = self.aliases.clone();
        for id in extra_deleted_ids {
            if !all.iter().any(|existing| existing == id) {
                all.push(id.clone());
            }
        }
        {
            // The handles are matched with the map released (lock order at the top of the file); the map is then held from the
            // removal to the revocation, so no chat reopens under a deleted id in between.
            let (mut map, gone) = self.chats.stable_entries(|entries| {
                entries
                    .iter()
                    .filter(|(_, handle)| {
                        let sid = handle.state.lock().unwrap()["sessionId"].as_str().unwrap_or("").to_owned();
                        let canon = handle.preview.lock().unwrap().canonical.clone();
                        all.iter().any(|d| d == &sid || canon.as_deref() == Some(d.as_str()))
                    })
                    .map(|(key, _)| key.clone())
                    .collect::<Vec<_>>()
            });
            for key in gone {
                if let Some(handle) = map.remove(&key) {
                    handle.mark_deleted();
                }
            }
            let mut inner = self.chats.1.inner.lock().unwrap();
            inner.revoke_all(&all);
            for id in &self.aliases {
                inner.deleting.remove(id);
            }
            self.slot.finish(true);
        }
        self.finished = true;
        self.chats.1.notify.notify_waiters();
    }
}

impl Drop for AssistantDeleteLock {
    fn drop(&mut self) {
        if !self.finished {
            {
                let mut inner = self.chats.1.inner.lock().unwrap();
                for id in &self.aliases {
                    inner.deleting.remove(id);
                }
                self.slot.finish(false);
            }
            self.chats.1.notify.notify_waiters();
        }
    }
}

/// Where a chat's new model or effort took effect (`Chats::apply_picks`).
pub(crate) struct AppliedPicks {
    pub(crate) session_id: String,
    /// The chat is open in PPM and a turn is running: that turn finishes on the old picks.
    pub(crate) running: bool,
}

/// Where a chat's new mode took effect (`AppliedChatMode`).
pub(crate) struct AppliedMode {
    pub(crate) session_id: String,
    /// `none`: no subprocess to restart: none runs, it already ran in the mode, or it took the mode live (`live`). `now` or
    /// `after-turn`: the provider could not switch it live, so it is restarted at once (idle) or at its first idle moment,
    /// and the running turn finishes in the old mode.
    pub(crate) restart: &'static str,
    /// Set when the running subprocess took the mode without a restart.
    pub(crate) live: Option<super::live_mode::TakesEffect>,
    /// With `SafePoint`: a spawned agent runs, and the turn keeps its old mode until it finishes.
    pub(crate) waiting_for_agent: bool,
}

/// The live chats by `{project}/{id}`. The map is taken after every handle lock (lock order at the top of the file), so it is
/// never held while a handle's `state`, `preview` or `cards` is taken: `entries` and `handle` copy handles out first.
#[derive(Clone, Default)]
pub struct Chats(Arc<Mutex<HashMap<String, Handle>>>, Arc<TurnDeleteGate>);

/// What a Claude user message carries (TS `buildMessageParam`): the text alone, or the images first and then the text,
/// which is left out when it is blank.
fn claude_user_content(text: Value, images: &Value) -> Value {
    let Some(images) = images.as_array().filter(|v| !v.is_empty()) else { return text };
    let mut blocks: Vec<Value> = images
        .iter()
        .map(|img| json!({"type":"image","source":{"type":"base64","media_type":img["mediaType"],"data":img["data"]}}))
        .collect();
    if text.as_str().is_some_and(|t| !t.trim().is_empty()) {
        blocks.push(json!({"type":"text","text":text}));
    }
    json!(blocks)
}

#[cfg(test)]
#[test]
fn a_claude_message_puts_its_images_before_its_text_and_drops_blank_text() {
    let png = json!([{"data":"AA","mediaType":"image/png"}]);
    let image = json!({"type":"image","source":{"type":"base64","media_type":"image/png","data":"AA"}});
    assert_eq!(claude_user_content(json!("look"), &png), json!([image, {"type":"text","text":"look"}]));
    assert_eq!(claude_user_content(json!("  "), &png), json!([image]));
    assert_eq!(claude_user_content(json!("look"), &Value::Null), json!("look"));
    assert_eq!(claude_user_content(json!("look"), &json!([])), json!("look"));
}

fn codex_turn_input(v: &Value, shared_context: Option<&str>) -> Value {
    let text = super::shared_context::with_shared_context(
        v["content"].as_str().unwrap_or(""),
        shared_context,
    );
    let mut items = vec![json!({"type":"text","text":text,"text_elements":[]})];
    items.extend(v["images"].as_array().into_iter().flatten().map(|img| {
        json!({
            "type": "image",
            "url": format!(
                "data:{};base64,{}",
                img["mediaType"].as_str().unwrap_or(""),
                img["data"].as_str().unwrap_or("")
            )
        })
    }));
    json!(items)
}
impl Chats {
    /// Re-keys the live actors of internal chats that project registration just moved (`chat::internal::rehome`), so the new
    /// project opens the same actor and never a second CLI on the same conversation. A turn already running finishes as it
    /// began; the actor takes the new project at its next turn (`execute_with_cli`).
    pub(crate) fn rehome(&self, ids: &[String], project: &str, path: &str) {
        if ids.is_empty() {
            return;
        }
        let mut map = self.0.lock().unwrap();
        for id in ids {
            let old = format!("{}/{id}", super::internal::PROJECT);
            let Some(handle) = map.remove(&old) else { continue };
            let mut moved = handle.clone();
            moved.project = project.to_string();
            moved.project_path = PathBuf::from(path);
            map.entry(format!("{project}/{id}")).or_insert(moved);
        }
    }
    /// Every live handle with its key, copied out: the map is released before the caller takes any handle lock.
    fn entries(&self) -> Vec<(String, Handle)> {
        self.0.lock().unwrap().iter().map(|(k, h)| (k.clone(), h.clone())).collect()
    }
    fn handles(&self) -> Vec<Handle> {
        self.0.lock().unwrap().values().cloned().collect()
    }
    fn handle(&self, key: &str) -> Option<Handle> {
        self.0.lock().unwrap().get(key).cloned()
    }
    /// Runs `read` over the handles with the map released, then takes the map and returns it with what `read` found, provided no
    /// chat was opened or closed meanwhile (otherwise it reads again). For a caller that must act on the map, or keep chats from
    /// opening, in step with what it read.
    fn stable_entries<R>(&self, mut read: impl FnMut(&[(String, Handle)]) -> R) -> (std::sync::MutexGuard<'_, HashMap<String, Handle>>, R) {
        loop {
            let snapshot = self.entries();
            let found = read(&snapshot);
            let map = self.0.lock().unwrap();
            let same = map.len() == snapshot.len()
                && snapshot.iter().all(|(k, h)| map.get(k).is_some_and(|m| Arc::ptr_eq(&m.state, &h.state)));
            if same {
                return (map, found);
            }
        }
    }
    pub(crate) fn assistant_canonical(&self,id:&str)->String{
        self.handle(&format!("__assistant__/{id}"))
            .and_then(|h|h.preview.lock().unwrap().canonical.clone()).unwrap_or_else(||id.to_owned())
    }
    /// The id a chat goes by now, whatever project it is in: a provider renames a new chat during its first turn (a Codex thread id, an
    /// Antigravity session id), after a tool's token was issued under the old one.
    pub(crate) fn canonical_of(&self,id:&str)->String{
        // A handle's two locks are taken one after the other, never nested: `collab_status` holds `state` while it waits for
        // `preview`, so holding `preview` while waiting for `state` could deadlock.
        for handle in self.handles(){
            let session_id=handle.state.lock().unwrap()["sessionId"].clone();
            let canonical=handle.preview.lock().unwrap().canonical.clone();
            if session_id==id {return canonical.unwrap_or_else(||id.to_owned());}
            if canonical.as_deref()==Some(id){return id.to_owned();}
        }
        id.to_owned()
    }
    /// A chat renamed: the live chat named `id` (by the id it is open under or its canonical one) greets every later socket
    /// with the new title. Its state is built once, when the chat is first opened, so without this a tab that reconnects or is
    /// reloaded is told the title the chat had then, and puts it back over the rename (tab bar and chat list alike).
    pub(crate) fn retitle(&self, project: &str, id: &str, title: &str) {
        let prefix = format!("{project}/");
        for (_, handle) in self.entries().into_iter().filter(|(k, _)| k.starts_with(&prefix)) {
            // The two locks are taken one after the other, never nested (see `canonical_of`).
            let canonical = handle.preview.lock().unwrap().canonical.clone();
            let mut state = handle.state.lock().unwrap();
            if state["sessionId"] == id || canonical.as_deref() == Some(id) {
                state["sessionTitle"] = json!(title);
            }
        }
    }
    /// What `chatTargetMode` reads of each live chat: its provider, whether its provider session is alive, the mode that
    /// session started in and the mode the latest message asked for. Keyed by the id the chat is open under and by its canonical id.
    pub(crate) fn chat_target_states(&self) -> HashMap<String, crate::schedules::scheduler::ChatTargetState> {
        let mut out = HashMap::new();
        for (key, handle) in self.entries() {
            let Some((_, raw_id)) = key.rsplit_once('/') else { continue };
            let (running, entry_mode) = {
                let state = handle.state.lock().unwrap();
                (state["phase"] != "idle", state["permissionMode"].as_str().map(str::to_owned))
            };
            // TS `isStreamingActive`: the chat's provider session is alive — a turn runs, or its subprocess is kept
            // between turns — so a message would run in the mode that session started in.
            let (canonical, live_mode, warm) = {
                let preview = handle.preview.lock().unwrap();
                (preview.canonical.clone(), preview.live_mode.clone(), preview.warm)
            };
            let running = running || warm;
            let chat = crate::schedules::scheduler::ChatTargetState { provider: handle.provider.as_str().to_owned(), running, live_mode, entry_mode };
            if let Some(canon) = canonical.filter(|c| c != raw_id) {
                out.insert(canon, chat.clone());
            }
            out.insert(raw_id.to_owned(), chat);
        }
        out
    }
    pub(crate) fn session_live(&self,id:&str)->Option<crate::assistant::telegram::ports::Live>{
        for handle in &self.handles(){
            let state=handle.state.lock().unwrap();
            let preview=handle.preview.lock().unwrap();
            if state["sessionId"]!=id && preview.canonical.as_deref()!=Some(id){continue}
            return Some(crate::assistant::telegram::ports::Live{
                running:state["phase"]!="idle",card:!state["pendingApproval"].is_null(),
                provider_id:Some(handle.provider.as_str().into()),
                turn_id:preview.turn_id.clone(),
            });
        }
        None
    }
    /// What will start the chat's next turn by itself, or keeps it busy now, for PPM's own wakes (ppm/371): `running`
    /// (a turn runs), `card` (a card waits for the user), `queued` (a message waits), `background` (its CLI runs a
    /// background task), `followup` (its CLI is answering one's end); `None` when nothing will.
    pub(crate) fn wake_blocker(&self, id: &str) -> Option<&'static str> {
        for handle in &self.handles() {
            let state = handle.state.lock().unwrap();
            let preview = handle.preview.lock().unwrap();
            if state["sessionId"] != id && preview.canonical.as_deref() != Some(id) {
                continue;
            }
            return if state["phase"] != "idle" {
                Some("running")
            } else if !state["pendingApproval"].is_null() || handle.cards.lock().unwrap().queued_count() > 0 {
                Some("card")
            } else if state["queue"].as_array().is_some_and(|q| !q.is_empty()) {
                Some("queued")
            } else if !preview.running_tasks.is_empty() || !preview.live_tasks.is_empty() || preview.shells.any_live() {
                Some("background")
            } else if preview.background_followup_active {
                Some("followup")
            } else {
                None
            };
        }
        None
    }
    /// What next-message suggestions read of a live chat (TS `liveState` + `hasBackgroundWork` + `entry.liveMode`).
    pub(crate) fn suggestion_live(&self, id: &str) -> Option<crate::suggestions::LiveFacts> {
        for handle in &self.handles() {
            let state = handle.state.lock().unwrap();
            let preview = handle.preview.lock().unwrap();
            if state["sessionId"] != id && preview.canonical.as_deref() != Some(id) {
                continue;
            }
            return Some(crate::suggestions::LiveFacts {
                running: state["phase"] != "idle",
                card: !state["pendingApproval"].is_null(),
                queued_cards: handle.cards.lock().unwrap().queued_count(),
                turn_id: preview.turn_id.clone(),
                provider_id: handle.provider.as_str().into(),
                background_work: !preview.running_tasks.is_empty() || preview.background_followup_active || preview.shells.any_live(),
                live_mode: preview.live_mode.clone().or_else(|| preview.cli_mode.map(str::to_owned)),
            });
        }
        None
    }
    /// An event for every browser showing the chat, outside the turn's numbered replay (TS `broadcast`): a reconnecting
    /// tab gets the current suggestion from its greeting instead.
    pub(crate) fn publish_unbuffered(&self, id: &str, event: Value) {
        for handle in self.handles() {
            // One lock at a time, as `canonical_of` takes them.
            let named = handle.state.lock().unwrap()["sessionId"] == id;
            if named || handle.preview.lock().unwrap().canonical.as_deref() == Some(id) {
                let _ = handle.events.send(event);
                return;
            }
        }
    }
    /// [`Self::live_card`] as card listeners see it, and since when it is on the screen (TS `liveState().cardShownAt`).
    /// The client ids of the messages the chat `id` still holds in its queue (as its last `queue_state` published them),
    /// or None when the chat is not open.
    pub(crate) fn queued_client_ids(&self,id:&str)->Option<Vec<String>>{
        for handle in &self.handles(){
            let state=handle.state.lock().unwrap();
            if state["sessionId"]!=id && handle.preview.lock().unwrap().canonical.as_deref()!=Some(id){continue}
            return Some(state["queue"].as_array().map(|q|q.iter().filter_map(|e|e["clientMessageId"].as_str().map(str::to_owned)).collect()).unwrap_or_default());
        }
        None
    }
    pub(crate) fn live_card_since(&self,id:&str)->Option<(Value,Option<i64>)>{
        for handle in &self.handles(){
            let state=handle.state.lock().unwrap();
            if state["sessionId"]!=id && handle.preview.lock().unwrap().canonical.as_deref()!=Some(id){continue}
            if state["pendingApproval"].is_null() || internal_turn_locked(handle){return None}
            return Some((crate::assistant::waiting_cards::live_card(&state["pendingApproval"]),handle.cards.lock().unwrap().shown_since()));
        }
        None
    }
    /// Count of chats with work that a server restart would cut (`busyChatCount`).
    pub(crate) fn busy_chat_count(&self) -> usize {
        let mut busy = 0usize;
        for handle in self.handles() {
            let state = handle.state.lock().unwrap();
            let preview = handle.preview.lock().unwrap();
            let working = state["phase"] != "idle"
                || !state["pendingApproval"].is_null()
                || preview.next_origin.is_some()
                || !preview.running_tasks.is_empty()
                || preview.background_followup_active;
            drop(preview);
            drop(state);
            if working {
                busy += 1;
            }
        }
        busy
    }
    /// Finds an active chat matching `session_id` (original or canonical thread id) and returns its
    /// canonical id along with any matching pending/queued approval card for `request_id`.
    pub(crate) fn find_pending_card(&self, session_id: &str, request_id: &str) -> Option<(String, Option<Value>)> {
        let handles: Vec<Handle> = self.0.lock().unwrap().values().cloned().collect();
        for handle in handles {
            let state = handle.state.lock().unwrap();
            let canonical = handle.preview.lock().unwrap().canonical.clone();
            let sid = state["sessionId"].as_str().unwrap_or("");
            if sid != session_id && canonical.as_deref() != Some(session_id) {
                continue;
            }
            let card = handle.cards.lock().unwrap().find(&state, request_id);
            let resolved_id = canonical.unwrap_or_else(|| sid.to_owned());
            return Some((resolved_id, card));
        }
        None
    }
    /// Matches TS `sweepGoneRequestCards` (`assistant-card-actions.ts:149`): returns
    /// `(showing_request_id, queued_cards)` for a live chat matching `session_id` (original or
    /// canonical), or `None` when not live.
    pub(crate) fn live_card_state(&self, session_id: &str) -> Option<(Option<String>, usize)> {
        let handles: Vec<Handle> = self.0.lock().unwrap().values().cloned().collect();
        for handle in handles {
            let state = handle.state.lock().unwrap();
            let canonical = handle.preview.lock().unwrap().canonical.clone();
            let sid = state["sessionId"].as_str().unwrap_or("");
            if sid != session_id && canonical.as_deref() != Some(session_id) {
                continue;
            }
            if internal_turn_locked(&handle) {
                return None;
            }
            let showing = state["pendingApproval"]["requestId"].as_str().map(str::to_owned);
            let queued = handle.cards.lock().unwrap().queued_count();
            return Some((showing, queued));
        }
        None
    }
    /// Where a live chat's cards belong (`cardPlace`): its project's name and folder, its provider, and the card in
    /// front of it now.
    pub(crate) fn card_place(&self,id:&str)->Option<CardPlace>{
        for handle in &self.handles(){
            let state=handle.state.lock().unwrap();
            let preview=handle.preview.lock().unwrap();
            if state["sessionId"]!=id && preview.canonical.as_deref()!=Some(id){continue}
            if preview.origin==Some(crate::assistant::full_mode::TurnOrigin::Internal){return None}
            return Some(CardPlace{
                project_name:handle.project.clone(),project_path:handle.project_path.to_string_lossy().into_owned(),
                provider_id:handle.provider.as_str().into(),
                showing:state["pendingApproval"]["requestId"].as_str().map(str::to_owned),
                extension_turn:preview.origin==Some(crate::assistant::full_mode::TurnOrigin::Extension),
            });
        }
        None
    }
    pub(crate) fn stream_predates(&self, project: &str, id: &str, assigned_at: i64) -> bool {
        self.handle(&format!("{project}/{id}")).is_some_and(|handle| {
            handle.preview.lock().unwrap().stream_start.is_some_and(|at| at < assigned_at)
        })
    }
    /// Chats with a turn in flight, as `{sessionId, phase, projectName}`, in session order.
    pub(crate) fn running(&self, project:Option<&str>)->Vec<Value>{
        let mut out=Vec::new();
        for (key,handle) in &self.entries(){
            let Some((chat_project,id))=key.rsplit_once('/') else{continue};
            if project.is_some_and(|p|p!=chat_project){continue}
            let state=handle.state.lock().unwrap();
            let phase=state["phase"].as_str().unwrap_or("idle");
            if phase=="idle" || internal_turn_locked(handle){continue}
            let canonical=handle.preview.lock().unwrap().canonical.clone();
            let sid=canonical.as_deref().unwrap_or(id);
            out.push(json!({"sessionId":sid,"phase":phase,"projectName":chat_project}));
        }
        out.sort_by(|a,b|a["sessionId"].as_str().cmp(&b["sessionId"].as_str()));
        out
    }
    /// Snapshot of every live session for `GET /api/chat/sessions/status` (`ws/chat.ts::listSessionLiveState`).
    /// Keyed by both canonical (migrated) and original session id so lookup succeeds under either.
    pub(crate) fn list_live_status(&self) -> HashMap<String, LiveSessionState> {
        let entries: Vec<(String, Handle)> = self
            .0
            .lock()
            .unwrap()
            .iter()
            .map(|(k, h)| (k.clone(), h.clone()))
            .collect();
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis() as i64)
            .unwrap_or(0);
        let mut out = HashMap::with_capacity(entries.len());
        for (key, handle) in entries {
            let Some((_, raw_id)) = key.rsplit_once('/') else { continue };
            let state = handle.state.lock().unwrap();
            if internal_turn_locked(&handle) {
                continue;
            }
            let phase = state["phase"].as_str().unwrap_or("idle").to_owned();
            let pending_val = &state["pendingApproval"];
            let (canonical, own_turn, background_tasks) = {
                let p = handle.preview.lock().unwrap();
                (p.canonical.clone(), p.background_followup_active, p.running_tasks.len())
            };
            let shown_since = handle.cards.lock().unwrap().shown_since();
            let pending = (!pending_val.is_null()).then(|| PendingCardState {
                tool: pending_val["tool"].as_str().unwrap_or("").to_owned(),
                request_id: pending_val["requestId"].as_str().unwrap_or("").to_owned(),
                since: shown_since.unwrap_or(now),
            });
            let live = LiveSessionState {
                phase,
                provider_id: handle.provider.as_str().to_owned(),
                pending,
                own_turn,
                background_tasks,
            };
            if let Some(canon) = canonical {
                if canon != raw_id {
                    out.insert(canon, live.clone());
                }
            }
            out.insert(raw_id.to_owned(), live);
        }
        out
    }
    /// Snapshot of every live chat handle for `chats_attention` (TS `chatControl().listLive()`).
    pub(crate) fn list_live(&self) -> Vec<LiveAttention> {
        let entries: Vec<(String, Handle)> = self
            .0
            .lock()
            .unwrap()
            .iter()
            .map(|(k, h)| (k.clone(), h.clone()))
            .collect();
        let mut out = Vec::with_capacity(entries.len());
        for (key, handle) in entries {
            let Some((project_name, raw_id)) = key.rsplit_once('/') else { continue };
            let state = handle.state.lock().unwrap();
            if internal_turn_locked(&handle) {
                continue;
            }
            let phase = state["phase"].as_str().unwrap_or("idle").to_owned();
            let pending = &state["pendingApproval"];
            let card = (!pending.is_null()).then(|| pending.clone());
            let canonical = handle.preview.lock().unwrap().canonical.clone();
            let queued_cards = handle.cards.lock().unwrap().queued_count();
            out.push(LiveAttention {
                session_id: canonical.unwrap_or_else(|| raw_id.to_owned()),
                project_name: project_name.to_owned(),
                provider_id: handle.provider.as_str(),
                running: phase != "idle",
                phase,
                card,
                queued_cards,
            });
        }
        out
    }
    /// The visible waiting approval/question card of a live chat, if any (`chatControl().liveState(id)?.card`).
    pub(crate) fn live_card(&self, session_id: &str) -> Option<Value> {
        let handles: Vec<Handle> = self.0.lock().unwrap().values().cloned().collect();
        for handle in handles {
            let state = handle.state.lock().unwrap();
            let sid_match = state["sessionId"] == session_id;
            let canon_match = handle.preview.lock().unwrap().canonical.as_deref() == Some(session_id);
            if sid_match || canon_match {
                if internal_turn_locked(&handle) {
                    return None;
                }
                let pending = &state["pendingApproval"];
                return (!pending.is_null()).then(|| pending.clone());
            }
        }
        None
    }
    /// Snapshot of one live chat for `chat_stop` / `chat_organize` (`chatControl().liveState(id)` + `hasBackgroundWork(id)`).
    pub(crate) fn live_stop_info(&self, session_id: &str) -> Option<LiveStopInfo> {
        for handle in &self.handles() {
            let state = handle.state.lock().unwrap();
            let preview = handle.preview.lock().unwrap();
            if state["sessionId"] != session_id && preview.canonical.as_deref() != Some(session_id) {
                continue;
            }
            return Some(LiveStopInfo {
                running: state["phase"] != "idle",
                turn_id: preview.turn_id.clone(),
                running_since: preview.running_since,
                has_background_work: !preview.running_tasks.is_empty(),
                has_card: !state["pendingApproval"].is_null(),
            });
        }
        None
    }
    /// Activity snapshot for the Linux leftover-process sweeper (`leftoverSessionActivity` in TS).
    #[cfg(target_os = "linux")]
    pub(crate) fn leftover_activity(&self, session_id: &str) -> crate::chat_session_processes::SessionActivity {
        for handle in &self.handles() {
            let state = handle.state.lock().unwrap();
            let preview = handle.preview.lock().unwrap();
            if state["sessionId"] != session_id && preview.canonical.as_deref() != Some(session_id) {
                continue;
            }
            let busy = state["phase"] != "idle"
                || !state["pendingApproval"].is_null()
                || !preview.running_tasks.is_empty()
                || preview.background_followup_active;
            let last_active_at = preview
                .ended
                .as_deref()
                .and_then(|s| s.parse::<jiff::Timestamp>().ok())
                .map(|t| t.as_millisecond());
            return crate::chat_session_processes::SessionActivity { busy, last_active_at };
        }
        crate::chat_session_processes::SessionActivity::default()
    }
    /// ppm/107: a note from PPM read by a chat's AI while its turn runs (`priority: "next"`, as `kill_shell_turn`).
    /// False when the chat has no running turn: a note to an idle chat would start a turn of its own.
    pub(crate) fn tell_running_turn(&self, session_id: &str, text: &str) -> bool {
        for handle in &self.handles() {
            let running = {
                let state = handle.state.lock().unwrap();
                let preview = handle.preview.lock().unwrap();
                if state["sessionId"] != session_id && preview.canonical.as_deref() != Some(session_id) {
                    continue;
                }
                state["phase"] != "idle"
            };
            return running
                && handle
                    .submit(json!({
                        "type": "message",
                        "clientMessageId": uuid::Uuid::new_v4().to_string(),
                        "content": text,
                        "priority": "next",
                        "_systemTurn": true
                    }))
                    .unwrap_or(false);
        }
        false
    }
    /// Puts a database change's card in front of chat `id`. False when nobody can be asked: the chat is not live or is
    /// closed, or no screen shows it and `unwatched_ok` is false. With `unwatched_ok` the card is kept as the chat's
    /// pending approval even with no screen on it: the PPM Assistant's Waiting-on-you card (a lifecycle event, sent
    /// whether or not a screen listens) is answered through the same broker, and a screen that opens later gets this
    /// same card in the chat's `session_state`, not another one.
    pub(crate) fn show_db_card(&self,p:&str,id:&str,e:Value,unwatched_ok:bool)->bool{
        let Some(h)=self.0.lock().unwrap().get(&format!("{p}/{id}")).cloned() else {return false};
        let ticket = h.reserve_unread();
        // As for a provider's card: the cards of a turn TS runs outside the chat socket are shown in the chat only, so a
        // quiet flag left by an earlier internal turn must not silence this turn's card.
        let internal = h.preview.lock().unwrap().origin == Some(crate::assistant::full_mode::TurnOrigin::Internal);
        let shown = {
            let mut state=h.state.lock().unwrap();
            if h.events.receiver_count()==0 && !unwatched_ok {return false;}
            let mut cards=h.cards.lock().unwrap();
            if cards.is_closed(){return false;}
            cards.quiet = internal;
            cards.offer(&mut state,&h.events,e)
        };
        if let Some(card) = shown {
            h.notify_approval(card, ticket);
        }
        true
    }
    /// Ends a password card (a database change, a vault unlock) as it really ended: only the user's answer is recorded as
    /// one, so a card withdrawn, timed out or dropped with its chat is never shown as the user's Deny.
    pub(crate) fn finish_db_card(&self,p:&str,id:&str,request:&str,end:super::card_withdrawal::CardEnd,in_waiting:bool){
        let Some(h)=self.0.lock().unwrap().get(&format!("{p}/{id}")).cloned() else {return};
        let ticket = h.reserve_unread();
        let resolved = match end {
            super::card_withdrawal::CardEnd::Answered { approved } => ResolvedCard::answered(approved,Some(if in_waiting {"waiting"} else {"ws"}.into()),None),
            other => ResolvedCard::ended(false,other.reason(),true),
        };
        let promoted = {
            let mut state=h.state.lock().unwrap();
            h.cards.lock().unwrap().finish(&mut state,&h.events,request,Some(resolved))
        };
        if let Some(card) = promoted {
            h.notify_approval(card, ticket);
        }
    }
    pub(crate) fn open_query_tab(&self,p:&str,id:&str,e:Value)->Option<broadcast::Receiver<Value>>{
        let h=self.handle(&format!("{p}/{id}"))?;
        let rx=h.tab_results.subscribe();
        h.events.send(e).ok()?;
        Some(rx)
    }
    pub(crate) fn cancel(&self, project:&str, id:&str)->crate::storage::Result<()> {
        self.cancel_by(project, id, "ppm")
    }
    /// The live chat under `id` or under the canonical id it was renamed to.
    fn live_handle(&self, project: &str, id: &str) -> Option<Handle> {
        self.handle(&format!("{project}/{id}")).or_else(|| {
            let prefix = format!("{project}/");
            self.entries()
                .into_iter()
                .filter(|(k, _)| k.starts_with(&prefix))
                .find(|(_, h)| h.preview.lock().unwrap().canonical.as_deref() == Some(id))
                .map(|(_, h)| h)
        })
    }
    /// The control channel of the Claude CLI running for this chat, if one runs (`streamingSessions.get`).
    pub(crate) fn claude_controller(&self, project: &str, id: &str) -> Option<crate::claude::Controller> {
        let handle = self.live_handle(project, id)?;
        if handle.provider != Provider::Claude || handle.is_deleted() {
            return None;
        }
        let controller = handle.preview.lock().unwrap().claude_control.clone();
        controller
    }
    /// TS `provider.setThreadName(id, name)` for Codex: `thread/name/set` on the app-server that holds the thread. TS keeps
    /// one warm; RS opens one per turn, so the name is kept in the chat's `Preview` (`codex_name_held`) and sent by the
    /// running turn at once (`Named::Sent`) or, with none running or one ending before it reads the name, at the start of
    /// the chat's next turn (`Named::Held`). `Named::No`: not a Codex chat with a live actor, so nothing can carry it; the
    /// title PPM shows stands either way.
    pub(crate) fn name_codex_thread(&self, project: &str, id: &str, name: &str) -> Named {
        let Some(handle) = self.live_handle(project, id) else { return Named::No };
        if handle.provider != Provider::Codex || handle.is_deleted() {
            return Named::No;
        }
        let mut preview = handle.preview.lock().unwrap();
        preview.codex_name_held = Some(name.to_owned());
        match preview.codex_name.as_ref() {
            Some(tx) if tx.send(()).is_ok() => Named::Sent,
            _ => Named::Held,
        }
    }
    pub(crate) fn cancel_by(&self, project: &str, id: &str, by: &str) -> crate::storage::Result<()> {
        let handle = self.live_handle(project, id);
        if let Some(handle) = handle {
            handle.commands.try_send(json!({"type": "cancel", "_cancelBy": by}))?;
        }
        Ok(())
    }
    /// Tears down a deleted session's live turn: removes its live handle, marks it deleted
    /// out-of-band (invalidating any pending/queued commands even under a saturated mailbox),
    /// clears pending approval cards synchronously, and waits (bounded) for the actor to finish
    /// cancelling and drop its receiver.
    pub(crate) async fn delete_session(&self, project: &str, id: &str) {
        let handle = {
            // A chat deleted by an alias is matched with the map released (lock order at the top of the file: the map is
            // never held while a chat's state or preview is taken); `stable_entries` gives the map back only if no handle
            // came or went meanwhile, so the key found is still the one removed.
            let exact = format!("{project}/{id}");
            let prefix = format!("{project}/");
            let (mut map, key) = self.stable_entries(|entries| {
                if entries.iter().any(|(k, _)| *k == exact) {
                    return Some(exact.clone());
                }
                entries
                    .iter()
                    .filter(|(k, _)| k.starts_with(&prefix))
                    .find(|(_, h)| {
                        let sid_match = h.state.lock().unwrap()["sessionId"] == id;
                        sid_match || h.preview.lock().unwrap().canonical.as_deref() == Some(id)
                    })
                    .map(|(k, _)| k.clone())
            });
            key.and_then(|k| map.remove(&k))
        };
        let mut canonical = None;
        if let Some(handle) = handle {
            canonical = handle.preview.lock().unwrap().canonical.clone();
            handle.mark_deleted();
            // Fail every in-flight approval ack immediately so HTTP/Telegram waiters never mistake a
            // dropped queued decision for answered or hang waiting on a dying actor.
            for (_, tx) in handle.acks.lock().unwrap().drain() {
                let _ = tx.send(ApprovalAck::Failed);
            }
            {
                // A card whose decision is in flight is left to its owner, which says how it really ended (`Cards::close`).
                let closing = Closing { state: handle.state.clone(), events: handle.events.clone(), reason: "cancelled" };
                let mut state = handle.state.lock().unwrap();
                handle.cards.lock().unwrap().close(&mut state, &handle.events, closing);
            }
            let _ = tokio::time::timeout(
                std::time::Duration::from_secs(2),
                handle.commands.closed(),
            )
            .await;
        }
        crate::chat_session_processes::stop_chat_session_processes(id);
        if let Some(canon) = canonical.as_deref().filter(|c| *c != id) {
            crate::chat_session_processes::stop_chat_session_processes(canon);
        }
    }
    /// Stops whichever live chat owns `id` (original or canonical) on behalf of `by`; false when idle or unknown.
    pub(crate) fn cancel_session_by(&self, id: &str, by: &str) -> bool {
        let handle = self.handle(&format!("__assistant__/{id}")).or_else(|| {
            self.handles().into_iter().find(|h| {
                let sid_match = h.state.lock().unwrap()["sessionId"] == id;
                sid_match || h.preview.lock().unwrap().canonical.as_deref() == Some(id)
            })
        });
        let Some(handle) = handle else { return false };
        let running = handle.state.lock().unwrap()["phase"] != "idle";
        running && handle.commands.try_send(json!({"type": "cancel", "_cancelBy": by})).is_ok()
    }
    pub(crate) fn offer_card(&self,project:&str,id:&str,event:Value)->bool{
        let Some(h)=self.0.lock().unwrap().get(&format!("{project}/{id}")).cloned() else{return false};
        let ticket = h.reserve_unread();
        let shown = {
            // A handle taken before its chat was deleted finds it closed here, under the state lock: refused.
            let mut state=h.state.lock().unwrap();
            let mut cards=h.cards.lock().unwrap();
            if cards.is_closed(){return false;}
            cards.offer(&mut state,&h.events,event)
        };
        if let Some(card) = shown {
            h.notify_approval(card, ticket);
        }
        true
    }
    /// Like `offer_card`, but says why a card was not shown: no such chat open, or another card holds the slot.
    pub(crate) fn try_offer_card(&self,project:&str,id:&str,event:Value)->Offer{
        let Some(h)=self.0.lock().unwrap().get(&format!("{project}/{id}")).cloned() else{return Offer::NoChat};
        let ticket = h.reserve_unread();
        let shown = {
            let mut state=h.state.lock().unwrap();
            let mut cards=h.cards.lock().unwrap();
            if cards.is_closed() {return Offer::NoChat}
            if !state["pendingApproval"].is_null() {return Offer::Busy}
            cards.offer(&mut state,&h.events,event)
        };
        if let Some(card) = shown {
            h.notify_approval(card, ticket);
        }
        Offer::Shown
    }
    /// Who opened the chat's running turn, as the server saw its first message; `None` when no turn runs.
    pub(crate) fn turn_origin(&self,project:&str,id:&str)->Option<crate::assistant::full_mode::TurnOrigin>{
        if let Some(h)=self.handle(&format!("{project}/{id}")){
            return h.preview.lock().unwrap().origin;
        }
        let prefix=format!("{project}/");
        for (_,h) in self.entries().into_iter().filter(|(k,_)|k.starts_with(&prefix)){
            let p=h.preview.lock().unwrap();
            if p.canonical.as_deref()==Some(id){return p.origin;}
        }
        None
    }
    #[cfg(test)]
    pub(crate) fn set_test_origin(&self, project: &str, session_id: &str, origin: Option<crate::assistant::full_mode::TurnOrigin>) {
        let (commands, _) = mpsc::channel(4);
        let (wakes, _) = mpsc::channel(1);
        let preview: Arc<Mutex<Preview>> = Default::default();
        preview.lock().unwrap().origin = origin;
        let handle = Handle {
            server: std::sync::Weak::new(),
            project: project.to_owned(),
            project_path: PathBuf::from("/tmp/test-project"),
            provider: Provider::Claude,
            wakes,
            cards: Default::default(),
            tab_results: broadcast::channel(1).0,
            preview,
            commands,
            events: broadcast::channel(4).0,
            state: Arc::new(Mutex::new(json!({"sessionId": session_id, "phase": "thinking", "pendingApproval": null}))),
            deleted: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            delete_scope: self.begin_scope(),
            deleted_signal: tokio::sync::watch::channel(false).0,
            acks: Default::default(),
            ack_timeout: std::time::Duration::from_secs(10),
        };
        self.0.lock().unwrap().insert(format!("{project}/{session_id}"), handle);
    }
    /// A browser watching a chat a test registered: what PPM's own cards need before they show.
    #[cfg(test)]
    pub(crate) fn test_watch(&self, project: &str, session_id: &str) -> broadcast::Receiver<Value> {
        self.handle(&format!("{project}/{session_id}")).expect("a registered chat").events.subscribe()
    }
    /// Who opened the running turn of any live chat matching `id` (original or canonical).
    pub(crate) fn any_turn_origin(&self, id: &str) -> Option<crate::assistant::full_mode::TurnOrigin> {
        if let Some(origin) = self.turn_origin("__assistant__", id) {
            return Some(origin);
        }
        let handles: Vec<Handle> = self.0.lock().unwrap().values().cloned().collect();
        for h in handles {
            let sid_match = h.state.lock().unwrap()["sessionId"] == id;
            let p = h.preview.lock().unwrap();
            if sid_match || p.canonical.as_deref() == Some(id) {
                return p.origin;
            }
        }
        None
    }
    pub(crate) fn emit_auto_approved(
        &self,
        project: &str,
        id: &str,
        request_id: &str,
        tool: &str,
        rule: &super::remembered_approvals::MatchedRule,
    ) {
        let event = json!({
            "type": "auto_approved",
            "requestId": request_id,
            "tool": tool,
            "ruleId": rule.id,
            "label": rule.label,
        });
        self.emit_auto_event(project, id, event);
    }
    /// An `auto_approved` event of chat `id` (its original or canonical id): a remembered rule's, or a signed paper's
    /// (`papers::gate::auto_approved_event`).
    pub(crate) fn emit_auto_event(&self, project: &str, id: &str, mut event: Value) {
        let handle = self.handle(&format!("{project}/{id}")).or_else(|| {
            let prefix = format!("{project}/");
            self.entries()
                .into_iter()
                .filter(|(k, _)| k.starts_with(&prefix))
                .find(|(_, h)| h.preview.lock().unwrap().canonical.as_deref() == Some(id))
                .map(|(_, h)| h)
        });
        if let Some(h) = handle {
            // TS `noteAutoApproved`: kept for a device that replays the turn (`bufferAndBroadcast`).
            {
                let mut state = h.state.lock().unwrap();
                h.cards.lock().unwrap().replay.number(&mut state, &mut event);
            }
            let _ = h.events.send(event);
        }
    }
    async fn answer_provider_card(
        &self,
        handle: &Handle,
        request_id: &str,
        answer: &Value,
        by: &'static str,
    ) -> String {
        if handle.is_deleted() {
            return "stale".into();
        }
        let approved = answer["approved"] == true;
        let remember = answer["remember"] == true;
        let person = super::remembered_approvals::is_person_origin(by);
        let allow_remember = remember && person;
        // The provider already decided this request and only its card's write is left. Its writer owns that write: this
        // call only asks it to try now and watches for the result, holding nothing, so dropping it leaves nothing behind.
        // Once stored, the card shows the provider's decision: `answered` only when that is this caller's decision too,
        // `answered_elsewhere` when another caller's decision went in (the request no longer waits for this one).
        let pending = handle.cards.lock().unwrap().persist_watch(request_id);
        if let Some((nudge, mut written, taken)) = pending {
            nudge.notify_one();
            let wait = handle.ack_timeout.min(PERSIST_NUDGE_WAIT);
            let stored = matches!(tokio::time::timeout(wait, written.wait_for(|w| *w)).await, Ok(Ok(_)));
            let mine = taken == decision_key(approved, allow_remember, answer.get("answers"), answer.get("answersById"));
            return match (stored, mine) {
                (false, _) => "busy",
                (true, true) => "answered",
                (true, false) => "answered_elsewhere",
            }
            .into();
        }
        let token = {
            let state = handle.state.lock().unwrap();
            match handle.cards.lock().unwrap().claim(&state, request_id) {
                ClaimOutcome::Claimed { token, .. } => token,
                ClaimOutcome::Busy => return "busy".into(),
                ClaimOutcome::Missing => return "stale".into(),
            }
        };
        static NEXT_ACK_ID: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
        let ack_id = NEXT_ACK_ID.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let (ack_tx, ack_rx) = tokio::sync::oneshot::channel();
        handle.acks.lock().unwrap().insert(ack_id, ack_tx);
        let mut guard = ClaimGuard::new(
            handle.cards.clone(),
            Some((handle.acks.clone(), ack_id)),
            Some(ack_rx),
            request_id.to_owned(),
            token,
        );
        let mut cmd = json!({
            "type": "approval_response",
            "requestId": request_id,
            "approved": approved,
            "_answerBy": by,
            "_allowRemember": allow_remember,
            "_ackId": ack_id,
            "_claimToken": token,
        });
        if let Some(a) = answer.get("answers").filter(|v| !v.is_null()) {
            cmd["answers"] = a.clone();
        }
        if let Some(a) = answer.get("answersById").filter(|v| !v.is_null()) {
            cmd["answersById"] = a.clone();
        }
        let mut del_rx = handle.deleted_signal.subscribe();
        let sent = tokio::select! {
            biased;
            _ = del_rx.wait_for(|&d| d) => false,
            res = tokio::time::timeout(std::time::Duration::from_millis(500), handle.commands.send(cmd)) => {
                matches!(res, Ok(Ok(()))) && !handle.is_deleted()
            }
        };
        if !sent {
            // `guard` drop removes `ack_id` and atomically cancels `Queued(token) -> Open`
            // (or preserves `Dispatching(token)` if the actor already began dispatch).
            return "failed".into();
        }
        let ack_outcome = match tokio::time::timeout(handle.ack_timeout, guard.ack_rx.as_mut().unwrap()).await {
            Ok(Ok(ack_val)) => Some(ack_val),
            Ok(Err(_)) => None,
            Err(_) => {
                // Close `ack_rx` atomically before checking `try_recv()` so caller and actor can
                // never disagree on whether `Answered` was delivered.
                if let Some(rx) = guard.ack_rx.as_mut() {
                    rx.close();
                    rx.try_recv().ok()
                } else {
                    None
                }
            }
        };
        match ack_outcome {
            // The actor already wrote the card's durable answer and recorded a remembered approval before it acked.
            Some(ApprovalAck::Answered) => {
                guard.disarm();
                "answered".into()
            }
            Some(ApprovalAck::Stale) => {
                guard.disarm();
                "stale".into()
            }
            Some(ApprovalAck::Failed) => {
                guard.disarm();
                "failed".into()
            }
            None => {
                // Timeout or dropped sender without ack: `guard` drop removes `ack_id`, closes
                // `ack_rx`, and atomically cancels ONLY if still `Queued(token)`. If the actor
                // already moved to `Dispatching(token)`, ownership stays with the actor. A decision the
                // provider took whose card is still being written is in progress, not failed.
                if handle.cards.lock().unwrap().persist_waiting(request_id) {
                    "busy".into()
                } else {
                    "failed".into()
                }
            }
        }
    }
    /// Answers a pending provider or session-collab approval or question in any live chat
    /// (called by Telegram, Assistant cards, or AI `chat_answer_approval`).
    /// Awaits actor acknowledgement so HTTP/Telegram only report `"answered"` and record remembered
    /// approvals once the actor actually wrote the decision to the provider; returns `"failed"` on
    /// write/delivery failure or session deletion while queued, and `"stale"` only when the request
    /// is definitively no longer waiting.
    pub(crate) async fn answer_approval(
        &self,
        server: &Server,
        session_id: &str,
        request_id: &str,
        answer: &Value,
        by: &'static str,
    ) -> Option<String> {
        if server.vault.broker.has(request_id) || server.db_approvals.has(request_id) {
            return Some("stale".into());
        }
        let handle = self.handle(&format!("__assistant__/{session_id}")).or_else(|| {
            self.handles().into_iter().find(|h| {
                let sid_match = h.state.lock().unwrap()["sessionId"] == session_id;
                sid_match || h.preview.lock().unwrap().canonical.as_deref() == Some(session_id)
            })
        });
        let Some(handle) = handle else { return Some("stale".into()) };
        if handle.is_deleted() {
            return Some("stale".into());
        }
        // A card of a turn TS runs outside the chat socket is answered from its own chat only (TS `activeSessions`).
        if internal_turn_locked(&handle) {
            return Some("stale".into());
        }
        let approved = answer["approved"] == true;
        let remember = answer["remember"] == true;
        let until_task_closes = answer["untilTaskCloses"] == true;
        if server.collab_approvals.has(request_id) {
            let state_sid = handle.state.lock().unwrap()["sessionId"]
                .as_str()
                .unwrap_or("")
                .to_owned();
            let canonical = handle.preview.lock().unwrap().canonical.clone();
            let mut ids: Vec<&str> = vec![session_id];
            if !state_sid.is_empty() && state_sid != session_id {
                ids.push(&state_sid);
            }
            if let Some(ref c) = canonical {
                if !ids.contains(&c.as_str()) {
                    ids.push(c.as_str());
                }
            }
            return Some(
                if server
                    .collab_approvals
                    .settle_from_server(server, &ids, request_id, approved, remember, until_task_closes, by)
                {
                    "answered"
                } else {
                    "stale"
                }
                .into(),
            );
        }
        Some(self.answer_provider_card(&handle, request_id, answer, by).await)
    }
    pub(crate) fn clear_card(&self,project:&str,id:&str,request:&str,answer:Option<&str>){
        self.clear_card_as(project,id,request,answer,super::card_withdrawal::CardEnd::Ended)
    }
    /// `clear_card` for a card that ended without an answer in a known way (withdrawn, expired): recorded as that, as a
    /// database or vault card's end is (`finish_db_card`).
    pub(crate) fn clear_card_as(&self,project:&str,id:&str,request:&str,answer:Option<&str>,end:super::card_withdrawal::CardEnd){
        let Some(h)=self.0.lock().unwrap().get(&format!("{project}/{id}")).cloned() else{return};
        let ticket = h.reserve_unread();
        let promoted = {
            let mut state=h.state.lock().unwrap();
            let resolved = match answer {
                Some(a) => ResolvedCard::answered(a != "deny", Some("ws".into()), Some(json!({"answer": a}))),
                None => ResolvedCard::ended(false, end.reason(), true),
            };
            h.cards.lock().unwrap().finish(&mut state,&h.events,request,Some(resolved))
        };
        if let Some(card) = promoted {
            h.notify_approval(card, ticket);
        }
    }
    /// Whether the chat's app-server is still held (`preview.warm`): its next turn is checked against its own account
    /// (`codex_turn_guard`) rather than picking one afresh.
    #[cfg(test)]
    pub(crate) fn set_warm_for_test(&self, project:&str,id:&str,warm:bool) {
        let handle=self.0.lock().unwrap().get(&format!("{project}/{id}")).cloned().expect("a test handle");
        handle.preview.lock().unwrap().warm=warm;
    }
    /// Whether the chat's provider process is still warm (its next turn reuses it and keeps its account; ppm/232).
    pub(crate) fn is_warm(&self, project:&str,id:&str)->bool {
        let handle=self.0.lock().unwrap().get(&format!("{project}/{id}")).cloned();
        handle.is_some_and(|h|h.preview.lock().unwrap().warm)
    }
    pub(crate) fn collab_status(&self, project:&str,id:&str)->Value {
        let handle=self.0.lock().unwrap().get(&format!("{project}/{id}")).cloned();
        let Some(handle)=handle else{return json!({"phase":"idle"})};
        let state=handle.state.lock().unwrap();
        let preview=handle.preview.lock().unwrap();
        let pending=&state["pendingApproval"];
        let mut status=json!({"phase":state["phase"],"model":preview.model,"accountStatus":state["accountStatus"],"turnStop":state["turnStop"],"queueCount":state["queue"].as_array().map_or(0,Vec::len),"updatedAt":if state["phase"]=="idle"{preview.ended.clone()}else{Some(jiff::Timestamp::now().to_string())},
               "lastAssistantText":preview.last,"waitingFor":if pending.is_null(){None}else if pending["tool"]=="AskUserQuestion"{Some("question")}else{Some("approval")},
               "receivedAt":preview.received_ms});
        // ppm/232: the newest turn's stop, once idle and only if it is newer than the message last handed to this chat:
        // `turnStop` stays set until the next turn starts, so an older one would read as this message's.
        if state["phase"]=="idle" {
            let stop=&state["turnStop"];
            if let (Some(message),Some(at))=(stop["message"].as_str().filter(|m|!m.trim().is_empty()),stop["at"].as_i64()) {
                if at>preview.received_ms.unwrap_or(0) {status["lastError"]=json!({"message":message,"at":crate::session_trace::iso_ms(at)});}
            }
        }
        status
    }
    /// A Design chat's answer to `client_message_id`, matching TS `designAnswerReply`: returns `None`
    /// unless the last completed (non-cancelled) turn took that message and wrote non-empty text.
    pub(crate) fn design_answer_reply(&self, project: &str, id: &str, client_message_id: &str) -> Option<Value> {
        let handle = self.0.lock().unwrap().get(&format!("{project}/{id}")).cloned()?;
        let preview = handle.preview.lock().unwrap();
        let (ids, text, at) = preview.last_full_answer.as_ref()?;
        if !ids.iter().any(|x| x == client_message_id) || text.trim().is_empty() {
            return None;
        }
        Some(json!({"replied": true, "text": text, "sentAt": at}))
    }
    pub(crate) fn phase(&self, project:&str, id:&str)->Value{
        let handle=self.0.lock().unwrap().get(&format!("{project}/{id}")).cloned();
        let state=handle.map(|h|h.state.lock().unwrap().clone()).unwrap_or(Value::Null);
        let phase=state["phase"].as_str().unwrap_or("idle");
        let mut result=json!({"phase":phase,"running":phase!="idle"});
        if let Some(error)=state["lastError"].as_str(){result["lastError"]=json!(error);}
        result
    }
    /// Marks every open Assistant session for an `assistant_permissions` restart at its first idle point,
    /// mirroring `onAssistantSettingsSaved` / `restartForBindingIfIdle` in `ws/chat.ts`. Ordinary chats are untouched.
    pub(crate) fn on_assistant_permissions_changed(&self, server: &Server) {
        let targets: Vec<(String, Handle)> = self
            .0
            .lock()
            .unwrap()
            .iter()
            .filter_map(|(k, h)| {
                k.strip_prefix("__assistant__/")
                    .map(|id| (id.to_owned(), h.clone()))
            })
            .collect();
        for (id, handle) in targets {
            let aborted = {
                let state = handle.state.lock().unwrap();
                let mut preview = handle.preview.lock().unwrap();
                preview.binding_restart_pending = true;
                preview.restart_why = Some("assistant_permissions".into());
                consume_idle_restart(&state, &mut preview, handle.provider.as_str(), &id)
            };
            if let Some((trace_id, provider_id, reason)) = aborted {
                crate::session_trace::record_server_event(
                    server,
                    &trace_id,
                    None,
                    "server",
                    "ws",
                    Some(provider_id),
                    "turn_aborted",
                    &json!({"type": "turn_aborted", "reason": reason}),
                );
            }
        }
    }
    /// `applyChatPermissionMode`: stores a chat's new mode under every id it has had, tells the open chat (its tabs adopt it,
    /// `permission_mode_changed`), and puts it in force in the chat's live provider, a turn in progress included
    /// (`follow_mode_live`): Claude's CLI decides its next tool call in it, a Codex turn is stopped at a safe point and goes
    /// on in it. A provider that cannot, or refuses, keeps the mode it started in and is restarted at its first idle
    /// moment instead, so a turn already running finishes in the old mode. Answers the chat's id, and how the mode took
    /// effect: `live`, or a `restart` that happened now, will after the turn, or is not needed.
    pub(crate) async fn apply_permission_mode(
        &self,
        server: &Server,
        session: &str,
        mode: &str,
    ) -> Result<AppliedMode, api::Failure> {
        let id = self.canonical_of(session);
        let aliases = self.store_mode_under_aliases(server, &id, mode).await?;
        // An open chat is kept under its stored id, which an Antigravity or Cursor chat's listed id is not.
        let open: Vec<String> =
            self.entries().into_iter().filter_map(|(key, _)| key.rsplit_once('/').map(|(_, raw)| raw.to_owned())).collect();
        let live = aliases.iter().find(|a| open.contains(a)).map_or(session, String::as_str);
        let Some((raw, handle)) = self.adopt_mode(live, &id, mode) else {
            return Ok(AppliedMode { session_id: id, restart: "none", live: None, waiting_for_agent: false });
        };
        use super::live_mode::LiveSwitch;
        match self.follow_mode_live(server, &handle, &id, mode).await {
            Some(LiveSwitch::Taken { takes_effect, waiting_for_agent }) => {
                Ok(AppliedMode { session_id: id, restart: "none", live: Some(takes_effect), waiting_for_agent })
            }
            refused => {
                if let Some(LiveSwitch::Refused(why)) = refused {
                    log_warn!("chat", "session={id} mode {mode} could not go live ({why}); restarting at its first idle moment");
                }
                let restart = self.restart_for_mode(server, &handle, &raw, mode);
                Ok(AppliedMode { session_id: id, restart, live: None, waiting_for_agent: false })
            }
        }
    }
    /// A model and/or effort pick for a chat, from a caller that is not the chat's own tab (`session_set_model`). It
    /// takes the footer chip's path: the picks are kept for the chat under every id it has had (the turn reads them back
    /// at its start), an open chat follows through `take_pick`, and every tab is sent the chat's `session_state` so the
    /// chip shows them. A running turn is not touched: it finishes on the old picks and the next one starts on these.
    pub(crate) async fn apply_picks(
        &self,
        server: &Server,
        session: &str,
        model: &super::session_picks::Pick,
        effort: &super::session_picks::Pick,
    ) -> Result<AppliedPicks, api::Failure> {
        use super::session_picks::Pick;
        let id = self.canonical_of(session);
        let (store_id, chosen_model, chosen_effort) = (id.clone(), model.clone(), effort.clone());
        let aliases = api::db(server.clone(), move |db| {
            let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
            let mut aliases = super::permission_mode::mode_ids(&tx, &store_id)?;
            if !aliases.contains(&store_id) {
                aliases.push(store_id.clone());
            }
            for alias in &aliases {
                super::session_picks::apply_model(&tx, alias, &chosen_model)?;
                super::session_picks::apply_effort(&tx, alias, &chosen_effort)?;
            }
            tx.commit()?;
            Ok(aliases)
        })
        .await?;
        let open: Vec<String> =
            self.entries().into_iter().filter_map(|(key, _)| key.rsplit_once('/').map(|(_, raw)| raw.to_owned())).collect();
        let live = aliases.iter().find(|a| open.contains(a)).map_or(session, String::as_str);
        let Some((_, handle)) = self.open_entry(live, &id) else {
            return Ok(AppliedPicks { session_id: id, running: false });
        };
        let running = handle.state.lock().unwrap()["phase"] != "idle";
        if *model != Pick::Keep {
            take_pick(server, &handle, "set_model");
        }
        if *effort != Pick::Keep {
            take_pick(server, &handle, "set_effort");
        }
        if running && handle.provider == Provider::Claude {
            // The CLI that runs the turn is parked when it ends: the turn after it must not reuse it as it is.
            handle.preview.lock().unwrap().picks_stale = true;
        }
        let assistant = handle.project == "__assistant__";
        let mut frame = pick_answer(server, &handle, assistant).await;
        // A sequence number would make a tab that already holds it drop the frame (`replayed_through`).
        if let Some(o) = frame.as_object_mut() {
            o.remove("streamSeq");
        }
        let _ = handle.events.send(frame);
        log_info!("chat", "session={id} model/effort picks set from a session tool: model={:?} effort={:?}", model, effort);
        Ok(AppliedPicks { session_id: id, running })
    }
    /// A mode, stored for the chat under every id it has had. Answers those ids.
    async fn store_mode_under_aliases(&self, server: &Server, id: &str, mode: &str) -> Result<Vec<String>, api::Failure> {
        let (store_id, chosen) = (id.to_owned(), mode.to_owned());
        api::db(server.clone(), move |db| {
            let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
            let aliases = super::permission_mode::mode_ids(&tx, &store_id)?;
            for alias in &aliases {
                tx.execute(
                    "INSERT INTO chat_permission_modes(id,mode) SELECT id,?2 FROM chat_sessions WHERE id=?1
                     ON CONFLICT(id) DO UPDATE SET mode=excluded.mode",
                    rusqlite::params![alias, chosen],
                )?;
            }
            tx.commit()?;
            Ok(aliases)
        })
        .await
    }
    /// The open chat for `session` or `id`, with the id its key holds.
    fn open_entry(&self, session: &str, id: &str) -> Option<(String, Handle)> {
        let (key, handle) = self.entries().into_iter().find(|(key, handle)| {
            let Some((_, raw)) = key.rsplit_once('/') else { return false };
            raw == session || raw == id || handle.preview.lock().unwrap().canonical.as_deref() == Some(id)
        })?;
        let raw = key.rsplit_once('/').map_or(key.as_str(), |(_, raw)| raw).to_owned();
        Some((raw, handle))
    }
    /// The open chat adopts `mode` and tells its tabs, which take it over even over a mode picked earlier in the tab
    /// (otherwise their next message would send the old mode back).
    fn adopt_mode(&self, session: &str, id: &str, mode: &str) -> Option<(String, Handle)> {
        let (raw, handle) = self.open_entry(session, id)?;
        {
            let mut state = handle.state.lock().unwrap();
            state["permissionMode"] = json!(mode);
            handle.preview.lock().unwrap().mode_picks += 1;
        }
        let _ = handle.events.send(json!({"type": "permission_mode_changed", "sessionId": id, "mode": mode}));
        Some((raw, handle))
    }
    /// The live half of `applyChatPermissionMode` for a caller that cannot wait (`bootstrap/choices.rs`, inside a database
    /// closure): the open chat adopts the mode and tells its tabs, and a live subprocess in another mode restarts at its
    /// first idle moment.
    pub(crate) fn put_mode_in_force(&self, server: &Server, session: &str, id: &str, mode: &str) -> &'static str {
        let Some((raw, handle)) = self.adopt_mode(session, id, mode) else { return "none" };
        self.restart_for_mode(server, &handle, &raw, mode)
    }
    /// `restartForModeAtIdle`: a live subprocess that could not take a new mode keeps the one it started in, so it is
    /// restarted the way a binding change restarts it: at once when idle, else at its first idle moment. `none` when no
    /// subprocess is kept (the next turn starts in the mode) or it already runs in it, or is about to.
    fn restart_for_mode(&self, server: &Server, handle: &Handle, raw: &str, mode: &str) -> &'static str {
        let (aborted, restart) = {
            let state = handle.state.lock().unwrap();
            let mut preview = handle.preview.lock().unwrap();
            if !preview.warm || preview.target_mode() == Some(mode) {
                return "none";
            }
            preview.binding_restart_pending = true;
            preview.restart_why = Some("permission_mode".into());
            let aborted = consume_idle_restart(&state, &mut preview, handle.provider.as_str(), raw);
            (aborted, if preview.binding_restart_pending { "after-turn" } else { "now" })
        };
        if let Some((trace_id, provider_id, reason)) = aborted {
            crate::session_trace::record_server_event(
                server,
                &trace_id,
                None,
                "server",
                "ws",
                Some(provider_id),
                "turn_aborted",
                &json!({"type": "turn_aborted", "reason": reason}),
            );
        }
        restart
    }
    /// `followModeLive`: hands a chat's new mode to its live provider, the turn in progress included. Claude switches the
    /// running CLI (`set_permission_mode`; its hooks read the mode per call), Codex stops the turn at a safe point and goes on
    /// in it (`CodexModeState`). None when there is nothing to switch: no live provider, the mode is the one the chat is in or
    /// waits for, or the chat's mode is not the stored one's to decide (a PPM Assistant chat runs under its own policy and an
    /// extension-bound chat under its tool policy, both fixed when the subprocess starts).
    async fn follow_mode_live(&self, server: &Server, handle: &Handle, id: &str, mode: &str) -> Option<super::live_mode::LiveSwitch> {
        use super::live_mode::{cli_mode, CodexModeRequest, LiveSwitch, TakesEffect};
        if handle.project == "__assistant__" {
            return None;
        }
        let (bound, design) = {
            let id = id.to_owned();
            api::db(server.clone(), move |db| {
                let design = db.query_row("SELECT EXISTS(SELECT 1 FROM session_designs WHERE session_id=?)", [&id], |r| r.get::<_, bool>(0))?;
                Ok((super::mode_change::bound_with_tool_policy(db, &id)?, design))
            })
            .await
            .ok()?
        };
        if bound {
            return None;
        }
        match handle.provider {
            Provider::Claude => {
                let (controller, target) = {
                    let preview = handle.preview.lock().unwrap();
                    (preview.claude_control.clone(), preview.target_mode().map(str::to_owned))
                };
                let controller = controller?;
                if target.as_deref() == Some(mode) {
                    return None;
                }
                let wire = cli_mode(design, mode);
                // Picked from this moment: a call the running CLI asks about before it answers is already decided by it
                // when it lowers the mode (ppm/295).
                handle.preview.lock().unwrap().want_mode(wire);
                let asked = tokio::time::timeout(
                    std::time::Duration::from_secs(5),
                    controller.request(json!({"subtype": "set_permission_mode", "mode": wire}), true),
                )
                .await;
                match asked {
                    Ok(Ok(_)) => {}
                    Ok(Err(e)) => return Some(LiveSwitch::Refused(e.to_string())),
                    Err(_) => return Some(LiveSwitch::Refused("the CLI did not answer".into())),
                }
                // Recorded only once the CLI took it, so the hooks never act on a mode the CLI is not in.
                let mut preview = handle.preview.lock().unwrap();
                preview.set_cli_mode(wire);
                preview.live_mode = Some(live_mode_of(&handle.project, mode));
                preview.pending_live_mode = None;
                log_info!("chat", "session={id} permission mode is now {mode} in the running CLI");
                Some(LiveSwitch::now())
            }
            Provider::Codex => {
                let (sender, target, warm) = {
                    let preview = handle.preview.lock().unwrap();
                    (preview.codex_mode.clone(), preview.target_mode().map(str::to_owned), preview.warm)
                };
                if target.as_deref() == Some(mode) {
                    return None;
                }
                let Some(sender) = sender else {
                    // Idle: a Codex turn opens its own app-server under the stored mode, so the next turn starts in it.
                    if !warm {
                        return None;
                    }
                    let mut preview = handle.preview.lock().unwrap();
                    preview.live_mode = Some(live_mode_of(&handle.project, mode));
                    preview.pending_live_mode = None;
                    return Some(LiveSwitch::next_turn());
                };
                let (reply, answer) = tokio::sync::oneshot::channel();
                if sender.send(CodexModeRequest { mode: mode.to_owned(), reply }).is_err() {
                    return Some(LiveSwitch::Refused("the turn ended".into()));
                }
                let switched = match tokio::time::timeout(std::time::Duration::from_secs(10), answer).await {
                    Ok(Ok(switched)) => switched,
                    _ => LiveSwitch::Refused("the turn did not answer".into()),
                };
                if let LiveSwitch::Taken { takes_effect, .. } = &switched {
                    // A provider that stops the turn first keeps the old policy until then, and says when it is gone.
                    let mut preview = handle.preview.lock().unwrap();
                    if *takes_effect == TakesEffect::SafePoint {
                        preview.pending_live_mode = Some(mode.to_owned());
                    } else {
                        preview.live_mode = Some(live_mode_of(&handle.project, mode));
                        preview.pending_live_mode = None;
                    }
                }
                Some(switched)
            }
            _ => None,
        }
    }
    /// The socket doors' half of `applyChatPermissionMode` (the mode picker, and a message carrying another mode) for a mode
    /// already stored: switch the live provider, or restart it at its first idle moment when it cannot switch
    /// (`followModeOrRestart`). A person's tab only: the caller checks (`live_mode::by_person`).
    async fn follow_mode_or_restart(
        &self,
        server: &Server,
        handle: &Handle,
        session: &str,
        id: &str,
        mode: &str,
    ) -> Option<super::live_mode::LiveSwitch> {
        let switched = self.follow_mode_live(server, handle, id, mode).await;
        if let Some(super::live_mode::LiveSwitch::Refused(why)) = &switched {
            let restart = self.restart_for_mode(server, handle, session, mode);
            log_warn!("chat", "session={id} mode {mode} could not go live ({why}); restart {restart}");
        }
        switched
    }
    /// The mode picker, and a person's message carrying another mode: the chat keeps the mode, its tabs adopt it (`tell_tabs`,
    /// for the picker; a message's own tab already holds it) and the live provider takes it before the message reaches it.
    /// `except_socket`: the picker's own tab, which already shows the pick, is not told (TS b39b1f736: the picker tells every
    /// tab but its own).
    async fn pick_mode(&self, server: &Server, handle: &Handle, session: &str, mode: &str, tell_tabs: bool, except_socket: Option<u64>) -> Option<super::live_mode::LiveSwitch> {
        let id = handle.preview.lock().unwrap().canonical.clone().unwrap_or_else(|| session.to_owned());
        if let Err(e) = self.store_mode_under_aliases(server, &id, mode).await {
            log_warn!("chat", "session={id} could not save permission mode: {}", e.1);
            return None;
        }
        {
            let mut state = handle.state.lock().unwrap();
            state["permissionMode"] = json!(mode);
            // The picker's choice is a pick; a person's message carrying a mode is that message's own (ppm/297).
            if tell_tabs {
                handle.preview.lock().unwrap().mode_picks += 1;
            }
        }
        if tell_tabs {
            let mut changed = json!({"type": "permission_mode_changed", "sessionId": id, "mode": mode});
            if let Some(socket) = except_socket {
                changed["_exceptSocket"] = json!(socket);
            }
            let _ = handle.events.send(changed);
        }
        self.follow_mode_or_restart(server, handle, session, &id, mode).await
    }
    /// Completes a deferred restart once `project/id` is idle with no pending approval or queued messages.
    pub(crate) fn restart_if_idle(&self, server: &Server, project: &str, id: &str) {
        let Some(handle) = self.0.lock().unwrap().get(&format!("{project}/{id}")).cloned() else {
            return;
        };
        let aborted = {
            let state = handle.state.lock().unwrap();
            let mut preview = handle.preview.lock().unwrap();
            consume_idle_restart(&state, &mut preview, handle.provider.as_str(), id)
        };
        if let Some((trace_id, provider_id, reason)) = aborted {
            crate::session_trace::record_server_event(
                server,
                &trace_id,
                None,
                "server",
                "ws",
                Some(provider_id),
                "turn_aborted",
                &json!({"type": "turn_aborted", "reason": reason}),
            );
        }
    }
    /// `handleMcpAuthorized` (`chat-mcp-sign-in-sync.ts`): a sign-in finished, so in every chat that lists the server as needing one the
    /// server leaves the list (told to the chat's clients at once) and the chat's own CLI reconnects it, since the CLI keeps reporting
    /// `needs-auth` until asked. A server the CLI still calls `needs-auth` goes back on the list; anything else is left to the next
    /// `init`. TS may also release an idle CLI that still cannot see the tokens, but its `canDrop` needs `isStreamingActive` false,
    /// which no CLI that is alive between turns has, so that branch never runs and is not ported.
    pub(crate) fn mcp_signed_in(&self, server_name: &str) {
        for (_, handle) in self.entries() {
            // Every chat: a refusal after this sign-in is news again (TS `handleMcpAuthorized`).
            handle.preview.lock().unwrap().mcp_calls.signed_in(server_name);
            // An internal turn (group, schedule, proxy) is not in TS's `activeSessions`.
            if handle.is_deleted() || handle.preview.lock().unwrap().origin == Some(crate::assistant::full_mode::TurnOrigin::Internal) {
                continue;
            }
            let rest = {
                let mut state = handle.state.lock().unwrap();
                let listed: Vec<String> = state["mcpNeedsAuth"].as_array().into_iter().flatten().filter_map(|n| n.as_str().map(str::to_owned)).collect();
                if !listed.iter().any(|n| n == server_name) {
                    continue;
                }
                let rest: Vec<String> = listed.into_iter().filter(|n| n != server_name).collect();
                state["mcpNeedsAuth"] = json!(rest);
                rest
            };
            let _ = handle.events.send(json!({"type": "mcp_status", "needsAuth": rest}));
            let controller = handle.preview.lock().unwrap().claude_control.clone();
            let (state, events, name) = (handle.state.clone(), handle.events.clone(), server_name.to_owned());
            tokio::spawn(async move {
                if reconnect_mcp_server(controller, &name).await.as_deref() != Some("needs-auth") {
                    return;
                }
                let again = {
                    let mut state = state.lock().unwrap();
                    let mut listed: Vec<String> = state["mcpNeedsAuth"].as_array().into_iter().flatten().filter_map(|n| n.as_str().map(str::to_owned)).collect();
                    if !listed.contains(&name) {
                        listed.push(name);
                    }
                    state["mcpNeedsAuth"] = json!(listed);
                    listed
                };
                let _ = events.send(json!({"type": "mcp_status", "needsAuth": again}));
            });
        }
    }
    /// Releases idle / memory-waiting / memory-pressured chat subprocesses (`releaseQuietSubprocesses`).
    pub(crate) fn release_quiet_subprocesses(
        &self,
        server: &Server,
        idle_minutes: u64,
        pressure: crate::memory_guard::idle_release::MemoryPressure,
        waits: &crate::memory_guard::waits::MemoryWaits,
        now_ms: i64,
    ) -> Vec<crate::memory_guard::idle_release::ReleasePick> {
        use crate::memory_guard::idle_release::{select_idle_releases, QuietSession};
        let snapshot: Vec<(String, Handle)> = self
            .0
            .lock()
            .unwrap()
            .iter()
            .map(|(k, h)| (k.clone(), h.clone()))
            .collect();
        let mut quiet = Vec::new();
        let mut by_key: HashMap<String, Handle> = HashMap::new();
        for (key, handle) in snapshot {
            if handle.is_deleted() {
                continue;
            }
            let state = handle.state.lock().unwrap();
            let preview = handle.preview.lock().unwrap();
            let busy = state["phase"] != "idle"
                || !state["pendingApproval"].is_null()
                || state["queue"].as_array().is_some_and(|q| !q.is_empty())
                || !preview.running_tasks.is_empty()
                || preview.background_followup_active;
            if busy || !preview.warm {
                continue;
            }
            let raw_id = state["sessionId"].as_str().unwrap_or("").to_owned();
            let canon = preview.canonical.clone();
            if waits.recently_woken(&raw_id, now_ms)
                || canon.as_deref().is_some_and(|c| waits.recently_woken(c, now_ms))
            {
                continue;
            }
            let waiting_for_memory = waits.is_waiting(&raw_id)
                || canon.as_deref().is_some_and(|c| waits.is_waiting(c));
            quiet.push(QuietSession {
                session_id: key.clone(),
                quiet_since: preview.quiet_since.unwrap_or(now_ms),
                waiting_for_memory,
            });
            drop(preview);
            drop(state);
            by_key.insert(key, handle);
        }
        let picks = select_idle_releases(&quiet, now_ms, idle_minutes, pressure);
        let mut released = Vec::new();
        for pick in picks {
            let Some(handle) = by_key.get(&pick.session_id) else {
                continue;
            };
            if release_warm(server, handle, pick.why.as_str()) {
                released.push(pick);
            }
        }
        released
    }
    /// Every open chat with background work, or whose CLI PPM holds between turns, and why it is held: what the PPM
    /// Assistant's `background_work` tool lists (ppm/371). Chats with background work come first. Commands are passed
    /// through the log secret rules.
    pub(crate) fn background_snapshot(&self) -> Vec<Value> {
        let snapshot: Vec<Handle> = self.0.lock().unwrap().values().cloned().collect();
        let mut busy = Vec::new();
        let mut warm = Vec::new();
        for handle in snapshot {
            if handle.is_deleted() {
                continue;
            }
            let state = handle.state.lock().unwrap();
            let p = handle.preview.lock().unwrap();
            let shells: Vec<Value> = p
                .shells
                .list()
                .into_iter()
                .filter(|s| s["status"] != "stopped")
                .map(|mut s| {
                    let command = crate::logs::redact::redact_log_text(s["command"].as_str().unwrap_or(""));
                    s["command"] = json!(crate::chat::background_wake::clip_command(&command));
                    s
                })
                .collect();
            let tasks: Vec<Value> = p
                .live_tasks
                .iter()
                .cloned()
                .map(|mut t| {
                    if let Some(d) = t["description"].as_str().map(crate::logs::redact::redact_log_text) {
                        t["description"] = json!(d);
                    }
                    t
                })
                .collect();
            let background = !p.running_tasks.is_empty() || !p.live_tasks.is_empty() || !shells.is_empty();
            if !background && !p.background_followup_active && !p.warm {
                continue;
            }
            let held = if background {
                "a background task runs in it: PPM keeps its CLI (a memory_wait does not release it, that would end the task)"
            } else if p.background_followup_active {
                "its CLI is answering the end of a background task"
            } else {
                "kept warm between turns (released when idle, under memory pressure or on memory_wait)"
            };
            let entry = json!({
                "sessionId": p.canonical.clone().unwrap_or_else(|| state["sessionId"].as_str().unwrap_or("").to_owned()),
                "project": handle.project,
                "provider": handle.provider.as_str(),
                "phase": state["phase"],
                "cliHeld": held,
                "backgroundTasks": tasks,
                "runningShells": shells,
                "taskEndsNotYetAnswered": p.task_ends.len(),
            });
            if background || p.background_followup_active { busy.push(entry) } else { warm.push(entry) }
        }
        busy.extend(warm);
        busy
    }
    /// `enforceWarmIdleCap`: past `MAX_WARM_IDLE` chats holding a Claude CLI with no tab watching, the longest quiet
    /// lose theirs (`warm_idle_cap`).
    pub(crate) fn enforce_warm_idle_cap(&self, server: &Server) {
        let snapshot: Vec<(String, Handle)> = self.0.lock().unwrap().iter().map(|(k, h)| (k.clone(), h.clone())).collect();
        let mut idle = Vec::new();
        let mut by_key: HashMap<String, Handle> = HashMap::new();
        for (key, handle) in snapshot {
            if handle.is_deleted() || handle.provider != Provider::Claude || handle.events.receiver_count() > 0 {
                continue;
            }
            let quiet_since = {
                let state = handle.state.lock().unwrap();
                let preview = handle.preview.lock().unwrap();
                let busy = state["phase"] != "idle"
                    || !state["pendingApproval"].is_null()
                    || state["queue"].as_array().is_some_and(|q| !q.is_empty())
                    || !preview.running_tasks.is_empty()
                    || preview.background_followup_active;
                if busy || !preview.warm || preview.claude_control.is_none() {
                    continue;
                }
                preview.quiet_since.unwrap_or(0)
            };
            idle.push((key.clone(), quiet_since));
            by_key.insert(key, handle);
        }
        for key in super::claude_warm::warm_idle_evictions(idle, super::claude_warm::MAX_WARM_IDLE) {
            if let Some(handle) = by_key.get(&key) {
                release_warm(server, handle, "warm_idle_cap");
            }
        }
    }
}

/// TS `abortQuery(…, "set_model" | "set_effort" | "set_thinking")`, which needs only an idle chat: the kept CLI goes at
/// once, or, while background work keeps it, is marked so the next turn starts a new one with the chat's picks.
fn release_warm_for_pick(server: &Server, handle: &Handle, why: &str) {
    if release_warm_beside(server, handle, why, true) {
        return;
    }
    let state = handle.state.lock().unwrap();
    let mut preview = handle.preview.lock().unwrap();
    if preview.warm && state["phase"] == "idle" {
        preview.picks_stale = true;
    }
}

/// What a model or effort pick does to the chat it was made for, the same whether the footer chip sent it (`set_model`,
/// `set_effort`) or `session_set_model` did: a new model drops what the chat's CLI said of its effort levels, and a
/// Claude CLI kept between turns goes (`release_warm_for_pick`), so the next turn starts on the chat's picks.
fn take_pick(server: &Server, handle: &Handle, why: &str) {
    if why == "set_model" {
        handle.preview.lock().unwrap().effort_status = None;
    }
    if handle.provider == Provider::Claude {
        release_warm_for_pick(server, handle, why);
    }
}

/// Marks an idle warm chat cold for `why`, tells its actor to drop the subprocess and records PPM's stop in the trace;
/// false when the chat got busy or cold meanwhile.
fn release_warm(server: &Server, handle: &Handle, why_str: &str) -> bool {
    release_warm_beside(server, handle, why_str, false)
}

/// `release_warm`, also ending a CLI that only background work keeps (`background`): TS `abortQuery` for a pick needs
/// only an idle chat, so the answered turn still reading its tasks, or the follow-up turn the CLI opened by itself when
/// one ended (the chat reads idle until it writes), ends with the CLI.
fn release_warm_beside(server: &Server, handle: &Handle, why_str: &str, background: bool) -> bool {
    let trace_id = {
        let state = handle.state.lock().unwrap();
        let mut preview = handle.preview.lock().unwrap();
        let busy = state["phase"] != "idle"
            || !state["pendingApproval"].is_null()
            || state["queue"].as_array().is_some_and(|q| !q.is_empty())
            || (!background && (!preview.running_tasks.is_empty() || preview.background_followup_active));
        if busy || !preview.warm {
            None
        } else {
            preview.warm = false;
            preview.teardown_reason = Some(why_str.to_owned());
            preview.trace_run_ended = true;
            let sid = preview
                .canonical
                .clone()
                .unwrap_or_else(|| state["sessionId"].as_str().unwrap_or("").to_owned());
            Some(sid)
        }
    };
    let Some(sid) = trace_id else {
        return false;
    };
    let _ = handle
        .commands
        .try_send(json!({"type": "release_idle", "reason": why_str}));
    if !sid.is_empty() {
        crate::session_trace::record_server_event(
            server,
            &sid,
            None,
            "server",
            "ws",
            Some(handle.provider.as_str()),
            "turn_aborted",
            &json!({"type": "turn_aborted", "reason": why_str}),
        );
    }
    true
}

/// `reconnectMcpServer` (`claude-agent-sdk.ts`): reconnects one MCP server inside a chat's live CLI and answers its status
/// afterwards; `None` when the chat has no live CLI or the CLI does not say.
async fn reconnect_mcp_server(controller: Option<crate::claude::Controller>, name: &str) -> Option<String> {
    let controller = controller?;
    let limit = std::time::Duration::from_secs(60);
    match tokio::time::timeout(limit, controller.request(json!({"subtype": "mcp_reconnect", "serverName": name}), false)).await {
        Ok(Ok(_)) => {}
        Ok(Err(e)) => log_warn!("mcp-sign-in", "reconnect of {name} failed: {e}"),
        Err(_) => log_warn!("mcp-sign-in", "reconnect of {name} timed out"),
    }
    let all = tokio::time::timeout(limit, controller.request(json!({"subtype": "mcp_status"}), false)).await.ok()?.ok()?;
    all["mcpServers"].as_array()?.iter().find(|s| s["name"] == name)?["status"].as_str().map(str::to_owned)
}

/// TS `claude-agent-sdk.ts` ("prompt_suggestion"): the CLI's guess at the next prompt (`promptSuggestions`), written
/// after a turn's `result`; a blank or missing one is none.
fn prompt_suggestion_text(frame: &Value) -> Option<String> {
    let suggestion = crate::basic::appearance::js_trim(frame["suggestion"].as_str()?);
    (!suggestion.is_empty()).then(|| suggestion.to_owned())
}

/// Extracts `msg.status ?? msg.patch?.status` matching `claude-agent-sdk.ts:2218`.
fn task_status(frame: &Value) -> Option<&str> {
    frame["status"]
        .as_str()
        .or_else(|| frame["patch"]["status"].as_str())
}

/// Terminal background task statuses matching `TERMINAL_TASK_STATUSES` in `chat-background-tasks.ts`.
fn is_terminal_task_status(status: Option<&str>) -> bool {
    matches!(status, Some("completed" | "failed" | "stopped" | "killed"))
}

/// Folds one `task_started` / `task_updated` / `task_notification` event into a tracked task set,
/// matching `noteTaskEvent` in `chat-background-tasks.ts`: terminal statuses remove the id; non-terminal
/// statuses add only on `task_started` and preserve tracked tasks on `task_updated` / `task_notification`.
fn note_task_event(
    running: &mut std::collections::HashSet<String>,
    subtype: &str,
    task_id: Option<&str>,
    status: Option<&str>,
) -> bool {
    let Some(id) = task_id.filter(|s| !s.is_empty()) else {
        return false;
    };
    if is_terminal_task_status(status) {
        return running.remove(id);
    }
    if subtype != "task_started" {
        return false;
    }
    running.insert(id.to_owned())
}

/// The CLI that ran the chat's background work is gone, so none of it still runs (TS, when the consumer ends:
/// `markAllStopped` and `broadcastBackgroundRegistry`, `clearBackgroundTasks` and `broadcastLiveTasks`, and
/// `bashOutputSpy.stopAllForSession`). Each list is said only when it changes what a tab shows: TS also sends both
/// unchanged.
fn end_live_tasks(preview: &Mutex<Preview>, events: &broadcast::Sender<Value>, session_id: &str) {
    let (had, shells) = {
        let mut p = preview.lock().unwrap();
        let shells = p.shells.mark_all_stopped().then(|| super::background_shells::frame(session_id, &p.shells));
        p.bash_spies.stop_all();
        (std::mem::take(&mut p.live_tasks), shells)
    };
    if let Some(frame) = shells {
        let _ = events.send(frame);
    }
    if !had.is_empty() {
        let _ = events.send(super::live_tasks::frame(session_id, &[]));
    }
}

/// TS `kill_background_shell` when the live CLI cannot stop the shell: an instruction for the model to call KillShell,
/// read next (TS pushes it with `priority: "next"`, or starts a turn with it when no turn runs). PPM sends it, not a
/// person (`_systemTurn`), and TS shows it on no device (`_noEcho`: no `user_message`, no queue entry); the transcript keeps
/// it, so a reload shows it on both.
pub(super) fn kill_shell_turn(shell_id: &str) -> Value {
    let instruction = format!("Call the KillShell tool with task_id \"{shell_id}\" to stop that background command, then reply with just \"Stopped.\".");
    json!({"type":"message","content":instruction,"priority":"next","_systemTurn":true,"_noEcho":true})
}

/// TS `broadcastBackgroundRegistry`: the chat's shells as they stand now.
fn send_shells(preview: &Mutex<Preview>, events: &broadcast::Sender<Value>, session_id: &str) {
    let frame = super::background_shells::frame(session_id, &preview.lock().unwrap().shells);
    let _ = events.send(frame);
}

fn consume_idle_restart(
    state: &Value,
    preview: &mut Preview,
    provider_id: &'static str,
    session_id: &str,
) -> Option<(String, &'static str, String)> {
    if !preview.binding_restart_pending {
        return None;
    }
    let busy = state["phase"] != "idle"
        || !state["pendingApproval"].is_null()
        || state["queue"].as_array().is_some_and(|q| !q.is_empty())
        || !preview.running_tasks.is_empty()
        || preview.background_followup_active;
    if busy {
        return None;
    }
    preview.binding_restart_pending = false;
    let reason = preview
        .restart_why
        .take()
        .unwrap_or_else(|| "extension_binding".into());
    if !preview.warm {
        return None;
    }
    preview.warm = false;
    preview.teardown_reason = Some(reason.clone());
    // The provider session goes: its trace run ends with it, so the next message opens a fresh run.
    preview.trace_run_ended = true;
    let trace_id = preview
        .canonical
        .clone()
        .unwrap_or_else(|| session_id.to_owned());
    Some((trace_id, provider_id, reason))
}
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Offer {
    Shown,
    NoChat,
    Busy,
}
/// Where a live chat's cards belong, as the Assistant's mirror reads it.
pub(crate) struct CardPlace {
    pub(crate) project_name: String,
    pub(crate) project_path: String,
    pub(crate) provider_id: String,
    /// The request of the card in front of the chat now.
    pub(crate) showing: Option<String>,
    pub(crate) extension_turn: bool,
}

/// `entry.liveMode = effectivePermissionMode(…)`: the mode a turn's subprocess starts in, which for the PPM Assistant is
/// always `default`, whatever the provider's setting or the message asked for.
fn live_mode_of(project: &str, mode: &str) -> String {
    if project == "__assistant__" { "default".into() } else { mode.to_owned() }
}

/// How many `turn_started` bindings a chat keeps for late joiners (TS `MAX_TURN_BINDINGS`).
const MAX_TURN_BINDINGS: usize = 50;

#[derive(Default)]
struct Preview {
    /// The PPM tool servers the chat's running provider process or session was started with (`feature_hints::Attached`),
    /// for the "PPM features" entry of a message that goes into it.
    ppm_servers: Option<super::feature_hints::Attached>,
    /// TS `entry.effortStatus`: what the chat's Claude CLI last said about the effort it sends, asked at each turn's
    /// `init`; dropped by `set_model`, when the settings files stand in again.
    effort_status: Option<Value>,
    /// The models the running Claude CLI's `initialize` answer listed, with the levels each takes.
    cli_models: Value,
    canonical: Option<String>,
    turn_id: Option<String>,
    /// When the phase last left idle (ms since epoch); cleared when it returns to idle.
    running_since: Option<i64>,
    /// When the chat last became idle (ms since epoch); cleared when a turn starts.
    quiet_since: Option<i64>,
    /// When a session tool last handed this chat a message (ms since epoch), set before the actor takes it (ppm/232).
    received_ms: Option<i64>,
    stream_start: Option<i64>,
    model: Option<String>,
    ended: Option<String>,
    last: Option<String>,
    current: String,
    final_text: String,
    final_units: usize,
    /// Client message ids that belonged to the running turn (initial + steered).
    turn_client_ids: Vec<String>,
    /// Client ids of every message the actor took since a run last settled its senders' waits (`settle_collab_waits`):
    /// the ones pushed into the running CLI and read by it, in this turn or in the turns it rolled on to, never begin a
    /// run of their own, so the run's first message cannot name them.
    taken_since_settled: Vec<String>,
    /// Internal messages their sender gave up on before their turn (`DeliveryChat::withdraw`): dropped when the actor
    /// would take them.
    withdrawn: std::collections::HashSet<String>,
    /// The client id of the message the actor took last (from the queue, or as it arrived), written after the event that
    /// starts its turn, for an internal turn's reader that fell behind the events (`DeliveryChat::taken`).
    taken: Option<String>,
    /// Final-answer text of the running turn, up to 24,000 chars (+1 sentinel) for Design replies.
    full_answer_buf: String,
    full_answer_chars: usize,
    /// Snapshot of the last completed turn's answer `(clientMessageIds, text, sentAt)`.
    last_full_answer: Option<(Vec<String>, String, String)>,
    space: bool,
    /// Who opened the running turn, as the server saw its first message (`None` between turns).
    origin: Option<crate::assistant::full_mode::TurnOrigin>,
    /// Extension / headless turn notification controls.
    is_extension: bool,
    notify_on_done: bool,
    /// Who will own the next turn opened from the queue behind the running turn (`nextTurnOrigin`).
    next_origin: Option<crate::assistant::full_mode::TurnOrigin>,
    /// The extension (or `rest`) whose turn is running, while `is_extension` (TS `entry.extensionId`).
    extension_owner: Option<String>,
    /// The extension of the first extension message waiting in the queue (TS `queuedExtensionTurn`).
    queued_extension: Option<String>,
    /// Extension and REST messages waiting for the actor's verdict as they leave the channel (`CommandInbox::admit`).
    admissions: HashMap<u64, tokio::sync::oneshot::Sender<Result<(), String>>>,
    next_admission: u64,
    /// The mode the provider's running turn started in (`entry.liveMode`); read only while the chat is not idle.
    live_mode: Option<String>,
    /// A mode the live provider took for a safe point (`LiveSwitch::Taken` `SafePoint`) and has not put in force yet: the turn
    /// that keeps `live_mode` is still running (`pendingLiveMode`). A later change is compared with this, not with `live_mode`,
    /// or changing back before the stop would be skipped. Cleared when that turn ends and when a turn starts.
    pending_live_mode: Option<String>,
    /// The mode the chat's Claude CLI is in now: the one it started in, then the one `set_permission_mode` put it in. The CLI's
    /// hooks and `canUseTool` answers read it per call (`cli_mode_now`).
    cli_mode: Option<&'static str>,
    /// The mode last picked for the chat while its Claude CLI runs, until the CLI takes it (ppm/295). Calls are decided in
    /// the stricter of this and `cli_mode`: a lowering holds from the moment it is picked, even if the CLI refuses it
    /// (it is then restarted at its first idle moment); a raise only once the CLI took it.
    wanted_mode: Option<&'static str>,
    /// How many modes were picked for the chat (the picker, a manager's or the Assistant's change, a setting that moved it),
    /// never counting a message's own mode. A message is stamped with it as it waits (`_modePicks`): one picked after it
    /// wins over the mode the message was sent with (ppm/297).
    mode_picks: u64,
    /// The mode each recent tool call was decided in, by `tool_use_id`, oldest first: the CLI asks several hooks about one
    /// call, each standing aside in the modes it is not for, and a change between two must not leave none asking.
    call_modes: std::collections::VecDeque<(String, &'static str)>,
    /// The mode calls are decided in is Bypass, readable without this lock by the CLI's shell capture (`ShellCapture`).
    cli_bypass: Arc<std::sync::atomic::AtomicBool>,
    /// Mode changes for the Codex turn that is running: its loop owns the tool calls and the approvals a safe point is judged by.
    codex_mode: Option<mpsc::UnboundedSender<super::live_mode::CodexModeRequest>>,
    /// The mode a Codex turn was stopped for with nothing queued behind it: PPM continues the chat in it (`mode_continue`).
    mode_continue: Option<String>,
    /// Whether this session has completed a turn and holds warm state (mirrors TS `hasStreamingSession`).
    warm: bool,
    /// Deferred subprocess restart waiting for the session's next idle moment.
    binding_restart_pending: bool,
    /// `set_model`, `set_effort` or `set_thinking` changed a pick while the kept Claude CLI could not go (background work
    /// still runs in it): TS has already torn that CLI down, so the next turn must not take it with the old picks.
    picks_stale: bool,
    /// Why a pending restart was requested (e.g. `"assistant_permissions"`).
    restart_why: Option<String>,
    /// A restart tore the provider session down while idle; the trace run ends before the next message.
    trace_run_ended: bool,
    /// Why the session was last torn down; reported once as `coldReason` on the next turn's usage.
    teardown_reason: Option<String>,
    /// SDK background task ids currently running in the live CLI subprocess (mirrors TS `runningTaskIds`).
    running_tasks: std::collections::HashSet<String>,
    /// The CLI's last `background_tasks_changed` list, what the footer's Tasks tab shows (TS `entry.liveTasks`): kept
    /// while that CLI lives, between turns too, and emptied once it is gone (`end_live_tasks`).
    live_tasks: Vec<Value>,
    /// The git worktree the chat's CLI reported working in (TS `entry.worktree`), and the name a new Claude chat's first
    /// message asked one under (`entry.worktreeRequest`), until the CLI reports it.
    worktree: Option<Value>,
    worktree_request: Option<String>,
    /// The chat's background commands for the shell bar (TS `backgroundShellRegistry`, one per chat): kept for the
    /// entry's life, each marked stopped once the CLI that ran it is gone.
    shells: super::background_shells::Shells,
    /// The spies streaming the chat's running Bash/PowerShell commands as `bash_output` (TS `bashOutputSpy`).
    bash_spies: super::bash_output::Spies,
    /// Set once a background task notification arrives after `done` until the follow-up turn ends.
    background_followup_active: bool,
    /// The background tasks that ended since the last turn a message started (ppm/371): what PPM tells the chat when
    /// its CLI could not answer them itself (`background_wake`).
    task_ends: Vec<super::background_wake::TaskEnd>,
    /// Whether this chat owes the user a "Chat completed" (ppm/108).
    done_gate: crate::notifications::chat_notify::DoneGate,
    /// The answered-card notes each Assistant message's context told, taken off the queue when that message's turn
    /// starts (`shared_context::card_notes_pending`).
    card_notes: super::shared_context::card_notes_pending::PendingCardNotes,
    /// What the CLI's last `init` said of each MCP server, and which refused calls this chat was already told about
    /// (TS `chat-mcp-blocked-calls.ts`): a sign-in notice is made only when the chat really calls a tool that is refused.
    mcp_calls: crate::assistant::mcp_sign_in_notice::CallState,
    /// The live Claude CLI's control channel, while one runs for this chat (`/btw`, `/context-usage`).
    claude_control: Option<crate::claude::Controller>,
    /// What the chat's context is measured by, for `done`'s `contextWindowPct`; kept across turns.
    context: super::context_meter::ContextMeter,
    /// The chat's last turn as this process saw it, for the greeting's `promptCache` (TS `entry.lastTurn*`).
    prompt_cache: super::prompt_cache::Memory,
    /// The last 50 `turn_started` bindings a late joiner needs to name its own messages' turns (TS `entry.turnBindings`).
    turn_bindings: Vec<Value>,
    /// The chat's last request and a person's last words, which Smart's judge reads.
    requests: super::smart::LastRequests,
    /// The sockets waiting for their `queue_take_back` answer, which TS sends the asking socket alone (`_replyId`).
    take_back_replies: HashMap<u64, tokio::sync::oneshot::Sender<Value>>,
    next_take_back: u64,
    /// Names the Codex thread through the app-server a running Codex turn holds (TS `setThreadName`, which needs a live
    /// app-server with the thread). Set while that turn's loop runs, so a name sent between turns finds nobody.
    codex_name: Option<mpsc::UnboundedSender<()>>,
    /// The name waiting for an app-server that holds the thread: set by `Chats::name_codex_thread`, taken by whichever
    /// comes first of the running turn's loop and the next turn's start (after `thread/resume`).
    codex_name_held: Option<String>,
}

/// What became of a name given to a Codex chat (`Chats::name_codex_thread`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Named {
    /// A running turn was told to send it now.
    Sent,
    /// Kept for the chat's next turn.
    Held,
    /// Nothing can carry it.
    No,
}

/// Clears `Preview::codex_name` when the Codex turn that set it ends, however it ends.
struct CodexNameSlot(Arc<Mutex<Preview>>);
impl Drop for CodexNameSlot {
    fn drop(&mut self) {
        if let Ok(mut preview) = self.0.lock() {
            preview.codex_name = None;
        }
    }
}

/// Takes the Codex turn's mode channel away when the turn ends, however it ends, and puts a mode it was stopping for in force
/// (the old policy went with the turn: `mode_applied`).
struct CodexModeSlot(Arc<Mutex<Preview>>);
impl Drop for CodexModeSlot {
    fn drop(&mut self) {
        if let Ok(mut preview) = self.0.lock() {
            preview.codex_mode = None;
            preview.mode_applied();
        }
    }
}

/// The mode a Claude CLI runs in for a chat asked to run in `mode`: the PPM Assistant's CLI always runs in `default`
/// (its own policy decides each call), and a chat an extension bound with a tool policy in `acceptEdits` unless
/// `default` was asked for. A message joins a running CLI when it would run in the mode that CLI is in, so it is
/// compared through this, never by the chat's mode alone: an Assistant message asking for `bypassPermissions` still
/// joins its `default` CLI.
fn cli_permission_mode(restricted: bool, policy_bound: bool, mode: &str) -> &str {
    if restricted {
        "default"
    } else if policy_bound && mode != "default" {
        "acceptEdits"
    } else {
        mode
    }
}

/// The mode the chat's Claude CLI is in now, which its hooks and approval answers follow (`LivePermissionMode.mode`).
fn cli_mode_now(preview: &Mutex<Preview>, started_in: &'static str) -> &'static str {
    preview.lock().unwrap().judged_mode(started_in)
}

/// The turn loop decides whether a wake can start. It must never enqueue one behind a user turn.
struct WakeRequest {
    message: Value,
    accepted: tokio::sync::oneshot::Sender<bool>,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ApprovalAck {
    Answered,
    Stale,
    Failed,
}

type AckMap = Arc<Mutex<HashMap<u64, tokio::sync::oneshot::Sender<ApprovalAck>>>>;

/// The prompt a retry sends the new CLI, as TS's `buildRetryMsg` does: without the `uuid` (or `priority`) it was first
/// sent with. The new CLI resumes a transcript that already holds that uuid and skips the message as a duplicate, so
/// the turn would never run (ppm/56).
fn retry_frame(frame: &Value) -> Value {
    let mut frame = frame.clone();
    if let Some(fields) = frame.as_object_mut() {
        fields.remove("uuid");
        fields.remove("priority");
    }
    frame
}

/// Where a chat's transcript stood just before PPM pushed the prompt an attempt answers: `None` for a file that did not
/// exist yet. An attempt an account refused before writing anything is put back to this point before the retry sends
/// the prompt again, so the model reads it once (ppm/339: three refusing accounts left four copies in one turn).
fn transcript_mark(path: &std::path::Path) -> Option<Option<u64>> {
    match std::fs::metadata(path) {
        Ok(meta) => Some(Some(meta.len())),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Some(None),
        // Unreadable: no mark, so nothing is rewound.
        Err(_) => None,
    }
}

/// Removes what a refused attempt appended to the transcript after `mark` (`transcript_mark`). Only ever called once
/// the CLI that wrote it was seen to exit (`rewind_after_exit`). Fails closed, leaving the file as it is, when anything
/// about the tail is not what a refusal leaves: the file is shorter than the mark (something rewrote it), the mark is
/// not on a record boundary, a line is not a whole JSON record (a partial write, or not the CLI's), or a record is an
/// assistant message that is not an API error (the attempt produced output after all). Answers how many bytes went.
fn rewind_refused_attempt(path: &std::path::Path, mark: Option<u64>) -> io::Result<u64> {
    let start = mark.unwrap_or(0);
    let bytes = match std::fs::read(path) {
        Ok(bytes) => bytes,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(0),
        Err(e) => return Err(e),
    };
    let len = bytes.len() as u64;
    if len < start {
        return Err(io::Error::other(format!("transcript is shorter ({len} bytes) than before the attempt ({start})")));
    }
    if start > 0 && bytes[start as usize - 1] != b'\n' {
        return Err(io::Error::other(format!("the mark ({start}) is not on a record boundary")));
    }
    let tail = &bytes[start as usize..];
    for line in tail.split(|b| *b == b'\n').filter(|l| !l.iter().all(u8::is_ascii_whitespace)) {
        let record = match serde_json::from_slice::<Value>(line) {
            Ok(record) if record.is_object() => record,
            _ => return Err(io::Error::other("a line after the mark is not a whole JSON record")),
        };
        if record["type"] == "assistant" && record["isApiErrorMessage"] != true && record["error"].is_null() {
            return Err(io::Error::other("the refused attempt wrote an answer; transcript left as it is"));
        }
    }
    match mark {
        None => std::fs::remove_file(path)?,
        Some(n) => std::fs::OpenOptions::new().write(true).open(path)?.set_len(n)?,
    }
    Ok(len - start)
}

/// Rewinds a refused attempt (`rewind_refused_attempt`) only when its CLI was seen to exit (`cli_gone`): a CLI still
/// alive could append an answer after the tail was read, and the truncation would erase it. Not seen to exit, the
/// transcript is kept and the retry may repeat the prompt, the lesser harm.
async fn rewind_after_exit(cli_gone: bool, path: PathBuf, mark: Option<u64>) -> io::Result<u64> {
    if !cli_gone {
        return Err(io::Error::other("its CLI was not seen to exit"));
    }
    tokio::task::spawn_blocking(move || rewind_refused_attempt(&path, mark)).await.map_err(io::Error::other)?
}

/// What a CLI restarted for a retry is sent (TS `buildRetryMsg`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RetryPrompt {
    /// The prompt again: the turn it opened has written nothing yet.
    Again,
    /// "Continue from where you left off.": the turn has output, or the CLI opened it by itself.
    Nudge,
    /// No turn was running: the new CLI waits for the next real message.
    Nothing,
}

/// `progressed`: the turn already has output in the transcript. `cli_opened`: the running turn is one the CLI opened by
/// itself for a task notification, with no message of PPM's waiting on it. `no_turn`: the turn had ended, and nothing
/// PPM pushed waits to open another.
fn retry_prompt(progressed: bool, cli_opened: bool, no_turn: bool) -> RetryPrompt {
    if progressed || cli_opened {
        RetryPrompt::Nudge
    } else if no_turn {
        RetryPrompt::Nothing
    } else {
        RetryPrompt::Again
    }
}

/// The error a release shows when it cut a turn that was still running (TS `announceReleasedMidTurn`).
fn released_mid_turn_message(reason: &str) -> String {
    format!("PPM stopped this chat's Claude process ({reason}) while a turn was still running, so that turn did not finish.\nSend a message to continue.")
}

#[cfg(test)]
mod retry_prompt_tests {
    use super::*;

    #[test]
    fn a_turn_the_cli_opened_is_resumed_with_the_nudge_never_the_older_message() {
        // ppm/237: a 401 in the turn a task notification opened re-sent the answered message as a new instruction.
        assert_eq!(retry_prompt(false, true, false), RetryPrompt::Nudge);
        assert_eq!(retry_prompt(true, false, false), RetryPrompt::Nudge);
        assert_eq!(retry_prompt(false, false, false), RetryPrompt::Again);
    }

    #[test]
    fn a_retry_with_no_turn_running_sends_nothing() {
        assert_eq!(retry_prompt(false, false, true), RetryPrompt::Nothing);
        // Output already in the transcript still gets the nudge, whatever else holds.
        assert_eq!(retry_prompt(true, false, true), RetryPrompt::Nudge);
    }

    #[test]
    fn a_release_that_cuts_a_turn_says_why_and_how_to_go_on() {
        assert_eq!(
            released_mid_turn_message("set_model"),
            "PPM stopped this chat's Claude process (set_model) while a turn was still running, so that turn did not finish.\nSend a message to continue."
        );
    }
}

/// Not delivered for now: a Stop paused it, or the person is editing it.
fn held_back(entry: &Value) -> bool {
    entry["paused"] == true || entry["editing"] == true
}

/// How long an edit of a queued message may stay open without Send before the message goes back to waiting by itself.
const QUEUED_EDIT_LIMIT: std::time::Duration = std::time::Duration::from_secs(15 * 60);

/// A queued message the AI has started reading can no longer be taken back or edited.
const ALREADY_READING: &str = "The AI has already started reading it";

/// How often the time limit's release is tried against a full command channel, 2 s apart (an hour in all).
const QUEUED_EDIT_RELEASE_TRIES: usize = 1800;

/// Why a script's or the CLI's socket cannot start an edit.
const QUEUED_EDIT_BROWSER_ONLY: &str = "Only your own browser tab can edit a queued message.";

/// Why an edit sent for a message no longer held for it was not sent.
const QUEUED_EDIT_GONE: &str = "The message you were editing is no longer waiting, so this was not sent. Your text is back in the input: send it again to add it as a new message.";

/// Why Edit does not take back a queued message the person did not write.
const QUEUED_EDIT_REFUSED: &str = "A message PPM, another chat or the PPM Assistant sent cannot be edited: if it were not sent again, no one would know. Remove it with X if the AI should not read it.";

/// TS's answer to a `queue_take_back` it cannot honour: no such entry, or the AI started reading it.
fn take_back_refused(id: &str) -> Value {
    json!({"type":"queue_taken_back","id":id,"error":ALREADY_READING})
}

fn take_ack_from(acks: &AckMap, cmd: &Value) -> Option<tokio::sync::oneshot::Sender<ApprovalAck>> {
    let id = cmd["_ackId"].as_u64()?;
    acks.lock().unwrap().remove(&id)
}

/// The durable answer of the DB card mirroring a request the provider just took: an Assistant card answered over HTTP
/// is answered by the user from PPM, any other answer resolves the mirror as answered where it came from.
/// `Err` only when the database refused the write; no open mirror to move is `Ok`.
async fn persist_answered_card(server: &Server, session_ids: &[String], request_id: &str, approved: bool, by: Option<&str>) -> Result<(), String> {
    if by == Some("assistant_card") {
        crate::assistant::card_store::answer_open_request_card(server, session_ids, request_id, approved).await?;
    } else {
        crate::assistant::card_store::resolve_open_request_card(server, session_ids, request_id, approved, "answered", by).await?;
    }
    Ok(())
}

/// How long a caller that finds a decision's card write pending waits for the write it asked for.
const PERSIST_NUDGE_WAIT: std::time::Duration = std::time::Duration::from_secs(2);
/// How long a decision's card write is retried before it is given up.
const PERSIST_GIVE_UP: std::time::Duration = std::time::Duration::from_secs(3600);

struct ClaudeApprovalDecision {
    id: String,
    approved: bool,
    answer: Value,
    by: Option<String>,
    answers: Option<Value>,
    choice: super::approval_rules::ApprovalChoice,
    save_rule: Option<super::approval_rules::ApprovalRule>,
    remember: Option<RememberAnswer>,
    dispatch: DispatchGuard,
    ack: Option<tokio::sync::oneshot::Sender<ApprovalAck>>,
    cmd: Value,
}

/// A person's answer to be remembered (`remembered_approvals::record_answer`), owned so the writer can carry it.
pub(super) struct RememberAnswer {
    tool: String,
    input: Value,
    project_path: String,
    project_name: String,
    approved: bool,
    allow_remember: bool,
    origin: String,
    /// The Smart hard limits the card showed: a rule the answer makes waives exactly those.
    hard_limits: Vec<crate::smart_approval::types::HardLimitCategory>,
}

impl RememberAnswer {
    fn new(tool: &str, input: &Value, project_path: &str, project_name: &str, approved: bool, allow_remember: bool, origin: &str) -> Self {
        Self {
            tool: tool.to_owned(),
            input: input.clone(),
            project_path: project_path.to_owned(),
            project_name: project_name.to_owned(),
            approved,
            allow_remember,
            origin: origin.to_owned(),
            hard_limits: Vec::new(),
        }
    }
    fn with_hard_limits(mut self, hard_limits: Vec<crate::smart_approval::types::HardLimitCategory>) -> Self {
        self.hard_limits = hard_limits;
        self
    }
    async fn record(self, server: &Server) {
        super::remembered_approvals::record_answer_limits(
            server,
            &self.tool,
            &self.input,
            &self.project_path,
            &self.project_name,
            self.approved,
            self.allow_remember,
            &self.origin,
            &self.hard_limits,
        )
        .await;
    }
}

/// What a decision is, compared between the provider's write and a later caller's (`Cards::persist_watch`): the same
/// fields a caller's answer and the actor's command carry.
fn decision_key(approved: bool, remember: bool, answers: Option<&Value>, answers_by_id: Option<&Value>) -> Value {
    let some = |v: Option<&Value>| v.filter(|v| !v.is_null()).cloned().unwrap_or(Value::Null);
    json!({"approved": approved, "remember": remember, "answers": some(answers), "answersById": some(answers_by_id)})
}

/// The decision an `approval_response` command carries (`answer_provider_card` builds it from the caller's answer).
fn decision_of_command(cmd: &Value) -> Value {
    let answers = cmd.get("answers").filter(|v| !v.is_null()).or_else(|| cmd.get("data"));
    decision_key(cmd["approved"] == true, cmd["_allowRemember"] == true, answers, cmd.get("answersById"))
}

/// Ends a live card: the queue, the claim, the `approval_resolved` publish and the next card shown. Owned, so the
/// decision's writer runs it whether or not the actor that took the decision is still there.
type FinishLiveCard = Box<dyn FnOnce(&str) + Send>;

/// Everything ending a chat's live card needs, owned (`Turn::finish_provider_card` and the decision writer both use it).
#[derive(Clone)]
struct LiveCard {
    server: Server,
    project: String,
    chat: String,
    provider: Provider,
    state: Arc<Mutex<Value>>,
    cards: Arc<Mutex<Cards>>,
    events: broadcast::Sender<Value>,
    preview: Arc<Mutex<Preview>>,
}

impl LiveCard {
    fn finish(&self, id: &str, resolved: Option<ResolvedCard>) {
        let ticket = self.server.unread_order.reserve();
        let promoted = {
            let mut state = self.state.lock().unwrap();
            self.cards.lock().unwrap().finish(&mut state, &self.events, id, resolved)
        };
        if let Some(card) = promoted {
            let session_id = self.preview.lock().unwrap().canonical.clone().unwrap_or_else(|| self.chat.clone());
            crate::notifications::chat_notify::on_approval_shown_with_ticket(
                self.server.clone(),
                self.project.clone(),
                session_id,
                self.provider.as_str().to_owned(),
                card,
                self.state.clone(),
                ticket,
            );
        }
        self.server.chats.restart_if_idle(&self.server, &self.project, &self.chat);
    }

    /// `Turn::hand_off_answer` on owned parts, so the task that wrote a decision to the provider hands it off whether
    /// or not the actor is still there (Hold 11). Synchronous: nothing is awaited before the writer owns the answer.
    #[allow(clippy::too_many_arguments)]
    fn hand_off(
        self,
        id: &str,
        approved: bool,
        by: Option<String>,
        answers: Option<Value>,
        remember: Option<RememberAnswer>,
        ack: Option<tokio::sync::oneshot::Sender<ApprovalAck>>,
        cmd: &Value,
    ) -> AcceptedAnswer {
        let session_ids = session_ids_of(&self.server, &self.preview, &self.chat);
        let (server, cards) = (self.server.clone(), self.cards.clone());
        let resolved = ResolvedCard::answered(approved, by.clone(), answers);
        let finish: FinishLiveCard = Box::new(move |id| self.finish(id, Some(resolved)));
        accept_provider_answer(&server, &cards, session_ids, id, approved, by, decision_of_command(cmd), remember, ack, finish)
    }
}

/// Every id a chat's card may be filed under: the chat's, its provider's canonical id, and the id the chats map gives.
fn session_ids_of(server: &Server, preview: &Mutex<Preview>, chat: &str) -> Vec<String> {
    let mut ids = vec![chat.to_owned()];
    if let Some(canon) = preview.lock().unwrap().canonical.clone() {
        if !canon.is_empty() && !ids.contains(&canon) {
            ids.push(canon);
        }
    }
    let mapped = server.chats.canonical_of(chat);
    if !mapped.is_empty() && !ids.contains(&mapped) {
        ids.push(mapped);
    }
    ids
}

/// Forced declines, written one after another: the cards a superseding message refuses (Claude, Codex) and the
/// permission requests a cancel answers `cancelled` (Antigravity). Each runs its write, its flush and its card's end
/// (`reason`, plus the trace's refusal when there is a `trace`) in one task the actor cannot cancel, owned meanwhile by
/// a `DeclineGuard`, so a delete leaves the card to the decline (`Cards::close`). A decline whose chat was closed before
/// it began is not written: the close ended its card (Hold 14). A failed write leaves its card as it was; `OnFailure`
/// says whether the rest are still written (Antigravity's cancel answers every request it can) or the error comes back
/// at once (Claude's and Codex's supersede).
async fn decline_owned<T, Fut>(
    declines: Vec<(String, T)>,
    send: impl Fn(T) -> Fut,
    trace: Option<&Arc<Mutex<crate::session_trace::Recorder>>>,
    card: &LiveCard,
    reason: &'static str,
    on_failure: OnFailure,
) -> io::Result<()>
where
    Fut: std::future::Future<Output = io::Result<()>> + Send + 'static,
{
    for (id, frame) in declines {
        let Some(owner) = DeclineGuard::begin(&card.cards, &id) else {
            continue;
        };
        let (trace, card) = (trace.cloned(), card.clone());
        let declined = write_then(send(frame), move || {
            let _owner = owner;
            if let Some(trace) = trace {
                trace.lock().unwrap().approval(&id, false, None);
            }
            card.finish(&id, Some(ResolvedCard::ended(false, reason, true)));
        });
        let written = declined.await.unwrap_or_else(|_| Err(io::Error::other("the decline writer stopped")));
        if let (Err(e), OnFailure::Stop) = (written, on_failure) {
            return Err(e);
        }
    }
    Ok(())
}

/// What `decline_owned` does after a failed write.
#[derive(Clone, Copy, Debug, PartialEq)]
enum OnFailure {
    /// Return the error; nothing after it is written.
    Stop,
    /// Go on with the next decline (each is answered on its own, best effort).
    Continue,
}

/// A forced decline's write (Hold 12): the provider write, `write_all` and `flush`, and once it is flushed `then` (the
/// card's end), in one spawned task. Codex's write was `write_all` alone, which returned at once; its flush is what can
/// be pending after the frame is delivered (on Windows), and an actor dropped there would leave a card the provider was
/// told to decline shown. On a failed write nothing is ended, as before; the actor gets the error back.
fn write_then<E: Send + 'static>(
    write: impl std::future::Future<Output = Result<(), E>> + Send + 'static,
    then: impl FnOnce() + Send + 'static,
) -> tokio::sync::oneshot::Receiver<Result<(), E>> {
    let (tx, rx) = tokio::sync::oneshot::channel();
    tokio::spawn(async move {
        let outcome = write.await;
        if outcome.is_ok() {
            then();
        }
        let _ = tx.send(outcome);
    });
    rx
}

/// Hold 11: writes a card's decision to the provider and settles it on the write's real outcome, both in one spawned
/// task, so the actor dropped anywhere in between changes nothing. `write` is the whole provider write, `write_all`
/// and `flush` (on Windows the write is only queued until the flush returns, and the flush reports its failure). On
/// success `accepted` runs at once with the ack (the hand-off; nothing is awaited before it) and the guard comes back
/// with its result, kept as the arm always kept it; on failure the guard gives the request back and the caller hears
/// `Failed`. The actor awaits the receiver only to learn which; a dropped receiver cancels nothing.
fn send_decision<T, E>(
    write: impl std::future::Future<Output = Result<(), E>> + Send + 'static,
    dispatch: DispatchGuard,
    ack: Option<tokio::sync::oneshot::Sender<ApprovalAck>>,
    accepted: impl FnOnce(Option<tokio::sync::oneshot::Sender<ApprovalAck>>) -> T + Send + 'static,
) -> tokio::sync::oneshot::Receiver<Result<(T, DispatchGuard), E>>
where
    T: Send + 'static,
    E: Send + 'static,
{
    let (tx, rx) = tokio::sync::oneshot::channel();
    tokio::spawn(async move {
        let outcome = match write.await {
            Ok(()) => Ok((accepted(ack), dispatch)),
            Err(err) => {
                drop(dispatch);
                let _ = send_ack(ack, ApprovalAck::Failed);
                Err(err)
            }
        };
        let _ = tx.send(outcome);
    });
    rx
}

/// A decision the provider took, already handed to its writer (`accept_provider_answer`), which owns everything that
/// follows: the answer remembered, the card stored, the live card ended and the ack. Settling only waits for the live
/// card to be gone, so the actor moves on in order; dropping it at any point changes nothing.
#[must_use = "settle it, so the actor moves on only once the live card is gone"]
struct AcceptedAnswer {
    /// The writer ended the live card (after its first try at the card write, stored or refused).
    finished: tokio::sync::oneshot::Receiver<()>,
}

/// Hands a decision the provider just took to its one writer, with no await: call it as the very next statement after
/// the provider write succeeds. The write is registered with its `decision` before it is tried (every claim meanwhile
/// is busy, so no caller can mark the card stale or reach the provider again), and the spawned writer, which nothing a
/// caller or the actor holds can cancel, remembers the answer (`remember`), tries the mirrored card, ends the live card
/// (`finish`, exactly once), and acks once the card is stored, in that order, whether or not anyone settles the
/// returned `AcceptedAnswer`.
#[allow(clippy::too_many_arguments)]
fn accept_provider_answer(
    server: &Server,
    cards: &Arc<Mutex<Cards>>,
    session_ids: Vec<String>,
    id: &str,
    approved: bool,
    by: Option<String>,
    decision: Value,
    remember: Option<RememberAnswer>,
    ack: Option<tokio::sync::oneshot::Sender<ApprovalAck>>,
    finish: FinishLiveCard,
) -> AcceptedAnswer {
    let writer = cards.lock().unwrap().hold_persist(id, decision);
    let (finished_tx, finished) = tokio::sync::oneshot::channel();
    tokio::spawn(write_answered_card(
        server.clone(),
        cards.clone(),
        id.to_owned(),
        session_ids,
        approved,
        by,
        remember,
        writer,
        ack,
        finish,
        finished_tx,
    ));
    AcceptedAnswer { finished }
}

impl AcceptedAnswer {
    /// What follows the handoff (`Turn::finish_handed_off`): waits for the writer to end the live card, so the actor
    /// reads its next command only once the card and its claim are gone. Nothing is done here: dropped anywhere, the
    /// writer still ends the card and acks.
    async fn settle(self) {
        let _ = self.finished.await;
    }
}

/// Test barrier on the decision writer's steps (before remembering, before each card write): a test that gates
/// `id` releases the writer one step per permit. Nothing gated, nothing waits.
#[cfg(test)]
static WRITER_GATES: std::sync::Mutex<Option<std::collections::HashMap<String, Arc<tokio::sync::Semaphore>>>> =
    std::sync::Mutex::new(None);
#[cfg(test)]
fn gate_writer(id: &str) -> Arc<tokio::sync::Semaphore> {
    let gate = Arc::new(tokio::sync::Semaphore::new(0));
    WRITER_GATES.lock().unwrap().get_or_insert_with(Default::default).insert(id.to_owned(), gate.clone());
    gate
}
async fn writer_step(id: &str) {
    #[cfg(test)]
    {
        let gate = WRITER_GATES.lock().unwrap().as_ref().and_then(|m| m.get(id).cloned());
        if let Some(gate) = gate {
            gate.acquire().await.unwrap().forget();
        }
    }
    #[cfg(not(test))]
    let _ = id;
}

/// The one owner of everything after a provider took a decision (`accept_provider_answer`): it first remembers the
/// answer, then writes the mirrored card until it is stored or an hour has passed, trying again at once when a caller
/// nudges it. After the first try, stored or refused, it ends the live card (`finish`) and tells `finished`; it acks
/// once the card is stored. A refused write does not undo the provider's decision: the live card goes as usual.
#[allow(clippy::too_many_arguments)]
async fn write_answered_card(
    server: Server,
    cards: Arc<Mutex<Cards>>,
    id: String,
    session_ids: Vec<String>,
    approved: bool,
    by: Option<String>,
    remember: Option<RememberAnswer>,
    writer: PersistWriter,
    ack: Option<tokio::sync::oneshot::Sender<ApprovalAck>>,
    finish: FinishLiveCard,
    finished: tokio::sync::oneshot::Sender<()>,
) {
    // Remembered before anything acks, as the reference does before it answers the caller.
    writer_step(&id).await;
    if let Some(remember) = remember {
        remember.record(&server).await;
    }
    let started = std::time::Instant::now();
    let mut wait = std::time::Duration::from_millis(50);
    // Ends the live card once, after the first try: no await between the end and the actor hearing of it.
    let mut live = Some((finish, finished));
    let mut end_live = |id: &str| {
        if let Some((finish, finished)) = live.take() {
            finish(id);
            let _ = finished.send(());
        }
    };
    loop {
        writer_step(&id).await;
        match persist_answered_card(&server, &session_ids, &id, approved, by.as_deref()).await {
            Ok(()) => {
                // The live card goes before the pending write: a caller in between still sees the write and waits for it.
                end_live(&id);
                cards.lock().unwrap().end_persist(&id);
                let _ = writer.written.send(true);
                let _ = send_ack(ack, ApprovalAck::Answered);
                return;
            }
            Err(e) => {
                log_warn!("approvals", "the card write for {id} failed after the provider took the answer: {e}");
                end_live(&id);
            }
        }
        if started.elapsed() > PERSIST_GIVE_UP {
            log_warn!("approvals", "gave up writing the approval card for {id}, which the provider already answered");
            cards.lock().unwrap().end_persist(&id);
            return;
        }
        tokio::select! {
            _ = tokio::time::sleep(wait) => {}
            _ = writer.nudge.notified() => {}
        }
        wait = (wait * 2).min(std::time::Duration::from_secs(5));
    }
}

fn send_ack(ack: Option<tokio::sync::oneshot::Sender<ApprovalAck>>, result: ApprovalAck) -> bool {
    match ack {
        Some(tx) => tx.send(result).is_ok(),
        None => false,
    }
}

/// RAII ownership guard for an in-flight approval claim (`Queued(token)` / `Dispatching(token)`).
/// Guarantees caller timeout, send error, or future cancellation/drop never leaks a `Queued` claim
/// and never prematurely releases a `Dispatching` claim already owned by the actor.
struct ClaimGuard {
    cards: Arc<Mutex<Cards>>,
    acks: Option<(AckMap, u64)>,
    ack_rx: Option<tokio::sync::oneshot::Receiver<ApprovalAck>>,
    request_id: String,
    token: u64,
    disarmed: bool,
}

impl ClaimGuard {
    fn new(
        cards: Arc<Mutex<Cards>>,
        acks: Option<(AckMap, u64)>,
        ack_rx: Option<tokio::sync::oneshot::Receiver<ApprovalAck>>,
        request_id: String,
        token: u64,
    ) -> Self {
        Self { cards, acks, ack_rx, request_id, token, disarmed: false }
    }
    fn disarm(&mut self) {
        self.disarmed = true;
    }
}

impl Drop for ClaimGuard {
    fn drop(&mut self) {
        if self.disarmed {
            return;
        }
        if let Some((acks, ack_id)) = self.acks.take() {
            acks.lock().unwrap().remove(&ack_id);
        }
        if let Some(mut rx) = self.ack_rx.take() {
            rx.close();
            if matches!(rx.try_recv(), Ok(ApprovalAck::Answered)) {
                // The actor answered the provider and already wrote the card's durable answer: nothing is left to undo.
                return;
            }
        }
        // Only cancels if still `Queued(token)`. If already `Dispatching(token)`, ownership stays
        // with the actor until the provider write definitively succeeds or fails.
        self.cards.lock().unwrap().cancel_queued(&self.request_id, self.token);
    }
}

struct CommandInbox {
    commands: mpsc::Receiver<Value>,
    wakes: mpsc::Receiver<WakeRequest>,
    deleted: tokio::sync::watch::Receiver<bool>,
    acks: AckMap,
    deleted_open: bool,
    delete_cancel_sent: bool,
    /// Where each message that reaches the chat is noted as its last request (`deliverMessage`).
    requests: Option<Arc<Mutex<Preview>>>,
    /// The chat's state, whose phase says whether a turn runs when an extension's message arrives (`admit`).
    state: Option<Arc<Mutex<Value>>>,
}
impl Drop for CommandInbox {
    fn drop(&mut self) {
        self.fail_all_acks();
        if let Some(preview) = &self.requests {
            for (_, tx) in preview.lock().unwrap().admissions.drain() {
                let _ = tx.send(Err("Chat closed".into()));
            }
        }
    }
}
impl CommandInbox {
    fn new(
        commands: mpsc::Receiver<Value>,
        wakes: mpsc::Receiver<WakeRequest>,
        deleted: tokio::sync::watch::Receiver<bool>,
        acks: AckMap,
    ) -> Self {
        Self { commands, wakes, deleted, acks, deleted_open: true, delete_cancel_sent: false, requests: None, state: None }
    }
    fn is_deleted(&self) -> bool {
        *self.deleted.borrow()
    }
    fn note_request(&self, msg: &Value) {
        if let Some(preview) = &self.requests {
            preview.lock().unwrap().requests.note(msg);
        }
    }
    fn fail_all_acks(&self) {
        for (_, tx) in self.acks.lock().unwrap().drain() {
            let _ = tx.send(ApprovalAck::Failed);
        }
    }
    /// Tells an extension's or REST sender its message was not taken in.
    fn refuse_admission(&self, cmd: &Value, why: &str) {
        let (Some(id), Some(preview)) = (cmd["_admitId"].as_u64(), &self.requests) else { return };
        if let Some(tx) = preview.lock().unwrap().admissions.remove(&id) {
            let _ = tx.send(Err(why.into()));
        }
    }
    /// An extension's or REST message is judged as it leaves the channel, after every message sent before it has been
    /// taken in: TS decides under the session lock, against the running turn and what is queued behind it. A refused
    /// message never reaches the actor; its sender hears the verdict either way.
    /// A sender that stopped waiting (`BUSY_STARTING`) was told its message did not go in, so it never runs. A message let
    /// in loses its id: one that still carries it never was.
    fn admit(&self, cmd: &mut Value) -> bool {
        let (Some(id), Some(preview), Some(state)) = (cmd["_admitId"].as_u64(), &self.requests, &self.state) else {
            return true;
        };
        let running = state.lock().unwrap()["phase"] != "idle";
        let mut preview = preview.lock().unwrap();
        let Some(tx) = preview.admissions.remove(&id) else { return false };
        let refusal = admission(&preview, cmd, running);
        if tx.send(refusal.map_or(Ok(()), |why| Err(why.into()))).is_err() || refusal.is_some() {
            return false;
        }
        if let Some(fields) = cmd.as_object_mut() {
            fields.remove("_admitId");
        }
        true
    }
    async fn recv(&mut self, idle: bool) -> Option<Value> {
        loop {
            if self.is_deleted() {
                // Drain/invalidate every stale command and wake queued before deletion (e.g. an
                // `approval_response` sitting in a saturated mailbox) so none reaches the provider. An idle actor gets
                // a user message back, only to refuse it as a deleted chat does ("Session was deleted").
                while let Ok(dropped) = self.commands.try_recv() {
                    if idle && dropped["type"] == "message" {
                        return Some(dropped);
                    }
                    self.refuse_admission(&dropped, "Session was deleted");
                    send_ack(take_ack_from(&self.acks, &dropped), ApprovalAck::Failed);
                }
                self.fail_all_acks();
                while let Ok(wake) = self.wakes.try_recv() {
                    let _ = wake.accepted.send(false);
                }
                if idle {
                    return None;
                }
                if !self.delete_cancel_sent {
                    self.delete_cancel_sent = true;
                    return Some(json!({"type": "cancel", "_cancelBy": "delete"}));
                }
                return None;
            }
            tokio::select! {
                biased;
                changed = self.deleted.changed(), if self.deleted_open => {
                    if changed.is_err() {
                        self.deleted_open = false;
                    }
                    continue;
                }
                command = self.commands.recv() => {
                    let mut command = command?;
                    if self.is_deleted() {
                        if idle && command["type"] == "message" {
                            return Some(command);
                        }
                        self.refuse_admission(&command, "Session was deleted");
                        send_ack(take_ack_from(&self.acks, &command), ApprovalAck::Failed);
                        continue;
                    }
                    if let Some(object) = command.as_object_mut() {
                        object.remove("_wakeContext");
                        object.remove("_watchTurn");
                    }
                    if !self.admit(&mut command) {
                        continue;
                    }
                    self.note_request(&command);
                    return Some(command);
                }
                Some(wake) = self.wakes.recv() => {
                    if self.is_deleted() {
                        let _ = wake.accepted.send(false);
                        continue;
                    }
                    if wake.accepted.send(idle).is_ok() && idle {
                        self.note_request(&wake.message);
                        return Some(wake.message);
                    }
                }
            }
        }
    }
}
/// TS `startHeadlessTurn` then `deliverExtensionMessage`, for an extension's or REST message (`_extension`). A Claude CLI
/// keeps the picks it was started with: other picks (`_picksDiffer`) are refused while a turn runs, and while a
/// background task lives in the CLI a new one would end. Behind a running turn, the turn that opens next has one owner:
/// a message is refused when that turn already belongs to someone else (a person's queued message, another extension),
/// or when it would be the second message behind a turn that is not its own.
fn admission(p: &Preview, msg: &Value, running: bool) -> Option<&'static str> {
    use crate::assistant::full_mode::TurnOrigin;
    if msg["_picksDiffer"] == true {
        if running {
            return Some("BUSY_DIFFERENT_MODEL");
        }
        if !p.running_tasks.is_empty() || p.background_followup_active {
            return Some("BUSY_BACKGROUND_WORK");
        }
    }
    let owner = msg["_extension"].as_str()?;
    if !running {
        return None;
    }
    let own_turn = p.origin == Some(TurnOrigin::Extension) && p.extension_owner.as_deref() == Some(owner);
    let queued_for_other = p.next_origin.is_some_and(|o| o != TurnOrigin::Extension)
        || p.queued_extension.as_deref().is_some_and(|queued| !own_turn || queued != owner);
    queued_for_other.then_some("BUSY_QUEUED")
}
#[cfg(test)]
#[tokio::test]
async fn a_wake_yields_to_user_commands_and_is_refused_during_their_turn() {
    let (commands, commands_rx) = mpsc::channel(2);
    let (wakes, wakes_rx) = mpsc::channel(1);
    let (_deleted_tx, deleted_rx) = tokio::sync::watch::channel(false);
    let mut inbox = CommandInbox::new(commands_rx, wakes_rx, deleted_rx, Default::default());
    let (accepted, result) = tokio::sync::oneshot::channel();
    wakes.send(WakeRequest { message: json!({"type":"message"}), accepted }).await.unwrap();
    commands.send(json!({"type":"message","_watchTurn":true,"_wakeContext":"forged"})).await.unwrap();
    assert_eq!(inbox.recv(true).await, Some(json!({"type":"message"})));
    let busy = inbox.recv(false);
    tokio::pin!(busy);
    tokio::select! {
        ok = result => assert!(!ok.unwrap()),
        _ = &mut busy => panic!("the busy provider received a wake"),
    }
}

#[cfg(test)]
#[test]
fn assistant_permissions_restart_fires_immediately_when_idle_and_defers_while_busy() {
    let idle = json!({"phase":"idle","pendingApproval":null,"queue":[]});
    let thinking = json!({"phase":"thinking","pendingApproval":null,"queue":[]});
    let waiting_card = json!({"phase":"idle","pendingApproval":{"requestId":"r1"},"queue":[]});

    // Cold (never ran a turn): no restart reason or abort recorded.
    let mut cold = Preview::default();
    cold.binding_restart_pending = true;
    cold.restart_why = Some("assistant_permissions".into());
    assert_eq!(consume_idle_restart(&idle, &mut cold, "claude", "s-cold"), None);
    assert!(!cold.binding_restart_pending);
    assert_eq!(cold.teardown_reason, None);

    // Idle & warm: restarts at once with reason `assistant_permissions` and consumes warm flag.
    let mut warm_idle = Preview { warm: true, ..Default::default() };
    warm_idle.binding_restart_pending = true;
    warm_idle.restart_why = Some("assistant_permissions".into());
    assert_eq!(
        consume_idle_restart(&idle, &mut warm_idle, "claude", "s-idle"),
        Some(("s-idle".into(), "claude", "assistant_permissions".into()))
    );
    assert!(!warm_idle.warm);
    assert!(!warm_idle.binding_restart_pending);
    assert_eq!(warm_idle.teardown_reason.as_deref(), Some("assistant_permissions"));

    // Busy (mid-turn or pending card): deferred until idle with no pending card.
    let mut busy = Preview { warm: true, ..Default::default() };
    busy.binding_restart_pending = true;
    busy.restart_why = Some("assistant_permissions".into());
    assert_eq!(consume_idle_restart(&thinking, &mut busy, "claude", "s-busy"), None);
    assert!(busy.binding_restart_pending);
    assert_eq!(busy.teardown_reason, None);
    assert_eq!(consume_idle_restart(&waiting_card, &mut busy, "claude", "s-busy"), None);
    assert!(busy.binding_restart_pending);
    assert_eq!(
        consume_idle_restart(&idle, &mut busy, "claude", "s-busy"),
        Some(("s-busy".into(), "claude", "assistant_permissions".into()))
    );
    assert_eq!(busy.teardown_reason.as_deref(), Some("assistant_permissions"));

    // Background task outstanding after `done` (phase == "idle"): neither a first cold turn nor an
    // already-warm session may consume or drop the pending restart until background work completes.
    for (label, initial_warm) in [("bg-cold", false), ("bg-warm", true)] {
        let mut bg = Preview { warm: initial_warm, ..Default::default() };
        bg.running_tasks.insert("task-1".into());
        bg.binding_restart_pending = true;
        bg.restart_why = Some("assistant_permissions".into());
        assert_eq!(consume_idle_restart(&idle, &mut bg, "claude", label), None);
        assert!(bg.binding_restart_pending, "{label}: pending restart was dropped while task ran");
        assert_eq!(bg.teardown_reason, None);
        // Task notification transitions to follow-up turn before result arrives: still deferred.
        bg.running_tasks.remove("task-1");
        bg.background_followup_active = true;
        assert_eq!(consume_idle_restart(&idle, &mut bg, "claude", label), None);
        assert!(bg.binding_restart_pending);
        // Follow-up turn ends: warm = true, followup_active = false -> exactly one restart.
        bg.background_followup_active = false;
        bg.warm = true;
        assert_eq!(
            consume_idle_restart(&idle, &mut bg, "claude", label),
            Some((label.into(), "claude", "assistant_permissions".into()))
        );
        assert!(!bg.binding_restart_pending);
        assert_eq!(bg.teardown_reason.as_deref(), Some("assistant_permissions"));
        // Calling again once idle does not fire a second restart.
        assert_eq!(consume_idle_restart(&idle, &mut bg, "claude", label), None);
    }

    // note_task_event + task_status parity with TS:
    // - `patch.status` terminal update removes tracked id without any later notification.
    // - non-terminal `task_notification` preserves tracked id.
    let mut tracked = std::collections::HashSet::new();
    let started = json!({"subtype":"task_started","task_id":"t-patch"});
    assert!(note_task_event(&mut tracked, "task_started", started["task_id"].as_str(), task_status(&started)));
    assert!(tracked.contains("t-patch"));
    let nonterm = json!({"subtype":"task_notification","task_id":"t-patch","status":"running"});
    assert!(!note_task_event(&mut tracked, "task_notification", nonterm["task_id"].as_str(), task_status(&nonterm)));
    assert!(tracked.contains("t-patch"), "non-terminal notification must preserve tracked task");
    let nonterm_missing = json!({"subtype":"task_notification","task_id":"t-patch"});
    assert!(!note_task_event(&mut tracked, "task_notification", nonterm_missing["task_id"].as_str(), task_status(&nonterm_missing)));
    assert!(tracked.contains("t-patch"));
    let patched_done = json!({"subtype":"task_updated","task_id":"t-patch","patch":{"status":"completed"}});
    assert_eq!(task_status(&patched_done), Some("completed"));
    assert!(note_task_event(&mut tracked, "task_updated", patched_done["task_id"].as_str(), task_status(&patched_done)));
    assert!(tracked.is_empty(), "patched terminal task_updated must clear tracked task");
}

impl Preview {
    /// A turn is starting in `live` (`entry.liveMode = effectivePermissionMode(…)`): nothing waits for a stop any more.
    fn start_turn_mode(&mut self, live: String) {
        self.live_mode = Some(live);
        self.pending_live_mode = None;
    }
    /// The Claude CLI is in `mode` now: a pick it took is no longer waiting.
    fn set_cli_mode(&mut self, mode: &'static str) {
        self.cli_mode = Some(mode);
        if self.wanted_mode == Some(mode) {
            self.wanted_mode = None;
        }
        self.refresh_cli_bypass();
    }
    /// A Claude CLI newly started in `mode` takes the old one's place, picks and calls included.
    fn cli_started(&mut self, mode: &'static str) {
        self.wanted_mode = None;
        self.call_modes.clear();
        self.set_cli_mode(mode);
    }
    /// A pick, recorded before the running CLI is asked to take it (ppm/295).
    fn want_mode(&mut self, mode: &'static str) {
        self.wanted_mode = (self.cli_mode != Some(mode)).then_some(mode);
        self.refresh_cli_bypass();
    }
    /// The mode calls are decided in now: the stricter of the CLI's (`started_in` until it says otherwise) and the pick.
    fn judged_mode(&self, started_in: &'static str) -> &'static str {
        let cli = self.cli_mode.unwrap_or(started_in);
        match self.wanted_mode {
            Some(wanted) if super::permission_mode::rank(Some(wanted)) < super::permission_mode::rank(Some(cli)) => wanted,
            _ => cli,
        }
    }
    /// The mode one tool call is decided in: the one its first hook got, for every hook of the call (ppm/295).
    fn mode_for_call(&mut self, call: Option<&str>, now: &'static str) -> &'static str {
        const CALLS_KEPT: usize = 256;
        let Some(call) = call.filter(|c| !c.is_empty()) else { return now };
        if let Some((_, mode)) = self.call_modes.iter().find(|(id, _)| id == call) {
            return mode;
        }
        if self.call_modes.len() >= CALLS_KEPT {
            self.call_modes.pop_front();
        }
        self.call_modes.push_back((call.to_owned(), now));
        now
    }
    fn refresh_cli_bypass(&self) {
        let bypass = self.cli_mode.is_some_and(|cli| self.judged_mode(cli) == "bypassPermissions");
        self.cli_bypass.store(bypass, std::sync::atomic::Ordering::SeqCst);
    }
    /// `mode_applied`: the turn that kept the old policy is over, so the mode it was waiting for is in force.
    fn mode_applied(&mut self) {
        if let Some(mode) = self.pending_live_mode.take() {
            self.live_mode = Some(mode);
        }
    }
    /// The mode the chat's live subprocess runs in, or will once a pending stop is over (`targetMode`).
    fn target_mode(&self) -> Option<&str> {
        super::live_mode::target_mode(&self.pending_live_mode, &self.live_mode)
    }
    fn reset_answer(&mut self) {
        self.final_text.clear();
        self.final_units = 0;
        self.full_answer_buf.clear();
        self.full_answer_chars = 0;
    }
    fn append(&mut self,chunk:&str) {
        for c in chunk.chars() {
            if self.final_units + c.len_utf16() > 1000 {
                self.final_units = 1000;
                break;
            }
            self.final_units += c.len_utf16();
            self.final_text.push(c);
        }
        const MAX_DESIGN_ANSWER_CHARS: usize = 24_000;
        for c in chunk.chars() {
            if self.full_answer_chars > MAX_DESIGN_ANSWER_CHARS {
                break;
            }
            self.full_answer_chars += 1;
            if self.full_answer_chars <= MAX_DESIGN_ANSWER_CHARS {
                self.full_answer_buf.push(c);
            }
        }
        push_preview(&mut self.current, &mut self.space, chunk);
    }
    fn finish_with_answer(&mut self, record_answer: bool) {
        self.ended=Some(jiff::Timestamp::now().to_string());
        self.running_since=None;
        self.quiet_since=Some(jiff::Timestamp::now().as_millisecond());
        if !self.current.is_empty() {
            self.last=Some(bounded_line(&self.current, 300));
        }
        if record_answer && !self.full_answer_buf.trim().is_empty() && !self.turn_client_ids.is_empty() {
            let mut raw = std::mem::take(&mut self.full_answer_buf);
            if self.full_answer_chars > 24_000 {
                raw.push('…');
            }
            let text = neutralize_fences(&raw);
            let at = self.ended.clone().unwrap_or_else(|| jiff::Timestamp::now().to_string());
            self.last_full_answer = Some((std::mem::take(&mut self.turn_client_ids), text, at));
        } else {
            self.turn_client_ids.clear();
        }
        self.current.clear();
        self.reset_answer();
        self.space=false;
    }
    #[cfg(test)]
    fn finish(&mut self) {
        self.finish_with_answer(true);
    }
}
#[cfg(test)]
#[test]
fn lifecycle_final_text_preserves_whitespace_and_only_keeps_the_last_answer() {
    let mut preview = Preview::default();
    preview.append("I will check.");
    preview.reset_answer();
    preview.append("First line\n");
    preview.append("  second line");
    assert_eq!(preview.final_text, "First line\n  second line");
    preview.finish();
    assert!(preview.final_text.is_empty());
    preview.append(&"😀".repeat(501));
    preview.append("more");
    assert_eq!(preview.final_text, "😀".repeat(500));
}

#[cfg(test)]
#[test]
fn preview_records_design_full_answer_only_for_completed_non_empty_turns() {
    let mut preview = Preview::default();
    preview.turn_client_ids = vec!["msg-1".into()];
    preview.append("Working...");
    preview.reset_answer();
    preview.append("Built hero ```html\n<main/>\n```");
    preview.finish_with_answer(true);
    let (ids, text, at) = preview.last_full_answer.as_ref().expect("recorded");
    assert_eq!(ids, &vec!["msg-1".to_string()]);
    assert!(!text.contains("```"), "triple backticks must be neutralized: {text}");
    assert!(!at.is_empty());

    // Cancelled turn does not overwrite last_full_answer with a partial reply.
    preview.turn_client_ids = vec!["msg-2".into()];
    preview.append("Partial cancelled text");
    preview.finish_with_answer(false);
    let (ids2, _, _) = preview.last_full_answer.as_ref().unwrap();
    assert_eq!(ids2, &vec!["msg-1".to_string()]);

    // Truncates above 24,000 chars with ellipsis.
    preview.turn_client_ids = vec!["msg-3".into()];
    preview.append(&"a".repeat(24_050));
    preview.finish_with_answer(true);
    let (ids3, text3, _) = preview.last_full_answer.as_ref().unwrap();
    assert_eq!(ids3, &vec!["msg-3".to_string()]);
    assert_eq!(text3.chars().count(), 24_001);
    assert!(text3.ends_with('…'));
}

fn neutralize_fences(text: &str) -> String {
    let mut quoted = String::new();
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        quoted.push(c);
        if matches!(c, '`' | '~') {
            let mut run = 1;
            while chars.next_if_eq(&c).is_some() {
                run += 1
            }
            for _ in 1..run {
                if run >= 3 {
                    quoted.push('\u{200B}')
                }
                quoted.push(c)
            }
        }
    }
    quoted
}

/// A turn's text as its one-line preview gathers it: whitespace runs become one space, at most ~1.2 KB kept.
fn push_preview(current: &mut String, space: &mut bool, chunk: &str) {
    for c in chunk.chars() {
        if current.len()>=1204 {break}
        if c.is_whitespace() {*space=!current.is_empty();continue}
        if *space {current.push(' ');*space=false}
        current.push(c);
    }
}

/// The `lastAssistantText` a chat's handle would hold after a turn that wrote `chunks` (`Preview::finish_with_answer`),
/// for a chat this process has no handle for.
pub(crate) fn preview_line_of<'a>(chunks: impl IntoIterator<Item = &'a str>) -> Option<String> {
    let (mut current, mut space) = (String::new(), false);
    for chunk in chunks {
        push_preview(&mut current, &mut space, chunk);
    }
    (!current.is_empty()).then(|| bounded_line(&current, 300))
}

fn bounded_line(value: &str, limit: usize) -> String {
    let mut text = String::new();
    let mut units = 0;
    for c in value.chars() {
        if units + c.len_utf16() > limit {
            while units >= limit {
                units -= text.pop().unwrap().len_utf16()
            }
            text.push('…');
            break;
        }
        text.push(c);
        units += c.len_utf16();
    }
    neutralize_fences(&text)
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Provider {
    Claude,
    Codex,
    Antigravity,
    Cursor,
}
impl Provider {
    fn from_param(v: Option<&str>) -> Self {
        match v {
            Some("codex") => Self::Codex,
            Some("antigravity") => Self::Antigravity,
            Some("cursor") => Self::Cursor,
            _ => Self::Claude,
        }
    }
    fn as_str(self) -> &'static str {
        match self {
            Self::Claude => "claude",
            Self::Codex => "codex",
            Self::Antigravity => "antigravity",
            Self::Cursor => "cursor",
        }
    }
}
#[derive(Clone)]
pub(super) struct Handle {
    server: std::sync::Weak<Server>,
    project: String,
    project_path: PathBuf,
    provider: Provider,
    cards:Arc<Mutex<Cards>>,
    preview:Arc<Mutex<Preview>>,
    tab_results:broadcast::Sender<Value>,
    commands: mpsc::Sender<Value>,
    wakes: mpsc::Sender<WakeRequest>,
    /// Wakes the actor's `CommandInbox` on delete; always set together with `deleted` (see `mark_deleted`).
    deleted_signal: tokio::sync::watch::Sender<bool>,
    acks: AckMap,
    ack_timeout: std::time::Duration,
    events: broadcast::Sender<Value>,
    state: Arc<Mutex<Value>>,
    deleted: Arc<std::sync::atomic::AtomicBool>,
    #[allow(dead_code)] // RAII guard: pins the TurnDeleteGate epoch until this Handle drops.
    delete_scope: DeleteScope,
}

impl Handle {
    pub(super) fn is_deleted(&self) -> bool {
        self.deleted.load(std::sync::atomic::Ordering::Acquire)
    }
    /// Marks the handle deleted for both readers: the flag turn admission checks and the signal
    /// the actor's inbox wakes on.
    fn mark_deleted(&self) {
        self.deleted.store(true, std::sync::atomic::Ordering::Release);
        self.deleted_signal.send_replace(true);
    }
    pub(super) fn submit(&self,msg:Value)->crate::storage::Result<bool>{
        if self.is_deleted() {
            return Err("Session was deleted".into());
        }
        let queued=self.state.lock().unwrap()["phase"]!="idle" || self.commands.capacity()<self.commands.max_capacity();
        self.commands.try_send(msg)?;
        Ok(queued)
    }
    /// An extension's or REST message: whether it waits (as `submit` says) once the actor took it in, or the refusal the
    /// actor gave it as it left the channel (`CommandInbox::admit`).
    pub(super) async fn submit_admitted(&self, mut msg: Value) -> crate::storage::Result<bool> {
        let (tx, verdict) = tokio::sync::oneshot::channel();
        let id = {
            let mut p = self.preview.lock().unwrap();
            p.next_admission += 1;
            let n = p.next_admission;
            p.admissions.insert(n, tx);
            n
        };
        msg["_admitId"] = json!(id);
        let queued = self.submit(msg).inspect_err(|_| {
            self.preview.lock().unwrap().admissions.remove(&id);
        })?;
        let mut verdict = verdict;
        let answer = tokio::select! {
            answer = &mut verdict => Some(answer.unwrap_or_else(|_| Err("Chat closed".into()))),
            _ = tokio::time::sleep(admit_wait(&self.project_path)) => {
                // Closed first, so a verdict sent until now is read and none can follow.
                verdict.close();
                verdict.try_recv().ok()
            }
        };
        match answer {
            Some(Ok(())) => Ok(queued),
            Some(Err(why)) => Err(why.into()),
            None => {
                self.preview.lock().unwrap().admissions.remove(&id);
                Err(BUSY_STARTING.into())
            }
        }
    }
    fn reserve_unread(&self) -> Option<crate::notifications::chat_notify::UnreadTicket> {
        self.server.upgrade().map(|s| s.unread_order.reserve())
    }
    fn notify_approval(&self, card: Value, ticket: Option<crate::notifications::chat_notify::UnreadTicket>) {
        let (Some(server), Some(ticket)) = (self.server.upgrade(), ticket) else { return };
        let base_id = self.state.lock().unwrap()["sessionId"].as_str().unwrap_or("").to_owned();
        let session_id = self.preview.lock().unwrap().canonical.clone().unwrap_or(base_id);
        if session_id.is_empty() { return; }
        crate::notifications::chat_notify::on_approval_shown_with_ticket(
            (*server).clone(),
            self.project.clone(),
            session_id,
            self.provider.as_str().to_owned(),
            card,
            self.state.clone(),
            ticket,
        );
    }
}
pub async fn upgrade(
    State(s): State<Server>,
    Path((project, id)): Path<(String, String)>,
    Query(q): Query<HashMap<String, String>>,
    ws: WebSocketUpgrade,
) -> Response {
    if !s.token.is(q.get("token").map(String::as_str)) {
        return api::Failure(StatusCode::UNAUTHORIZED, "Unauthorized".into()).into_response();
    }
    let requested = Provider::from_param(q.get("providerId").map(String::as_str));
    let server=s.clone();
    let assistant=project=="__assistant__";
    let client_id=q.get("clientId").filter(|s|(8..=64).contains(&s.len()) && s.bytes().all(|c|c.is_ascii_alphanumeric() || c==b'-')).cloned();
    let non_viewer=q.get("viewer").is_some_and(|s|s=="0");
    let has_query_origin=q.get("origin").is_some_and(|s|!s.is_empty());
    match open_upgrade_target(s,project,id,requested).await {
        Ok(UpgradeTarget::Live(handle,scope))=>ws.on_upgrade(move |socket| attach(socket, handle, scope, server,assistant,client_id,non_viewer,has_query_origin)),
        Ok(UpgradeTarget::IdleOnly(idle))=>ws.on_upgrade(move |socket| attach_idle_only(socket, idle, server)),
        Err(error)=>error.into_response(),
    }
}
enum UpgradeTarget {
    Live(Handle, crate::tab_tools::GrantScope),
    IdleOnly(IdleOnlySession),
}
/// What a socket may grant its chat's AI ends with a delete of that chat that came after the socket began, so the scope begins before
/// the chat is opened: a delete that finishes between `open_session` and `attach` must still revoke this socket (`turn_grants`).
async fn open_upgrade_target(s:Server,project:String,session:String,requested:Provider)->Result<UpgradeTarget,api::Failure>{
    let scope=crate::tab_tools::GrantScope::begin();
    #[cfg(test)]
    let watched=session.clone();
    match open_session_inner(s,project,session,requested,OpenPolicy::Upgrade).await? {
        OpenResult::Live(handle) => {
            #[cfg(test)]
            {
                let gap=HANDOVER_GAP.lock().unwrap().clone();
                if let Some((id,reached,release))=gap{if id==watched{reached.notify_one();release.notified().await;}}
            }
            Ok(UpgradeTarget::Live(handle,scope))
        }
        OpenResult::IdleOnly(idle) => Ok(UpgradeTarget::IdleOnly(idle)),
    }
}
#[cfg(test)]
async fn open_with_grant_scope(s:Server,project:String,session:String,requested:Provider)->Result<(Handle,crate::tab_tools::GrantScope),api::Failure>{
    match open_upgrade_target(s,project,session,requested).await? {
        UpgradeTarget::Live(handle,scope) => Ok((handle,scope)),
        UpgradeTarget::IdleOnly(idle) => Err(api::Failure(idle.reject_status,idle.reject_message.into())),
    }
}
#[cfg(test)]
static HANDOVER_GAP:std::sync::Mutex<Option<(String,Arc<tokio::sync::Notify>,Arc<tokio::sync::Notify>)>>=std::sync::Mutex::new(None);
pub(super) async fn open(s:Server,project:String,session:String,provider:&str)->Result<Handle,api::Failure>{
    open_session(s,project,session,Provider::from_param(Some(provider)),OpenPolicy::Any).await
}

/// The text `Lifecycle::UserMessage` carries for `msg`. A browser's message already ends in its reply block
/// (`tab_tools::admit`, `_blocksEncoded`), so only other doors' replies are written here.
fn lifecycle_text(msg: &Value, session_id: &str, provider: &str) -> String {
    let encoded = msg["_blocksEncoded"] == true;
    crate::assistant::provenance::encode_lifecycle_message_text(
        msg["content"].as_str().unwrap_or_default(),
        msg.get("replyTo").filter(|_| !encoded),
        session_id,
        provider,
        msg["_fromUserSocket"] == true && !encoded,
    )
}

#[cfg(test)]
#[test]
fn a_reply_reaches_the_lifecycle_text_once() {
    use crate::assistant::provenance::{decode_reply, encode_reply, validate_reply};
    let reply = json!({"version":1,"sessionId":"s1","providerId":"claude","messageId":"m-1","role":"assistant","timestamp":"2026-12-08T11:55:00.000Z","quote":"q","truncated":false});
    let block = encode_reply("này á", &validate_reply(&reply).unwrap());
    let browser = json!({"type":"message","content":block,"replyTo":reply,"_fromUserSocket":true,"_blocksEncoded":true});
    assert_eq!(lifecycle_text(&browser, "s1", "claude"), block, "written once, by admit");
    let other_door = json!({"type":"message","content":"này á","replyTo":reply});
    assert_eq!(lifecycle_text(&other_door, "s1", "claude"), block);
    let (rest, found) = decode_reply(&block);
    assert_eq!((rest, found.is_some()), ("này á", true));
}

/// Whether a message would open the chat (`opensChat`): no mode of its own yet, no turn running and no subprocess kept
/// for it (a parked Claude CLI or a live Codex thread). Only then may a socket that is not a person's give it a mode.
fn opens_chat(h: &Handle) -> bool {
    let state = h.state.lock().unwrap();
    let no_mode = state["permissionMode"].as_str().is_none_or(str::is_empty);
    let idle = state["phase"].as_str().is_none_or(|p| p == "idle");
    drop(state);
    let preview = h.preview.lock().unwrap();
    no_mode && idle && preview.claude_control.is_none() && !preview.warm
}

/// `chat-live-mode-change.test.ts` (TS ec0080af9): a script's socket keeps a chat's stored mode, and still gives the mode
/// to a chat it opens.
#[cfg(test)]
#[tokio::test]
async fn a_non_person_socket_gives_a_mode_only_to_a_chat_it_opens() {
    let dir = tempfile::tempdir().unwrap();
    let s = crate::test_server(dir.path().join("home"));
    let (_commands, state) = s.chats.insert_test_handle(&s, "demo", dir.path().join("demo"), "s1", "idle");
    let h = s.chats.live_handle("demo", "s1").unwrap();
    assert!(opens_chat(&h), "a new idle chat with no mode is opened by the message");
    state.lock().unwrap()["permissionMode"] = json!("acceptEdits");
    assert!(!opens_chat(&h), "a chat with a stored mode keeps it");
    state.lock().unwrap()["permissionMode"] = Value::Null;
    state.lock().unwrap()["phase"] = json!("streaming");
    assert!(!opens_chat(&h), "a running chat keeps the mode it runs in");
    state.lock().unwrap()["phase"] = json!("idle");
    h.preview.lock().unwrap().warm = true;
    assert!(!opens_chat(&h), "an idle chat with a live Codex thread keeps the mode that thread runs in");
}

/// What a browser socket's frame may not carry: every field only the server sets (`_internalOrigin` and the per-message options
/// of PPM's own turns among them), and the mark that it came from a person's socket.
pub(super) fn strip_server_fields(v: &mut Value) {
    if let Some(obj)=v.as_object_mut(){obj.remove("_extension");obj.remove("_notifyOnDone");obj.remove("_collabExpectedMode");obj.remove("_systemTurn");obj.remove("_unattendedTurn");obj.remove("_noEcho");obj.remove("_watchTurn");obj.remove("_fromTelegram");obj.remove("_telegramRecent");obj.remove("_cancelBy");obj.remove("_answerBy");obj.remove("_origin");obj.remove("_traceOrigin");obj.remove("_internalOrigin");obj.remove("_maxTurns");obj.remove("_oneMContext");obj.remove("_noPpmTools");obj.remove("_allowRemember");obj.remove("_rememberRecorded");obj.remove("_recordRemember");obj.remove("_ackId");obj.remove("_claimToken");obj.remove("_supersedeApproval");obj.remove("_blocksEncoded");obj.remove("_mergedClientIds");obj.remove("_admitId");obj.remove("_picksDiffer");obj.remove("_modeContinue");obj.remove("_queuedBy");obj.remove("_editor");obj.remove("_editToken");obj.remove("_modePicks");obj.insert("_fromUserSocket".into(),Value::Bool(true));}
}

/// A fake Claude CLI for the chats of one folder, so a test drives the real actor without touching the process environment.
#[cfg(test)]
static TEST_CLIS: Mutex<Vec<(PathBuf, std::ffi::OsString)>> = Mutex::new(Vec::new());
#[cfg(test)]
pub(crate) fn set_test_cli(folder: &std::path::Path, cli: &std::ffi::OsStr) {
    TEST_CLIS.lock().unwrap().push((folder.to_path_buf(), cli.to_os_string()));
}
#[cfg(test)]
pub(crate) fn test_cli_for(folder: &std::path::Path) -> Option<std::ffi::OsString> {
    TEST_CLIS.lock().unwrap().iter().rev().find(|(f, _)| f == folder).map(|(_, c)| c.clone())
}

/// Chats of one folder whose turns are named as with the SDK host on: by the CLI's prompt hook only, which a fake CLI
/// never calls, so the actor sends no `turn_started` (what a fixture CLI does under `ai.claude_sdk_host`).
#[cfg(test)]
static TEST_HOST_TURNS: Mutex<Vec<PathBuf>> = Mutex::new(Vec::new());
#[cfg(test)]
pub(crate) fn set_test_host_turns(folder: &std::path::Path) {
    TEST_HOST_TURNS.lock().unwrap().push(folder.to_path_buf());
}
#[cfg(test)]
fn test_host_turns(folder: &std::path::Path) -> bool {
    TEST_HOST_TURNS.lock().unwrap().iter().any(|f| f == folder)
}
#[cfg(not(test))]
fn test_host_turns(_: &std::path::Path) -> bool {
    false
}
/// Chats of one folder whose fake CLI, when it exits, reads as the SDK host PPM ended on purpose (`ended_on_purpose`),
/// which only a real host can say.
#[cfg(test)]
static TEST_HOST_ENDS_ON_PURPOSE: Mutex<Vec<PathBuf>> = Mutex::new(Vec::new());
#[cfg(test)]
pub(crate) fn set_test_host_ends_on_purpose(folder: &std::path::Path) {
    TEST_HOST_ENDS_ON_PURPOSE.lock().unwrap().push(folder.to_path_buf());
}
#[cfg(test)]
fn test_host_ends_on_purpose(folder: &std::path::Path) -> bool {
    TEST_HOST_ENDS_ON_PURPOSE.lock().unwrap().iter().any(|f| f == folder)
}
#[cfg(not(test))]
fn test_host_ends_on_purpose(_: &std::path::Path) -> bool {
    false
}
/// TS `LIVE_STREAM_WAIT_MS`: how long an extension's or REST message waits for the chat to take it in. TS waits that long
/// for a consumer still starting or ending; the actor reads no message while it starts a CLI (up to the 60 s
/// `initialize`, longer with startup hooks) or does other work between reads.
const ADMIT_WAIT: std::time::Duration = std::time::Duration::from_secs(30);
/// TS `BUSY_STARTING`: the chat did not take the message in within `ADMIT_WAIT`; it never runs (REST answers 503).
pub(crate) const BUSY_STARTING: &str = "BUSY_STARTING";
/// Chats of one folder whose extension and REST senders wait for the actor's verdict this long, not `ADMIT_WAIT`.
#[cfg(test)]
static TEST_ADMIT_WAITS: Mutex<Vec<(PathBuf, std::time::Duration)>> = Mutex::new(Vec::new());
#[cfg(test)]
pub(crate) fn set_test_admit_wait(folder: &std::path::Path, wait: std::time::Duration) {
    TEST_ADMIT_WAITS.lock().unwrap().push((folder.to_path_buf(), wait));
}
fn admit_wait(_folder: &std::path::Path) -> std::time::Duration {
    #[cfg(test)]
    if let Some((_, wait)) = TEST_ADMIT_WAITS.lock().unwrap().iter().rev().find(|(f, _)| f == _folder) {
        return *wait;
    }
    ADMIT_WAIT
}
/// Chats of one folder where another thread's event lands right after `message_accepted`.
#[cfg(test)]
static TEST_GAP_EVENTS: Mutex<Vec<PathBuf>> = Mutex::new(Vec::new());
#[cfg(test)]
pub(crate) fn set_test_gap_events(folder: &std::path::Path) {
    TEST_GAP_EVENTS.lock().unwrap().push(folder.to_path_buf());
}
#[cfg(test)]
fn test_gap_events(folder: &std::path::Path) -> bool {
    TEST_GAP_EVENTS.lock().unwrap().iter().any(|f| f == folder)
}
/// Chats of one folder that send a burst of filler events right after taking a message from the queue, so a reader
/// on the same thread falls behind past that message's `user_message`.
#[cfg(test)]
static TEST_FLOOD_ON_TAKE: Mutex<Vec<PathBuf>> = Mutex::new(Vec::new());
#[cfg(test)]
pub(crate) fn set_test_flood_on_take(folder: &std::path::Path) {
    TEST_FLOOD_ON_TAKE.lock().unwrap().push(folder.to_path_buf());
}
/// Chats of one folder that send the same burst when they take a message into the queue behind a running turn: a reader
/// falls behind during the turn in front, before its own message is taken.
#[cfg(test)]
static TEST_FLOOD_ON_QUEUED_ACCEPT: Mutex<Vec<PathBuf>> = Mutex::new(Vec::new());
#[cfg(test)]
pub(crate) fn set_test_flood_on_queued_accept(folder: &std::path::Path) {
    TEST_FLOOD_ON_QUEUED_ACCEPT.lock().unwrap().push(folder.to_path_buf());
}
/// Chats of one folder that, as they take a message from the queue, first send a burst and then the tail of a turn
/// ("stale" text, a success `done`): a reader falls behind with the turn in front's end still in its window.
#[cfg(test)]
static TEST_STALE_TAIL_ON_TAKE: Mutex<Vec<PathBuf>> = Mutex::new(Vec::new());
#[cfg(test)]
pub(crate) fn set_test_stale_tail_on_take(folder: &std::path::Path) {
    TEST_STALE_TAIL_ON_TAKE.lock().unwrap().push(folder.to_path_buf());
}
/// Chats of one folder that, once, right after a turn's `done`, send a burst and then a turn the actor opens without any
/// message id (`start` is its first event, `user_message` as an ACP auto-continue or `turn_started` as a CLI's own turn
/// under the SDK host), with "continued" text and its `done`: a reader falls behind past the turn's end. `dropped`: both
/// start events go out first and the burst after them, so the reader misses them too.
#[cfg(test)]
static TEST_IDLESS_TURN_AFTER_DONE: Mutex<Vec<(PathBuf, &'static str)>> = Mutex::new(Vec::new());
#[cfg(test)]
pub(crate) fn set_test_idless_turn_after_done(folder: &std::path::Path, start: &'static str) {
    TEST_IDLESS_TURN_AFTER_DONE.lock().unwrap().push((folder.to_path_buf(), start));
}

/// A chat as scheduled delivery sees it: what it shows now, what it says, and a door for one message.
#[derive(Clone)]
pub(crate) struct DeliveryChat(Handle);
#[derive(Clone, Debug)]
pub(crate) struct LiveAttention {
    pub session_id: String,
    pub project_name: String,
    pub provider_id: &'static str,
    pub running: bool,
    pub phase: String,
    pub card: Option<Value>,
    pub queued_cards: usize,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct PendingCardState {
    pub tool: String,
    pub request_id: String,
    pub since: i64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct LiveSessionState {
    pub phase: String,
    pub provider_id: String,
    pub pending: Option<PendingCardState>,
    /// The Claude CLI is in a turn it opened by itself (a background task ended). `phase` stays `idle` through one until
    /// it writes text, so a restart that asked the phase alone took the chat for one it would not cut (ppm/300).
    pub own_turn: bool,
    /// Background work (commands, agents) that ends with the chat's CLI.
    pub background_tasks: usize,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct LiveStopInfo {
    pub running: bool,
    pub turn_id: Option<String>,
    pub running_since: Option<i64>,
    pub has_background_work: bool,
    pub has_card: bool,
}

#[derive(Clone, Copy, Default)]
pub(crate) struct LiveChat {
    pub running: bool,
    pub card: bool,
}
impl DeliveryChat {
    pub(crate) async fn submit_wake(&self, msg: Value) -> Result<(), crate::assistant::telegram::ports::WakeError> {
        use crate::assistant::telegram::ports::WakeError;
        let live = self.live();
        if live.running || live.card { return Err(WakeError::Busy); }
        let (accepted, result) = tokio::sync::oneshot::channel();
        self.0.wakes.try_send(WakeRequest { message: msg, accepted }).map_err(|e| match e {
            mpsc::error::TrySendError::Full(_) => WakeError::Busy,
            mpsc::error::TrySendError::Closed(_) => WakeError::Other("Chat closed".into()),
        })?;
        match result.await {
            Ok(true) => Ok(()),
            Ok(false) => Err(WakeError::Busy),
            Err(_) => Err(WakeError::Other("Chat closed".into())),
        }
    }
    pub(crate) fn live(&self) -> LiveChat {
        live_of(&self.0)
    }
    pub(crate) fn events(&self) -> broadcast::Receiver<Value> {
        self.0.events.subscribe()
    }
    /// The chat's state as its socket greets a client: phase, pending approval.
    pub(crate) fn state(&self) -> Value {
        self.0.state.lock().unwrap().clone()
    }
    /// True when the message waits behind a turn or another message, false when it starts at once.
    pub(crate) fn submit(&self, msg: Value) -> crate::storage::Result<bool> {
        self.0.submit(msg)
    }
    /// Takes back a message sent with `client` that has not started: the actor drops it from its queue, or on arrival,
    /// and never runs it. The turn in front of it is not touched.
    pub(crate) fn withdraw(&self, client: &str) {
        self.0.preview.lock().unwrap().withdrawn.insert(client.to_owned());
    }
    /// The client id of the message the actor took last: its turn has begun (or ended).
    pub(crate) fn taken(&self) -> Option<String> {
        self.0.preview.lock().unwrap().taken.clone()
    }
    /// Delivers user words forwarded from a card (`deliverUserWords`), reporting whether a turn
    /// `started`, the words were `inserted`, or they `queued` behind a waiting approval/compaction.
    pub(crate) fn submit_user_words(&self, msg: Value, supersede: bool) -> crate::storage::Result<&'static str> {
        if self.0.is_deleted() {
            return Err("Session was deleted".into());
        }
        let delivery = {
            let state = self.0.state.lock().unwrap();
            let idle = state["phase"].as_str().unwrap_or("idle") == "idle"
                && self.0.commands.capacity() == self.0.commands.max_capacity();
            if idle {
                "started"
            } else if !supersede && (!state["pendingApproval"].is_null() || state["compactStatus"] == "compacting") {
                "queued"
            } else {
                "inserted"
            }
        };
        self.0.commands.try_send(msg)?;
        Ok(delivery)
    }
    #[cfg(test)]
    pub(crate) fn raw_commands_sender(&self) -> mpsc::Sender<Value> {
        self.0.commands.clone()
    }
    #[cfg(test)]
    pub(crate) fn delete_state(&self) -> (Arc<std::sync::atomic::AtomicBool>, DeleteScope) {
        (self.0.deleted.clone(), self.0.delete_scope.clone())
    }
}
fn live_of(h: &Handle) -> LiveChat {
    let state = h.state.lock().unwrap();
    // A turn TS runs outside the chat socket is not in its `activeSessions`: whoever asks, the chat looks idle.
    if internal_turn_locked(h) {
        return LiveChat { running: false, card: false };
    }
    LiveChat { running: state["phase"].as_str().unwrap_or("idle") != "idle", card: !state["pendingApproval"].is_null() }
}
/// The chat's running turn was opened by `_internalOrigin` (a group member or router turn, a prompt schedule run, an
/// agent proxy turn). TS runs these outside `ws/chat.ts`, so no live-state reader (attention, `running`, status, the
/// card doors, the dispatcher) sees them. Takes `preview` only: call it after `state` (the file's lock order).
fn internal_turn_locked(h: &Handle) -> bool {
    h.preview.lock().unwrap().origin == Some(crate::assistant::full_mode::TurnOrigin::Internal)
}
impl Chats {
    /// Starts a lifetime scope before opening a chat handle (same epoch-ledger discipline as
    /// `turn_grants::GrantScope`): any delete committed after this call stays revoked for as long
    /// as this scope or the resulting `Handle`/socket lives, with no timer or entry cap.
    pub(crate) fn begin_scope(&self) -> DeleteScope {
        let epoch = self.1.inner.lock().unwrap().begin_scope();
        DeleteScope(Arc::new(DeleteScopeInner {
            gate: self.1.clone(),
            epoch,
        }))
    }

    /// Serializes turn start against Assistant `chat_delete` on the same session.
    /// Returns `None` if the handle was invalidated or the session was deleted after `scope_epoch`
    /// (or while waiting on an active delete), or `Some(TurnGuard)` once registered as running.
    pub(crate) async fn begin_turn_for_handle(
        &self,
        id: &str,
        canonical: Option<&str>,
        handle_deleted: &std::sync::atomic::AtomicBool,
        scope_epoch: u64,
    ) -> Option<TurnGuard> {
        let mut ids = vec![id.to_owned()];
        if let Some(c) = canonical.filter(|s| !s.is_empty() && *s != id) {
            ids.push(c.to_owned());
        }
        loop {
            if handle_deleted.load(std::sync::atomic::Ordering::Acquire) {
                return None;
            }
            let notified = self.1.notify.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            let wait_slot = {
                let mut inner = self.1.inner.lock().unwrap();
                if handle_deleted.load(std::sync::atomic::Ordering::Acquire)
                    || ids.iter().any(|k| inner.revoked_since(k, scope_epoch))
                {
                    return None;
                }
                if let Some(slot) = ids.iter().find_map(|k| inner.deleting.get(k).cloned()) {
                    Some(slot)
                } else {
                    for k in &ids {
                        *inner.active_turns.entry(k.clone()).or_insert(0) += 1;
                    }
                    return Some(TurnGuard {
                        gate: self.1.clone(),
                        ids,
                    });
                }
            };
            if let Some(slot) = wait_slot {
                loop {
                    if handle_deleted.load(std::sync::atomic::Ordering::Acquire) {
                        return None;
                    }
                    match slot.status() {
                        DELETE_COMMITTED => return None,
                        DELETE_ABORTED => break,
                        _ => {
                            notified.as_mut().await;
                            let next = self.1.notify.notified();
                            notified.set(next);
                            notified.as_mut().enable();
                        }
                    }
                }
            }
        }
    }

    /// A turn driven outside the chat's own actor (a prompt schedule's), for as long as the guard is held.
    pub(crate) async fn begin_turn(&self, id: &str, canonical: Option<&str>) -> Option<TurnGuard> {
        let scope = self.begin_scope();
        let deleted = std::sync::atomic::AtomicBool::new(false);
        self.begin_turn_for_handle(id, canonical, &deleted, scope.epoch())
            .await
    }

    /// Atomically checks whether any alias of a session is currently running (either active in
    /// `TurnDeleteGate` or live `phase != "idle"`) and acquires an `AssistantDeleteLock` that
    /// blocks new turns from starting until the delete commits or aborts.
    pub(crate) fn try_begin_assistant_delete(
        &self,
        project: &str,
        seed_aliases: &[String],
        allow_running: bool,
    ) -> Result<AssistantDeleteLock, BeginDeleteError> {
        // The map stays held from the check to the `deleting` entries, so no chat opens in between; the handles are read with
        // it released (lock order at the top of the file).
        let (_map, (all_aliases, live_running)) = self.stable_entries(|entries| {
            let mut all_aliases: Vec<String> = Vec::new();
            for a in seed_aliases {
                if !a.is_empty() && !all_aliases.iter().any(|x| x == a) {
                    all_aliases.push(a.clone());
                }
            }
            let mut live_running = false;
            for (key, handle) in entries {
                let state = handle.state.lock().unwrap();
                let preview = handle.preview.lock().unwrap();
                let sid = state["sessionId"].as_str().unwrap_or("");
                let canon = preview.canonical.as_deref();
                let matches = all_aliases.iter().any(|a| {
                    key == &format!("{project}/{a}") || sid == a || canon == Some(a.as_str())
                });
                if !matches {
                    continue;
                }
                if state["phase"] != "idle" {
                    live_running = true;
                }
                if !sid.is_empty() && !all_aliases.iter().any(|x| x == sid) {
                    all_aliases.push(sid.to_owned());
                }
                if let Some(c) = canon {
                    if !c.is_empty() && !all_aliases.iter().any(|x| x == c) {
                        all_aliases.push(c.to_owned());
                    }
                }
            }
            (all_aliases, live_running)
        });
        let mut inner = self.1.inner.lock().unwrap();
        if all_aliases.iter().any(|a| inner.deleting.contains_key(a)) {
            return Err(BeginDeleteError::AlreadyDeleting);
        }
        let active_turn = all_aliases
            .iter()
            .any(|a| inner.active_turns.get(a).copied().unwrap_or(0) > 0);
        let running = live_running || active_turn;
        if !allow_running && running {
            return Err(BeginDeleteError::StartedWhileWaiting);
        }
        let slot = DeleteSlot::new();
        for a in &all_aliases {
            inner.deleting.insert(a.clone(), slot.clone());
        }
        Ok(AssistantDeleteLock {
            chats: self.clone(),
            aliases: all_aliases,
            slot,
            finished: false,
            was_live_running: running,
        })
    }

    /// True if any alias of the session still has a live non-idle phase or active `TurnGuard`.
    pub(crate) fn is_any_running(&self, project: &str, aliases: &[String]) -> bool {
        for (key, handle) in &self.entries() {
            let state = handle.state.lock().unwrap();
            let preview = handle.preview.lock().unwrap();
            let sid = state["sessionId"].as_str().unwrap_or("");
            let canon = preview.canonical.as_deref();
            let matches = aliases.iter().any(|a| {
                key == &format!("{project}/{a}") || sid == a || canon == Some(a.as_str())
            });
            if matches && state["phase"] != "idle" {
                return true;
            }
        }
        let inner = self.1.inner.lock().unwrap();
        aliases
            .iter()
            .any(|a| inner.active_turns.get(a).copied().unwrap_or(0) > 0)
    }

    /// Sends one cancel command to the live chat handle matching any of `aliases`.
    pub(crate) fn cancel_any(&self, project: &str, aliases: &[String]) {
        let handle = {
            let mut found = None;
            for (key, h) in &self.entries() {
                let state = h.state.lock().unwrap();
                let preview = h.preview.lock().unwrap();
                let sid = state["sessionId"].as_str().unwrap_or("");
                let canon = preview.canonical.as_deref();
                if aliases.iter().any(|a| {
                    key == &format!("{project}/{a}") || sid == a || canon == Some(a.as_str())
                }) {
                    found = Some(h.clone());
                    break;
                }
            }
            found
        };
        if let Some(handle) = handle {
            let _ = handle.commands.try_send(json!({"type": "cancel", "_cancelBy": "ppm"}));
        }
    }

    fn is_revoked_since_locked(&self, id: &str, epoch: u64) -> bool {
        self.1.inner.lock().unwrap().revoked_since(id, epoch)
    }

    #[cfg(test)]
    pub(crate) fn is_deleting(&self, id: &str) -> bool {
        self.1.inner.lock().unwrap().deleting.contains_key(id)
    }

    #[cfg(test)]
    pub(crate) fn revoke_noise_sessions_for_test(&self, count: usize) {
        let mut inner = self.1.inner.lock().unwrap();
        for i in 0..count {
            inner.revoke_all(&[format!("noise-deleted-{i}")]);
        }
    }

    #[cfg(test)]
    pub(crate) fn revoked_stamp_count(&self) -> usize {
        self.1.inner.lock().unwrap().revoked.len()
    }

    #[cfg(test)]
    pub(crate) fn insert_test_handle(
        &self,
        server: &Server,
        project: &str,
        project_path: PathBuf,
        session_id: &str,
        phase: &str,
    ) -> (mpsc::Receiver<Value>, Arc<Mutex<Value>>) {
        let delete_scope = self.begin_scope();
        let (commands, commands_rx) = mpsc::channel(16);
        let (wakes, _wakes_rx) = mpsc::channel(1);
        let (events, _) = broadcast::channel(16);
        let state = Arc::new(Mutex::new(json!({
            "type": "session_state",
            "sessionId": session_id,
            "phase": phase,
            "pendingApproval": null,
        })));
        self.0.lock().unwrap().insert(
            format!("{project}/{session_id}"),
            Handle {
                server: server.weak.clone(),
                project: project.to_owned(),
                project_path,
                provider: Provider::Claude,
                wakes,
                deleted_signal: tokio::sync::watch::channel(false).0,
                acks: Default::default(),
                ack_timeout: std::time::Duration::from_secs(10),
                cards: Default::default(),
                tab_results: broadcast::channel(4).0,
                preview: Default::default(),
                commands,
                events,
                state: state.clone(),
                deleted: Arc::new(std::sync::atomic::AtomicBool::new(false)),
                delete_scope,
            },
        );
        (commands_rx, state)
    }

    /// The chat's live state without opening it: a chat nobody has opened runs nothing.
    pub(crate) fn live(&self, project: &str, id: &str) -> Option<LiveChat> {
        if let Some(h) = self.handle(&format!("{project}/{id}")) {
            return Some(live_of(&h));
        }
        let prefix = format!("{project}/");
        for (_, h) in self.entries().into_iter().filter(|(k, _)| k.starts_with(&prefix)) {
            if h.preview.lock().unwrap().canonical.as_deref() == Some(id) {
                return Some(live_of(&h));
            }
        }
        None
    }
}
/// Whether a Claude chat's conversation is on disk (a chat never started has none).
pub(crate) fn transcript_exists(path: &str, id: &str) -> bool {
    super::history::transcript_path(path, id).ok().is_some_and(|p| p.symlink_metadata().is_ok_and(|m| m.is_file()))
}
#[derive(Clone, PartialEq, Eq)]
pub(crate) enum OpenPolicy {
    Any,
    Upgrade,
    ExistingProject { allow_design: bool },
    /// PPM's own chat in a folder that is no registered project (`chat::internal`): the agent proxy's workspace and a prompt
    /// schedule's unregistered folder. Built only in `proxy/agent.rs` and `schedules/run.rs` (`folder_policy_is_built_only_there`);
    /// no WS or HTTP door parses it.
    Folder(PathBuf),
    /// An ordinary chat of the project, as `ExistingProject` with no design chat, whose CLI starts in this folder: a group's
    /// members and router run in the group's own folder, as TS group sessions carry the group's `projectPath`.
    ExistingProjectIn(PathBuf),
}

fn is_safe_segment(id: &str) -> bool {
    !id.is_empty()
        && !id.contains('/')
        && !id.contains('\\')
        && !id.contains('\0')
        && id != "."
        && id != ".."
}

fn is_valid_provider_session_id(provider: Provider, id: &str) -> bool {
    match provider {
        Provider::Claude | Provider::Codex => uuid::Uuid::parse_str(id).is_ok(),
        Provider::Antigravity => {
            uuid::Uuid::parse_str(id).is_ok() || crate::antigravity::history::is_safe_session_id(id)
        }
        Provider::Cursor => is_safe_segment(id),
    }
}

struct IdleOnlySession {
    id: String,
    provider: Provider,
    title: Option<String>,
    stop: Option<Value>,
    stored: Option<String>,
    reject_status: StatusCode,
    reject_message: &'static str,
}

enum OpenResult {
    Live(Handle),
    IdleOnly(IdleOnlySession),
}

fn idle_session_state(
    id: &str,
    title: Option<&str>,
    stop: Option<&Value>,
    stored: Option<&str>,
) -> Value {
    json!({
        "type": "session_state",
        "sessionId": id,
        "phase": "idle",
        "streamSeq": 0,
        "pendingApproval": null,
        "sessionTitle": title,
        "compactStatus": null,
        "turnStop": stop,
        "permissionMode": stored,
        "boundPermissionMode": null,
    })
}

/// Opens (or finds) an existing ordinary chat for scheduled delivery.
pub(crate) async fn open_for_delivery(s: Server, project: String, session: String) -> Result<DeliveryChat, api::Failure> {
    open_session(s, project, session, Provider::Claude, OpenPolicy::ExistingProject { allow_design: false }).await.map(DeliveryChat)
}

/// Opens (or finds) an existing ordinary chat for server delivery using its declared provider.
/// `open_for_delivery`, the chat's CLI starting in `folder` rather than the project's own (`OpenPolicy::ExistingProjectIn`).
/// A chat already open keeps the folder it started in.
pub(crate) async fn open_for_delivery_in(s: Server, project: String, session: String, folder: PathBuf) -> Result<DeliveryChat, api::Failure> {
    open_session(s, project, session, Provider::Claude, OpenPolicy::ExistingProjectIn(folder)).await.map(DeliveryChat)
}

pub(crate) async fn open_for_delivery_provider(s: Server, project: String, session: String, provider_id: &str) -> Result<DeliveryChat, api::Failure> {
    open_session(s, project, session, Provider::from_param(Some(provider_id)), OpenPolicy::ExistingProject { allow_design: false }).await.map(DeliveryChat)
}

pub(crate) async fn open_assistant(s:Server, session:String, provider:&str)->Result<DeliveryChat,api::Failure>{
    open_session(s,"__assistant__".into(),session,Provider::from_param(Some(provider)),OpenPolicy::Any).await.map(DeliveryChat)
}

pub(crate) async fn send_project_turn(s:Server,project:String,session:String,text:String)->Result<bool,api::Failure>{
    let handle=open_session(s,project,session,Provider::Claude,OpenPolicy::ExistingProject { allow_design: false }).await?;
    handle.submit(json!({"type":"message","clientMessageId":uuid::Uuid::new_v4().to_string(),"content":text,"priority":"later","_systemTurn":true})).map_err(|e|api::bad(e.to_string()))
}

/// Wakes a chat whose `memory_wait` succeeded or expired (`memory-guard.service.ts`).
/// Waits behind any running turn (`priority: "later"`) instead of steering it.
pub(crate) async fn wake_for_memory(
    s: Server,
    project: String,
    session: String,
    provider_id: String,
    text: String,
) -> Result<bool, api::Failure> {
    deliver_system_note(s, project, session, provider_id, text).await
}

/// Puts a note from PPM itself into a chat as a system turn, behind any running turn
/// (`priority: "later"`): the memory wake, and the note a chat gets when it is made an agent.
/// Answers whether it was queued behind a turn (false: it started one).
pub(crate) async fn deliver_system_note(
    s: Server,
    project: String,
    session: String,
    provider_id: String,
    text: String,
) -> Result<bool, api::Failure> {
    let policy = if project == "__assistant__" {
        OpenPolicy::Any
    } else {
        OpenPolicy::ExistingProject { allow_design: true }
    };
    let handle = open_session(
        s,
        project,
        session,
        Provider::from_param(Some(&provider_id)),
        policy,
    )
    .await?;
    handle
        .submit(json!({
            "type": "message",
            "clientMessageId": uuid::Uuid::new_v4().to_string(),
            "content": text,
            "priority": "later",
            "_systemTurn": true
        }))
        .map_err(|e| api::bad(e.to_string()))
}

pub(crate) async fn send_project_turn_with_mode(
    s: Server,
    project: String,
    session: String,
    text: String,
    unattended: bool,
) -> Result<&'static str, api::Failure> {
    let handle = open_session(
        s,
        project,
        session,
        Provider::Claude,
        OpenPolicy::ExistingProject { allow_design: false },
    )
    .await?;
    if unattended {
        let busy = {
            let state = handle.state.lock().unwrap();
            state["phase"].as_str().unwrap_or("idle") != "idle"
                || !state["pendingApproval"].is_null()
                || handle.commands.capacity() < handle.commands.max_capacity()
        };
        if busy {
            return Err(api::Failure(StatusCode::CONFLICT, "busy".into()));
        }
    }
    let mut payload = json!({
        "type": "message",
        "clientMessageId": uuid::Uuid::new_v4().to_string(),
        "content": text,
        "priority": "later",
        "_systemTurn": true,
    });
    if unattended {
        payload["_turnOrigin"] = json!("watch");
    }
    let queued = handle.submit(payload).map_err(|e| api::bad(e.to_string()))?;
    Ok(if queued { "queued" } else { "started" })
}

pub(crate) async fn deliver_collab(s:Server,project:String,id:String,delivery:&str,sender:&str,body:String,expected_mode:&str,model:Option<&str>)->Result<bool,api::Failure>{
    let handle=open_session(s.clone(),project,id.clone(),Provider::Claude,OpenPolicy::ExistingProject { allow_design: true }).await?;
    // ppm/232: when this message reached the chat, written before `submit` returns. The actor takes the message later,
    // so a status read right after the send must already know a stop older than this is not the message's.
    handle.preview.lock().unwrap().received_ms=Some(crate::notifications::now_ms());
    s.collab_unread.add(sender,&id,delivery);
    // The from-session block of what PPM delivers here is believed by the turn tracker; a block in any other message is not.
    crate::collab::turn_routing::TRACKER.vouch(&body);
    let result=handle.submit(json!({"type":"message","clientMessageId":delivery,"content":body,"model":model,"priority":"next","_collabExpectedMode":expected_mode,"_queuedBy":sender})).map_err(|e|api::bad(e.to_string()));
    if result.is_err(){s.collab_unread.taken(delivery)} else {
        let state=handle.state.lock().unwrap();
        provider_card(&s,&id,&state["pendingApproval"]);
    }
    result
}
/// Opens PPM's own Claude chat `session` in `policy`'s folder under the reserved project `__internal__`, writing its rows first
/// (`chat::internal::ensure_row`). Refused when the row belongs to a project (registration moved it there): the caller then
/// opens it in that project.
pub(crate) async fn open_in_folder(s:Server,session:String,policy:OpenPolicy,title:String)->Result<DeliveryChat,api::Failure>{
    open_in_folder_for(s,session,policy,title,"claude").await
}
/// `open_in_folder` for the provider `provider_id` names: the agent proxy serves every registered provider (TS
/// `proxy-agent-turn.ts`), so its chat for Cursor or Antigravity runs on the same actor a browser chat of theirs does.
/// Codex has its own door in the proxy and is refused here. The chat's provider is recorded with its row, as `insert_session`
/// does for an ordinary chat, so `open_session_inner` reads it like any other chat's and needs no case of its own.
pub(crate) async fn open_in_folder_for(s:Server,session:String,policy:OpenPolicy,title:String,provider_id:&str)->Result<DeliveryChat,api::Failure>{
    let OpenPolicy::Folder(folder)=&policy else { return Err(api::bad("Not a folder chat")) };
    let provider=match provider_id{
        "claude"=>Provider::Claude,
        "cursor"=>Provider::Cursor,
        "antigravity"=>Provider::Antigravity,
        other=>return Err(api::bad(format!("An internal chat cannot run on provider \"{other}\""))),
    };
    if !is_valid_provider_session_id(provider,&session){return Err(api::bad("Invalid session id"));}
    let (id,dir)=(session.clone(),folder.to_string_lossy().into_owned());
    api::db(s.clone(),move|db|{
        super::internal::ensure_row(db,&id,&title,&dir)?;
        match provider{
            Provider::Cursor=>{db.execute("INSERT OR IGNORE INTO cursor_sessions(id) VALUES(?)",[&id])?;}
            Provider::Antigravity=>{db.execute("INSERT OR IGNORE INTO antigravity_sessions(id) VALUES(?)",[&id])?;}
            Provider::Claude|Provider::Codex=>{}
        }
        Ok(())
    }).await?;
    open_session(s,super::internal::PROJECT.into(),session,provider,policy).await.map(DeliveryChat)
}
async fn open_session(s:Server,project:String,session:String,requested:Provider,policy:OpenPolicy)->Result<Handle,api::Failure>{
    let internal=project==super::internal::PROJECT;
    match open_session_inner(s,project,session,requested,policy).await? {
        OpenResult::Live(handle) => {
            // A server-side door (a delivery, a headless turn) made or found the chat's entry: TS greets the first socket
            // to open it as an existing one (`activeSessions.get` finds it), whose `mcpNeedsAuth` is at least `[]`. An
            // internal turn runs outside the chat's entry there.
            if !internal {
                let mut state=handle.state.lock().unwrap();
                if state.get("mcpNeedsAuth").is_none(){state["mcpNeedsAuth"]=json!([]);}
            }
            Ok(handle)
        }
        OpenResult::IdleOnly(idle) => Err(api::Failure(idle.reject_status,idle.reject_message.into())),
    }
}
async fn open_session_inner(s:Server,project:String,session:String,requested:Provider,policy:OpenPolicy)->Result<OpenResult,api::Failure>{
    let delete_scope = s.chats.begin_scope();
    let raw_session = session.clone();
    let project_name=project.clone();
    let assistant_path=s.home.join("assistant/ppm");
    let info = api::db(s.clone(), move |db| {
        use rusqlite::OptionalExtension;
        // Preserve strict per-provider session ID validation for all internal open policies.
        // Only the WS upgrade path (`OpenPolicy::Upgrade`) permits arbitrary safe path segments
        // so browser tabs / probes (e.g. `9371`) can receive an idle `session_state` greeting
        // matching TS `src/server/index.ts` + `src/server/ws/chat.ts`, without creating live
        // handles or writing DB rows for provider-invalid IDs.
        let valid_id = if policy == OpenPolicy::Upgrade {
            is_safe_segment(&session)
        } else {
            is_valid_provider_session_id(requested, &session)
        };
        if !valid_id {
            return Err(api::bad("Invalid session id"));
        }
        let canonical_codex:Option<String>=db.query_row("SELECT id FROM codex_sessions WHERE thread_id=?",[&session],|r|r.get(0)).optional()?;
        let canonical_ag:Option<String>=db.query_row("SELECT id FROM antigravity_sessions WHERE acp_id=?",[&session],|r|r.get(0)).optional()?;
        let canonical_cur:Option<String>=db.query_row("SELECT id FROM cursor_sessions WHERE cli_id=?",[&session],|r|r.get(0)).optional()?;
        let session=canonical_codex.or(canonical_ag).or(canonical_cur).unwrap_or(session);
        // The provider PPM recorded for this chat (`row_provider` is the one door that infers it from the tables).
        let recorded=crate::basic::sessions::recorded_provider(db,&session)?;
        let kind=crate::basic::sessions::known_provider(&recorded);
        if !matches!(kind,"claude"|"codex"|"antigravity"|"cursor") {
            return Err(api::bad(format!("Chat transport for provider \"{recorded}\" is unavailable")));
        }
        let assistant=db.query_row("SELECT provider,title FROM assistant_sessions WHERE id=?",[&session],|r|Ok((r.get::<_,String>(0)?,r.get::<_,String>(1)?))).optional()?;
        // `__internal__` is no project to every door but the folder opener (`chat::internal`); there the row must be internal.
        let path=if let OpenPolicy::Folder(ref folder)=policy{
            if project!=super::internal::PROJECT || assistant.is_some() || !super::internal::is_internal(db,&session)?{
                return Err(api::Failure(StatusCode::NOT_FOUND,"Session not found".into()));
            }
            Some(folder.to_string_lossy().into_owned())
        }else if project==super::internal::PROJECT{
            if policy!=OpenPolicy::Upgrade{return Err(api::missing(&project));}
            None
        }else if project=="__assistant__"{
            if assistant.is_none(){return Err(api::Failure(StatusCode::NOT_FOUND,"Session not found".into()));}
            Some(assistant_path.to_string_lossy().into_owned())
        }else{
            if assistant.is_some(){return Err(api::Failure(StatusCode::NOT_FOUND,"Session not found".into()));}
            match api::project_path(db,&project) {
                Ok(_) if matches!(policy, OpenPolicy::ExistingProjectIn(_)) => {
                    let OpenPolicy::ExistingProjectIn(ref folder) = policy else { unreachable!() };
                    Some(folder.to_string_lossy().into_owned())
                }
                // A chat an Overnight night made lives in its worktree: its transcript is filed under that folder,
                // and a browser opening it in the project's own folder would find no history (ppm/162).
                Ok(p) => Some(
                    crate::overnight::store::session_folder(db, &session)
                        .ok()
                        .flatten()
                        .filter(|f| std::path::Path::new(f).is_dir())
                        .unwrap_or(p),
                ),
                // Match TS `src/server/index.ts` + `src/server/ws/chat.ts` (`reportUnregisteredProject`):
                // an authenticated browser chat socket for a deleted/unregistered project still upgrades
                // and greets with an idle `session_state` rather than failing the HTTP handshake, while
                // internal callers remain fail-closed and never run without a registered project path.
                Err(api::Failure(StatusCode::NOT_FOUND, _)) if policy == OpenPolicy::Upgrade => None,
                Err(e) => return Err(e),
            }
        };
        let row:Option<(String,String)>=db.query_row(
            "SELECT coalesce(project,CASE WHEN id IN (SELECT id FROM internal_chats) THEN '__internal__' ELSE '__assistant__' END),title FROM chat_sessions WHERE id=?",[&session],
            |r| Ok((r.get(0)?,r.get(1)?))
        ).optional()?;
        let existing = match policy {
            OpenPolicy::ExistingProject { allow_design } => Some(allow_design),
            OpenPolicy::ExistingProjectIn(_) => Some(false),
            _ => None,
        };
        if let Some(allow_design) = existing {
            let blocked_design = !allow_design
                && db.query_row("SELECT EXISTS(SELECT 1 FROM session_designs WHERE session_id=?)", [&session], |r| r.get::<_, bool>(0))?;
            if row.is_none() || project == "__assistant__" || blocked_design {
                return Err(api::bad("No ordinary project chat for this task"));
            }
        }
        if row.as_ref().is_some_and(|(owner,_)|owner!=&project){
            return Err(api::Failure(StatusCode::NOT_FOUND,"Session not found".into()));
        }
        let provider = if let Some((ref p, _)) = assistant {
            Provider::from_param(Some(p.as_str()))
        } else if kind=="claude" && row.is_none() {
            // Nothing recorded for the id: the opener's request decides.
            requested
        } else {
            Provider::from_param(Some(kind))
        };
        let provider_valid = is_valid_provider_session_id(provider, &session);
        let has_owned_row = row.is_some();
        let title=assistant.or(row).map(|(_,t)|t);
        let started = if path.is_some() && provider_valid {
            db.query_row("SELECT EXISTS(SELECT 1 FROM claude_started_sessions WHERE id=?)",[&session],|r| r.get::<_,bool>(0))?
        } else {
            false
        };
        let (stop, stored) = if (path.is_some() && provider_valid) || has_owned_row {
            let stop:Option<String>=db.query_row("SELECT stop FROM chat_turn_stops WHERE id=?",[&session],|r|r.get(0)).optional()?;
            let stop:Option<Value>=stop.map(|v|serde_json::from_str(&v)).transpose()?;
            let stored:Option<String>=db.query_row("SELECT mode FROM chat_permission_modes WHERE id=?",[&session],|r|r.get(0)).optional()?;
            (stop, stored)
        } else {
            (None, None)
        };
        let resume=path.as_deref().is_some_and(|p| provider==Provider::Claude && provider_valid && (started || transcript_exists(p,&session)));
        Ok((path,title,resume,stop,session,provider,stored,provider_valid))
    })
    .await?;
    let (path,title,started,stop,id,provider,stored,provider_valid) = info;
    let idle_reason = if path.is_none() {
        Some((StatusCode::NOT_FOUND, "Project not found"))
    } else if !provider_valid {
        Some((StatusCode::BAD_REQUEST, "Invalid session id"))
    } else {
        None
    };
    if let Some((reject_status, reject_message)) = idle_reason {
        let epoch = delete_scope.epoch();
        if s.chats.is_revoked_since_locked(&id, epoch)
            || s.chats.is_revoked_since_locked(&raw_session, epoch)
        {
            return Err(api::Failure(StatusCode::NOT_FOUND, "Session not found".into()));
        }
        return Ok(OpenResult::IdleOnly(IdleOnlySession {
            id,
            provider,
            title,
            stop,
            stored,
            reject_status,
            reject_message,
        }));
    }
    let path = path.expect("checked above");
    let handle = {
        let mut map = s.chats.0.lock().unwrap();
        let epoch = delete_scope.epoch();
        if s.chats.is_revoked_since_locked(&id, epoch)
            || s.chats.is_revoked_since_locked(&raw_session, epoch)
        {
            return Err(api::Failure(StatusCode::NOT_FOUND, "Session not found".into()));
        }
        map.entry(format!("{project_name}/{id}")).or_insert_with(||{
            let (commands,commands_rx)=mpsc::channel(64);let(wakes,wakes_rx)=mpsc::channel(1);let(deleted_signal,deleted_rx)=tokio::sync::watch::channel(false);let acks:AckMap=Default::default();let rx=CommandInbox::new(commands_rx,wakes_rx,deleted_rx,acks.clone());let(events,_)=broadcast::channel(512);
            let cwd=PathBuf::from(path);
            let deleted = Arc::new(std::sync::atomic::AtomicBool::new(false));
            let initial = idle_session_state(&id, title.as_deref(), stop.as_ref(), stored.as_deref());
            let h=Handle{server:s.weak.clone(),project:project_name.clone(),project_path:cwd.clone(),provider,wakes,deleted_signal,acks:acks.clone(),ack_timeout:std::time::Duration::from_secs(10),cards:Default::default(),tab_results:broadcast::channel(32).0,preview:Default::default(),commands,events,state:Arc::new(Mutex::new(initial)),deleted:deleted.clone(),delete_scope:delete_scope.clone()};
            tokio::spawn(run(s.clone(),project_name,started,provider,id,cwd,rx,h.events.clone(),h.state.clone(),h.preview.clone(),h.cards.clone(),acks,deleted,delete_scope)); h
        }).clone()
    };
    Ok(OpenResult::Live(handle))
}
struct DeviceSocket(mpsc::Sender<String>);
impl crate::assistant::requesting_device::Socket for DeviceSocket{
    fn send(&self,frame:&str)->bool{self.0.try_send(frame.into()).is_ok()}
}
struct DeviceRegistration(Server,String,u64);
impl Drop for DeviceRegistration{
    fn drop(&mut self){self.0.devices.disconnect(&self.0.chats.canonical_of(&self.1),self.2);}
}
async fn enrich_initial_state(server: &Server, initial: &mut Value, provider: Provider, assistant: bool) {
    // How the last turn went when it was not clean (ppm/154's scorecard), only while the chat is idle.
    initial["runOutcome"] = crate::learn::greeting_outcome(server, initial["sessionId"].as_str().unwrap_or_default().to_owned(), initial["phase"] == "idle").await;
    // The next-step box under the last answer, only while the chat is idle (ppm/155).
    initial["nextStep"] = crate::next_step::live::for_greeting(initial["sessionId"].as_str().unwrap_or_default(), initial["phase"] == "idle");
    // The session's "AI-approved" marks (`aiApprovedMarks`); none when the trace cannot be read.
    let session = initial["sessionId"].as_str().unwrap_or_default().to_owned();
    // The next-message suggestion on screen, only while the chat is idle (`suggestionForGreeting`).
    initial["suggestion"] = server.suggestions.greeting(&server.chats.canonical_of(&session), initial["phase"] == "idle");
    let home = server.home.clone();
    let marks = tokio::task::spawn_blocking(move || crate::session_trace::ai_approved_marks(&home, &session).map_err(|e| (session, e))).await;
    initial["aiApproved"] = match marks {
        Ok(Ok(marks)) => json!(marks),
        Ok(Err((session, e))) => {
            log_warn!("chat", "session={session} could not read its AI-approved marks: {e}");
            json!([])
        }
        Err(e) => {
            log_warn!("chat", "could not read AI-approved marks: {e}");
            json!([])
        }
    };
    let prov_id = provider.as_str();
    let mode_session = initial["sessionId"].as_str().unwrap_or_default().to_owned();
    if let Ok((def_model, def_effort, default_mode, thinking)) = api::db(server.clone(), move |db| {
        use rusqlite::OptionalExtension;
        let ai_raw: Option<String> = db
            .query_row("SELECT value FROM settings WHERE key='ai'", [], |r| r.get(0))
            .optional()?;
        let ai: Value = serde_json::from_str(ai_raw.as_deref().unwrap_or("{}"))?;
        let (a_model, a_effort) = if assistant {
            let cfg = crate::assistant::settings::current(db)?;
            crate::assistant::persona::provider_defaults(&cfg, prov_id)
        } else {
            (None, None)
        };
        // `sessionProviderConfig`: the provider's settings over a new install's defaults (Claude: opus, high).
        let cfg = super::prepare::config(db)?;
        let p_model = cfg["providers"][prov_id]["model"]
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        let p_effort = cfg["providers"][prov_id]["effort"]
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        // `resolveSessionModel`/`resolveSessionEffort`: the chat's own pick first.
        let (s_model, s_effort) = super::session_picks::stored(db, &mode_session)?;
        // `greetingPermission`: what a message carrying no mode runs in when nothing is stored — shown, never sent.
        let default_mode = super::permission_mode::chat_default_mode(db, &cfg, &mode_session, prov_id).0;
        // `resolveSessionThinkingEnabled`: the chat's own pick, else the provider's budget.
        let thinking = super::session_thinking::enabled(super::session_thinking::stored(db, &mode_session)?, &ai["providers"][prov_id]);
        Ok((s_model.or(a_model).or(p_model), s_effort.or(a_effort).or(p_effort), default_mode, thinking))
    })
    .await
    {
        initial["defaultPermissionMode"] = json!(default_mode);
        // TS greets a new entry without `thinking` (`ws/chat.ts`, the new-entry greeting); a reconnect, `ready`/`resync`
        // and a `set_thinking` answer carry it. A greeting of a live chat after its first has `mcpNeedsAuth`.
        let later = initial.get("mcpNeedsAuth").is_some();
        if later {
            initial["thinking"] = json!(thinking);
        }
        if let Some(m) = def_model {
            initial["model"] = json!(m);
        }
        // The new-entry greeting carries the model but no effort; every later one, and each pick's answer, both.
        if let Some(e) = def_effort.filter(|_| later) {
            initial["effort"] = json!(e);
        }
    }
}

fn idle_only_frame_replies(text: &str, id: &str, greeting: &str, reject_message: &str) -> Vec<String> {
    let Ok(v) = serde_json::from_str::<Value>(text) else {
        return vec![json!({"type":"error","message":"Invalid JSON"}).to_string()];
    };
    match v["type"].as_str() {
        Some("ready" | "resync") => vec![greeting.to_owned()],
        Some("message") => vec![
            json!({"type":"error","message":reject_message}).to_string(),
            json!({"type":"done","sessionId":id,"resultSubtype":"error"}).to_string(),
        ],
        _ => Vec::new(),
    }
}

async fn attach_idle_only(mut ws: WebSocket, session: IdleOnlySession, server: Server) {
    let mut initial = idle_session_state(
        &session.id,
        session.title.as_deref(),
        session.stop.as_ref(),
        session.stored.as_deref(),
    );
    enrich_initial_state(&server, &mut initial, session.provider, false).await;
    let greeting = initial.to_string();
    if ws.send(Message::Text(greeting.clone().into())).await.is_err() {
        return;
    }
    while let Some(frame) = ws.recv().await {
        match frame {
            Ok(Message::Text(t)) => {
                for reply in idle_only_frame_replies(&t, &session.id, &greeting, session.reject_message) {
                    if ws.send(Message::Text(reply.into())).await.is_err() {
                        return;
                    }
                }
            }
            Ok(Message::Close(_)) | Err(_) => return,
            _ => {}
        }
    }
}

/// TS `resolveEffortStatus`: what the chat's CLI last reported (`entry.effortStatus`), else what overrides the chat's
/// effort in the settings files and the environment, for its model (`estimateEffortStatus`); nothing for other providers.
async fn add_effort_status(server: &Server, h: &Handle, state: &mut Value) {
    let reported = h.preview.lock().unwrap().effort_status.clone();
    let status = if let Some(reported) = reported.filter(|_| h.provider == Provider::Claude) {
        reported
    } else if h.provider == Provider::Claude {
        let (s, project, model) = (server.clone(), h.project_path.clone(), state["model"].as_str().map(str::to_owned));
        api::db(server.clone(), move |_| super::effort::claude_status(&s, Some(&project), model.as_deref()))
            .await
            .map(|v| v["status"].clone())
            .unwrap_or(Value::Null)
    } else {
        Value::Null
    };
    state["effortStatus"] = status;
}

/// TS `promptCacheSnapshot`: when the chat's prompt cache was last written, how long it lives and what writing it again
/// would cost, for the composer's countdown and the "cache gone cold" notice. Null for a provider with no prompt cache
/// (only Claude declares one); the window is the API's last report, else what the chat's credential implies.
async fn add_prompt_cache(server: &Server, h: &Handle, state: &mut Value) {
    if h.provider != Provider::Claude {
        state["promptCache"] = Value::Null;
        return;
    }
    let memory = h.preview.lock().unwrap().prompt_cache.clone();
    let session = state["sessionId"].as_str().unwrap_or_default().to_owned();
    let (home, has_turn) = (server.home.clone(), memory.has_turn());
    let read = api::db(server.clone(), move |db| {
        let declared = super::prompt_cache::declared_ttl_ms(db, &home, &session)?;
        // Memory forgets nothing this process saw; a chat it never ran answers from its last row.
        let persisted = if has_turn { None } else { crate::basic::turn_usage::last_cache_state(db, &session)? };
        Ok((declared, persisted))
    })
    .await;
    state["promptCache"] = match read {
        Ok((declared, persisted)) => super::prompt_cache::snapshot(&memory, persisted.as_ref(), Some(declared)),
        Err(e) => {
            log_warn!("chat", "session={} could not read its prompt cache state: {}", state["sessionId"].as_str().unwrap_or_default(), e.1);
            Value::Null
        }
    };
}

/// What a chat the server already holds adds to its greeting, and to `ready`/`resync` (TS `ws/chat.ts`): its prompt cache
/// (`add_prompt_cache`) and the turns it started, which name a tab's own messages (`turnBindings`).
async fn add_entry_facts(server: &Server, h: &Handle, state: &mut Value) {
    state["turnBindings"] = json!(h.preview.lock().unwrap().turn_bindings);
    add_prompt_cache(server, h, state).await;
}

/// TS `sendTurnEvents` for a chat that is not idle, read under the state lock the events are numbered under.
fn turn_events_snapshot(h: &Handle) -> Option<Value> {
    let state = h.state.lock().unwrap();
    if state["phase"] == "idle" {
        return None;
    }
    h.cards.lock().unwrap().replay.frame(state["streamSeq"].as_u64().unwrap_or(0))
}

/// The `session_state` TS answers `set_model`, `set_effort` and `set_thinking` with: that field set, the picks resolved.
async fn pick_answer(server: &Server, h: &Handle, assistant: bool) -> Value {
    let mut state = h.state.lock().unwrap().clone();
    enrich_initial_state(server, &mut state, h.provider, assistant).await;
    add_effort_status(server, h, &mut state).await;
    let mut reply = json!({"type":"session_state","serverTime":jiff::Timestamp::now().as_millisecond()});
    for key in ["sessionId","phase","streamSeq","pendingApproval","sessionTitle","compactStatus","mcpNeedsAuth","model","effort","effortStatus","thinking"] {
        if let Some(value) = state.get(key) {
            reply[key] = value.clone();
        }
    }
    reply
}

/// The person answered a card in the chat itself: this tab is the device they are on now, so a file the Assistant opens
/// "for the user" lands there (TS `chat.ts`, `noteUserDevice` on an answered approval).
fn note_answering_device(server: &Server, session: &str, client: Option<&str>) {
    use crate::assistant::user_devices::{UserDevice, DEVICES};
    if let Some(client) = client {
        DEVICES.note(&server.chats.canonical_of(session), UserDevice::Browser { client_id: client.to_owned(), at: jiff::Timestamp::now().as_millisecond() });
    }
}

async fn attach(mut ws: WebSocket, h: Handle, grant_scope: crate::tab_tools::GrantScope, server: Server, assistant:bool,client_id:Option<String>,non_viewer:bool,has_query_origin:bool) {
    use crate::assistant::{device_broker,requesting_device::Client};
    static NEXT:std::sync::atomic::AtomicU64=std::sync::atomic::AtomicU64::new(1);
    let socket_id=NEXT.fetch_add(1,std::sync::atomic::Ordering::Relaxed);
    let (device_tx,mut device_rx)=mpsc::channel(16);
    // The tab's own id, for `note_answering_device`: a person's tab, never a non-viewer or a loopback socket a server door opened.
    let answering_client=client_id.clone().filter(|_|!non_viewer && !has_query_origin);
    // Frames for this tab alone that are answered off the loop (`background_tool`) come back through the same channel.
    let tab_tx=device_tx.clone();
    let session=h.state.lock().unwrap()["sessionId"].as_str().unwrap_or_default().to_owned();
    // Every chat's socket is a device: the Assistant's screen tools and the tab tools of any chat both reach the user through it.
    let _registration={
        server.devices.connect(&server.chats.canonical_of(&session),Client{id:socket_id,client_id,non_viewer:non_viewer || has_query_origin,socket:Arc::new(DeviceSocket(device_tx))});
        DeviceRegistration(server.clone(),session.clone(),socket_id)
    };
    let mut offered=std::collections::HashSet::<String>::new();
    // A socket closing gives no edit up: a reload or a phone dropping its connection must not send the original while
    // the edited text waits in the draft (the tab takes the edit up again).
    // A browser tab showing the chat: only its picks move a running turn's permission mode (`byPersonOnSocket`).
    let by_person=super::live_mode::by_person(non_viewer,has_query_origin);
    let mut rx = h.events.subscribe();
    let mut initial = {
        let mut state = h.state.lock().unwrap();
        let initial = state.clone();
        // TS greets a new entry without `mcpNeedsAuth`; every later greeting sends `mcpNeedsAuth ?? []`.
        if state.get("mcpNeedsAuth").is_none() {
            state["mcpNeedsAuth"] = json!([]);
        }
        initial
    };
    let reconnect = initial.get("mcpNeedsAuth").is_some();
    enrich_initial_state(&server, &mut initial, h.provider, assistant).await;
    if reconnect {
        add_effort_status(&server, &h, &mut initial).await;
        // TS's greeting of an existing entry always sends the queue, empty or not.
        if initial.get("queue").is_none() {
            initial["queue"] = json!([]);
        }
        add_entry_facts(&server, &h, &mut initial).await;
    }
    if ws
        .send(Message::Text(initial.to_string().into()))
        .await
        .is_err()
    {
        return;
    }
    // A socket joining a chat that is mid-turn gets the turn so far (TS sends it right after the reconnect greeting).
    let mut replayed_through = 0u64;
    if reconnect {
        if let Some(frame) = turn_events_snapshot(&h) {
            replayed_through = frame["streamSeq"].as_u64().unwrap_or(0);
            if ws.send(Message::Text(frame.to_string().into())).await.is_err() {
                return;
            }
        }
    }
    loop {
        tokio::select! {
            Some(frame)=device_rx.recv()=>{
                if let Ok(value)=serde_json::from_str::<Value>(&frame){
                    if let Some(id)=value["requestId"].as_str(){
                        offered.retain(|id|device_broker::assistant_ui_broker().owns(id)||device_broker::tab_open_broker().owns(id)||crate::tab_tools::tabs::tabs_broker().owns(id));
                        offered.insert(id.to_owned());
                    }
                }
                if ws.send(Message::Text(frame.into())).await.is_err(){return}
            },
            input=ws.recv()=>match input{
                Some(Ok(Message::Text(t)))=>if let Ok(mut v)=serde_json::from_str::<Value>(&t){
                    if v["type"]=="assistant_ui_result"{
                        if assistant && !non_viewer{
                            if let Some(result)=device_broker::parse_assistant_ui_result(&v){
                                if result["requestId"].as_str().is_some_and(|id|offered.remove(id)){
                                    device_broker::assistant_ui_broker().settle(&session,&result);
                                }
                            }
                        }
                        continue;
                    }
                    if let Some(obj)=v.as_object_mut(){obj.remove("_deviceSocket");if !non_viewer{obj.insert("_deviceSocket".into(),json!(socket_id));}}
                    if v["type"]=="tabs_result"{
                        // `list_tabs` / `close_tabs`: each device answers for its own tabs, only on the socket it was asked on.
                        if !non_viewer{
                            if let Some(result)=crate::tab_tools::tabs::parse_tabs_result(&v){
                                if result["requestId"].as_str().is_some_and(|id|offered.remove(id)){
                                    crate::tab_tools::tabs::tabs_broker().answer(&session,socket_id,&result);
                                }
                            }
                        }
                        continue;
                    }
                    if v["type"]=="tab_open_result"{
                        // A tab tool's answer settles its call only from the socket the request was offered to.
                        if !non_viewer{
                            if let Some(result)=crate::tab_tools::parse_tab_open_result(&v){
                                if result["requestId"].as_str().is_some_and(|id|offered.remove(id)){
                                    device_broker::tab_open_broker().settle(&session,&result);
                                }
                            }
                        }
                        let _=h.tab_results.send(v);continue;
                    }
                    strip_server_fields(&mut v);
                    // A card the Assistant's own tool endpoint is waiting on is answered here, not by the provider's loop; and
                    // a message typed instead of answering withdraws it.
                    let session=h.state.lock().unwrap()["sessionId"].as_str().unwrap_or("").to_owned();
                    match v["type"].as_str() {
                        Some("approval_response") => {
                            const APPROVAL_NO_LONGER_VALID_MESSAGE: &str = "This approval request is no longer valid — it was already answered, timed out or withdrawn, or PPM restarted. Nothing was run.";
                            let id = v["requestId"].as_str().unwrap_or("").to_owned();
                            let approved = v["approved"] == true;
                            // Mirror TS ws/chat.ts:4227: PPM's own HTTP-only approvals (db_execute,
                            // session_collab, vault) are silently ignored on WS.
                            let card = {
                                let state = h.state.lock().unwrap();
                                h.cards.lock().unwrap().find(&state, &id)
                            };
                            if server.vault.broker.has(&id)
                                || server.db_approvals.has(&id)
                                || server.collab_approvals.has(&id)
                                || card.as_ref().is_some_and(Cards::is_ppm_card)
                            {
                                continue;
                            }
                            // Assistant endpoint approvals settle atomically through the broker's own mutex.
                            let canonical = h.preview.lock().unwrap().canonical.clone();
                            if server.assistant_approvals.has(&id)
                                || card.as_ref().is_some_and(|c| c["origin"] == "endpoint")
                            {
                                let settled = server.assistant_approvals.settle(&session, &id, approved)
                                    || canonical.as_deref().is_some_and(|c| c != session && server.assistant_approvals.settle(c, &id, approved));
                                if settled {
                                    note_answering_device(&server, &session, answering_client.as_deref());
                                    let mut ids = vec![session.clone()];
                                    if let Some(c) = canonical.filter(|c| !c.is_empty() && c != &session) {
                                        ids.push(c);
                                    }
                                    if let Err(e) = crate::assistant::card_store::resolve_open_request_card(&server, &ids, &id, approved, "answered", Some("ws")).await { log_warn!("approvals", "the card of {id} could not be resolved: {e}"); }
                                } else {
                                    let stale = json!({"type":"approval_stale","requestId":&id,"message":APPROVAL_NO_LONGER_VALID_MESSAGE});
                                    if ws.send(Message::Text(stale.to_string().into())).await.is_err() { return; }
                                }
                                continue;
                            }
                            let human_tab = !non_viewer && !has_query_origin;
                            let allow_remember = v["remember"] == true && human_tab;
                            if let Some(obj) = v.as_object_mut() {
                                obj.insert("_allowRemember".into(), Value::Bool(allow_remember));
                                obj.insert("_recordRemember".into(), Value::Bool(human_tab));
                            }
                            // Provider approvals share the exact same atomic claim across WS, HTTP, Telegram, and extension timeouts.
                            // Never persist or announce card resolution here: only the actor loop persists it after the provider
                            // actually receives the decision (so actor exit while waiting on a full mailbox leaves the card open).
                            match dispatch_ws_provider_approval(&h.state, &h.cards, &h.commands, &h.deleted_signal, &id, v).await {
                                WsApprovalHandoff::Dispatched => {
                                    note_answering_device(&server, &session, answering_client.as_deref());
                                    continue;
                                }
                                WsApprovalHandoff::Busy | WsApprovalHandoff::Stale => {
                                    let stale = json!({"type":"approval_stale","requestId":&id,"message":APPROVAL_NO_LONGER_VALID_MESSAGE});
                                    if ws.send(Message::Text(stale.to_string().into())).await.is_err() { return; }
                                    continue;
                                }
                                WsApprovalHandoff::Closed => return,
                            }
                        }
                        Some("message")=>{
                            // A chat deleted under this socket: its actor is stopped, so the message is told why before anything
                            // else looks at it (no turn-reference check, no grant, no approval withdrawn), and nothing runs.
                            if h.is_deleted() {
                                let _ = ws.send(Message::Text(json!({"type":"error","message":"Session was deleted"}).to_string().into())).await;
                                return;
                            }
                            // A socket that is not a person's (a script's loopback, a non-viewer) gives a chat its mode only when
                            // it opens the chat. Stored into a chat that has one, it reaches the user's tab with the next greeting
                            // and the user's next message carries it into the running turn, with nobody having chosen it.
                            if (non_viewer || has_query_origin) && v["permissionMode"].is_string() && !opens_chat(&h) {
                                log_info!("chat", "session={session} kept its own mode: a message from a non-person socket carried {}", v["permissionMode"]);
                                if let Some(obj)=v.as_object_mut(){obj.remove("permissionMode");}
                            }
                            // The reply, turn and task references the person attached and the images: checked, the references written into the message,
                            // the turn references granted to this chat's AI (browser frames only).
                            if let crate::tab_tools::Admitted::Reject(frame)=crate::tab_tools::admit_turn_refs(&server,&h.project,&h.project_path.to_string_lossy(),&session,h.provider.as_str(),&mut v,&grant_scope,has_query_origin).await{
                                if ws.send(Message::Text(frame.to_string().into())).await.is_err(){return}
                                continue;
                            }
                            server.assistant_approvals.withdraw_session(&session,crate::assistant::approval_broker::TYPED_INSTEAD);
                            // A mode the message carries: a person's pick is stored and put in force before the message reaches
                            // the provider, so the turn it joins or opens is decided in it. A socket a server door opened (a
                            // script schedule's `ctx.ai.chat` loopback) or a non-viewer one never moves a running turn, and gives
                            // a mode only to a chat it opens: stored into a chat that has one, it would reach the user's tab with
                            // the next greeting and then the running turn, with nobody having chosen it. Its message runs in the
                            // chat's own mode instead.
                            if let Some(requested)=v["permissionMode"].as_str().filter(|m|matches!(*m,"default"|"acceptEdits"|"plan"|"bypassPermissions")).map(str::to_owned){
                                let busy=h.state.lock().unwrap()["phase"]!="idle";
                                let (subprocess,target)={let p=h.preview.lock().unwrap();(p.warm||p.claude_control.is_some()||p.codex_mode.is_some(),p.target_mode().map(str::to_owned))};
                                let stored={let id=session.clone();api::db(server.clone(),move|db|Ok(super::permission_mode::stored_any_alias(db,&id).is_some())).await.unwrap_or(true)};
                                match super::live_mode::message_mode(by_person,super::live_mode::opens_chat(busy,subprocess,stored)){
                                    super::live_mode::MessageMode::Pick=>{
                                        let held=h.state.lock().unwrap()["permissionMode"].as_str()==Some(requested.as_str());
                                        if target.as_deref()!=Some(requested.as_str()) || !held {
                                            server.chats.pick_mode(&server,&h,&session,&requested,false,None).await;
                                        }
                                    }
                                    super::live_mode::MessageMode::Give=>{}
                                    super::live_mode::MessageMode::Drop=>{
                                        if let Some(obj)=v.as_object_mut(){obj.remove("permissionMode");}
                                        log_info!("chat", "session={session} kept its own mode: a message from a script or non-viewer socket carried {requested}");
                                    }
                                }
                            }
                            // A message's model, effort and thinking picks are kept for the chat (`ws/chat.ts`, the message's
                            // `model`/`effort`/`thinking`), before the turn reads them.
                            {
                                let id=session.clone();
                                let msg=json!({"model":v["model"],"effort":v["effort"],"thinking":v["thinking"]});
                                if let Err(e)=api::db(server.clone(),move|db|Ok(super::session_picks::store_from_message(db,&id,&msg)?)).await{
                                    log_warn!("chat", "session={session} could not save its message's picks: {}",e.1);
                                }
                            }
                            // A new Claude chat that should run in a worktree of its own; the provider honours it only on the
                            // session's first turn, so a stale request on an old chat does nothing.
                            if let Some(name)=v["worktree"].as_str().filter(|n|super::session_worktree::name_ok(n)){
                                let mut p=h.preview.lock().unwrap();
                                if h.provider==Provider::Claude && p.worktree.is_none(){p.worktree_request=Some(name.to_owned());}
                            }
                        }
                        Some("ready"|"resync")=>{
                            // TS: `session_state` again (a tunnel may have lost the greeting), then the running turn so far.
                            let mut state=h.state.lock().unwrap().clone();
                            enrich_initial_state(&server,&mut state,h.provider,assistant).await;
                            add_effort_status(&server,&h,&mut state).await;
                            add_entry_facts(&server,&h,&mut state).await;
                            let mut reply=json!({"type":"session_state","serverTime":jiff::Timestamp::now().as_millisecond()});
                            for key in ["sessionId","phase","streamSeq","pendingApproval","sessionTitle","compactStatus","mcpNeedsAuth","model","effort","effortStatus","thinking","promptCache","turnStop","suggestion","nextStep","aiApproved","turnBindings","boundPermissionMode","runOutcome"]{
                                if let Some(value)=state.get(key){reply[key]=value.clone();}
                            }
                            if reply["phase"]!="idle"{reply["turnStop"]=Value::Null;reply["runOutcome"]=Value::Null;}
                            if ws.send(Message::Text(reply.to_string().into())).await.is_err(){return}
                            if let Some(frame)=turn_events_snapshot(&h){
                                replayed_through=frame["streamSeq"].as_u64().unwrap_or(0);
                                if ws.send(Message::Text(frame.to_string().into())).await.is_err(){return}
                            }
                            // TS replays the shell bar and the CLI's live background tasks, so a reconnecting tab repopulates both.
                            let shells={let p=h.preview.lock().unwrap();(!p.shells.is_empty()).then(||super::background_shells::frame(&session,&p.shells))};
                            if let Some(frame)=shells{if ws.send(Message::Text(frame.to_string().into())).await.is_err(){return}}
                            let tasks=h.preview.lock().unwrap().live_tasks.clone();
                            if !tasks.is_empty() && ws.send(Message::Text(super::live_tasks::frame(&session,&tasks).to_string().into())).await.is_err(){return}
                            // The worktree the chat runs in: the one its CLI reported, else the record PPM kept.
                            let kept=h.preview.lock().unwrap().worktree.clone();
                            let worktree=match kept{
                                Some(wt)=>Some(wt),
                                None=>{let id=session.clone();api::db(server.clone(),move|db|Ok(super::session_worktree::get(db,&id)?.map(|(wt,_)|wt))).await.ok().flatten()}
                            };
                            if let Some(wt)=worktree{
                                h.preview.lock().unwrap().worktree=Some(wt.clone());
                                if ws.send(Message::Text(super::session_worktree::frame(&session,&wt).to_string().into())).await.is_err(){return}
                            }
                            continue;
                        }
                        Some("kill_background_shell")=>{
                            // TS: only a running shell, so a second Stop asks nothing again; it shows `stopping` at once, and the
                            // live CLI stops it (its task id is the shell's) with no model turn. The CLI reports the end itself.
                            // With no live CLI, or one that cannot stop it, the model is asked to call KillShell (`kill_shell_turn`).
                            let shell_id=match &v["shellId"]{Value::String(s)=>s.clone(),other=>other.to_string()};
                            let controller={
                                let mut p=h.preview.lock().unwrap();
                                if p.shells.get(&shell_id).is_none_or(|s|s.status!="running"){continue;}
                                p.shells.set_status(&shell_id,"stopping");
                                p.claude_control.clone()
                            };
                            send_shells(&h.preview,&h.events,&session);
                            let (h2,session2)=(h.clone(),session.clone());
                            tokio::spawn(async move {
                                match controller {
                                    None=>log_info!("chat", "session={session2} kill_background_shell shellId={shell_id}: no live CLI to stop it"),
                                    Some(controller)=>match controller.request(json!({"subtype":"stop_task","task_id":shell_id}),false).await {
                                        Ok(_)=>{log_info!("chat", "session={session2} kill_background_shell stopped directly shellId={shell_id}");return;}
                                        Err(e)=>log_warn!("chat", "session={session2} kill_background_shell direct stop failed shellId={shell_id}: {e}"),
                                    },
                                }
                                match h2.submit(kill_shell_turn(&shell_id)) {
                                    Ok(_)=>log_info!("chat", "session={session2} kill_background_shell requested shellId={shell_id}"),
                                    Err(e)=>log_error!("chat", "session={session2} follow-up failed (kill_background_shell shellId={shell_id}): {e}"),
                                }
                            });
                            continue;
                        }
                        // Only PPM's time limit gives an edit up.
                        Some("queue_edit_release")=>continue,
                        Some("queue_edit_start")=>{
                            let id=v["id"].as_str().unwrap_or("").to_owned();
                            // An edit holds the message until Send, Cancel or the time limit, whatever happens to the
                            // socket: only a person's own browser tab may start one, never a script's or the CLI's socket.
                            if non_viewer || has_query_origin {
                                let reply=json!({"type":"queue_edit_started","id":id,"error":QUEUED_EDIT_BROWSER_ONLY});
                                if ws.send(Message::Text(reply.to_string().into())).await.is_err(){return}
                                continue;
                            }
                            let (tx,reply_rx)=tokio::sync::oneshot::channel();
                            let reply_id={let mut p=h.preview.lock().unwrap();p.next_take_back+=1;let n=p.next_take_back;p.take_back_replies.insert(n,tx);n};
                            if h.is_deleted() || h.commands.send(json!({"type":"queue_edit_start","id":id,"_replyId":reply_id})).await.is_err(){return}
                            let reply=match tokio::time::timeout(std::time::Duration::from_secs(10),reply_rx).await{
                                Ok(Ok(reply))=>reply,
                                _=>{h.preview.lock().unwrap().take_back_replies.remove(&reply_id);json!({"type":"queue_edit_started","id":id,"error":ALREADY_READING})}
                            };
                            if ws.send(Message::Text(reply.to_string().into())).await.is_err(){return}
                            continue;
                        }
                        Some("queue_take_back")=>{
                            // TS answers the asking socket alone (its composer gets the text back); the new list goes to every
                            // device as `queue_state`. The chat's actor owns the queue, so it answers through `_replyId`.
                            let id=v["id"].as_str().unwrap_or("").to_owned();
                            let (tx,reply_rx)=tokio::sync::oneshot::channel();
                            let reply_id={let mut p=h.preview.lock().unwrap();p.next_take_back+=1;let n=p.next_take_back;p.take_back_replies.insert(n,tx);n};
                            if h.is_deleted() || h.commands.send(json!({"type":"queue_take_back","id":id,"discard":v["discard"]==true,"_replyId":reply_id})).await.is_err(){return}
                            let reply=match tokio::time::timeout(std::time::Duration::from_secs(10),reply_rx).await{
                                Ok(Ok(reply))=>reply,
                                _=>{h.preview.lock().unwrap().take_back_replies.remove(&reply_id);take_back_refused(&id)}
                            };
                            if ws.send(Message::Text(reply.to_string().into())).await.is_err(){return}
                            continue;
                        }
                        Some("stop_background_task")=>{
                            // TS: the live CLI stops the task itself (`stop_task`, no model turn) and its next list drops the
                            // row; with no live CLI to ask, or one that refuses, the row is stale and goes at once.
                            let Some(task_id)=v["taskId"].as_str().filter(|t|!t.is_empty()).map(str::to_owned) else {continue};
                            let controller=h.preview.lock().unwrap().claude_control.clone();
                            let (h2,session2)=(h.clone(),session.clone());
                            tokio::spawn(async move {
                                if let Some(controller)=controller {
                                    match controller.request(json!({"subtype":"stop_task","task_id":task_id}),false).await {
                                        Ok(_)=>{log_info!("chat", "session={session2} stop_background_task taskId={task_id}");return;}
                                        Err(e)=>log_warn!("chat", "session={session2} stop_background_task taskId={task_id} failed: {e}"),
                                    }
                                }
                                let tasks={
                                    let mut p=h2.preview.lock().unwrap();
                                    p.live_tasks.retain(|t|t["taskId"]!=task_id.as_str());
                                    p.live_tasks.clone()
                                };
                                let _=h2.events.send(super::live_tasks::frame(&session2,&tasks));
                            });
                            continue;
                        }
                        Some("background_tool")=>{
                            // ppm-rs only (ppm/152): the tab's "Run in background" on a running Bash call. The live CLI
                            // moves that call (`backgroundTasks(toolUseId)`); only the asking tab hears whether it did.
                            let Some(tool_use_id)=super::background_tool::tool_use_id(&v) else {continue};
                            // Answered through this tab's own channel, off the loop: a CLI between turns answers nothing.
                            let controller=h.preview.lock().unwrap().claude_control.clone();
                            super::background_tool::spawn(controller,session.clone(),tool_use_id,tab_tx.clone());
                            continue;
                        }
                        Some("suggestion_feedback")=>{
                            // What became of a next-message suggestion, for the back-off; nothing for the provider.
                            if let (Some(id),Some(action))=(v["id"].as_str(),v["action"].as_str()){server.suggestions.feedback(id,action);}
                            continue;
                        }
                        Some("set_permission_mode")=>{
                            // The mode picker: the chat takes the mode now, a running turn included, rather than with the next
                            // message. The user's own pick, so it needs no card, as a message carrying it never did. Only a
                            // person's tab picks a chat's mode, and a PPM Assistant chat runs under its own setting.
                            let Some(mode)=v["mode"].as_str().filter(|m|matches!(*m,"default"|"acceptEdits"|"plan"|"bypassPermissions")).map(str::to_owned) else {continue};
                            if !by_person || assistant {continue;}
                            let switched=server.chats.pick_mode(&server,&h,&session,&mode,true,Some(socket_id)).await;
                            match switched {
                                Some(super::live_mode::LiveSwitch::Taken{takes_effect,..})=>log_info!("chat", "session={session} mode picked in the UI: {mode} ({takes_effect:?})"),
                                Some(super::live_mode::LiveSwitch::Refused(why))=>log_info!("chat", "session={session} mode picked in the UI: {mode} not live: {why}"),
                                None=>{}
                            }
                            continue;
                        }
                        Some("set_thinking")=>{
                            // TS `set_thinking`: on = adaptive, off = 0, kept for the chat and winning over the provider's
                            // setting. A Claude CLI kept between turns ends at once (TS `abortQuery(…, "set_thinking")`).
                            // `parsed.enabled ? THINKING_ADAPTIVE : 0`: any truthy value is on, as in JavaScript.
                            let on=crate::assistant::card_store::truthy(&v["enabled"]);
                            let id=session.clone();
                            if let Err(e)=api::db(server.clone(),move|db|Ok(super::session_thinking::store(db,&id,super::session_thinking::budget_of(on))?)).await{
                                log_warn!("chat", "session={session} could not save its thinking pick: {}",e.1);
                            }
                            if h.provider==Provider::Claude{release_warm_for_pick(&server,&h,"set_thinking");}
                            log_info!("chat", "session={session} thinking {}",if on {"on"} else {"off"});
                            let reply=pick_answer(&server,&h,assistant).await;
                            if ws.send(Message::Text(reply.to_string().into())).await.is_err(){return}
                            continue;
                        }
                        Some("set_model")=>{
                            // TS `set_model`: kept for the chat and shown at once; a Claude CLI kept between turns ends at once
                            // (TS `abortQuery(…, "set_model")`), so the next turn starts on the new model.
                            let Some(model)=v["model"].as_str().filter(|m|!m.is_empty()).map(str::to_owned) else {
                                if ws.send(Message::Text(json!({"type":"error","message":"model is required"}).to_string().into())).await.is_err(){return}
                                continue;
                            };
                            let (id,m)=(session.clone(),model.clone());
                            if let Err(e)=api::db(server.clone(),move|db|Ok(super::session_picks::store_model(db,&id,&m)?)).await{
                                log_warn!("chat", "session={session} could not save its model: {}",e.1);
                            }
                            // Its levels and limits were the old model's; the settings files stand in until the next turn asks.
                            take_pick(&server,&h,"set_model");
                            log_info!("chat", "session={session} model switched to {model}");
                            let reply=pick_answer(&server,&h,assistant).await;
                            if ws.send(Message::Text(reply.to_string().into())).await.is_err(){return}
                            continue;
                        }
                        Some("set_effort")=>{
                            // TS `set_effort`: only a level the CLI takes ("extra" is the UI's label for xhigh).
                            // A Claude CLI kept between turns ends at once, as for `set_model`.
                            let Some(effort)=super::session_picks::valid_effort(&v["effort"]).map(str::to_owned) else {
                                let message=format!("effort must be one of: {}",super::session_picks::EFFORT_LEVELS.join(", "));
                                if ws.send(Message::Text(json!({"type":"error","message":message}).to_string().into())).await.is_err(){return}
                                continue;
                            };
                            let (id,e)=(session.clone(),effort.clone());
                            if let Err(e)=api::db(server.clone(),move|db|Ok(super::session_picks::store_effort(db,&id,&e)?)).await{
                                log_warn!("chat", "session={session} could not save its effort: {}",e.1);
                            }
                            take_pick(&server,&h,"set_effort");
                            log_info!("chat", "session={session} effort switched to {effort}");
                            let reply=pick_answer(&server,&h,assistant).await;
                            if ws.send(Message::Text(reply.to_string().into())).await.is_err(){return}
                            continue;
                        }
                        _=>{}
                    }
                    if h.is_deleted() || h.commands.send(v).await.is_err(){return}
                },
                Some(Ok(Message::Close(_)))|None|Some(Err(_))=>return,_=>{}
            },
            output=rx.recv()=>match output{
                // A frame the replay just sent already holds is not sent again.
                Ok(v) if v["streamSeq"].as_u64().is_some_and(|seq|seq<=replayed_through)=>{}
                // The echo of a message goes to every device but the one that typed it (TS `echoUserMessage`'s `except`).
                Ok(v) if v["_exceptSocket"].as_u64()==Some(socket_id)=>{}
                Ok(mut v)=>{
                    if let Some(obj)=v.as_object_mut(){obj.remove("_exceptSocket");}
                    if ws.send(Message::Text(v.to_string().into())).await.is_err(){return}
                },
                Err(_)=>return
            }
        }
    }
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum WsApprovalHandoff {
    Dispatched,
    Busy,
    Stale,
    Closed,
}

async fn dispatch_ws_provider_approval(
    state: &Mutex<Value>,
    cards: &Arc<Mutex<Cards>>,
    commands: &mpsc::Sender<Value>,
    deleted: &tokio::sync::watch::Sender<bool>,
    id: &str,
    mut frame: Value,
) -> WsApprovalHandoff {
    if *deleted.borrow() {
        return WsApprovalHandoff::Closed;
    }
    let token = {
        let s = state.lock().unwrap();
        match cards.lock().unwrap().claim(&s, id) {
            ClaimOutcome::Claimed { token, .. } => token,
            ClaimOutcome::Busy => return WsApprovalHandoff::Busy,
            ClaimOutcome::Missing => return WsApprovalHandoff::Stale,
        }
    };
    if let Some(obj) = frame.as_object_mut() {
        obj.insert("_claimToken".into(), json!(token));
    }
    let mut guard = ClaimGuard::new(cards.clone(), None, None, id.to_owned(), token);
    let mut del_rx = deleted.subscribe();
    let sent = tokio::select! {
        biased;
        _ = del_rx.wait_for(|&d| d) => false,
        res = commands.send(frame) => res.is_ok() && !*deleted.borrow(),
    };
    if !sent {
        return WsApprovalHandoff::Closed;
    }
    guard.disarm();
    WsApprovalHandoff::Dispatched
}

#[derive(Clone, Debug)]
struct PendingAgyApproval {
    rpc_id: Value,
    options: Vec<Value>,
    tool: String,
    input: Value,
}

#[derive(Debug)]
enum AcpDispatch<T> {
    /// The decision went to `agy` (written and flushed) and `accepted` ran on it; the guard is the arm's to drop.
    Sent(PendingAgyApproval, T, DispatchGuard),
    /// The claim was cancelled before dispatch; the ack is the caller's to answer.
    Cancelled(Option<tokio::sync::oneshot::Sender<ApprovalAck>>),
    /// The request is no longer pending; the ack is the caller's to answer.
    Missing(Option<tokio::sync::oneshot::Sender<ApprovalAck>>),
}

/// Dispatches an Antigravity ACP permission decision after atomically claiming actor ownership
/// (`Queued(token) -> Dispatching(token)`). If the caller cancelled before dispatch, returns
/// `Ok(AcpDispatch::Cancelled)` without writing to `agy`. The write, its flush and `accepted` (the hand-off) run in
/// one task through `send_decision`, so this future dropped anywhere settles nothing differently (Hold 11). On a write
/// error that task gives the request back (`Dispatching(token) -> Open`) and acks `Failed`, so neither the UI nor the
/// DB card is marked answered, and `pending_perms` gets the request back.
#[allow(clippy::too_many_arguments)]
async fn dispatch_acp_permission_response<T: Send + 'static>(
    rpc: &crate::antigravity::acp::AcpRpc,
    cards: &Arc<Mutex<Cards>>,
    pending_perms: &mut HashMap<String, PendingAgyApproval>,
    req_id: &str,
    token: u64,
    approved: bool,
    ack: Option<tokio::sync::oneshot::Sender<ApprovalAck>>,
    accepted: impl FnOnce(&PendingAgyApproval, Option<tokio::sync::oneshot::Sender<ApprovalAck>>) -> T + Send + 'static,
) -> Result<AcpDispatch<T>, String> {
    let Some(dispatch) = DispatchGuard::begin(cards, req_id, token) else {
        return Ok(AcpDispatch::Cancelled(ack));
    };
    let Some(entry) = pending_perms.remove(req_id) else {
        return Ok(AcpDispatch::Missing(ack));
    };
    let outcome = crate::antigravity::acp::permission_outcome(&entry.options, approved);
    let taken = entry.clone();
    let decided = send_decision(rpc.respond_owned(entry.rpc_id.clone(), outcome), dispatch, ack, move |ack| accepted(&taken, ack));
    match decided.await {
        Ok(Ok((value, dispatch))) => Ok(AcpDispatch::Sent(entry, value, dispatch)),
        Ok(Err(err)) => {
            pending_perms.insert(req_id.to_owned(), entry);
            Err(err)
        }
        Err(_) => {
            pending_perms.insert(req_id.to_owned(), entry);
            Err("the decision writer stopped".into())
        }
    }
}

fn provider_card(server: &Server, session: &str, event: &Value) {
    let Some(tool) = event["tool"].as_str() else {
        return;
    };
    if tool == "ppm:session_collab" {
        return;
    }
    let (kind, title) = if tool == "AskUserQuestion" {
        let questions = event["questions"]
            .as_array()
            .filter(|q| !q.is_empty())
            .or_else(|| event["input"]["questions"].as_array());
        let first = questions
            .and_then(|q| q.first())
            .and_then(|q| q["question"].as_str())
            .map(str::trim)
            .filter(|q| !q.is_empty());
        let count = questions.map_or(0, Vec::len);
        let title = match first {
            Some(text) if count > 1 => format!("{text} (+{} more)", count - 1),
            Some(text) => text.into(),
            None => "A question".into(),
        };
        ("question", title)
    } else {
        let title = if tool == "ppm:db_execute" {
            "A database change"
        } else {
            event["summary"]["headline"]
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or(if tool.is_empty() { "An approval" } else { tool })
        };
        ("approval", title.to_owned())
    };
    let flat = title.split_whitespace().collect::<Vec<_>>().join(" ");
    server.collab_waits.target_card(
        session,
        json!({"kind":kind,"title":bounded_line(&flat,160)}),
    );
}
struct Turn {
    provider: Provider,
    acp: Option<crate::antigravity::acp::LiveAcp>,
    /// This chat's Claude CLI between turns (`claude_warm.rs`).
    claude_warm: Option<super::claude_warm::Parked>,
    cancel_origin:Option<String>,
    last_error:Option<String>,
    cards:Arc<Mutex<Cards>>,
    acks: AckMap,
    preview:Arc<Mutex<Preview>>,
    project:String,
    server: Server,
    id: String,
    cwd: PathBuf,
    events: broadcast::Sender<Value>,
    state: Arc<Mutex<Value>>,
    deleted: Arc<std::sync::atomic::AtomicBool>,
    delete_scope: DeleteScope,

    started: bool,
    queue: std::collections::VecDeque<(Value, Value)>,
    /// Cards a replaced CLI was waiting on when its turn moved to another account. Nothing will
    /// read their answer, but the reference leaves them shown, past the turn's end, until the user
    /// answers one or sends a message (which refuses them).
    held_cards: Vec<String>,
    /// What this chat's runs write into `session-trace.db`. Shared with the task that writes a card's decision to the
    /// provider, which records the answer (Hold 11).
    trace: Arc<Mutex<crate::session_trace::Recorder>>,
    /// The tasks of the chat's `bash_output` spies (`Preview::bash_spies` stops one): dropped with the actor, whatever
    /// ends it, so no spy outlives the actor that started it.
    bash_spy_tasks: Mutex<tokio::task::JoinSet<()>>,
}
/// The arguments a kept CLI is matched by: a message's own `maxTurns` is left out, so a schedule's message goes into a
/// chat's live CLI as TS pushes it into an existing stream, and a CLI it opened stays usable to the chat's next turn.
fn fingerprint_args(args: &[&str], limit: &str, provider_limit: &str) -> Vec<String> {
    let mut out: Vec<String> = args.iter().map(|a| (*a).to_owned()).collect();
    // `--worktree <name>` is on a session's first spawn only, and the CLI that took it stays usable to the chat's next turn.
    if let Some(at) = out.iter().position(|a| a == "--worktree") {
        out.drain(at..(at + 2).min(out.len()));
    }
    if limit == provider_limit {
        return out;
    }
    if let Some(at) = out.iter().rposition(|a| a == "--max-turns") {
        out.drain(at..(at + 2).min(out.len()));
    }
    if provider_limit != "0" {
        out.extend(["--max-turns".to_owned(), provider_limit.to_owned()]);
    }
    out
}
/// A fingerprint's `--model` as the chat's own settings name it (`own`, `cli_model` without the message's `oneMContext`),
/// when it is this turn's model (`effective`): a message's own 1M choice is left out, as its `maxTurns` is. A kept CLI's
/// other model (`with_kept_picks`) is left as it is.
fn fingerprint_model(args: &mut [String], effective: &str, own: &str) {
    let Some(at) = args.iter().position(|a| a == "--model").map(|i| i + 1).filter(|i| *i < args.len()) else { return };
    let strip = super::claude_spawn::strip_1m;
    if strip(&args[at]).eq_ignore_ascii_case(strip(effective)) {
        args[at] = own.to_owned();
    }
}
/// Which door a message came through, as the trace names it (`TraceOrigin`).
fn trace_origin(msg: &Value) -> &'static str {
    if let Some(origin) = crate::assistant::full_mode::internal_origin(msg) {
        return origin;
    }
    if msg["_traceOrigin"].as_str() == Some("scheduler") {
        return "scheduler";
    }
    if msg["_extension"].is_string() {
        return "extension";
    }
    // PPM continuing a chat whose turn it stopped at a safe point to put a new permission mode in force (`mode_continue`).
    if msg["_modeContinue"] == true {
        return "mode_change";
    }
    if msg["_providerContinue"] == true {
        return "provider";
    }
    match crate::assistant::full_mode::TurnOrigin::of_message(msg).channel() {
        "ws" => "ws",
        "telegram" => "telegram",
        "watch" => "watch",
        "ppm" => "ppm_ui",
        _ => "session",
    }
}
/// How long a turn's own start-up writes keep trying while PPM's database is busy, before the turn gives up.
const TURN_DB_BUDGET: std::time::Duration = std::time::Duration::from_secs(120);
/// After this long waiting for the database, the chat says so.
const TURN_DB_NOTICE_AFTER: std::time::Duration = std::time::Duration::from_secs(2);
/// A message taken in while a turn runs waits no longer than SQLite used to (5 s): the running turn's own events,
/// Stop and approvals wait behind it.
const QUEUED_DB_BUDGET: std::time::Duration = std::time::Duration::from_secs(5);
impl Turn {
    /// A write this turn needs before it can start, waited out while PPM's database is busy instead of failing the
    /// turn (`api::db_retry`). After a moment the chat says it is waiting: a status line only, no card and no
    /// notification. `action` may run more than once, so it must be one statement, one transaction, or reads before a
    /// single write.
    #[track_caller]
    fn turn_db<'a, T: Send + 'static>(
        &'a self,
        action: impl Fn(&mut rusqlite::Connection) -> Result<T, api::Failure> + Send + Sync + 'static,
    ) -> impl std::future::Future<Output = io::Result<T>> + 'a {
        self.turn_db_within(TURN_DB_BUDGET, action)
    }
    /// `turn_db` with its own budget.
    #[track_caller]
    fn turn_db_within<'a, T: Send + 'static>(
        &'a self,
        budget: std::time::Duration,
        action: impl Fn(&mut rusqlite::Connection) -> Result<T, api::Failure> + Send + Sync + 'static,
    ) -> impl std::future::Future<Output = io::Result<T>> + 'a {
        let at = std::panic::Location::caller();
        let server = self.server.clone();
        async move {
            let work = crate::db_call::retry_at(server, at, budget, action);
            tokio::pin!(work);
            tokio::select! {
                done = &mut work => return done.map_err(|e| io::Error::other(e.1)),
                _ = tokio::time::sleep(TURN_DB_NOTICE_AFTER) => {}
            }
            self.emit(json!({"type":"status_update","phase":"routing","message":"Waiting for the database..."}));
            let done = work.await;
            // The line goes once the wait is over, whatever comes next.
            self.emit(json!({"type":"status_update","phase":"ready","message":""}));
            done.map_err(|e| io::Error::other(e.1))
        }
    }
    /// The trace's view of a message reaching the provider; true when it opened a run.
    fn trace_message(&self, msg: &Value) -> bool {
        let restarted = {
            let mut p = self.preview.lock().unwrap();
            if crate::assistant::full_mode::TurnOrigin::of_message(msg).is_user() {
                p.done_gate.user_wrote();
            }
            std::mem::take(&mut p.trace_run_ended)
        };
        let mut trace = self.trace.lock().unwrap();
        if restarted {
            trace.end(false);
        }
        trace.user_message(msg, trace_origin(msg))
    }

    /// The PPM tool servers the running provider process or session was started with. The lock is released before
    /// this returns, so the value can be used across an `.await`.
    fn live_ppm_servers(&self) -> Option<super::feature_hints::Attached> {
        self.preview.lock().unwrap().ppm_servers
    }

    /// Builds `<ppm-shared-context>` for `msg`, records `context_added` in the trace, and commits
    /// snapshot + manager task-news cursors (`prepareSendOptions` + `rememberSharedContext`).
    async fn prepare_shared_context(
        &self,
        msg: &Value,
        is_design: bool,
        is_extension_bound: bool,
        attached: Option<super::feature_hints::Attached>,
    ) -> Option<String> {
        let active_sid = self
            .preview
            .lock()
            .unwrap()
            .canonical
            .clone()
            .unwrap_or_else(|| self.id.clone());
        let prepared = Box::pin(super::shared_context::prepare_for_turn(
            &self.server,
            super::shared_context::TurnInput {
                provider_id: self.provider.as_str(),
                session_id: &active_sid,
                project: &self.project,
                project_path: &self.cwd,
                message: msg["content"].as_str().unwrap_or(""),
                message_id: msg["clientMessageId"].as_str(),
                origin: Some(trace_origin(msg)),
                is_design,
                is_extension_bound,
                from_telegram: msg["_fromTelegram"] == true,
                telegram_recent: (msg["_fromTelegram"] == true)
                    .then(|| msg["_telegramRecent"].as_str())
                    .flatten(),
                wake_context: (msg["_watchTurn"] == true)
                    .then(|| msg["_wakeContext"].as_str())
                    .flatten(),
                ui_summary: msg.get("uiSummary"),
                attached,
            },
        ))
        .await;
        if let Some(ref ctx) = prepared.shared_context {
            self.trace
                .lock()
                .unwrap()
                .context_added(ctx, "provider", trace_origin(msg));
        }
        super::shared_context::commit_turn(&self.server, &prepared).await;
        if let Some(commit) = prepared.card_notes_commit {
            let client = msg["clientMessageId"].as_str().unwrap_or("");
            let now = self.preview.lock().unwrap().card_notes.hold(client, commit);
            if let Some(commit) = now {
                super::shared_context::acknowledge_card_notes(&commit);
            }
        }
        prepared.shared_context
    }
    /// `stop`: how an error ended the turn (the state's `turnStop`, which the caller reads under its own state lock).
    fn publish_end(&self,subtype:&str,stop:Option<Value>){
        use crate::assistant::telegram::ports::{self,Lifecycle,Outcome};
        let stop=stop.filter(|s|s["message"].is_string());
        let (session_id, final_text, origin, internal) = {
            let preview = self.preview.lock().unwrap();
            (
                preview.canonical.clone().unwrap_or_else(|| self.id.clone()),
                (!preview.final_text.is_empty()).then(|| preview.final_text.clone()),
                preview.origin.map(|o| o.channel().into()),
                preview.origin == Some(crate::assistant::full_mode::TurnOrigin::Internal),
            )
        };
        let turn_still_running=self.queue_ready();
        if self.project=="__assistant__" && !turn_still_running{
            self.server.assistant_provenance.turn_ended(&session_id);
            self.server.task_unattended.flush(&self.server, &session_id, Some(&self.id));
        } else if self.project=="__assistant__" {
            // The queued message opens the next turn, so that turn is its sender's: a Telegram message queued behind a
            // turn PPM started opens a turn the user started. Keeping the finished turn's record here (because the queue
            // keeps the session running) is what made `card_withdraw` read the user's turn as PPM's.
            if let Some((next,_))=self.unpaused_at(0) {
                let (_, text, origin, trace)=self.provenance_input(next);
                self.server.assistant_provenance.turn_opens_with(&session_id,&text,&origin,trace.as_deref());
            }
        }
        if let Some(ports)=ports::get().filter(|_|!internal){
            let outcome=if self.cancel_origin.is_some(){Outcome::Stopped}
                else if subtype.starts_with("error") || self.last_error.is_some(){Outcome::Failed}else{Outcome::Done};
            let _=ports.lifecycle.send(Lifecycle::TurnEnded{
                session_id,outcome,
                final_text,error:self.last_error.clone(),cancelled_by:self.cancel_origin.clone(),
                turn_still_running,
                origin,
                stop,
            });
        }
    }
    /// The session, text, lifecycle origin and trace origin a message is recorded under (`Lifecycle::UserMessage`, the
    /// Assistant's turn provenance).
    fn provenance_input(&self,msg:&Value)->(String,String,String,Option<String>){
        let origin=crate::assistant::full_mode::TurnOrigin::of_message(msg);
        let session_id=self.preview.lock().unwrap().canonical.clone().unwrap_or_else(||self.id.clone());
        let trace_origin=msg["_traceOrigin"].as_str().map(str::to_owned);
        let lifecycle_origin: String = if trace_origin.is_some(){"ws".into()}else if msg["origin"].as_str()==Some("schedule") && msg["_fromUserSocket"]!=true{"schedule".into()}else{origin.channel().into()};
        let text=lifecycle_text(msg,&session_id,self.provider.as_str());
        (session_id,text,lifecycle_origin,trace_origin)
    }
    fn publish_user_message(&self,msg:&Value){
        use crate::assistant::{full_mode::{MessagePriority, TurnOrigin},telegram::ports::{self,Lifecycle}};
        let origin=TurnOrigin::of_message(msg);
        if origin == TurnOrigin::Ws { self.server.presence.note_ppm_message(); }
        let priority=MessagePriority::of_message(msg);
        let canonical=self.server.chats.canonical_of(&self.id);
        {
            // The device that typed the message is where the Assistant's screen tools and any chat's tab tools open things.
            self.server.devices.note_sender(&canonical,msg["_deviceSocket"].as_u64(),false);
        }
        let running=self.state.lock().unwrap()["phase"]!="idle";
        {
            let mut preview=self.preview.lock().unwrap();
            let p=&mut *preview;
            // TS pushes PPM's KillShell instruction past its turn-origin bookkeeping (`claimTurnOrigin`).
            if msg["_noEcho"] != true { TurnOrigin::claim_on_arrive(&mut p.origin,&mut p.next_origin,running,origin,priority); }
        }
        if origin.is_user() && msg["_providerContinue"] != true {
            if self.project == "__assistant__" {
                self.server.collab_send_guards.user_wrote(&self.server, &[&self.id, &canonical]);
            } else {
                crate::tasks::wake_budget::on_user_wrote(&self.server, &[&self.id, &canonical]);
            }
            // The user wrote: the AI-message pairs this chat is in start counting again, and a paused one reopens.
            let members = if self.project == "__assistant__" {
                vec![crate::ai_messages::pairs::ASSISTANT.to_owned()]
            } else {
                vec![self.id.clone(), canonical.clone()]
            };
            crate::ai_messages::pairs::on_user_wrote(&self.server, members);
        }
        let (session_id,text,lifecycle_origin,trace_origin)=self.provenance_input(msg);
        if self.project=="__assistant__"{
            // A message queued `later` behind a running turn does not reach it: the user's words count for the turn it opens.
            let joins=!running || priority!=Some(MessagePriority::Later);
            self.server.assistant_provenance.note_message_joining(&session_id,&text,&lifecycle_origin,trace_origin.as_deref(),joins);
        }
        if let Some(ports)=ports::get().filter(|_|origin!=TurnOrigin::Internal){
            let _=ports.lifecycle.send(Lifecycle::UserMessage{
                session_id,project_name:self.project.clone(),text,origin:lifecycle_origin,trace_origin,
                image_count:msg["images"].as_array().map_or(0,Vec::len),
            });
        }
    }
    /// Claude's own next-message suggestion (opt-in, TS `nativeSuggestion`): not turn content, and only the suggestion
    /// service decides whether anyone sees it, so it is never sent to the browser as it came.
    fn native_suggestion(&self, frame: &Value) {
        if let Some(text) = prompt_suggestion_text(frame) {
            let session_id = self.preview.lock().unwrap().canonical.clone().unwrap_or_else(|| self.id.clone());
            self.server.suggestions.native(&session_id, &text);
        }
    }
    /// An extension message's wall-clock budget: its deadline and length (`timeoutMs`, 30 min by default).
    fn extension_budget(msg: &Value) -> Option<(tokio::time::Instant, u64)> {
        msg["_extension"].is_string().then(|| {
            let ms = msg["timeoutMs"].as_u64().unwrap_or(1_800_000);
            (tokio::time::Instant::now() + std::time::Duration::from_millis(ms), ms)
        })
    }
    /// A queued message the CLI now starts as its own turn: the turn takes that message's owner, notification choice and
    /// budget, and an extension's place in its cap is given back (TS counts a turn until it is delivered).
    fn steered_turn_owner(&self, msg: &Value) -> (bool, Option<(tokio::time::Instant, u64)>) {
        let owner = msg["_extension"].as_str();
        {
            let mut p = self.preview.lock().unwrap();
            p.is_extension = owner.is_some();
            p.extension_owner = owner.map(str::to_owned);
            p.notify_on_done = msg["_notifyOnDone"] == true;
        }
        if let Some(owner) = owner {
            self.server.headless.release(owner, &self.id);
        }
        (owner.is_some(), Self::extension_budget(msg))
    }
    fn take_ack(&self, cmd: &Value) -> Option<tokio::sync::oneshot::Sender<ApprovalAck>> {
        take_ack_from(&self.acks, cmd)
    }
    /// A user message that reached a chat after it was deleted: nothing starts, and the sender hears why.
    fn refuse_deleted_message(&self, msg: &Value) {
        let delivery = msg["clientMessageId"].as_str().unwrap_or("").to_owned();
        self.server.collab_unread.taken(&delivery);
        // A sender still waiting for its verdict hears it, and gives its place back itself.
        if let Some(n) = msg["_admitId"].as_u64() {
            if let Some(tx) = self.preview.lock().unwrap().admissions.remove(&n) {
                let _ = tx.send(Err("Session was deleted".into()));
            }
        } else if let Some(owner) = msg["_extension"].as_str() {
            self.server.headless.release(owner, &self.id);
        }
        self.emit(json!({"type":"error","message":"Session was deleted"}));
    }
    fn live_card(&self) -> LiveCard {
        LiveCard {
            server: self.server.clone(),
            project: self.project.clone(),
            chat: self.id.clone(),
            provider: self.provider,
            state: self.state.clone(),
            cards: self.cards.clone(),
            events: self.events.clone(),
            preview: self.preview.clone(),
        }
    }
    fn finish_provider_card(&self,id:&str,resolved:Option<ResolvedCard>){
        self.live_card().finish(id, resolved);
    }
    /// Call as the very next statement after the provider took the decision (`cmd`, the `approval_response` it came
    /// from), with no await in between: hands the decision, the answer to remember, the ack and the ending of the live
    /// card to the writer (`accept_provider_answer`), which nothing the actor holds can cancel. The writer remembers the
    /// answer, tries the mirrored DB card, ends the live card (queue, claim, `approval_resolved`, the next card shown)
    /// and acks once the card is stored; `finish_handed_off` only waits for the live card to go. While the write runs
    /// every claim is busy, and once the live card is gone the DB card is no longer open, so no caller finds the
    /// request gone while its card still waits.
    #[allow(clippy::too_many_arguments)]
    fn hand_off_answer(
        &self,
        id: &str,
        approved: bool,
        by: Option<String>,
        answers: Option<Value>,
        remember: Option<RememberAnswer>,
        ack: Option<tokio::sync::oneshot::Sender<ApprovalAck>>,
        cmd: &Value,
    ) -> AcceptedAnswer {
        self.live_card().hand_off(id, approved, by, answers, remember, ack, cmd)
    }
    async fn finish_handed_off(&self, accepted: AcceptedAnswer) {
        accepted.settle().await;
    }
    /// Single Claude decision-write and hand-off path shared by direct approval responses and
    /// post-heavy-gate user approvals (`GateComplete::UserApproved`), preserving the Hold 9/11
    /// invariant that nothing awaits between provider acceptance and card hand-off.
    async fn send_claude_approval_decision(
        &self,
        conn: &crate::claude::Connection,
        cwd_str: &str,
        d: ClaudeApprovalDecision,
    ) -> io::Result<()> {
        let ClaudeApprovalDecision {
            id,
            approved,
            answer,
            by,
            answers,
            choice,
            save_rule,
            remember,
            dispatch,
            ack,
            cmd,
        } = d;
        let (server, chat, cwd, trace, handoff, req) = (
            self.server.clone(),
            self.id.clone(),
            cwd_str.to_owned(),
            self.trace.clone(),
            self.live_card(),
            id.clone(),
        );
        let frame = json!({"type":"control_response","response":{"subtype":"success","request_id":id,"response":answer}});
        // The write, its flush and the hand-off run in one task the actor cannot cancel (Hold 11).
        let decided = send_decision(conn.send_owned(&frame), dispatch, ack, move |ack| {
            // PROVIDER-ACCEPTED: the provider took the decision; no await before the hand-off (source-checked).
            let mut warning = None;
            if let Some(rule) = save_rule {
                match choice.scope {
                    Some(super::approval_rules::ApprovalScope::Chat) => {
                        server.chat_approval_rules.allow_for_chat(&chat, &rule.key);
                    }
                    Some(super::approval_rules::ApprovalScope::Project) if !cwd.is_empty() => {
                        if let Err(err) = server.chat_approval_rules.allow_for_project(&server.home, &cwd, &rule) {
                            warning = Some(format!("Approved this call, but could not save the project approval rule: {err}"));
                        }
                    }
                    _ => {}
                }
            }
            trace.lock().unwrap().approval(&req, approved, answers.as_ref());
            (handoff.hand_off(&req, approved, by, answers, remember, ack, &cmd), warning)
        });
        match decided.await {
            Ok(Ok(((handed, warning), _dispatch))) => {
                if let Some(message) = warning {
                    self.emit(json!({"type": "error", "message": message}));
                }
                self.finish_handed_off(handed).await;
                Ok(())
            }
            Ok(Err(e)) => Err(e),
            Err(_) => Err(io::Error::other("the decision writer stopped")),
        }
    }
    /// A message from the user settles every held card as refused, as it supersedes a card in the reference.
    fn release_held_cards(&mut self){
        for id in std::mem::take(&mut self.held_cards){
            self.finish_provider_card(&id,Some(ResolvedCard::ended(false,"superseded_by_message",true)));
        }
    }
    /// A stopped turn kills the call that asked for a database change, so the change stops waiting: a card still on a
    /// screen must not take an approval for a call that is gone.
    fn cancel_db_changes(&self) {
        let canonical = self.preview.lock().unwrap().canonical.clone();
        self.server.db_approvals.cancel_session(&self.id);
        if let Some(c) = canonical.filter(|c| c != &self.id) {
            self.server.db_approvals.cancel_session(&c);
        }
    }
    /// Settles every pending PPM/broker approval for this session before a superseding user message runs.
    fn cancel_ppm_approvals(&self, reason: &str) {
        let canonical = self.preview.lock().unwrap().canonical.clone();
        let mut ids = vec![self.id.as_str()];
        if let Some(ref c) = canonical {
            if c != &self.id {
                ids.push(c.as_str());
            }
        }
        // The user wrote to the chat instead of answering: its cards of PPM's own are recorded as withdrawn ("you wrote to
        // the chat"), as the user's typed words withdraw them anywhere; what that leaves (a card being answered this
        // moment, the Assistant's own approvals) is cancelled as before.
        super::card_withdrawal::withdraw_for_typed_reply(&self.server, &ids);
        for id in ids {
            self.server.assistant_approvals.withdraw_session(id, reason);
            self.server.collab_approvals.cancel(id);
            self.server.db_approvals.cancel_session(id);
            self.server.vault.broker.cancel_session(id, reason);
        }
    }
    /// An answer to a held card only takes it away: the CLI that asked is gone.
    async fn answer_held_card(
        &mut self,
        id: &str,
        approved: bool,
        by: Option<String>,
        ack: Option<tokio::sync::oneshot::Sender<ApprovalAck>>,
        cmd: &Value,
    ) -> Result<(), Option<tokio::sync::oneshot::Sender<ApprovalAck>>> {
        let Some(at)=self.held_cards.iter().position(|h|h==id) else{return Err(ack)};
        self.held_cards.remove(at);
        let handed = self.hand_off_answer(id, approved, by, None, None, ack, cmd);
        self.finish_handed_off(handed).await;
        Ok(())
    }
    fn approval(&self, event:Value, extension:bool) {
        self.approval_with(event, extension, true)
    }
    /// PPM answered a request without a card (`resolveApproval` with its reason).
    fn trace_auto_answer(&self, request_id: &str, reason: &str) {
        self.trace.lock().unwrap().server(json!({"type":"approval_resolved","requestId":request_id,"approved":true,"reason":reason}));
    }
    /// TS `chat.ts` (0136cd5d1): a turn PPM opened on its own with nobody in it (a watch report, a deferred card's
    /// outcome) asks the user nothing. A card there would ring on Telegram with nobody having asked, one tap from
    /// acting on another chat's words. The provider hears a plain denial before Smart, a remembered rule or a card;
    /// the turn's context already told the model why.
    fn refuse_unattended_card(&self, tool: &str, input: &Value) {
        let tool: String = tool.chars().take(60).collect();
        log_info!("chat", "session={} approval for {tool} refused without asking: {}", self.id, crate::assistant::full_mode::UNATTENDED_REFUSAL);
        self.note_paper_refusal(&tool, input, crate::assistant::full_mode::UNATTENDED_REFUSAL);
    }
    /// A paper this chat holds and did not use for a call PPM refused says why in its book (`papers::gate::note_refusal`).
    fn note_paper_refusal(&self, tool: &str, input: &Value, why: &str) {
        // Found now, written after: the turn may end (and let the paper go) before the line is written.
        let Some(held) = crate::papers::gate::held_for_refusal(&self.server, &self.id, tool) else { return };
        let (s, tool, input, why) = (self.server.clone(), tool.to_owned(), input.clone(), why.to_owned());
        tokio::spawn(async move { crate::papers::gate::record_refusal(&s, held, &tool, &input, &why).await });
    }
    /// A card, whose request is already in the trace when `trace` is false (Smart traced it first).
    fn approval_with(&self, mut event:Value, extension:bool, trace:bool) {
        let unattended=extension && self.events.receiver_count()==0;
        if unattended {event["approved"]=json!(false);}
        let id=event["requestId"].clone();
        self.emit_with(event, trace);
        if extension {
            let Some(handle)=self.server.chats.handle(&format!("{}/{}",self.project,self.id)) else{return;};
            tokio::spawn(async move{
                if !unattended {tokio::time::sleep(std::time::Duration::from_secs(120)).await;}
                if handle.is_deleted() {
                    return;
                }
                let Some(req) = id.as_str() else { return };
                let token = {
                    let state = handle.state.lock().unwrap();
                    if state["pendingApproval"]["requestId"] != id {
                        return;
                    }
                    match handle.cards.lock().unwrap().claim(&state, req) {
                        ClaimOutcome::Claimed { token, .. } => token,
                        ClaimOutcome::Busy | ClaimOutcome::Missing => return,
                    }
                };
                let mut guard = ClaimGuard::new(handle.cards.clone(), None, None, req.to_owned(), token);
                let mut del_rx = handle.deleted_signal.subscribe();
                let sent = tokio::select! {
                    biased;
                    _ = del_rx.wait_for(|&d| d) => false,
                    res = handle.commands.send(json!({"type":"approval_response","requestId":id,"approved":false,"_answerBy":"extension","_claimToken":token})) => {
                        res.is_ok() && !handle.is_deleted()
                    }
                };
                if sent {
                    guard.disarm();
                }
            });
        }
    }
    /// Stop: what was queued stays queued, marked `paused`, for the person to send or edit (TS `pauseQueue`, which
    /// announces it at once).
    fn pause_queue(&mut self) {
        if self.queue.is_empty() {
            return;
        }
        for (_, entry) in self.queue.iter_mut() {
            entry["paused"] = json!(true);
        }
        self.announce_queue();
    }
    /// Send now: what a Stop paused goes out with the rest. TS takes the longest prefix of the held entries that can go as
    /// one message, paused or not (`sendQueuedNow`, `dispatchQueued` with `paused`), and leaves the rest paused; the queue
    /// is announced once, when they leave it, so nothing is announced here.
    fn resume_queue(&mut self) {
        let n = super::queue_merge::mergeable_prefix(&self.queue.iter().map(|(m, _)| m).collect::<Vec<_>>());
        for (_, entry) in self.queue.iter_mut().take(n) {
            if let Some(o) = entry.as_object_mut() {
                o.remove("paused");
            }
        }
    }
    /// The `n`th entry nothing has paused: a Stop pauses what was queued then, and a message queued during a later turn
    /// is not held back by it (TS marks `paused` on each entry, `pauseQueue`).
    fn unpaused_at(&self, n: usize) -> Option<&(Value, Value)> {
        self.queue.iter().filter(|(_, e)| !held_back(e)).nth(n)
    }
    /// The first entry no Stop paused that is not in the Claude CLI already (`steered`).
    fn unsteered(&self, steered: &std::collections::VecDeque<super::steered::Steered>) -> Option<usize> {
        self.queue.iter().position(|(_, e)| !held_back(e) && !steered.iter().any(|s| e["id"] == s.id.as_str()))
    }
    /// Whether anything is queued that a turn's end may send by itself.
    fn queue_ready(&self) -> bool {
        self.unpaused_at(0).is_some()
    }
    fn announce_queue(&self) {
        let entries: Vec<_> = self.queue.iter().filter(|(msg, _)| msg["_noEcho"] != true).map(|(_, entry)| entry).collect();
        self.emit(json!({"type":"queue_state","queue":entries}));
        // An AI message that waited behind a card and left the queue (read, removed with X, withdrawn) leaves the list
        // kept for the next start (`messages_behind_cards`).
        self.server.card_withdrawals.behind.queue_changed(&self.server);
    }
    fn sync_next_origin(&self) {
        let mut p = self.preview.lock().unwrap();
        p.next_origin = compute_next_origin(&self.queue);
        p.queued_extension = self.queue.iter().find_map(|(m, _)| m["_extension"].as_str().map(str::to_owned));
    }
    fn enqueue(&mut self, mut msg: Value) {
        use crate::assistant::full_mode::MessagePriority;
        // The picks made so far: one made while it waits wins over the mode it was sent with (ppm/297).
        if msg.get("_modePicks").is_none() {
            msg["_modePicks"] = json!(self.preview.lock().unwrap().mode_picks);
        }
        let prio = MessagePriority::of_message(&msg);
        if msg["_fromUserSocket"] == true {
            let mut by = json!({"kind":"user"});
            if (msg["queued"] == true && msg["sendNow"] != true) || prio == Some(MessagePriority::Later) {
                by["queued"] = json!(true);
            }
            self.server.collab_waits.incoming(&self.id, by);
        } else if msg["_systemTurn"] == true {
            self.server.collab_waits.incoming(&self.id, json!({"kind":"ppm","queued":true}));
        }
        if self.replace_edited(&mut msg) {
            return;
        }
        let entry=json!({"id":uuid::Uuid::new_v4().to_string(),"queuedAt":jiff::Timestamp::now().to_string(),
            "imageCount":msg["images"].as_array().map_or(0,Vec::len),"content":msg["content"],"clientMessageId":msg["clientMessageId"],
            "from":super::queue_sender::queued_from(&msg)});
        enqueue_prioritized(&mut self.queue, msg, entry);
        self.sync_next_origin();
        self.announce_queue();
    }
    /// A message taken in while the chat runs or between turns: a person's edit whose message is no longer held for it
    /// is refused here, before `accept`, so nothing treats it as sent (no `message_accepted`, no receipt, no relay to
    /// Telegram, no card closed); the tab gets its text back. Anything else is accepted as before.
    async fn accept_queued(&self, msg: &Value) -> io::Result<bool> {
        if self.edit_target_gone(msg) {
            self.emit(json!({"type":"message_rejected","clientMessageId":msg["clientMessageId"],"content":msg["content"],
                "replyTo":msg["replyTo"],"message":QUEUED_EDIT_GONE}));
            return Ok(false);
        }
        self.accept(msg, true).await
    }
    /// A person's edit (`replacesQueued`) whose message is not held for an edit any more.
    fn edit_target_gone(&self, msg: &Value) -> bool {
        let Some(target) = msg["replacesQueued"].as_str() else { return false };
        super::queue_sender::queued_from(msg) == super::queue_sender::USER
            && !self.queue.iter().any(|(_, e)| e["id"] == target && e["editing"] == true)
    }
    /// The person's edit of their own queued message (`replacesQueued`): while that message is held for the edit, the new
    /// text takes its place in one step, so the chat never reads both. It gets a new id: a Claude CLI was told to cancel
    /// the old one, and the edit goes back in under a name it has not seen. A message no longer held (sent, removed, or
    /// given up while the tab was offline) is not replaced and nothing is added: the tab gets its text back and says why,
    /// since only a Send its banner already announced as a new message may add one. Only a person's frame replaces.
    fn replace_edited(&mut self, msg: &mut Value) -> bool {
        let Some(target) = msg.as_object_mut().and_then(|o| o.remove("replacesQueued")) else { return false };
        if super::queue_sender::queued_from(msg) != super::queue_sender::USER {
            return false;
        }
        let Some(at) = self.queue.iter().position(|(_, e)| e["id"] == target && e["editing"] == true) else {
            self.emit(json!({"type":"message_rejected","clientMessageId":msg["clientMessageId"],"content":msg["content"],
                "replyTo":msg["replyTo"],"message":QUEUED_EDIT_GONE}));
            return true;
        };
        // The composer had only the text: the original's images go on while their marker lines are still in it.
        super::queued_edit_images::keep_images(&self.queue[at].0, msg);
        let old = &self.queue[at].1;
        let entry = json!({"id":uuid::Uuid::new_v4().to_string(),"queuedAt":old["queuedAt"],"imageCount":msg["images"].as_array().map_or(0,Vec::len),
            "content":msg["content"],"clientMessageId":msg["clientMessageId"],"from":super::queue_sender::USER});
        self.queue[at] = (msg.take(), entry);
        self.sync_next_origin();
        self.announce_queue();
        true
    }
    /// The person's edit of their own queued message on what PPM holds: `queue_edit_start` marks it `editing` and gives
    /// its text to the asking tab; `queue_edit_cancel` (from any of the person's tabs) and `queue_edit_release` (the time
    /// limit, by its token) put it back to waiting. False for any other command.
    fn queue_edit(&mut self, cmd: &Value) -> bool {
        match cmd["type"].as_str() {
            Some("queue_edit_start") => {
                let id = cmd["id"].as_str().unwrap_or("");
                let reply = match self.queue.iter().position(|(_, e)| e["id"] == id) {
                    Some(at) if self.queue[at].1["from"] != super::queue_sender::USER => {
                        json!({"type":"queue_edit_started","id":id,"error":QUEUED_EDIT_REFUSED})
                    }
                    Some(at) => self.mark_editing(at, cmd),
                    None => json!({"type":"queue_edit_started","id":id,"error":ALREADY_READING}),
                };
                self.reply_take_back(cmd, reply);
            }
            Some("queue_edit_cancel") => {
                let id = cmd["id"].clone();
                self.end_edits(|_, e| e["id"] == id);
            }
            // Only the time limit releases, by the token it was set with; a socket closing gives nothing up. The message
            // does not go out: it is paused in the queue as after a Stop, for the person to resume, edit or remove.
            Some("queue_edit_release") if cmd["token"].is_string() => {
                let (id, token) = (cmd["id"].clone(), cmd["token"].clone());
                for (msg, entry) in self.queue.iter_mut() {
                    if entry["id"] == id && entry["editing"] == true && msg["_editToken"] == token {
                        entry["paused"] = json!(true);
                    }
                }
                self.end_edits(|m, e| e["id"] == id && m["_editToken"] == token);
            }
            Some("queue_edit_release") => {}
            _ => return false,
        }
        true
    }
    /// Marks the entry at `at` as being edited by the asking tab, and sets the time limit after which it goes back to
    /// waiting by itself (an open tab could otherwise hold it for good). Answers the asking tab with its text. A tab that
    /// stopped waiting for the answer (its 10 s ran out) gets no edit: none of its tabs would hold it. A message already
    /// held (the tab came back on a new socket, or another of the person's tabs) keeps its edit and its first deadline.
    fn mark_editing(&mut self, at: usize, cmd: &Value) -> Value {
        let id = self.queue[at].1["id"].as_str().unwrap_or("").to_owned();
        // The asker's reply slot is taken before anything is marked, so a socket that gives up meanwhile cannot leave a
        // hold no tab knows about. The answer goes out here; the caller's `reply_take_back` then finds no slot.
        let asker = cmd["_replyId"].as_u64().and_then(|n| self.preview.lock().unwrap().take_back_replies.remove(&n));
        let Some(asker) = asker else {
            return json!({"type":"queue_edit_started","id":id,"error":ALREADY_READING});
        };
        let (msg, entry) = &mut self.queue[at];
        let reply = json!({"type":"queue_edit_started","id":id,"content":entry["content"],"imageCount":entry["imageCount"]});
        let _ = asker.send(reply.clone());
        if entry["editing"] == true {
            return reply;
        }
        let token = uuid::Uuid::new_v4().to_string();
        msg["_editToken"] = json!(token);
        entry["editing"] = json!(true);
        self.sync_next_origin();
        self.announce_queue();
        let (server, key) = (self.server.clone(), format!("{}/{}", self.project, self.id));
        tokio::spawn(async move {
            tokio::time::sleep(QUEUED_EDIT_LIMIT).await;
            // A full command channel is retried, never dropped: this release is the only one an edit gets.
            let release = json!({"type":"queue_edit_release","id":id,"token":token});
            for _ in 0..QUEUED_EDIT_RELEASE_TRIES {
                let Some((_, h)) = server.chats.entries().into_iter().find(|(k, _)| *k == key) else { return };
                match h.commands.try_send(release.clone()) {
                    Err(mpsc::error::TrySendError::Full(_)) => tokio::time::sleep(std::time::Duration::from_secs(2)).await,
                    _ => return,
                }
            }
        });
        reply
    }
    /// Puts the edits `which` picks back to waiting.
    fn end_edits(&mut self, which: impl Fn(&Value, &Value) -> bool) {
        let mut changed = false;
        for (msg, entry) in self.queue.iter_mut() {
            if entry["editing"] == true && which(msg, entry) {
                if let Some(o) = entry.as_object_mut() {
                    o.remove("editing");
                }
                if let Some(o) = msg.as_object_mut() {
                    o.remove("_editor");
                    o.remove("_editToken");
                }
                changed = true;
            }
        }
        if changed {
            self.sync_next_origin();
            self.announce_queue();
        }
    }
    /// Drops withdrawn messages from the queue; true when `msg` is one of them.
    fn drop_withdrawn(&mut self, msg: Option<&Value>) -> bool {
        let mut withdrawn = std::mem::take(&mut self.preview.lock().unwrap().withdrawn);
        if withdrawn.is_empty() {
            return false;
        }
        let before = self.queue.len();
        self.queue.retain(|(m, _)| !m["clientMessageId"].as_str().is_some_and(|c| withdrawn.remove(c)));
        let dropped = msg.and_then(|m| m["clientMessageId"].as_str()).is_some_and(|c| withdrawn.remove(c));
        self.preview.lock().unwrap().withdrawn.extend(withdrawn);
        if self.queue.len() != before {
            self.sync_next_origin();
            self.announce_queue();
        }
        dropped
    }
    /// The asking socket's answer to its `queue_take_back`.
    fn reply_take_back(&self, cmd: &Value, reply: Value) {
        let tx = cmd["_replyId"].as_u64().and_then(|n| self.preview.lock().unwrap().take_back_replies.remove(&n));
        if let Some(tx) = tx {
            let _ = tx.send(reply);
        }
    }
    /// TS `takeBackQueued`: the entry leaves the queue, every device gets the new list, the asker gets the entry back.
    /// Removed with X (`discard`), a message another chat or the PPM Assistant sent is reported to that chat, once.
    fn remove_queued(&mut self, at: usize, cmd: &Value) -> Value {
        let (msg, entry) = self.queue.remove(at).expect("a queued entry");
        if cmd["discard"] == true {
            if let Some((sender, start)) = super::queue_sender::removal_notice(&msg, &entry) {
                if let Some(delivery) = msg["clientMessageId"].as_str() {
                    self.server.collab_unread.dropped(delivery);
                }
                let target = self.preview.lock().unwrap().canonical.clone().unwrap_or_else(|| self.id.clone());
                tokio::spawn(super::queue_sender::tell_sender(self.server.clone(), sender, target, start));
            }
        }
        self.sync_next_origin();
        self.announce_queue();
        json!({"type":"queue_taken_back","id":entry["id"],"content":entry["content"],"imageCount":entry["imageCount"]})
    }
    /// A `queue_take_back` to edit a message the person did not write (PPM, another chat or the PPM Assistant sent it):
    /// refused, whoever holds it (PPM or the Claude CLI), so a tab with older web code cannot lose it either. X sends
    /// `discard` and removes it as before.
    fn edit_refused(&self, cmd: &Value) -> Option<Value> {
        if cmd["discard"] == true {
            return None;
        }
        let id = cmd["id"].as_str()?;
        self.queue.iter().find(|(_, e)| e["id"] == id && e["from"] != super::queue_sender::USER)?;
        Some(json!({"type":"queue_taken_back","id":id,"error":QUEUED_EDIT_REFUSED}))
    }
    /// `queue_take_back` for an entry PPM holds (TS `native: false`), which comes back at once. An id the queue does not
    /// hold is already being read.
    fn take_back_held(&mut self, cmd: &Value) {
        if let Some(reply) = self.edit_refused(cmd) {
            self.reply_take_back(cmd, reply);
            return;
        }
        let id = cmd["id"].as_str().unwrap_or("");
        let reply = match self.queue.iter().position(|(_, e)| e["id"] == id) {
            Some(at) => self.remove_queued(at, cmd),
            None => take_back_refused(id),
        };
        self.reply_take_back(cmd, reply);
    }
    /// TS `queuedMessageStarted`: a message the CLI starts reading once the turn before it is over opens the next turn,
    /// so the tabs show the AI working again at once (an idle phase becomes `thinking`), not when the model's first token
    /// arrives, which can be seconds later (ppm/84). A turn the CLI opens with no message of anyone's (its answer to a
    /// background task's end, from that turn's first block; a prompt it submits itself) starts the same way: it often
    /// opens with thinking or a tool, and only a text block would otherwise move the phase, so the tabs read it as idle
    /// (no Stop) and drew its blocks into the answer before it.
    fn queued_turn_started(&self) {
        if self.state.lock().unwrap()["phase"] == "idle" {
            self.emit(json!({"type":"phase_changed","phase":"thinking"}));
        }
    }
    fn take_queued(&mut self) -> Option<Value> {
        let at = self.queue.iter().position(|(_, e)| !held_back(e))?;
        self.take_queued_at(at)
    }
    /// The message pushed into the CLI under `id`, once the CLI starts reading it. Steering goes by id: an entry a Stop
    /// paused can sit ahead of it in the queue.
    fn take_queued_id(&mut self, id: &str) -> Option<Value> {
        let at = self.queue.iter().position(|(_, e)| e["id"] == id)?;
        self.take_queued_at(at)
    }
    fn take_queued_at(&mut self, at: usize) -> Option<Value> {
        let (msg,entry) = self.queue.remove(at)?;
        self.sync_next_origin();
        self.announce_queue();
        #[cfg(test)]
        if TEST_STALE_TAIL_ON_TAKE.lock().unwrap().iter().any(|f| *f == self.cwd) {
            for _ in 0..600 {
                let _ = self.events.send(json!({"type":"test_filler"}));
            }
            let _ = self.events.send(json!({"type":"text","content":"stale"}));
            let _ = self.events.send(json!({"type":"done","sessionId":self.id,"resultSubtype":"success"}));
        }
        if msg["_noEcho"] != true {
            self.emit(json!({"type":"user_message","content":msg["content"],"imageCount":entry["imageCount"],"clientMessageId":msg["clientMessageId"],"timestamp":jiff::Timestamp::now().to_string()}));
        }
        // After the event: a reader that finds its id here knows that event is in the channel or was dropped.
        {
            let mut preview=self.preview.lock().unwrap();
            preview.taken=msg["clientMessageId"].as_str().map(str::to_owned);
            if let Some(id)=preview.taken.clone().filter(|id|!id.is_empty()){
                // Part of the turn it is read in, so a Design sender's wait finds its answer under this id.
                if !preview.turn_client_ids.contains(&id){preview.turn_client_ids.push(id.clone());}
                preview.taken_since_settled.push(id);
            }
        }
        #[cfg(test)]
        if TEST_FLOOD_ON_TAKE.lock().unwrap().iter().any(|f| *f == self.cwd) {
            for _ in 0..600 {
                let _ = self.events.send(json!({"type":"test_filler"}));
            }
        }
        Some(msg)
    }
    /// What PPM sends from its queue at a turn's end or on Send now (TS `dispatchQueued`, `sendQueueNow`): every leading
    /// message that can go out together leaves the queue as one message (`queue_merge`), shown once in the conversation
    /// on every device. One message is `take_queued`.
    /// The turn PPM goes on with after it stopped a Codex turn to put a new permission mode in force (`mode_continue`): its own
    /// message, drawn on every device once it is taken and never answering a card, traced as `mode_change` (`_modeContinue`).
    /// It carries the new mode, so the turn it opens runs under it.
    fn take_mode_continue(&self) -> Option<Value> {
        let mode = self.preview.lock().unwrap().mode_continue.take()?;
        let content = super::live_mode::continue_message(&mode);
        self.open_turn_without_message(json!({"type": "user_message", "content": content}));
        Some(json!({
            "type": "message",
            "content": content,
            "permissionMode": mode,
            "clientMessageId": uuid::Uuid::new_v4().to_string(),
            "_providerContinue": true,
            "_modeContinue": true,
            "_systemTurn": true,
        }))
    }
    fn take_queued_batch(&mut self) -> Option<Value> {
        // Only what no Stop paused (those wait for Send now, which has unpaused them) and nobody is editing.
        let ready: Vec<usize> = (0..self.queue.len()).filter(|&i| !held_back(&self.queue[i].1)).collect();
        let n = super::queue_merge::mergeable_prefix(&ready.iter().map(|&i| &self.queue[i].0).collect::<Vec<_>>());
        if n <= 1 {
            return self.take_queued();
        }
        let (mut msgs, mut entries) = (Vec::new(), Vec::new());
        for &i in ready[..n].iter().rev() {
            let (m, e) = self.queue.remove(i).expect("a queued entry");
            msgs.push(m);
            entries.push(e);
        }
        msgs.reverse();
        entries.reverse();
        self.sync_next_origin();
        self.announce_queue();
        let msg = super::queue_merge::merge(&msgs, &self.project);
        let images: u64 = entries.iter().map(|e| e["imageCount"].as_u64().unwrap_or(0)).sum();
        self.emit(json!({"type":"user_message","content":msg["content"],"imageCount":images,"clientMessageId":msg["clientMessageId"],"timestamp":jiff::Timestamp::now().to_string()}));
        self.preview.lock().unwrap().taken = msg["clientMessageId"].as_str().map(str::to_owned);
        Some(msg)
    }
    fn emit(&self, event: Value) {
        self.emit_with(event, true)
    }
    /// A `thinking` event. TS's socket moves a streaming turn back to the `thinking` phase on one, whichever provider
    /// sent it (`ws/chat.ts`, the thinking/streaming transitions); a subagent's own thinking leaves the phase, because
    /// TS hands every `parentToolUseId` event to its Agent card (`emitNestedChild`) before those transitions.
    fn emit_thinking(&self, event: Value, top_level: bool) {
        if top_level && self.state.lock().unwrap()["phase"] == "streaming" {
            self.emit(json!({"type":"phase_changed","phase":"thinking"}));
        }
        self.emit(event);
    }
    /// Emits the first event of a turn the actor opens without a message of anyone's (an ACP auto-continue, a turn the
    /// CLI starts itself under the SDK host), then notes it (`note_turn_without_message`).
    fn open_turn_without_message(&self, event: Value) {
        self.emit(event);
        self.note_turn_without_message();
    }
    /// The shell bar's and the output spy's side of a Claude tool call (TS, the `tool_use` branch of the consumer), a
    /// subagent's too: every Bash or PowerShell command's `.output` file is looked for and, once found, streamed as
    /// `bash_output`, and a background command is registered for the bar; `KillShell` marks the shell it names stopped and
    /// ends its spy.
    fn note_background_shell(&self, tool: &str, tool_use_id: &str, input: &Value) {
        if matches!(tool, "Bash" | "PowerShell") && !tool_use_id.is_empty() {
            let command = match &input["command"] {
                Value::Null => String::new(),
                Value::String(s) => s.clone(),
                other => other.to_string(),
            };
            if command.is_empty() {
                return;
            }
            let background = input["run_in_background"] == true;
            // Held across the spawn, so a spy that ends at once is forgotten only after it was counted.
            let mut p = self.preview.lock().unwrap();
            if p.bash_spies.contains(tool_use_id) {
                return;
            }
            let (preview, events, id, cwd, tool_use) =
                (self.preview.clone(), self.events.clone(), self.id.clone(), self.cwd.to_string_lossy().into_owned(), tool_use_id.to_owned());
            let task = super::bash_output::spawn_in(&mut self.bash_spy_tasks.lock().unwrap(), async move {
                if let Some(path) = super::background_shells::find_output_file(&command, &cwd, background).await {
                    if background {
                        let shell_id = super::background_shells::shell_id_of(&path);
                        preview.lock().unwrap().shells.register(
                            super::background_shells::NewShell { shell_id: &shell_id, command: &command, output_path: &path, tool_use_id: &tool_use },
                            jiff::Timestamp::now().as_millisecond(),
                        );
                        log_info!("chat", "session={id} registered background shell {shell_id}");
                        send_shells(&preview, &events, &id);
                    }
                    super::bash_output::stream(&path, &tool_use, &events).await;
                }
                preview.lock().unwrap().bash_spies.forget(&tool_use);
            });
            p.bash_spies.insert(tool_use_id, background, task);
        } else if tool == "KillShell" {
            let shell_id = super::background_shells::killed_shell_id(input);
            let stopped = {
                let mut p = self.preview.lock().unwrap();
                let tool_use = p.shells.get(&shell_id).map(|s| s.tool_use_id.clone());
                let stopped = !shell_id.is_empty() && p.shells.set_status(&shell_id, "stopped");
                if let Some(tool_use) = tool_use.filter(|_| stopped) {
                    p.bash_spies.stop(&tool_use);
                }
                stopped
            };
            if stopped {
                send_shells(&self.preview, &self.events, &self.id);
            }
        }
    }
    /// Notes a turn no message opened as what the actor took last, as `take_queued` and `accept` do for a message: a
    /// reader that lags past its own turn's end then sees the turn now running is not its own. Alone where that turn
    /// sends no event of its own (the CLI carrying on after a background task, which TS does not announce either).
    fn note_turn_without_message(&self) {
        self.preview.lock().unwrap().taken = Some(format!("{TAKEN_WITHOUT_MESSAGE}{}", uuid::Uuid::new_v4()));
    }
    /// The Claude CLI opened a turn by itself after the last one ended; returns the new turn's id. The chat runs again from
    /// here, before anything is written, so a "Chat completed" still waiting out its delay is void.
    /// The failure of the turn before comes back beside the id, set aside until this one shows it was a turn: a delivery
    /// that runs none leaves that failure the chat's last.
    fn open_cli_turn(&mut self) -> (String, Option<(Option<String>, Value)>) {
        self.note_turn_without_message();
        let stop = self.state.lock().unwrap()["turnStop"].clone();
        let before = (self.last_error.take(), stop);
        let mut p = self.preview.lock().unwrap();
        p.background_followup_active = true;
        p.done_gate.ran();
        (uuid::Uuid::new_v4().to_string(), Some(before))
    }
    /// The running turn, or the one about to open, is no longer (only) the user's. Both who decides the CLI's own calls and
    /// what PPM's tools read when they ask are told.
    fn turn_without_user(&self, origin: &mut crate::assistant::full_mode::TurnOrigin) {
        if origin.is_user() {
            *origin = origin.without_user();
            self.preview.lock().unwrap().origin = Some(*origin);
        }
    }
    /// A turn the CLI opened by itself on an account at its usage cap cannot move to another account: that CLI holds the
    /// account's token and the notification it would answer. It goes on with another account when one can take it
    /// (`move_capped_own_turn`); only when none can is the turn stopped before it spends, with a card and a word to the
    /// chat's manager.
    async fn stop_capped_own_turn(&mut self, conn: Connection, label: &str, block: &crate::accounts::usage_caps::CapBlock, fable: bool, nested_spy: Option<&mut crate::basic::subagent_merge::NestedSubagentSpy>) -> io::Result<()> {
        if self.another_account_can_take_capped_turn(fable).await {
            return self.move_capped_own_turn(conn, label, nested_spy).await;
        }
        let message = crate::accounts::usage_caps::followup_stopped_message(label, block, chrono::Utc::now().timestamp_millis());
        let subtype = crate::accounts::usage_caps::STOP_SUBTYPE;
        log_warn!("chat", "session={} stopped the CLI's follow-up turn: account at its usage cap", self.id);
        if conn.through_host() {
            super::prompt_turn_binder::forget(&self.id);
        }
        self.last_error = Some(message.clone());
        self.emit(json!({"type":"error","message":message}));
        self.record_provider_stop(&message, Some(subtype)).await?;
        if let Err(e) = crate::accounts::session_status::waiting(&self.server, &self.project, &self.id, &message, subtype).await {
            log_warn!("chat", "session={} hold report failed: {}", self.id, e.1);
        }
        self.close_capped_cli(conn, nested_spy).await?;
        let session = self.preview.lock().unwrap().canonical.clone().unwrap_or_else(|| self.id.clone());
        // The turn may be one no lifecycle event reports (an internal turn's follow-up), and the card can be dismissed:
        // the chat's manager and the stall watch hear of it directly, so the chat does not stand still unseen.
        // Not while a queued message carries the chat on (it starts at once on an account that can take it).
        if !self.queue_ready() {
            crate::tasks::child_alerts::chat_held_by_account(&session, message.lines().next().unwrap_or(""));
        }
        self.claude_done(json!({"type":"done","sessionId":session,"resultSubtype":subtype}));
        Ok(())
    }
    /// Closes the CLI that runs on an account at its usage cap, with the background work it still holds, and marks the
    /// chat cold: its next turn starts a new CLI, on an account that can take it.
    async fn close_capped_cli(&self, conn: Connection, nested_spy: Option<&mut crate::basic::subagent_merge::NestedSubagentSpy>) -> io::Result<()> {
        conn.cancel().await?;
        {
            let mut p = self.preview.lock().unwrap();
            p.running_tasks.clear();
            p.background_followup_active = false;
            p.warm = false;
            p.teardown_reason = Some("account_capped".into());
        }
        if let Some(spy) = nested_spy {
            for child in spy.stop_all() {
                self.emit(child);
            }
        }
        Ok(())
    }
    /// Whether the turn the CLI opened on a capped account can go on with another account (ppm/481): PPM has a background
    /// task's end to tell the chat (else there is nothing true to say), the chat's hourly budget of such notes is not
    /// spent, no Overnight night holds the chat to its account (it keeps the account the night's budget gave it), and
    /// the account pick would hand another one out.
    async fn another_account_can_take_capped_turn(&self, fable: bool) -> bool {
        // A chat PPM opened in a loose folder (`__internal__`) cannot be handed a note: `deliver_system_note` refuses that project.
        if self.project == super::internal::PROJECT {
            return false;
        }
        let (ends, session) = {
            let p = self.preview.lock().unwrap();
            (p.task_ends.len(), p.canonical.clone().unwrap_or_else(|| self.id.clone()))
        };
        if ends == 0 || !super::background_wake::background_wake_allowed(&super::background_wake::recent(), &session, jiff::Timestamp::now().as_millisecond()) {
            return false;
        }
        let id = self.id.clone();
        // A read that fails counts as a night: the chat then keeps its account and is stopped.
        let night = api::db(self.server.clone(), move |db| Ok(crate::overnight::store::binding(db, &id)?.is_some())).await.unwrap_or(true);
        !night && crate::accounts::claude_account_can_take_turn(self.server.clone(), fable).await
    }
    /// The chat goes on with another account: PPM closes the CLI that is on the capped one before it spends and tells the
    /// chat what ended, in a turn of its own that `session_login_for` starts on an account under its caps. No error and
    /// no card: nothing is waiting for anyone.
    async fn move_capped_own_turn(&mut self, conn: Connection, label: &str, nested_spy: Option<&mut crate::basic::subagent_merge::NestedSubagentSpy>) -> io::Result<()> {
        log_info!("chat", "session={} the CLI's own turn is on {label}, at its usage cap: going on with another account", self.id);
        if conn.through_host() {
            super::prompt_turn_binder::forget(&self.id);
        }
        self.close_capped_cli(conn, nested_spy).await?;
        // The turn that follows says it switched account ("… reached its cap; switched to …") when it picks one.
        self.emit(json!({"type":"phase_changed","phase":"idle"}));
        self.wake_for_task_ends("account_capped", Some(label));
        Ok(())
    }
    /// Drops `stop` from the chat and the store, and only it: one recorded since stays.
    fn forget_stop(&self, stop: Value) {
        if stop.is_null() {
            return;
        }
        {
            let mut s = self.state.lock().unwrap();
            if s["turnStop"] != stop {
                return;
            }
            s["turnStop"] = Value::Null;
        }
        self.forget_turn_stop(stop);
    }
    /// The approval request as the reference's provider yields it, into the trace before PPM decides it.
    fn trace_approval_request(&self, event: &Value) {
        if event["hardLimits"].as_array().is_some_and(|l| !l.is_empty()) {
            self.trace.lock().unwrap().note_hard_limit();
        }
        let mut traced = event.clone();
        if let Some(o) = traced.as_object_mut() {
            o.shift_remove("origin");
            o.shift_remove("remember");
            o.shift_remove("hardLimits");
        }
        self.trace.lock().unwrap().observe(&traced);
    }
    /// A sign-in notice the moment a call is refused for want of one (TS `chat.ts`, `noteMcpCall` and
    /// `confirmMcpSignInLost`), a level-1 subagent's call included: a call to a server the last `init` listed as
    /// `needs-auth` is told at once; an error that only looks like a lost sign-in is checked with the CLI first
    /// (`mcp_reconnect`, then its status), and told only when the CLI says `needs-auth`. Never for an internal turn.
    fn observe_mcp_call(&self, event: &Value) {
        use crate::assistant::telegram::ports::{self, Lifecycle};
        let (blocked, internal, session_id, controller) = {
            let mut p = self.preview.lock().unwrap();
            let blocked = p.mcp_calls.observe(event);
            if blocked.refused.is_empty() && blocked.suspect.is_empty() {
                return;
            }
            let internal = p.origin == Some(crate::assistant::full_mode::TurnOrigin::Internal);
            (blocked, internal, p.canonical.clone().unwrap_or_else(|| self.id.clone()), p.claude_control.clone())
        };
        if internal {
            return;
        }
        if !blocked.refused.is_empty() {
            if let Some(p) = ports::get() {
                let _ = p.lifecycle.send(Lifecycle::McpSignInNeeded { session_id: session_id.clone(), servers: blocked.refused });
            }
        }
        for name in blocked.suspect {
            let (preview, controller, session_id) = (self.preview.clone(), controller.clone(), session_id.clone());
            tokio::spawn(async move {
                if reconnect_mcp_server(controller, &name).await.as_deref() != Some("needs-auth") {
                    return;
                }
                let servers = preview.lock().unwrap().mcp_calls.confirm(&name);
                if !servers.is_empty() {
                    if let Some(p) = ports::get() {
                        let _ = p.lifecycle.send(Lifecycle::McpSignInNeeded { session_id, servers });
                    }
                }
            });
        }
    }
    fn emit_with(&self, mut event: Value, trace: bool) {
        use crate::assistant::telegram::ports::{self,Lifecycle};
        crate::assistant::rule_source::bound(&self.server, &self.id, &event);
        if matches!(event["type"].as_str(), Some("tool_use" | "tool_result")) {
            self.observe_mcp_call(&event);
        }
        // The provider's events go into the trace as the reference's provider yields them: not the browser-only
        // signals, not the answer to a card (a server row of its own), and Claude's `turn_started` only where the
        // reference learns it, from the CLI (`execute`).
        let browser_only=matches!(event["type"].as_str(),Some("phase_changed"|"queue_state"|"session_state"|"message_accepted"|"user_message"|"turn_stop"|"mcp_status"|"approval_resolved"|"auto_approved"))
            || (self.provider==Provider::Claude && event["type"]=="turn_started");
        if !browser_only && trace {
            if event["type"]=="approval_request" {
                self.trace_approval_request(&event);
            } else {
                self.trace.lock().unwrap().observe(&event);
            }
        }
        // Whether this chat's "Chat completed" is held back reads the wake queue and the chats map, so it is sampled before
        // the chat's state is taken (lock order at the top of the file).
        let done_suppressed = (event["type"] == "done").then(|| {
            let id = self.preview.lock().unwrap().canonical.clone().unwrap_or_else(|| self.id.clone());
            crate::notifications::chat_notify::done_suppressed(&self.server, &id)
        });
        // The chat running again voids a "Chat completed" still waiting out its delay.
        let runs = match event["type"].as_str() {
            Some("turn_started" | "user_message") => true,
            Some("text" | "thinking" | "tool_use") => event["parentToolUseId"].is_null(),
            Some("phase_changed") => event["phase"] != "idle",
            _ => false,
        };
        if runs {
            self.preview.lock().unwrap().done_gate.ran();
        }
        // The model now has this message's prompt: the answered cards its context told are delivered. Taken here, before
        // the chat's state is locked, as the queue is persisted.
        if event["type"] == "turn_started" {
            let started = self.preview.lock().unwrap().card_notes.started(event["clientMessageId"].as_str());
            if let Some(commit) = started {
                super::shared_context::acknowledge_card_notes(&commit);
            }
        }
        let mut s = self.state.lock().unwrap();
        if matches!(event["type"].as_str(), Some("text" | "thinking" | "tool_use")) && event["parentToolUseId"].is_null() {
            s["accountStatus"] = Value::Null;
        }
        match event["type"].as_str() {
            Some("status_update") => s["accountStatus"] = if event["phase"] == "ready" { Value::Null } else { event.clone() },
            Some("turn_started") => {
                plog!(Info, "chat", &self.id, "session={} turn started turn={} delivery={}", self.id, event["turnId"].as_str().unwrap_or("?"), event["clientMessageId"].as_str().unwrap_or("-"));
                // A message that waited behind a failed turn starts inside the same provider run, past the clearing each
                // run does at its start: the earlier turn's stop must not read as this one's.
                if !s["turnStop"].is_null() {self.forget_turn_stop(s["turnStop"].take());}
                let mut p=self.preview.lock().unwrap();
                p.turn_id=event["turnId"].as_str().map(str::to_owned);
                // TS `rememberTurnBinding`: a turn a chat's own consumer sees (never an internal one, which TS runs outside
                // the entry), 50 kept.
                if let (Some(turn),false)=(event["turnId"].as_str(),p.origin==Some(crate::assistant::full_mode::TurnOrigin::Internal)){
                    let mut binding=json!({"turnId":turn});
                    if let Some(client)=event["clientMessageId"].as_str(){binding["clientMessageId"]=json!(client);}
                    p.turn_bindings.push(binding);
                    if p.turn_bindings.len()>MAX_TURN_BINDINGS{let extra=p.turn_bindings.len()-MAX_TURN_BINDINGS;p.turn_bindings.drain(..extra);}
                }
            }
            Some("phase_changed") => {
                if s["phase"] == event["phase"] { return; }
                let was_idle = s["phase"] == "idle";
                s["phase"] = event["phase"].clone();
                if s["phase"] == "idle" {
                    s["accountStatus"] = Value::Null;
                    let mut p = self.preview.lock().unwrap();
                    p.running_since = None;
                    p.quiet_since = Some(jiff::Timestamp::now().as_millisecond());
                } else if was_idle {
                    let mut p = self.preview.lock().unwrap();
                    p.running_since = Some(jiff::Timestamp::now().as_millisecond());
                    p.quiet_since = None;
                }
            }
            Some("queue_state") => s["queue"] = event["queue"].clone(),
            Some("approval_request") => {
                // Admission under the state lock: a deleted chat's card does nothing at all, the collab target included.
                if self.cards.lock().unwrap().is_closed() {
                    return;
                }
                // A card of a turn TS runs outside the chat socket is shown in the chat only: no collab target, no
                // lifecycle (`Cards::quiet`), no notification.
                let internal = self.preview.lock().unwrap().origin == Some(crate::assistant::full_mode::TurnOrigin::Internal);
                if !internal { provider_card(&self.server,&self.id,&event); }
                let ticket = self.server.unread_order.reserve();
                let shown = { let mut cards = self.cards.lock().unwrap(); cards.quiet = internal; cards.offer(&mut s,&self.events,event) };
                drop(s);
                if let Some(card) = shown.filter(|_| !internal) {
                    let session_id = self.preview.lock().unwrap().canonical.clone().unwrap_or_else(|| self.id.clone());
                    crate::notifications::chat_notify::on_approval_shown_with_ticket(
                        self.server.clone(),
                        self.project.clone(),
                        session_id,
                        self.provider.as_str().to_owned(),
                        card,
                        self.state.clone(),
                        ticket,
                    );
                }
                return;
            }
            Some("text") if event["parentToolUseId"].is_null() => {if let Some(chunk)=event["content"].as_str(){self.preview.lock().unwrap().append(chunk)}},
            Some("tool_use") if event["parentToolUseId"].is_null() => self.preview.lock().unwrap().reset_answer(),
            Some("done") => {
                let (canonical_id, final_text, is_extension, notify_on_done, internal) = {
                    let mut preview = self.preview.lock().unwrap();
                    if preview.origin != Some(crate::assistant::full_mode::TurnOrigin::Internal) {
                        preview.prompt_cache.on_done(event.get("usage"), jiff::Timestamp::now().as_millisecond());
                    }
                    (
                        preview.canonical.clone().unwrap_or_else(|| self.id.clone()),
                        (!preview.final_text.is_empty()).then(|| preview.final_text.clone()),
                        preview.is_extension,
                        preview.notify_on_done,
                        preview.origin == Some(crate::assistant::full_mode::TurnOrigin::Internal),
                    )
                };
                let turn_stop = s.get("turnStop").filter(|v| !v.is_null()).cloned();
                let due = {
                    let preview = self.preview.lock().unwrap();
                    preview.done_gate.at_turn_end(crate::notifications::chat_notify::TurnEnd {
                        queued: self.queue_ready(),
                        background: !preview.running_tasks.is_empty(),
                        card: self.held_cards.iter().any(|id| s["pendingApproval"]["requestId"] == id.as_str()),
                        stopped: turn_stop.as_ref().and_then(crate::notifications::chat_notify::describe_turn_stop).is_some(),
                    })
                };
                // Reserve unread order before `publish_end` emits `Lifecycle::TurnEnded` (matching TS `ws/chat.ts:2212`); the
                // suppressors were sampled before this chat's state was taken (`done_suppressed` above).
                // A turn TS runs outside the chat socket notifies nobody ("Chat completed", unread): D-b's own
                // `schedule` notification is the schedule runner's.
                if !internal { crate::notifications::chat_notify::on_chat_done_sampled(
                    self.server.clone(),
                    self.project.clone(),
                    canonical_id,
                    self.provider.as_str().to_owned(),
                    final_text,
                    turn_stop,
                    is_extension,
                    notify_on_done,
                    done_suppressed.unwrap_or(false),
                    due,
                ); }
                self.publish_end(event["resultSubtype"].as_str().unwrap_or_default(),Some(s["turnStop"].clone()));
                let cancelled = self.cancel_origin.is_some() || event["resultSubtype"] == "interrupted";
                self.preview.lock().unwrap().finish_with_answer(!cancelled);
                s["phase"] = json!("idle");
                if !self.held_cards.iter().any(|id|s["pendingApproval"]["requestId"]==id.as_str()) {
                    self.cards.lock().unwrap().clear_all(&mut s,&self.events,"turn_ended",false);
                }
            }
            _ => {}
        }
        // TS `emitNestedChild`: a nested agent's child is buffered, and so numbered, only while the turn is in flight and
        // within the children's share of the buffer; any other is sent with no number, as is a Codex subagent card's late
        // result once the chat is idle. Numbering one the replay cannot hold would make a resyncing tab skip it.
        let nested = event.get("parentToolUseId").is_some_and(|p| !p.is_null());
        let idle = s["phase"] == "idle";
        let buffered = if nested {
            !idle && self.cards.lock().unwrap().replay.take_nested_slot()
        } else {
            !(idle && event["type"] == "tool_result" && event["toolUseId"].as_str().is_some_and(|id| id.starts_with("subagent-")))
        };
        if buffered {
            self.cards.lock().unwrap().replay.number(&mut s, &mut event);
        }
        if event["type"].as_str() == Some("session_migrated") {
            if let (Some(old), Some(new)) = (event["oldSessionId"].as_str(), event["newSessionId"].as_str()) {
                self.server.vault.scrubber.rekey(old, new);
                self.server.vault.redactor.rekey(old, new);
                self.server.shared_context.move_session(self.provider.as_str(), old, new);
                self.server.schedules.dispatch().rename(old, new);
            }
        }
        let session_id=self.preview.lock().unwrap().canonical.clone().unwrap_or_else(||self.id.clone());
        let invalidates_context = matches!(event["type"].as_str(), Some("error"))
            || (event["type"].as_str() == Some("done")
                && event["resultSubtype"].as_str().is_some_and(|sub| sub.starts_with("error")))
            || (event["type"].as_str() == Some("system") && event["subtype"].as_str() == Some("compact_done"))
            || (event["type"].as_str() == Some("compact_status") && event["status"].as_str() == Some("done"));
        if invalidates_context {
            self.server.shared_context.invalidate(self.provider.as_str(), &session_id);
            if session_id != self.id {
                self.server.shared_context.invalidate(self.provider.as_str(), &self.id);
            }
        }
        if self.project=="__assistant__"{
            match event["type"].as_str(){
                Some("tool_use")=>{
                    let live_origin=self.preview.lock().unwrap().origin.map(|o|o.channel());
                    self.server.assistant_provenance.note_tool_use_known_assistant(&session_id,&event,live_origin);
                }
                Some("session_migrated")=>{
                    if let (Some(old),Some(new))=(event["oldSessionId"].as_str(),event["newSessionId"].as_str()){
                        self.server.assistant_provenance.migrated(old,new);
                        self.server.full_mode.migrated(old,new);
                        self.server.sent_file_grants.migrated(old,new);
                        self.server.task_unattended.migrated(old,new);
                    }
                }
                _=>{}
            }
        }
        let internal=self.preview.lock().unwrap().origin==Some(crate::assistant::full_mode::TurnOrigin::Internal);
        if let Some(ports)=ports::get().filter(|_|!internal){
            match event["type"].as_str(){
                Some("turn_started"|"text"|"thinking"|"tool_use")=>{
                    let _=ports.lifecycle.send(Lifecycle::Stream{session_id,event:event.clone()});
                }
                Some("session_migrated")=>{
                    if let (Some(old),Some(new))=(event["oldSessionId"].as_str(),event["newSessionId"].as_str()){
                        let _=ports.lifecycle.send(Lifecycle::Migrated{old_session_id:old.into(),new_session_id:new.into()});
                    }
                }
                _=>{}
            }
        }
        let _ = self.events.send(event);
    }
    /// A Stop in the middle of a turn whose stream ends with no `done` (TS: Codex and Antigravity close their channel,
    /// a Claude CLI that already finished a turn has yielded its `done`): "Chat stopped", the turn's end, then idle.
    fn stopped_idle(&self) {
        // No notification: TS says "Chat completed" or "Chat stopped" from a `done` only (`ws/chat.ts`), and this stream
        // ended without one.
        self.publish_end("stopped", None);
        self.emit(json!({"type":"phase_changed","phase":"idle"}));
    }
    /// A Stop in the middle of the first turn of a Claude CLI: TS's stream then ends with a `done` that has no result
    /// (`!yieldedDone`), which says "Chat stopped" and publishes the turn's end (`emit`), then idle. A stopped turn has no
    /// stop to show (TS `lastTurnStop` reads a cancel as none).
    fn stopped_done(&self, last_message_uuid: Option<String>) {
        self.state.lock().unwrap()["turnStop"] = Value::Null;
        let session = self.preview.lock().unwrap().canonical.clone().unwrap_or_else(|| self.id.clone());
        let mut done = json!({"type":"done","sessionId":session});
        // As the reference's done names the turn's last top-level assistant message (`lastMessageUuid: lastAssistantUuid`).
        if let Some(uuid) = last_message_uuid {
            done["lastMessageUuid"] = json!(uuid);
        }
        self.claude_done(done);
    }
    /// A turn's `done`, then `phase_changed` idle for the tabs already open (TS sets the phase idle after every
    /// provider's `done`). Every provider ends its turns here, not only Claude.
    fn claude_done(&self,event:Value) {
        self.emit(event);
        // emit(done) already updates the reconnect snapshot. Live clients also need the transition.
        let _=self.events.send(json!({"type":"phase_changed","phase":"idle"}));
        #[cfg(test)]
        {
            let mut armed = TEST_IDLESS_TURN_AFTER_DONE.lock().unwrap();
            if let Some(i) = armed.iter().position(|(f, _)| *f == self.cwd) {
                let (_, start) = armed.remove(i);
                if start == "dropped" {
                    self.open_turn_without_message(json!({"type":"user_message","content":"continue"}));
                    self.open_turn_without_message(json!({"type":"turn_started","turnId":"cli-own"}));
                }
                for _ in 0..600 {
                    let _ = self.events.send(json!({"type":"test_filler"}));
                }
                match start {
                    "turn_started" => drop(self.events.send(json!({"type":"turn_started","turnId":"cli-own"}))),
                    "user_message" => drop(self.events.send(json!({"type":"user_message","content":"continue"}))),
                    _ => {}
                }
                let _ = self.events.send(json!({"type":"text","content":"continued"}));
                let _ = self.events.send(json!({"type":"done","sessionId":self.id,"resultSubtype":"success"}));
            }
        }
        // An Antigravity chat's store is scrubbed when its turn ends (`execute_antigravity`): it has no Claude transcript.
        if self.provider == Provider::Antigravity {
            return;
        }
        if let Ok(main_file) = super::history::transcript_path(&self.cwd.to_string_lossy(), &self.id) {
            self.server.vault.redactor.schedule_turn_ended(self.id.clone(), self.runs_again(), move || {
                crate::vault::redactor::TranscriptRedactor::claude_files(&main_file)
            });
        }
    }
    /// However a Codex turn ended, and once its app-server is gone: the vault values its AI was handed leave the rollout.
    fn hide_codex_vault_values(&self) {
        let canonical = self.preview.lock().unwrap().canonical.clone();
        let (home, ids) = (self.server.home.clone(), [canonical.clone(), Some(self.id.clone())]);
        self.server.vault.redactor.schedule_turn_ended(canonical.unwrap_or_else(|| self.id.clone()), self.runs_again(), move || {
            ids.iter().flatten().map(|id| super::rollout::copies(&home, id)).find(|found| !found.is_empty()).unwrap_or_default()
        });
    }
    /// Whether a turn of this chat runs, asked after this one: its transcript is not replaced meanwhile.
    fn runs_again(&self) -> crate::vault::redactor::Running {
        let (chats, project) = (self.server.chats.clone(), self.project.clone());
        let mut ids = vec![self.id.clone()];
        ids.extend(self.preview.lock().unwrap().canonical.clone());
        Arc::new(move || chats.is_any_running(&project, &ids))
    }
    /// Every account is at its own usage cap: the turn is refused before a CLI starts, with a stop the chat keeps
    /// across a reload (`error_accounts_capped`) naming each account and when it frees up. Nothing goes over a cap.
    async fn refuse_capped(&mut self,message:String,session:String)->io::Result<()> {
        let subtype=crate::accounts::usage_caps::STOP_SUBTYPE;
        self.last_error=Some(message.clone());
        self.emit(json!({"type":"error","message":message}));
        self.record_provider_stop(&message,Some(subtype)).await?;
        if let Err(e)=crate::accounts::session_status::waiting(&self.server,&self.project,&self.id,&message,subtype).await { log_warn!("chat", "session={} hold report failed: {}",self.id,e.1); }
        self.claude_done(json!({"type":"done","sessionId":session,"resultSubtype":subtype}));
        Ok(())
    }
    /// The cap holding back the Claude account this CLI runs on, if any, after re-reading it when only a projection on
    /// an old reading says so. Nothing more may start on this CLI then: a queued message waits for a fresh turn (which
    /// moves to another account) and a turn the CLI would open by itself is stopped.
    async fn account_capped(&self,account:Option<&str>,fable:bool)->Option<(String,crate::accounts::usage_caps::CapBlock)> {
        let id=account.filter(|id|!id.is_empty())?.to_owned();
        crate::accounts::usage_caps::reread_claude_near_line(&self.server,&self.id,fable).await;
        api::db(self.server.clone(),move|db|{
            let now=chrono::Utc::now().timestamp_millis();
            Ok(crate::accounts::store::account(db,"claude",&id)?.and_then(|a|{
                crate::accounts::usage_caps::block_for(db,"claude",&a,now,fable).map(|b|(crate::accounts::usage_caps::label_of(&a),b))
            }))
        }).await.ok().flatten()
    }
    /// Whether the Antigravity account this chat is bound to is at a usage cap of the group a turn on `model` draws on.
    async fn agy_account_capped(&self,model:Option<&str>)->bool {
        let id=self.id.clone();let model=model.map(str::to_owned);
        api::db(self.server.clone(),move|db|{
            let account:Option<String>=rusqlite::OptionalExtension::optional(db.query_row("SELECT account FROM managed_session_accounts WHERE provider='antigravity' AND session=?1",[&id],|r|r.get::<_,String>(0)))?;
            let now=chrono::Utc::now().timestamp_millis();
            Ok(account.and_then(|a|crate::antigravity::get_account(db,&a).ok().flatten()).is_some_and(|record|crate::accounts::usage_caps::agy_block_for(db,&record,model.as_deref(),now).is_some()))
        }).await.unwrap_or(false)
    }
    async fn record_provider_stop(&self,message:&str,subtype:Option<&str>)->io::Result<()> {
        let mut stop=json!({"message":message,"at":jiff::Timestamp::now().as_millisecond()});
        if let Some(subtype)=subtype {stop["subtype"]=json!(subtype);}
        let id=self.id.clone();let raw=stop.to_string();
        api::db(self.server.clone(),move|db|{db.execute("INSERT OR REPLACE INTO chat_turn_stops VALUES (?,?)",[id,raw])?;Ok(())}).await.map_err(|e|io::Error::other(e.1))?;
        self.state.lock().unwrap()["turnStop"]=stop.clone();
        self.emit(json!({"type":"turn_stop","stop":stop}));
        Ok(())
    }
    async fn clear_provider_stop(&self) -> io::Result<()> {
        let id = self.id.clone();
        api::db(self.server.clone(),move |db| { db.execute("DELETE FROM chat_turn_stops WHERE id=?",[id])?; Ok(()) }).await.map_err(|e|io::Error::other(e.1))?;
        self.state.lock().unwrap()["turnStop"] = Value::Null;
        self.emit(json!({"type":"turn_stop","stop":null}));
        Ok(())
    }
    /// Removes the stored copy of `stop`, and only that one: a newer turn's, written meanwhile, stays.
    fn forget_turn_stop(&self,stop:Value) {
        let (server,id,at)=(self.server.clone(),self.id.clone(),stop["at"].as_i64());
        tokio::spawn(async move {
            let row=id.clone();
            let gone=api::db(server,move|db|{db.execute("DELETE FROM chat_turn_stops WHERE id=? AND json_extract(stop,'$.at') IS ?",rusqlite::params![row,at])?;Ok(())}).await;
            if let Err(e)=gone {log_warn!("chat","session={id} could not forget the earlier turn's stop: {}",e.1);}
        });
    }
    /// `queued`: taken in while a turn runs, so it waits in the queue; otherwise it opens the turn now. Said on
    /// `message_accepted` for an internal message only (TS runs those outside the socket), for its reader.
    async fn accept(&self, msg:&Value, queued: bool) -> io::Result<bool> {
        let client=msg["clientMessageId"].as_str().unwrap_or("");
        if client.is_empty(){self.publish_user_message(msg);return Ok(true);}
        let project=self.project.clone();
        let session=self.id.clone();
        let key=client.to_owned();
        let content=msg["content"].as_str().unwrap_or("").to_owned();
        let budget=if queued {QUEUED_DB_BUDGET} else {TURN_DB_BUDGET};
        let (fresh,accepted)=self.turn_db_within(budget,move|db|{
            let tx=db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
            let fresh=tx.execute("INSERT OR IGNORE INTO chat_receipts VALUES(?,?,?,?)",rusqlite::params![project,session,key,content])?==1;
            let accepted:String=tx.query_row("SELECT content FROM chat_receipts WHERE project=? AND session=? AND client_id=?",rusqlite::params![project,session,key],|r|r.get(0))?;
            tx.commit()?;
            Ok((fresh,accepted))
        }).await?;
        let mut accepted_event = json!({"type":"message_accepted","clientMessageId":client,"content":accepted});
        if crate::assistant::full_mode::internal_origin(msg).is_some() {
            accepted_event["queued"] = json!(queued);
        }
        self.emit(accepted_event);
        // A message that opens the turn now is shown on every device, as `take_queued` shows a queued one when it leaves
        // the queue (TS `echoUserMessage`, `echoHandedOff`). Without it a message no tab typed (another chat's, the PPM
        // Assistant's, a card answer) never appeared live: only the reply did. The tab that typed it drew its own copy
        // and drops this one by its id.
        if !queued && fresh && msg["_noEcho"] != true {
            let images = msg["images"].as_array().map_or(0, Vec::len);
            let mut echo=json!({"type":"user_message","content":accepted,"imageCount":images,"clientMessageId":client,"timestamp":jiff::Timestamp::now().to_string()});
            if let Some(sender)=msg["_deviceSocket"].as_u64(){echo["_exceptSocket"]=json!(sender);}
            self.emit(echo);
        }
        if !queued {
            // After the event, as `take_queued` does.
            self.preview.lock().unwrap().taken = Some(client.to_owned());
        }
        #[cfg(test)]
        if queued && TEST_FLOOD_ON_QUEUED_ACCEPT.lock().unwrap().iter().any(|f| *f == self.cwd) {
            for _ in 0..600 {
                let _ = self.events.send(json!({"type":"test_filler"}));
            }
        }
        #[cfg(test)]
        if test_gap_events(&self.cwd) {
            // Another thread's event (a PPM card, a mode change) landing between this and the queue it goes into.
            let _ = self.events.send(json!({"type":"permission_mode_changed","sessionId":self.id,"mode":"default"}));
        }
        if fresh{self.publish_user_message(msg);}
        Ok(fresh)
    }
    async fn store_mode(&self,msg:&Value)->io::Result<()> {
        let Some(mode)=msg["permissionMode"].as_str() else{return Ok(())};
        let id=self.id.clone();let selected=mode.to_owned();
        // Before the database: a mode picked while that runs must not be written over afterwards (ppm/295).
        self.state.lock().unwrap()["permissionMode"]=json!(mode);
        self.turn_db(move|db|{
            db.execute("INSERT OR REPLACE INTO chat_permission_modes VALUES(?,?)",[&id,&selected])?;
            Ok(())
        }).await?;
        Ok(())
    }
    /// A message pushed into a running Claude CLI went in because its mode was the one in force then. A chat whose mode can
    /// change while its CLI runs (not the Assistant's, nor one an extension bound with a tool policy) keeps what was picked
    /// since, so the message's mode must not be written over it when its turn begins (ppm/295).
    async fn store_steered_mode(&self,msg:&Value,switchable:bool)->io::Result<()> {
        if switchable {return Ok(())}
        self.store_mode(msg).await
    }
    async fn execute(&mut self, msg: Value, accepted: bool, rx: &mut CommandInbox) -> io::Result<()> {
        #[allow(unused_mut)]
        let mut cli = crate::app_files::claude_cli();
        #[cfg(test)]
        if let Some(fake) = test_cli_for(&self.cwd) {
            cli = fake;
        }
        let done = self.execute_with_cli(msg, accepted, rx, cli).await;
        // A CLI parked between turns still answers /btw and /context-usage.
        if let Some(parked) = &self.claude_warm {
            self.preview.lock().unwrap().claude_control = Some(parked.conn.controller());
        } else {
            // No CLI is kept: the one that ran this turn is gone, its background tasks with it.
            end_live_tasks(&self.preview, &self.events, &self.id);
        }
        done
    }
    async fn execute_with_cli(
        &mut self,
        msg: Value,
        accepted: bool,
        rx: &mut CommandInbox,
        cli: std::ffi::OsString,
    ) -> io::Result<()> {
        // A turn the parked CLI opened by itself (`Idle::OwnTurn`): no message goes in, so nothing of one is recorded and
        // no login, mode or settings are picked. It is heard out on that CLI as it is, from the state a turn's end leaves:
        // the loop below reads the `init` and opens the turn (`open_cli_turn`).
        let mut own=self.claude_warm.take_if(|p|p.own_turn);
        if let Some(parked)=own.as_mut(){parked.own_turn=false;}
        let own_turn=own.is_some();
        let own_origin=own.as_ref().map(own_turn_origin);
        // An extension's place for this message is held while its turn runs and given back when that turn ends (or
        // this returns), not when the CLI does: a CLI kept up for a background task would hold it for hours (TS counts
        // an extension's turn while it runs).
        let mut first_slot = msg["_extension"].as_str().map(|owner| self.server.headless.held(owner, &self.id));
        if !is_valid_provider_session_id(Provider::Claude, &self.id) {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "Invalid session id"));
        }
        let client = msg["clientMessageId"].as_str().unwrap_or("");
        if !accepted && !own_turn && !self.accept(&msg, false).await? {return Ok(());}
        // TS: `initializing`, then `connecting` as the consumer starts — through the CLI's start and until its first system
        // frame, with a beat every 5 s carrying the elapsed seconds (`connect_heartbeat.rs`).
        let mut connecting=(!own_turn).then(||{
            self.emit(json!({"type":"phase_changed","phase":"initializing"}));
            self.emit(json!({"type":"phase_changed","phase":"connecting"}));
            super::connect_heartbeat::Heartbeat::start(self.events.clone(),self.state.clone())
        });
        let id=self.id.clone();
        if self.project==super::internal::PROJECT {
            // Registration may have moved this internal chat into a project since its last turn (`Chats::rehome`).
            let row=id.clone();
            let moved=api::db(self.server.clone(),move|db|{use rusqlite::OptionalExtension;Ok(db.query_row("SELECT project FROM chat_sessions WHERE id=?",[&row],|r|r.get::<_,Option<String>>(0)).optional()?.flatten())}).await.ok().flatten();
            if let Some(p)=moved{self.project=p;}
        }
        let project=self.project.clone();
        let (ai,recovery_on,design,binding,ext_bound,sessions_on,tabs_on,assistant_cfg)=self.turn_db(move|db|{
            use rusqlite::OptionalExtension;
            db.execute("INSERT INTO chat_sessions(id,project,title,created) VALUES (?1,CASE WHEN ?2 IN ('__assistant__','__internal__') THEN NULL ELSE ?2 END,coalesce((SELECT title FROM assistant_sessions WHERE id=?1),'New Chat'),strftime('%Y-%m-%dT%H:%M:%fZ','now')) ON CONFLICT(id) DO NOTHING",rusqlite::params![id,project])?;
            let owner:String=db.query_row("SELECT coalesce(project,CASE WHEN id IN (SELECT id FROM internal_chats) THEN '__internal__' ELSE '__assistant__' END) FROM chat_sessions WHERE id=?",[&id],|r|r.get(0))?;
            if owner!=project{return Err(api::Failure(StatusCode::NOT_FOUND,"Session not found".into()))}
            let blocked=db.query_row("SELECT EXISTS(SELECT 1 FROM extension_sessions WHERE id=? AND closed)",[&id],|r|r.get::<_,bool>(0))?;
            if blocked{return Err(api::bad("Extension binding is unavailable for this turn"));}
            // The CLI's own turn sets an earlier stop aside itself, once it has shown it is a turn.
            if !own_turn{db.execute("DELETE FROM chat_turn_stops WHERE id=?",[&id])?;}
            let raw:Option<String>=db.query_row("SELECT value FROM settings WHERE key='ai'",[],|r|r.get(0)).optional()?;
            let mut ai:Value=serde_json::from_str(raw.as_deref().unwrap_or("{}"))?;
            // A chat with no mode of its own runs in its project's mode for new chats, else the provider's configured
            // default with a new install's defaults filled in (`chatService.sendMessage`, `configService.get("ai")`):
            // it stands in for the provider's setting in this turn's copy only.
            ai["providers"]["claude"]["permission_mode"]=match super::permission_mode::project_default_mode_for_session(db,&id){
                Some(mode)=>json!(mode),
                None=>super::prepare::config(db)?["providers"]["claude"]["permission_mode"].clone(),
            };
            // The chat's own thinking pick wins over the provider's budget (TS `opts.thinkingBudget ?? config`).
            super::session_thinking::apply(&mut ai,"claude",super::session_thinking::stored(db,&id)?);
            let design=db.query_row("SELECT EXISTS(SELECT 1 FROM session_designs WHERE session_id=?)",[&id],|r|r.get::<_,bool>(0))?;
            let raw:Option<String>=db.query_row("SELECT binding FROM extension_sessions WHERE id=? AND bindable AND NOT closed",[&id],|r|r.get(0)).optional()?;
            let binding=raw.map(|v|serde_json::from_str::<Value>(&v)).transpose()?.unwrap_or(Value::Null);
            let ext_bound=db.query_row("SELECT EXISTS(SELECT 1 FROM extension_sessions WHERE id=?)",[&id],|r|r.get::<_,bool>(0))?;
            let sessions_on = super::claude_spawn::sessions_on(db, &ai, &project, &id, design, ext_bound);
            let assistant_cfg = if project == "__assistant__" {
                crate::assistant::settings::current(db)?
            } else {
                Value::Null
            };
            let recovery_on = ai["resume_recovery"] != false;
            let tabs_on = crate::tab_tools::any_on(&ai);
            Ok((ai, recovery_on, design, binding, ext_bound, sessions_on, tabs_on, assistant_cfg))
        }).await?;
        let provider = &ai["providers"]["claude"];
        // The CLI's own turn runs in the mode that CLI is in (`Preview::cli_mode`), whatever is stored since.
        let own_mode=if own_turn {self.preview.lock().unwrap().cli_mode.map(str::to_owned)} else {None};
        let stored=own_mode.or_else(||self.state.lock().unwrap()["permissionMode"].as_str().map(str::to_owned));
        let mode = match msg.get("permissionMode") {
            None => stored.as_deref().or(provider["permission_mode"].as_str()).unwrap_or("bypassPermissions"),
            Some(value) => value.as_str().unwrap_or(""),
        };
        if !matches!(mode, "default" | "acceptEdits" | "plan" | "bypassPermissions") {
            return Err(io::Error::new(io::ErrorKind::InvalidInput,"Invalid permission mode"));
        }
        if !own_turn {self.store_mode(&msg).await?;}
        if msg["_collabExpectedMode"].as_str().is_some_and(|m|m!=mode){return Err(io::Error::other("The target permission mode changed before delivery"))}
        if !own_turn {self.preview.lock().unwrap().start_turn_mode(live_mode_of(&self.project,mode));}
        let restricted = self.project == "__assistant__";
        let (assistant_model, assistant_effort) = if restricted {
            crate::assistant::persona::provider_defaults(&assistant_cfg, "claude")
        } else {
            (None, None)
        };
        let effective_model = own.as_ref().and_then(|p| super::claude_warm::model_arg(&p.args)).or(msg["model"].as_str())
            .filter(|s| !s.is_empty())
            .or(assistant_model.as_deref())
            .or(provider["model"].as_str().filter(|s| !s.is_empty()))
            .unwrap_or("claude-opus-5-6")
            .to_owned();
        let effective_effort = msg["effort"]
            .as_str()
            .filter(|s| !s.is_empty())
            .or(assistant_effort.as_deref())
            .or(provider["effort"].as_str().filter(|s| !s.is_empty()))
            // A new install's default (`DEFAULT_CONFIG`: high) when the settings name no effort at all.
            .or_else(|| provider.get("effort").is_none().then_some("high"))
            .filter(|e| crate::assistant::persona::EFFORT_LEVELS.contains(e))
            .map(str::to_owned);
        let policy=binding.get("toolPolicy").filter(|v|!v.is_null());
        // Whether this chat's mode can change while its CLI runs (`follow_mode_live`): not the Assistant's, nor a chat an
        // extension bound with a tool policy.
        let mode_switchable=self.project!="__assistant__" && policy.is_none();
        let policy_bound=policy.is_some();
        let mode = cli_permission_mode(restricted, policy_bound, mode);
        // The CLI's own turn (`Idle::OwnTurn`) has no message: nothing of one is traced, and an earlier stop is set aside by
        // that turn once it shows it is a turn.
        let opened_run=if own_turn {false} else {
            self.state.lock().unwrap()["turnStop"]=Value::Null;
            self.preview.lock().unwrap().model=Some(effective_model.clone());
            self.trace_message(&msg)
        };
        // TS `sendMessage`'s `maxTurns`, `oneMContext` and a send without `prepareSend` (no PPM tools): only the internal
        // callers set them, and like TS's options they shape a CLI this message opens, never one it is pushed into. A kept
        // CLI is matched without them (`fingerprint_args`).
        let provider_limit=provider["max_turns"].as_u64().unwrap_or(1000).to_string();
        let limit=msg["_maxTurns"].as_u64().map(|n|n.to_string()).unwrap_or_else(||provider_limit.clone());
        let ppm_tools=msg["_noPpmTools"]!=true;
        let one_m=msg["_oneMContext"].as_bool();
        let transcript_missing = self.started && !own_turn
            && super::history::transcript_path(&self.cwd.to_string_lossy(), &self.id)
                .is_ok_and(|p| p.symlink_metadata().is_err_and(|e| e.kind() == io::ErrorKind::NotFound));
        if transcript_missing {
            self.server.shared_context.invalidate("claude", &self.id);
        }
        let shared_ctx = if ppm_tools && !own_turn { self.prepare_shared_context(&msg, design, ext_bound, None).await } else { None };
        let mut user_content = json!(super::shared_context::with_shared_context(
            msg["content"].as_str().unwrap_or(""),
            shared_ctx.as_deref(),
        ));
        if transcript_missing {
            let id=self.id.clone();
            let handoff=api::db(self.server.clone(),move|db|{
                let tx=db.transaction()?;
                let copy=super::recovery::handoff(&tx,&id)?;
                tx.execute("DELETE FROM claude_started_sessions WHERE id=?",[id])?;
                tx.commit()?;Ok(copy)
            }).await.map_err(|e|io::Error::other(e.1))?;
            self.started=false;
            if let Some((text,event))=handoff.filter(|_|recovery_on){
                user_content=json!(super::shared_context::with_added_shared_context(
                    user_content.as_str().unwrap_or(""),
                    &text,
                ));
                self.emit(event);
            }else{
                let message=if recovery_on {"Claude Code no longer has this chat's history, and PPM kept no copy.\nYour next message starts a new session."}
                    else{"Claude Code no longer has this chat's history.\nYour next message starts a new session. Recovery is off in Settings → AI Provider."};
                let stop=json!({"message":message,"subtype":"error_session_missing","at":jiff::Timestamp::now().as_millisecond()});
                let id=self.id.clone();let saved=stop.to_string();
                api::db(self.server.clone(),move|db|{db.execute("INSERT OR REPLACE INTO chat_turn_stops VALUES (?,?)",[id,saved])?;Ok(())}).await.map_err(|e|io::Error::other(e.1))?;
                self.state.lock().unwrap()["turnStop"]=stop.clone();
                self.emit(json!({"type":"error","message":message}));
                self.emit(json!({"type":"turn_stop","stop":stop}));
                self.claude_done(json!({"type":"done","sessionId":self.id,"resultSubtype":"error_session_missing"}));return Ok(());
            }
        }
        let worktree_request=self.preview.lock().unwrap().worktree_request.clone();
        let spawn_plan=super::claude_spawn::plan(super::claude_spawn::Inputs{server:&self.server,project:&self.project,id:&self.id,started:self.started,
            mode,model:&effective_model,effort:effective_effort.as_deref(),binding:&binding,extension_turn:msg["_extension"].is_string(),
            restricted,design,sessions_on,tabs_on,ai:&ai,assistant_cfg:&assistant_cfg,limit:&limit,ppm_tools,worktree:worktree_request.as_deref(),one_m}).await?;
        let warm_paths:Vec<String>=spawn_plan.config_paths().into_iter().map(str::to_owned).collect();
        // Written only while a CLI of this turn starts, at those paths, and removed once it has answered `initialize`.
        let mcp_files=spawn_plan.config_files();
        self.preview.lock().unwrap().ppm_servers=Some(super::feature_hints::Attached{
            tabs:spawn_plan.tab_access.is_some(),
            sessions:spawn_plan.spec_access.as_ref().is_some_and(|a|a.has_sessions()),
            db:spawn_plan.db_access.is_some(),
        });
        let status_id=self.id.clone();
        let before=api::db(self.server.clone(),move|db|crate::accounts::session_status::read(db,&status_id,"claude")).await.map_err(|e|io::Error::other(e.1))?;
        if !own_turn {self.emit(json!({"type":"status_update","phase":"routing","message":"Checking account availability..."}));}
        let selection_started=std::time::Instant::now();
        // The CLI's own turn runs on the account that CLI is signed in to; it cannot move to another.
        let selection=if let Some(parked)=own.as_ref(){Ok(parked.account.clone())}
            else{crate::accounts::session_login_for(self.server.clone(),self.id.clone(),"claude",Some(effective_model.as_str())).await};
        log_info!("accounts","session={} account selection completed in {}ms success={}",self.id,selection_started.elapsed().as_millis(),selection.is_ok());
        let mut account=match selection {
            Ok(account)=>account,
            Err(e)=>{
                self.emit(account_wait_status(&e.1));
                if crate::accounts::usage_caps::is_refusal(&e) {let session=self.id.clone();return self.refuse_capped(e.1,session).await;}
                return Err(io::Error::other(e.1));
            }
        };
        self.emit(json!({"type":"status_update","phase":"ready","message":""}));
        if let Some((selected,_))=&account {
            let old=&before["account"];
            let block=if !old["capState"]["blocked"].is_null(){&old["capState"]["blocked"]}else if crate::accounts::usage_caps::is_fable_model(Some(&effective_model)){&old["capState"]["fableBlocked"]}else{&Value::Null};
            if old["id"].as_str().is_some_and(|id|id!=selected) && !block.is_null() {
                let selected=selected.clone();
                let label=api::db(self.server.clone(),move|db|Ok(crate::accounts::store::account(db,"claude",&selected)?.map(|a|crate::accounts::usage_caps::label_of(&a)).unwrap_or(selected))).await.map_err(|e|io::Error::other(e.1))?;
                let reason=if block["early"]==true{"is near"}else{"reached"};
                let message=format!("{} {reason} its {}% cap; switched to {label}",old["label"].as_str().unwrap_or("The previous account"),block["cap"]);
                log_info!("accounts","session={} {message}",self.id);
                self.emit(json!({"type":"status_update","phase":"switching","message":message}));
            }
        }
        // A retry on another account honours its Fable cap too when this turn runs on Fable.
        let fable_turn=crate::accounts::usage_caps::is_fable_model(Some(effective_model.as_str()));
        if let Some((account_id,_))=account.as_ref().filter(|_|opened_run){
            // A new stream picks its account as the reference's does, and its trace says so: routing, the token check, the account.
            let lookup=account_id.clone();
            let record=api::db(self.server.clone(),move|db|crate::accounts::store::account(db,"claude",&lookup)).await.ok().flatten().unwrap_or(Value::Null);
            let label=record["label"].as_str().or(record["email"].as_str()).unwrap_or("Unknown").to_owned();
            let mut trace=self.trace.lock().unwrap();
            trace.observe(&json!({"type":"status_update","phase":"routing","message":"Selecting account..."}));
            trace.observe(&json!({"type":"status_update","phase":"refreshing","message":format!("Checking token for {label}..."),"accountLabel":label}));
            trace.observe(&json!({"type":"account_info","accountId":account_id,"accountLabel":label}));
        }
        let mut login=CliLogin{token:account.as_ref().map(|(_,token)|token.clone()),..Default::default()};
        // An account that refused a long-context request a short while ago (`retry::no_long_context`) runs this turn
        // without 1M, as a turn that turned it off does, instead of being refused again.
        let long_ok=!crate::accounts::retry::no_long_context(account.as_ref().map_or("",|(id,_)|id.as_str()));
        let one_m=if long_ok {one_m} else {Some(false)};
        // `ai.claude_sdk_host`: the CLI is a query on the SDK host, started with TS's options (`buildQueryOptions`).
        let mut host_options=if super::sdk_host::enabled(){
            // The model the CLI's command line names, the default included, as TS's options always carry one.
            let model=Some(effective_model.as_str());
            Some(super::claude_spawn::turn_host_options(&spawn_plan,super::claude_spawn::TurnHost{server:&self.server,project:&self.project,cwd:&self.cwd,id:&self.id,
                cli:&cli,started:self.started,mode,model,effort:effective_effort.as_deref(),ai:&ai,restricted,extension_policy:policy.is_some(),
                token:login.token.as_deref(),limit:&limit,one_m}).await?)
        }else{None};
        let super::claude_spawn::Plan{args:mut spawn_args,extension_access,spec_access,db_access,design_access,tab_access,assistant_access,attached_ppm_mcp,design_check_tool,context_env,chat_token,..}=spawn_plan;
        let context_env=if long_ok {context_env} else {
            super::claude_spawn::args_without_1m(&mut spawn_args);
            super::claude_spawn::context_env("",false)
        };
        // A design chat in Smart runs under the design policy, which follows the mode the CLI is in (`designPolicyNow`).
        let design_capable=!restricted && policy.is_none() && design;
        let args:Vec<&str>=spawn_args.iter().map(String::as_str).collect();
        let mut retry_args:Vec<String>=args.iter().map(|arg|arg.to_string()).collect();
        // The "1M context" switch is said in the environment too (`context_env`): a CLI this turn starts gets the turn's own
        // entries.
        let mut child_env = super::claude_spawn::child_env(&self.server, &self.project, &chat_token);
        // A night's chat starts with no way to authenticate to a remote (Overnight); its fingerprint holds that too.
        child_env.extend(crate::overnight::hook::chat_env(&self.server, &self.id));
        let mut claude_env = child_env.clone();
        claude_env.extend(context_env);
        // A kept CLI is matched by the window the chat's own settings give it: a message's own `oneMContext` (an internal
        // caller's) is left out of the fingerprint as its `maxTurns` is (`fingerprint_args`), so such a message goes into
        // the chat's live CLI as TS pushes it into an existing stream.
        // An account kept off 1M (`long_ok`) is matched as 1M off.
        let switch_on = super::claude_spawn::one_m_switch(provider) && long_ok;
        let own_model = super::claude_spawn::cli_model(&effective_model, (!long_ok).then_some(false), provider);
        let window_env_of = |args: &[String]| {
            let model = args.iter().position(|a| a == "--model").and_then(|i| args.get(i + 1)).map_or("", String::as_str);
            let mut env = child_env.clone();
            env.extend(super::claude_spawn::context_env(model, switch_on));
            env
        };
        // What else the CLI is started with: its environment, what its MCP config files hold and its handshake. The hooks are the
        // same in every mode: each handler asks the mode the CLI is in per call, which can change while it runs.
        let hooks_init = super::claude_spawn::chat_init(&ai);
        // The fingerprint of a CLI started with `args` and `env`, exactly as they are.
        let real_print_of=|args:&[String],env:&[(&'static str,String)]|{
            let refs:Vec<&str>=args.iter().map(String::as_str).collect();
            let print_args=fingerprint_args(&refs,&limit,&provider_limit);
            let print_refs:Vec<&str>=print_args.iter().map(String::as_str).collect();
            super::claude_spawn::print(&print_refs,&warm_paths,super::claude_spawn::Facts{cwd:&self.cwd,env,restricted,
                assistant_cfg:&assistant_cfg,binding:&binding,design,specs:spec_access.as_ref().map(|a|[a.has_specs(),a.has_sessions()]),
                config_dir:&login.config_dir,init:&hooks_init})
        };
        // A kept CLI is matched by this: a message's own `oneMContext` left out (`fingerprint_model`), the window env the
        // chat's own settings give the model.
        let fingerprint_args_of=|args:&[String]|{
            let mut out=args.to_vec();
            if one_m.is_some() {
                fingerprint_model(&mut out,&effective_model,&own_model);
            }
            out
        };
        let print_of=|args:&[String]|{
            let matched=fingerprint_args_of(args);
            real_print_of(&matched,&window_env_of(&matched))
        };
        let mut warm_print=print_of(&retry_args);
        let warm_digest=warm_print.digest(login.token.as_deref());
        // What a CLI this turn starts really is: its own window. A kept CLI that is exactly that also takes the turn, and a
        // CLI parked after this turn is kept under it, so a CLI held to 200K is never taken for a 1M one (or the reverse).
        let own_print=real_print_of(&retry_args,&claude_env);
        let own_digest=own_print.digest(login.token.as_deref());
        // The same turn again without 1M after a long-context refusal (`Failure::LongContext`): its arguments, environment
        // and real fingerprint, worked out now because the turn loop below may not borrow what a fingerprint reads.
        let mut fallback=retry_args.iter().any(|a|a.to_ascii_lowercase().ends_with("[1m]")).then(||{
            let mut args=retry_args.clone();
            super::claude_spawn::args_without_1m(&mut args);
            let mut env=child_env.clone();
            env.extend(super::claude_spawn::context_env("",false));
            let print=real_print_of(&args,&env);
            (args,env,print)
        });
        // TS pushes a message into the live stream whatever model, effort or thinking it carries: a kept CLI that differs
        // from this turn's only there takes the turn, which then runs on the picks it was started with (the message's are
        // kept for the chat all the same).
        // A kept CLI that was switched live to this turn's mode still names the mode it was spawned in, and its fingerprint holds
        // it. The reference's `queryOptions.permissionMode` follows the switch, so it is matched by the mode it is in.
        {
            let switched=self.preview.lock().unwrap().cli_mode;
            if let (Some(parked),Some(switched))=(self.claude_warm.as_mut(),switched.filter(|m|*m==mode)) {
                if let Some(patched)=super::claude_warm::with_permission_mode(&parked.args,switched) {
                    if patched!=parked.args {
                        parked.fingerprint=print_of(&patched).digest(login.token.as_deref());
                        parked.args=patched;
                    }
                }
            }
        }
        // Picks are compared as the fingerprint compares the model: a message's own `oneMContext` left out.
        let kept_picks=self.claude_warm.as_ref().filter(|p|p.fingerprint!=warm_digest && p.fingerprint!=own_digest)
            .and_then(|p|super::claude_warm::with_kept_picks(&fingerprint_args_of(&retry_args),&p.args))
            .map(|kept|{let print=print_of(&kept);let digest=print.digest(login.token.as_deref());(kept,print,digest)});
        let also=kept_picks.as_ref().map(|(_,_,d)|d.as_str()).or((own_digest!=warm_digest).then_some(own_digest.as_str()));
        // What the CLI of its own turn was started with, which a change of settings since does not alter: it is put back as
        // that, and the next message finds it out of date.
        let mut own_turn_print=own.as_ref().map(|p|(p.fingerprint.clone(),p.args.clone()));
        let kept=if own_turn {own.take()} else {
            Self::take_warm_claude(&mut self.claude_warm,&self.preview,&self.events,&self.id,&warm_digest,also,&retry_args)
        };
        // Whether this CLI has finished a turn (TS `yieldedDone`, per query): a kept CLI has, a new or prewarmed one not yet.
        let mut cli_turn_done=kept.is_some();
        let adopted=match kept {
            // A new chat's first turn takes over the CLI prewarmed for it, if that is exactly the process it would spawn.
            None if !self.started && !restricted => super::claude_spare::spares().adopt(&self.id,&warm_digest).await,
            kept => kept,
        };
        let reused=adopted.is_some();
        let taken_as_own=adopted.as_ref().is_some_and(|p|p.fingerprint==own_digest && own_digest!=warm_digest);
        if let Some((kept,print,_))=kept_picks.filter(|(_,_,d)|adopted.as_ref().is_some_and(|p|p.fingerprint==*d)){
            // A CLI started again for this turn (a retry) is the kept one's: its picks and the window they give it.
            claude_env=window_env_of(&kept);
            fallback=kept.iter().any(|a|a.to_ascii_lowercase().ends_with("[1m]")).then(||{
                let mut args=kept.clone();
                super::claude_spawn::args_without_1m(&mut args);
                let mut env=child_env.clone();
                env.extend(super::claude_spawn::context_env("",false));
                let print=real_print_of(&args,&env);
                (args,env,print)
            });
            retry_args=kept;
            warm_print=print;
        } else if !reused || taken_as_own {
            // A CLI this turn starts, or one that is exactly what it would start, is parked under what it really is.
            warm_print=own_print;
        }
        // A kept CLI calls the extension's tools with the token it was started with: that token must name this turn's origin.
        if reused && !own_turn && extension_access.is_some() {
            self.server.ext_tokens.set_turn_origin(&self.id,if msg["_extension"].is_string(){"extension"}else{"ws"});
        }
        let mut warm_window=adopted.as_ref().map_or_else(super::claude_warm::WarmWindow::new,|p|super::claude_warm::WarmWindow::of(p.started(),Some(p.cache_ttl_ms)));
        // What this CLI's top-level calls said about the prompt cache: the turn's usage row and the composer's clock.
        let mut call_facts=adopted.as_ref().map(|p|p.call_facts).unwrap_or_default();
        // A CLI this turn spawns reads its MCP config files while it starts; the SDK host writes its own.
        let mcp_reading=if !reused && host_options.is_none() {Some(mcp_files.for_start()?)} else {None};
        let (mut conn,mut warm_keep)=match adopted {
            Some(parked)=>(parked.conn,Some(parked.keep)),
            None=>(match &host_options{
                Some(options)=>super::claude_spawn::open_turn_host(&self.server,&self.project,&self.id,&ai,restricted,login.token.as_deref(),options,&hooks_init,None).await?,
                None=>Connection::spawn_with_env(cli.as_ref(), &self.cwd, &login, &args, restricted, &claude_env)?,
            },None),
        };
        let mut _spawn_guard = (!reused).then(|| self.server.spawn_tracker.track(conn.pid(), "claude", Some(self.id.clone())));
        struct LiveStream(Arc<Mutex<Preview>>);
        impl Drop for LiveStream {
            fn drop(&mut self) {
                let mut p = self.0.lock().unwrap();
                p.stream_start = None;
                p.running_tasks.clear();
                p.background_followup_active = false;
                p.claude_control = None;
            }
        }
        let _stream = LiveStream(self.preview.clone());
        let mut cold_reason = {
            let mut p = self.preview.lock().unwrap();
            p.stream_start = Some(jiff::Timestamp::now().as_millisecond());
            let torn = p.teardown_reason.take();
            // A message pushed into a live CLI replays nothing; a CLI started for a conversation it resumes replays all of it.
            if reused { None } else if self.started { torn.or_else(|| Some("resume".into())) } else { torn }
        };
        if !reused {
        let init = conn.initialize_with(hooks_init.clone()).await?;
        self.preview.lock().unwrap().cli_models = init["models"].clone();
        super::claude_models::remember(&self.server.home, &init["models"]);
        }
        // The CLI read its MCP config files before it answered: they hold tokens, and go now.
        drop(mcp_reading);
        // The CLI is in this turn's mode from here until `set_permission_mode` moves it: its hooks and approval answers read
        // that per call, and so does the shell capture (through the flag).
        let live_bypass=self.preview.lock().unwrap().cli_bypass.clone();
        self.preview.lock().unwrap().cli_started(super::live_mode::static_mode(mode));
        conn.track_shell(crate::basic::file_changes::shell::ShellCapture::new(self.server.clone(), self.id.clone(), live_bypass.clone()));
        self.preview.lock().unwrap().claude_control = Some(conn.controller());
        let mut turn = uuid::Uuid::new_v4().to_string();
        let mut turn_origin = own_origin.unwrap_or_else(||crate::assistant::full_mode::TurnOrigin::of_message(&msg));
        let mut active_content=msg["content"].as_str().unwrap_or("").to_owned();
        let mut steered=std::collections::VecDeque::<super::steered::Steered>::new();
        user_content=claude_user_content(user_content,&msg["images"]);
        let initial_frame=json!({"type":"user","uuid":turn,"session_id":self.id,"parent_tool_use_id":null,"message":{"role":"user","content":user_content}});
        // With the SDK host the CLI names its turns (`UserPromptSubmit`): every push is remembered for the hook.
        let host_turns=conn.through_host() || test_host_turns(&self.cwd);
        // A new CLI starts with nothing queued: the old one's unsubmitted pushes will never open a turn (TS forgets them
        // when that subprocess ends).
        if host_turns && !reused {super::prompt_turn_binder::forget(&self.id);}
        let mut last_client=client.to_owned();
        // The transcript, and where it stood before this attempt's prompt (`transcript_mark`): a retry before any output
        // puts it back there, so the prompt is not left in it once per refusing account.
        let mut attempt_mark=super::history::transcript_path(&self.cwd.to_string_lossy(),&self.id).ok()
            .and_then(|path|transcript_mark(&path).map(|mark|(path,mark)));
        if !own_turn {
            if host_turns{super::prompt_turn_binder::register(&self.id,&super::prompt_turn_binder::frame_text(&initial_frame),Some(client));}
            conn.send(&initial_frame).await?;
        }
        // What a retry before any committed output sends again: the message whose turn runs, its images included. One
        // still waiting in the CLI (`steered`) takes its place when its own turn begins, not when it is pushed: until then
        // it can be taken back.
        let mut last_frame=initial_frame.clone();
        // A top-level assistant message has reached the transcript: a retry then asks the CLI to
        // carry on instead. Streamed text alone never commits anything.
        let mut progressed=false;
        let mut retries=0usize;
        let max_account_retries=api::db(self.server.clone(),|db| {
            Ok(crate::accounts::normalize_max_retry(crate::basic::settings_store::get(db,"account_max_retry")?).as_u64().unwrap_or(0))
        }).await.map_err(|e|io::Error::other(e.1))?;
        let mut account_switches=0u64;
        let mut auth_retries=0usize;
        // G20: the API refused an image the transcript replays. `strip_pass` is where the next attempt starts in
        // `image_strip::PASSES` (kept across attempts, as TS keeps `stripPass`); `strip_pending` says the retry that is
        // now due closes the CLI and rewrites the transcript first.
        let mut strip_pass=0usize;
        let mut strip_pending=false;
        // Accounts refused this turn, so a switch moves to one that has not said no yet.
        let mut usage_limited=Vec::<String>::new();
        let mut rate_limited=Vec::<String>::new();
        let mut retry_at=None::<tokio::time::Instant>;
        if !host_turns && !own_turn{crate::accounts::session_status::resumed(self.server.clone(),self.id.clone()).await;
        self.emit(json!({"type":"turn_started","turnId":turn,"clientMessageId":client}));}
        // The reference learns a turn's id from the CLI's prompt hook, which runs once the CLI has started the turn
        // (when its `init` arrives); the trace writes it there. Through the host, the hook itself does.
        let mut trace_turn_started=(!host_turns && !own_turn).then(||json!({"type":"turn_started","turnId":uuid::Uuid::new_v4().to_string(),"clientMessageId":client}));
        let mut last_assistant_uuid=None::<String>;
        let mut answer=String::new();let mut tools=Vec::new();
        // How much of `answer` a CLI that was since replaced wrote: what the running one adds is past it.
        let mut answer_mark=0usize;
        // An API error the CLI closed with a `success` result still ended the turn in error (TS `turnEndedInError`):
        // the result then reads `error_during_execution`. Reset at every result, so a steered turn starts clean.
        let mut turn_ended_in_error=false;
        // What the CLI said when it took a refused image out of the conversation and went on with the turn
        // (`retry::image_removed_and_resumed`), until its answer comes. Only a turn that ends with none says it.
        let mut image_removed=None::<String>;
        // The running turn was opened by the CLI itself (a background task's notification, a Monitor's event), not by a
        // prompt: its result is that turn's end, even an empty one.
        let mut notification_turn=false;
        // The task ends a notification turn opened to answer: only those are settled by its result (ppm/371).
        let mut followup_ids=Vec::<String>::new();
        // The failure before a turn the CLI opened by itself (`open_cli_turn`), until that turn's `result`.
        let mut before_own_turn=None::<(Option<String>,Value)>;
        let mut auto_approved_readonly=std::collections::HashSet::<String>::new();
        struct PendingClaudeApproval {
            hook: bool,
            tool: String,
            input: Value,
            rule: Option<super::approval_rules::ApprovalRule>,
            /// The Smart hard limits the card showed.
            hard_limits: Vec<crate::smart_approval::types::HardLimitHit>,
            /// Bypass's hard-limit hook: a refusal is the bare "User denied tool execution".
            limit_hook: bool,
            /// The call's `tool_use_id`: the heavy-job lease an approved command takes is let go by its result.
            call_id: Option<String>,
        }
        let mut pending: HashMap<String, PendingClaudeApproval> = HashMap::new();
        let cwd_str = self.cwd.to_string_lossy().into_owned();
        // Who owns the running turn. A message the CLI starts as a turn of its own takes over (TS takes a pushed
        // message's origin when the provider starts it), so an extension's approvals still deny themselves.
        let mut is_extension_turn = turn_origin == crate::assistant::full_mode::TurnOrigin::Extension;
        // An extension turn's wall-clock budget (TS `armBudget`): it runs with the turn and ends with it.
        let mut turn_budget = Self::extension_budget(&msg);
        let smart_project = self.project.clone();
        let mut smart_chat = super::smart::SmartChat {
            provider: "claude",
            project_path: &cwd_str,
            project_name: &smart_project,
            mode: Some(mode),
            design,
            bound_by_extension: policy.is_some(),
        };
        let mut turn_tool_uses = super::smart::TurnToolUses::default();
        let mut background_request = None::<String>;
        // `cancel_async_message` requests in flight, by request id: the entry asked for and the asker's command.
        let mut take_backs = HashMap::<String, (String, Value)>::new();
        let mut grace = None::<tokio::time::Instant>;
        let mut interrupted_for_queue = false;
        let mut live_tasks = std::collections::HashSet::<String>::new();
        // The background tasks by whose turn started them. Only the user's own are answered with the user's word; one PPM
        // did not see start (a resumed CLI's orphan) is nobody's.
        let mut users_tasks = std::collections::HashSet::<String>::new();
        let mut others_tasks = std::collections::HashSet::<String>::new();
        let mut ended = own_turn;
        // The turn is over but the CLI stays up for its background tasks: what waits in the queue goes to it now, as
        // TS's `later` push does (the CLI runs it once its turn ends, whatever runs in the background).
        let mut send_queued = false;
        // A background task has ended since the last turn's end, and whether one of those was not the user's (or PPM did not
        // see it start): a turn the CLI then opens by itself goes on with the user's work only behind a task of the user's.
        let mut owed = false;
        let mut owed_to_others = false;
        enum GateComplete {
            Bypass {
                id: String,
                deny_reason: Option<String>,
            },
            AutoAllow {
                id: String,
                deny_reason: Option<String>,
                auto_approved: Option<Value>,
            },
            UserApproved {
                entry: PendingClaudeApproval,
                decision: ClaudeApprovalDecision,
                deny_reason: Option<String>,
            },
            /// Smart's async half answered (`shellCheckThenAnswer`); `request` is the card it would show.
            Smart {
                request: Value,
                outcome: super::smart::SmartOutcome,
                deny_reason: Option<String>,
                call_id: Option<String>,
            },
        }
        struct GateCancelOnDrop(tokio::sync::watch::Sender<bool>);
        impl Drop for GateCancelOnDrop {
            fn drop(&mut self) {
                let _ = self.0.send(true);
            }
        }
        let (gate_tx, mut gate_rx) = mpsc::unbounded_channel::<(u64, GateComplete)>();
        let (gate_cancel_init, mut gate_cancel_rx) = tokio::sync::watch::channel(false);
        let mut gate_cancel = GateCancelOnDrop(gate_cancel_init);
        // However this loop ends (the turn, the CLI, the chat), the heavy-job leases its calls hold go with it.
        let _heavy_leases = crate::memory_guard::heavy_queue::SessionLeases {
            gate: self.server.memory_heavy_gate.clone(),
            session_id: self.id.clone(),
        };
        let mut gate_gen: u64 = 0;
        let mut nested_spy = super::history::transcript_path(&self.cwd.to_string_lossy(), &self.id)
            .ok()
            .map(|p| crate::basic::subagent_merge::NestedSubagentSpy::new(p.with_extension("")));
        let mut nested_tick = tokio::time::interval(std::time::Duration::from_secs(1));
        nested_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        if own_turn {
            if let Some((label,block))=self.account_capped(account.as_ref().map(|(id,_)|id.as_str()),fable_turn).await {
                return self.stop_capped_own_turn(conn,&label,&block,fable_turn,nested_spy.as_mut()).await;
            }
        }

        // Whether a top-level thinking block has streamed text and nothing has said yet that it ended.
        let mut thinking_open = false;
        'frames: loop {
            // The mode the CLI is in now: a chat's mode can change while its CLI runs (`set_permission_mode`), and every
            // decision below (Bypass or not, the design policy, what Smart reads) follows it, not the mode the turn began in.
            let mode:&'static str=cli_mode_now(&self.preview,super::live_mode::static_mode(mode));
            smart_chat.mode=Some(mode);
            tokio::select! {
                _ = nested_tick.tick(), if nested_spy.as_ref().is_some_and(|s| !s.is_empty()) => {
                    if let Some(spy) = nested_spy.as_mut() {
                        for child in spy.tick() { self.emit(child); }
                    }
                }
                Some((completion_gen, gate_done)) = gate_rx.recv() => {
                    if completion_gen != gate_gen || *gate_cancel_rx.borrow() {
                        continue;
                    }
                    match gate_done {
                        GateComplete::Bypass { id, deny_reason } => {
                            let response = match deny_reason {
                                Some(reason) => json!({"hookSpecificOutput":{"hookEventName":"PreToolUse","permissionDecision":"deny","permissionDecisionReason":reason}}),
                                None => json!({}),
                            };
                            conn.send(&json!({"type":"control_response","response":{"subtype":"success","request_id":id,"response":response}})).await?;
                        }
                        GateComplete::AutoAllow { id, deny_reason, auto_approved } => {
                            if let Some(reason) = deny_reason {
                                conn.send(&json!({"type":"control_response","response":{"subtype":"success","request_id":id,"response":{"hookSpecificOutput":{"hookEventName":"PreToolUse","permissionDecision":"deny","permissionDecisionReason":reason}}}})).await?;
                            } else {
                                conn.send(&json!({"type":"control_response","response":{"subtype":"success","request_id":id,"response":{"hookSpecificOutput":{"hookEventName":"PreToolUse","permissionDecision":"allow"}}}})).await?;
                                if let Some(ev) = auto_approved {
                                    self.emit(ev);
                                }
                            }
                        }
                        GateComplete::UserApproved { entry, mut decision, deny_reason } => {
                            if let Some(reason) = deny_reason {
                                decision.answer = json!({"hookSpecificOutput":{"hookEventName":"PreToolUse","permissionDecision":"deny","permissionDecisionReason":reason}});
                            }
                            let req_id = decision.id.clone();
                            if let Err(e) = self.send_claude_approval_decision(&conn, &cwd_str, decision).await {
                                pending.insert(req_id, entry);
                                return Err(e);
                            }
                        }
                        GateComplete::Smart { mut request, outcome, deny_reason, call_id } => {
                            let id = request["requestId"].as_str().unwrap_or("").to_owned();
                            let tool_name = request["tool"].as_str().unwrap_or("").to_owned();
                            if let Some(row) = outcome.judgement {
                                self.trace.lock().unwrap().server(row);
                            }
                            let allow = |reason: Option<String>| match reason {
                                Some(reason) => json!({"type":"control_response","response":{"subtype":"success","request_id":id,"response":{"hookSpecificOutput":{"hookEventName":"PreToolUse","permissionDecision":"deny","permissionDecisionReason":reason}}}}),
                                None => json!({"type":"control_response","response":{"subtype":"success","request_id":id,"response":{"hookSpecificOutput":{"hookEventName":"PreToolUse","permissionDecision":"allow"}}}}),
                            };
                            match outcome.answer {
                                super::smart::SmartAnswer::Allow { source, reason } => {
                                    conn.send(&allow(deny_reason)).await?;
                                    self.trace_auto_answer(&id, &format!("smart:{source}"));
                                    super::smart::log_smart_approved(&self.id, &tool_name, source, &reason);
                                    if source == "judge" {
                                        let call = turn_tool_uses.mark(&tool_name);
                                        let (event, trace) = super::smart::judge_marks(&id, &tool_name, &reason, call.as_deref());
                                        self.emit(event);
                                        if let Some(row) = trace {
                                            self.trace.lock().unwrap().server(row);
                                        }
                                    }
                                }
                                super::smart::SmartAnswer::Rule(matched) => {
                                    conn.send(&allow(deny_reason)).await?;
                                    self.trace_auto_answer(&id, &format!("remembered_rule:{}", matched.id));
                                    self.emit(json!({"type":"auto_approved","requestId":id,"tool":tool_name,"source":"rule","ruleId":matched.id,"label":matched.label}));
                                }
                                super::smart::SmartAnswer::Card { hard_limits, remember } => {
                                    if let Some(rem) = remember {
                                        request["remember"] = rem;
                                    }
                                    if !hard_limits.is_empty() {
                                        request["hardLimits"] = json!(hard_limits);
                                    }
                                    let rule = request.get("rule").is_some().then(|| super::approval_rules::approval_rule_for(&tool_name, &request["input"])).flatten();
                                    pending.insert(id.clone(), PendingClaudeApproval {
                                        hook: true,
                                        tool: tool_name.clone(),
                                        input: request["input"].clone(),
                                        rule,
                                        hard_limits,
                                        limit_hook: false,
                                        call_id,
                                    });
                                    self.approval_with(request, is_extension_turn, false);
                                }
                            }
                        }
                    }
                }
                _=async {match retry_at{Some(at)=>tokio::time::sleep_until(at).await,None=>std::future::pending().await}}=>{
                    retry_at=None;
                    if std::mem::take(&mut strip_pending){
                        // The CLI is closed (and gone) before the file it appends to is rewritten: a rewrite under a
                        // live CLI drops what it writes meanwhile and breaks the parentUuid chain. A host's `cancel`
                        // only sends `query.close`, so the close is waited for here (ppm/79).
                        let _ = conn.cancel().await;
                        if host_options.is_some(){crate::claude_host::wait_for_close(&self.id).await;}
                        let mut last=None::<super::image_strip::Stripped>;
                        while strip_pass<super::image_strip::PASSES.len(){
                            let pass=&super::image_strip::PASSES[strip_pass];
                            strip_pass+=1;
                            self.emit(super::image_strip::status_event(pass));
                            let (cwd,id)=(self.cwd.to_string_lossy().into_owned(),self.id.clone());
                            let done=tokio::task::spawn_blocking(move||super::image_strip::strip_session_images(&cwd,&id,pass)).await.map_err(io::Error::other)?;
                            // A pass that removed nothing is not a retry. A refused rewrite says nothing about what the
                            // file holds, so it stops here rather than escalate to delete more than the evidence justifies.
                            let stop=done.removed>0||done.failed;
                            last=Some(done);
                            if stop{break;}
                        }
                        if !last.as_ref().is_some_and(|s|s.removed>0){
                            let reason=last.map(|s|s.reason).filter(|r|!r.is_empty()).unwrap_or_else(||"no images left to remove".to_owned());
                            let message=super::image_strip::nothing_removed_message(&reason);
                            self.last_error=Some(message.clone());self.emit(json!({"type":"error","message":message}));
                            self.record_provider_stop(&message,Some("error_during_execution")).await?;
                            if !answer.is_empty() || !tools.is_empty() {
                                let (id,user,recorded_turn,answer,tools)=(self.id.clone(),std::mem::take(&mut active_content),turn.clone(),std::mem::take(&mut answer),std::mem::take(&mut tools));
                                api::db(self.server.clone(),move|db|{super::recovery::record(db,&id,&recorded_turn,&user,&answer,&tools)?;Ok(())}).await.map_err(|e|io::Error::other(e.1))?;
                            }
                            if let Some(spy) = nested_spy.as_mut() {
                                for child in spy.stop_all() { self.emit(child); }
                            }
                            self.claude_done(json!({"type":"done","sessionId":self.id,"resultSubtype":"error_during_execution"}));return Ok(())
                        }
                    } else if let Some((path,mark))=attempt_mark.take().filter(|_|!progressed && !ended && !notification_turn && steered.is_empty()) {
                        // The refused attempt left its prompt (and the API's error record) in the transcript, and the
                        // prompt is about to be sent again: without this the model reads it once per refusing account
                        // (ppm/339). Rewound rather than forked: it needs no CLI flag, works on a chat's first turn
                        // (no earlier message to fork from) and leaves no dead branch for history views to show. The file
                        // is touched only once the CLI that appends to it was seen to exit (`rewind_after_exit`).
                        let cli_gone=conn.cancel_confirmed(&self.id).await;
                        let shown=path.display().to_string();
                        match rewind_after_exit(cli_gone,path,mark).await {
                            Ok(bytes)=>log_info!("chat","session={} refused attempt rewound from {shown} ({bytes} bytes) before the retry",self.id),
                            Err(e)=>log_warn!("chat","session={} refused attempt not rewound ({e}): transcript kept, the retry may repeat the prompt",self.id),
                        }
                    } else if steered.is_empty() {
                        drop(conn);
                    } else {
                        // Gone before the transcript is read for what it did with the messages that waited in it.
                        let _ = conn.cancel().await;
                        if host_options.is_some(){crate::claude_host::wait_for_close(&self.id).await;}
                    }
                    // Asked of the old CLI, which will never answer: PPM still holds what it had not begun.
                    for (id,cmd) in std::mem::take(&mut take_backs).into_values(){
                        steered.retain(|s|s.id!=id);
                        self.take_back_held(&cmd);
                    }
                    // PPM reads nothing from a refused CLI, which may have gone on to the messages behind the refused turn.
                    // One it answered is not sent twice, nor one it took and left unanswered: that one stands in the chat.
                    let (mut went_on,mut taken)=(false,Vec::new());
                    if !steered.is_empty(){
                        let (cwd,id,sent)=(self.cwd.to_string_lossy().into_owned(),self.id.clone(),steered.iter().map(|s|s.sent_as.clone()).collect::<Vec<_>>());
                        let gone=tokio::task::spawn_blocking(move||super::steered::gone(&cwd,&id,&sent)).await.map_err(io::Error::other)?;
                        went_on=gone.taken>0;
                        taken=steered.drain(..gone.taken).collect();
                        for next in taken.drain(..gone.answered){
                            log_warn!("chat","session={} the refused CLI had already answered a queued message: not sent again",self.id);
                            self.take_queued_id(&next.id);
                        }
                    }
                    // A mode changed while the CLI ran is the mode a CLI restarted for a retry starts in.
                    if let Some(moved)=super::claude_warm::with_permission_mode(&retry_args,mode){retry_args=moved;}
                    let mut args:Vec<&str>=retry_args.iter().map(String::as_str).collect();
                    if self.started && super::history::transcript_path(&self.cwd.to_string_lossy(),&self.id).is_ok_and(|p|p.is_file()){
                        if let Some(flag)=args.iter_mut().find(|arg|**arg=="--session-id"){*flag="--resume";}
                    }
                    let _ = gate_cancel.0.send(true);
                    let (next_cancel_tx, next_cancel_rx) = tokio::sync::watch::channel(false);
                    gate_cancel = GateCancelOnDrop(next_cancel_tx);
                    gate_cancel_rx = next_cancel_rx;
                    gate_gen = gate_gen.wrapping_add(1);
                    // The old CLI's calls never run nor answer: the heavy-job leases they took go with them.
                    self.server.memory_heavy_gate.release_session(&self.id, "CLI restarted");
                    // The first CLI's MCP config files were removed once it started: written again, at the same paths, for this one.
                    let mcp_reading=if host_options.is_none() {Some(mcp_files.for_start()?)} else {None};
                    conn=match &host_options{
                        Some(options)=>super::claude_spawn::open_turn_host(&self.server,&self.project,&self.id,&ai,restricted,login.token.as_deref(),
                            options,&hooks_init,Some(args.contains(&"--resume"))).await?,
                        None=>Connection::spawn_with_env(cli.as_ref(),&self.cwd,&login,&args,restricted,&claude_env)?,
                    };
                    warm_keep=None;
                    own_turn_print=None;
                    warm_window.respawned();
                    _spawn_guard = Some(self.server.spawn_tracker.track(conn.pid(), "claude", Some(self.id.clone())));
                    let init = conn.initialize_with(hooks_init.clone()).await?;
                    drop(mcp_reading);
                    self.preview.lock().unwrap().cli_models = init["models"].clone();
                    super::claude_models::remember(&self.server.home, &init["models"]);
                    conn.track_shell(crate::basic::file_changes::shell::ShellCapture::new(self.server.clone(), self.id.clone(), live_bypass.clone()));
                    {
                        let mut p=self.preview.lock().unwrap();
                        p.claude_control = Some(conn.controller());
                        // Started in the mode calls were decided in (`mode`, a lowering included): a restart that waited to
                        // put a mode in force is this one (ppm/295).
                        p.cli_started(mode);
                        if mode_switchable && p.restart_why.as_deref()==Some("permission_mode") {
                            p.binding_restart_pending=false;
                            p.restart_why=None;
                        }
                    }
                    // Whatever the old CLI was waiting on or about to do went with it.
                    self.held_cards.extend(pending.drain().map(|(id,_)|id));
                    grace=None;background_request=None;interrupted_for_queue=false;image_removed=None;
                    // What the old CLI was running when it went (TS 04e64dcd1, 1f1b0d8a2; ppm/237): PPM's own turn, a turn it
                    // opened by itself for a task notification (no message of PPM's waits for that one: sending PPM's last
                    // again would answer it a second time, hours late, and leave the notification unanswered), or none at
                    // all (a background agent's request refused after the turn had ended), when nothing is pushed. Read
                    // before `notification_turn` is reset below.
                    let mut retry=retry_prompt(progressed,notification_turn||self.preview.lock().unwrap().background_followup_active,ended);
                    if !taken.is_empty()||(went_on&&retry==RetryPrompt::Again){
                        // The old CLI got past the refused turn: its message stands in the chat with the ones taken.
                        retry=RetryPrompt::Nudge;
                    }else if retry==RetryPrompt::Nothing{
                        // No turn ran, so the first message waiting is the one to run. Left to open its turn when the new CLI
                        // begins it, that CLI's report of an orphaned task, which comes first, was taken for a turn of its own.
                        if let Some(next)=steered.pop_front(){retry=RetryPrompt::Again;taken.push(next);}
                    }
                    for next in taken{
                        last_client=next.client();
                        let super::steered::Steered{id:next_id,msg:next,frame,..}=next;
                        last_frame=frame;
                        self.take_queued_id(&next_id);
                        self.last_error=None;
                        self.queued_turn_started();
                        self.store_steered_mode(&next,mode_switchable).await?;
                        (is_extension_turn, turn_budget) = self.steered_turn_owner(&next);
                        turn_origin = crate::assistant::full_mode::TurnOrigin::of_message(&next);
                        self.preview.lock().unwrap().origin = Some(turn_origin);
                        turn=next_id;active_content=next["content"].as_str().unwrap_or("").to_owned();ended=false;
                        // Through the host the CLI announces what it is sent, which a nudge does not name.
                        if !host_turns||retry==RetryPrompt::Nudge{
                        crate::accounts::session_status::resumed(self.server.clone(),self.id.clone()).await;
                        self.emit(json!({"type":"turn_started","turnId":turn,"clientMessageId":next["clientMessageId"]}));
                        trace_turn_started=Some(json!({"type":"turn_started","turnId":uuid::Uuid::new_v4().to_string(),"clientMessageId":next["clientMessageId"]}));
                        }
                    }
                    // A nudged turn is carried on again, never answered with the message before it, if it is refused too.
                    if retry==RetryPrompt::Nudge{progressed=true;}
                    // The new CLI runs a real turn now (the prompt again, or the nudge to carry on), so an empty
                    // task-notification result it writes first is an orphan's, whatever turn the old CLI was in.
                    notification_turn=false;
                    answer_mark=answer.len();
                    // Once an assistant message is in the transcript, sending the prompt again would start the turn over, so the
                    // CLI is asked to carry on instead (`retry`, decided above).
                    if host_turns{super::prompt_turn_binder::forget(&self.id);if retry==RetryPrompt::Again{super::prompt_turn_binder::register(&self.id,&super::prompt_turn_binder::frame_text(&last_frame),Some(&last_client));}}
                    // The prompt sent again opens a new attempt, marked like the first; a nudge or nothing is not rewound.
                    attempt_mark=(retry==RetryPrompt::Again).then(||super::history::transcript_path(&self.cwd.to_string_lossy(),&self.id).ok()).flatten()
                        .and_then(|path|transcript_mark(&path).map(|mark|(path,mark)));
                    match retry{
                        RetryPrompt::Nudge=>conn.send(&json!({"type":"user","session_id":self.id,"parent_tool_use_id":null,"message":{"role":"user","content":crate::basic::turns::CONTINUE_NUDGE}})).await?,
                        RetryPrompt::Again=>conn.send(&retry_frame(&last_frame)).await?,
                        RetryPrompt::Nothing=>{}
                    }
                    // The messages still waiting in the old CLI died with it: a resumed CLI does not read its queue back. They
                    // wait in the new one, in order, and open their turns when it begins them. Under an id of their own: a
                    // CLI skips a message whose id its transcript already holds, and the old one may have begun it (ppm/56).
                    for next in &mut steered{
                        next.sent_as=uuid::Uuid::new_v4().to_string();
                        next.frame["uuid"]=json!(next.sent_as);
                        if host_turns{super::prompt_turn_binder::register(&self.id,&super::prompt_turn_binder::frame_text(&next.frame),Some(&next.client()));}
                        conn.send(&next.frame).await?;
                    }
                }
                _=async {match turn_budget {Some((deadline,_))=>tokio::time::sleep_until(deadline).await,None=>std::future::pending().await}}=>{
                    let ms=turn_budget.map_or(0,|(_,ms)|ms);
                    return Err(io::Error::other(format!("Headless turn cancelled: exceeded the {}s wall-clock budget",ms/1000)));
                }
                _=async {match grace {Some(deadline)=>tokio::time::sleep_until(deadline).await,None=>std::future::pending().await}}=>{
                    grace=None; background_request=None;
                    interrupted_for_queue=true;
                    conn.send(&json!({"type":"control_request","request_id":uuid::Uuid::new_v4().to_string(),"request":{"subtype":"interrupt"}})).await?;
                }
                input=async{if std::mem::take(&mut send_queued){Some(json!({"type":"queue_send_now"}))}else{rx.recv(false).await}}=>{let Some(v)=input else{
                    if let Some(spy) = nested_spy.as_mut() {
                        for child in spy.stop_all() { self.emit(child); }
                    }
                    return Ok(())
                };match v["type"].as_str(){
                    Some("cancel")=>{let _ = gate_cancel.0.send(true);self.pause_queue();
                        // TS `abortQuery`: the CLI is killed with its queue, so its pushes never open a turn.
                        if conn.through_host(){super::prompt_turn_binder::forget(&self.id);}
                        conn.cancel().await?;
                        {let mut trace=self.trace.lock().unwrap();trace.server(json!({"type":"turn_aborted","reason":"ws_cancel"}));trace.claude_stopped(&self.id);}
                        self.server.vault.broker.cancel_session(&self.id, "The call was cancelled before the user answered.");
                        self.cancel_db_changes();
                        let by = v["_cancelBy"].as_str().unwrap_or_else(|| if v["_fromUserSocket"] == true { "ws" } else { "user" });
                        self.cancel_origin=Some(by.to_owned());
                        // "Chat stopped" and the turn's end go out below (`stopped_idle`, `stopped_done`).
                        // The status route reads a stopped turn from here: the transcript does not say who stopped it.
                        {let id=self.id.clone();let _=api::db(self.server.clone(),move|db|{db.execute("INSERT OR REPLACE INTO chat_cancels VALUES (?,?)",rusqlite::params![id,jiff::Timestamp::now().as_millisecond()])?;Ok(())}).await;}
                        {let mut state=self.state.lock().unwrap();self.cards.lock().unwrap().clear_all(&mut state,&self.events,"cancelled",true);}
                        {let mut p=self.preview.lock().unwrap();p.warm=false;p.teardown_reason=Some("ws_cancel".into());}
                        if let Some(spy) = nested_spy.as_mut() {
                            for child in spy.stop_all() { self.emit(child); }
                        }
                        self.held_cards.clear();
                        // TS: the killed CLI's stream ends with a `done` that has no result only while the CLI has not
                        // finished a turn yet (`!yieldedDone`); otherwise it just ends.
                        if cli_turn_done || ended {self.stopped_idle();} else {self.stopped_done(last_assistant_uuid.take());}
                        return Ok(());}
                    // `release_warm_beside`: a pick changed while the answered turn still reads its background work, or
                    // while the CLI's own follow-up turn has not written yet. TS's `abortQuery` ends that stream and the
                    // work with it, the follow-up unanswered; the next message starts a new CLI.
                    Some("release_idle") if ended || self.preview.lock().unwrap().background_followup_active=>{
                        if conn.through_host(){super::prompt_turn_binder::forget(&self.id);}
                        // Not `ended`: the CLI is running the turn it opened for a task notification. That turn ends
                        // here as failed, with an error the chat shows and the trace keeps, so a tab opened later and
                        // the chat's listeners (its manager, Telegram) hear it; it used to vanish without a word (ppm/237).
                        let cut_turn=!ended;
                        if cut_turn{
                            let reason=v["reason"].as_str().unwrap_or("release_idle");
                            log_warn!("chat","session={} released subprocess ({reason}) mid-turn",self.id);
                            let message=released_mid_turn_message(reason);
                            self.last_error=Some(message.clone());
                            self.emit(json!({"type":"error","message":message}));
                            self.record_provider_stop(&message,None).await?;
                        }
                        conn.cancel().await?;
                        {
                            let mut p=self.preview.lock().unwrap();
                            p.running_tasks.clear();
                            p.background_followup_active=false;
                        }
                        if let Some(spy) = nested_spy.as_mut() {
                            for child in spy.stop_all() { self.emit(child); }
                        }
                        if cut_turn{
                            let session=self.preview.lock().unwrap().canonical.clone().unwrap_or_else(||self.id.clone());
                            self.claude_done(json!({"type":"done","sessionId":session,"resultSubtype":"error_during_execution"}));
                            // The CLI was answering a background task's end: PPM tells the chat what it cut (ppm/371).
                            if notification_turn {self.wake_for_task_ends("released", None);}
                        }
                        return Ok(());
                    }
                    Some("approval_response")=>{
                        let ack = self.take_ack(&v);
                        if rx.is_deleted() {
                            pending.clear();
                            let _ = send_ack(ack, ApprovalAck::Failed);
                            continue;
                        }
                        let (Some(id), Some(token)) = (v["requestId"].as_str(), v["_claimToken"].as_u64()) else {
                            let _ = send_ack(ack, ApprovalAck::Stale);
                            continue;
                        };
                        // Held across the provider write and its settling; dropped anywhere before the decision
                        // moved the request on (a failed write, or this future going away), it hands the request back.
                        let Some(_dispatch) = DispatchGuard::begin(&self.cards, id, token) else {
                            let _ = send_ack(ack, ApprovalAck::Failed);
                            continue;
                        };
                        let by = v["_answerBy"].as_str().map(str::to_owned)
                            .or_else(|| (v["_fromUserSocket"] == true).then(|| "ws".into()))
                            .or_else(|| is_extension_turn.then(|| "extension".into()));
                        let ack = match self.answer_held_card(id, v["approved"] == true, by.clone(), ack, &v).await {
                            Ok(()) => continue,
                            Err(ack) => ack,
                        };
                        if let Some(entry)=pending.remove(id){
                            let approved = v["approved"] == true;
                            // A question card is answered by question id (an older tab still sends Claude's own shape); no
                            // answer at all is a skip, and a skip shows no answers (`answerApprovalCore`).
                            let answers = if entry.tool == "AskUserQuestion" {
                                use crate::assistant::telegram::questions as q;
                                let qs = q::normalize_claude(&entry.input);
                                let by_id = match v.get("answersById").filter(|a| a.is_object() || a.is_array()) {
                                    Some(raw) => q::coerce_answers_by_id(&qs, raw),
                                    None => q::legacy_answers_to_by_id(&qs, v.get("answers").filter(|a| !a.is_null()).unwrap_or(&v["data"])),
                                };
                                (approved && !by_id.is_empty()).then(|| q::answers_by_text(&qs, &by_id, false))
                            } else {
                                v.get("answers").or_else(|| v.get("data")).filter(|a| !a.is_null()).cloned()
                            };
                            let choice = super::approval_rules::approval_choice_from(answers.as_ref().unwrap_or(&Value::Null));
                            let answer = if entry.hook {
                                if approved && entry.limit_hook {
                                    // `preToolUseDecision("allow")`: no reason.
                                    json!({"hookSpecificOutput":{"hookEventName":"PreToolUse","permissionDecision":"allow"}})
                                } else if approved {
                                    json!({"hookSpecificOutput":{"hookEventName":"PreToolUse","permissionDecision":"allow","permissionDecisionReason":"User decision"}})
                                } else {
                                    let reason = match &choice.message {
                                        Some(m) if !entry.limit_hook => format!("User denied tool execution and said what to do instead: {m}"),
                                        _ => "User denied tool execution".into(),
                                    };
                                    json!({"hookSpecificOutput":{"hookEventName":"PreToolUse","permissionDecision":"deny","permissionDecisionReason":reason}})
                                }
                            } else if entry.tool == "AskUserQuestion" {
                                if approved && answers.is_some() {
                                    let mut updated_input = entry.input.clone();
                                    if let (Some(obj), Some(ans)) = (updated_input.as_object_mut(), answers.as_ref()) {
                                        obj.insert("answers".into(), ans.clone());
                                    }
                                    json!({"behavior":"allow","updatedInput":updated_input})
                                } else {
                                    json!({"behavior":"deny","message":"User skipped the question"})
                                }
                            } else if approved {
                                json!({"behavior":"allow","updatedInput":entry.input})
                            } else {
                                json!({"behavior":"deny","message":"Denied by user"})
                            };
                            let save_rule = (approved && v["_fromUserSocket"] == true && v["_recordRemember"] == true)
                                .then(|| entry.rule.clone())
                                .flatten();
                            let remember = (v["_recordRemember"] != false
                                && !restricted
                                && turn_origin != crate::assistant::full_mode::TurnOrigin::Internal
                                && entry.tool != "AskUserQuestion")
                                .then(|| {
                                    // Remembered only as a waiver of exactly the limits the card showed,
                                    // else the fixed rules' own (`rememberRequest`).
                                    let hard_limits = if entry.hard_limits.is_empty() {
                                        let smart = super::smart::smart_decision_for(&self.server, &smart_chat, &entry.tool, &entry.input);
                                        super::smart::asked_limits(smart.as_ref())
                                    } else {
                                        entry.hard_limits.clone()
                                    };
                                    RememberAnswer::new(
                                        &entry.tool,
                                        &entry.input,
                                        &cwd_str,
                                        &self.project,
                                        approved,
                                        v["_allowRemember"] == true,
                                        by.as_deref().unwrap_or("extension"),
                                    )
                                    .with_hard_limits(super::smart::categories(&hard_limits))
                                });
                            let decision = ClaudeApprovalDecision {
                                id: id.to_owned(),
                                approved,
                                answer,
                                by,
                                answers,
                                choice,
                                save_rule,
                                remember,
                                dispatch: _dispatch,
                                ack,
                                cmd: v,
                            };
                            if entry.hook && approved && crate::memory_guard::heavy_gate::is_shell_tool(&entry.tool) {
                                if let Some(cmd_str) = crate::memory_guard::heavy_queue::shell_request(&entry.input, entry.call_id.as_deref(), &self.cwd, None, &self.id, &self.project, "claude")
                                {
                                    let srv = self.server.clone();
                                    let tx = gate_tx.clone();
                                    let cancel = gate_cancel_rx.clone();
                                    let req_gen = gate_gen;
                                    tokio::spawn(async move {
                                        let deny_reason = srv.memory_heavy_gate.check(&srv, cmd_str, cancel).await;
                                        let _ = tx.send((req_gen, GateComplete::UserApproved {
                                            entry,
                                            decision,
                                            deny_reason,
                                        }));
                                    });
                                    continue;
                                }
                            }
                            let req_id = decision.id.clone();
                            if let Err(e) = self.send_claude_approval_decision(&conn, &cwd_str, decision).await {
                                pending.insert(req_id, entry);
                                return Err(e);
                            }
                        } else {
                            self.finish_provider_card(id, Some(ResolvedCard::ended(false, "request_ended", true)));
                            let _ = send_ack(ack, ApprovalAck::Stale);
                        }
                    }
                    Some("message"|"queue_send_now")=>{
                        use crate::assistant::full_mode::{MessagePriority, TurnOrigin};
                        if v["type"]=="queue_send_now"{self.resume_queue();}
                        let prio = if v["type"] == "message" { MessagePriority::of_message(&v) } else { Some(MessagePriority::Now) };
                        if v["type"]=="message" {
                            if !self.accept_queued(&v).await? {continue;}
                            let supersede = v["_supersedeApproval"] == true;
                            if TurnOrigin::of_message(&v).is_user() || supersede {
                                self.release_held_cards();
                            }
                            if supersede {
                                self.cancel_ppm_approvals(PPM_APPROVAL_SUPERSEDED);
                                // FORCED-DECLINE: Claude's superseded cards.
                                let declines = pending.drain().map(|(id, entry)| {
                                    let answer = if entry.hook {
                                        json!({"hookSpecificOutput":{"hookEventName":"PreToolUse","permissionDecision":"deny","permissionDecisionReason":SUPERSEDED_PROVIDER_REASON}})
                                    } else {
                                        json!({"behavior":"deny","message":SUPERSEDED_PROVIDER_REASON})
                                    };
                                    let frame = json!({"type":"control_response","response":{"subtype":"success","request_id":id,"response":answer}});
                                    (id, frame)
                                }).collect::<Vec<_>>();
                                decline_owned(declines, |frame| conn.send_owned(&frame), Some(&self.trace), &self.live_card(), "superseded_by_message", OnFailure::Stop).await?;
                                let mut state = self.state.lock().unwrap();
                                self.cards.lock().unwrap().clear_all(&mut state, &self.events, "superseded_by_message", true);
                            }
                            let requested=v.get("permissionMode").map(|v|v.as_str().unwrap_or(""))
                                .unwrap_or(mode);
                            if !matches!(requested,"default"|"acceptEdits"|"plan"|"bypassPermissions"){
                                self.emit(json!({"type":"error","message":"Invalid permission mode"}));
                                continue;
                            }
                            // A person's message from a PPM tab goes into the CLI at once, which reads it at the turn's next
                            // step, even behind a card (TS `enqueueMessage`: Claude queues it natively). Others wait as before.
                            let typed = v["_fromUserSocket"] == true && prio.is_none();
                            self.enqueue(v);
                            if retry_at.is_some() || (!typed && !pending.is_empty()) || (!ended && !typed && !matches!(prio, Some(MessagePriority::Now | MessagePriority::Next))) {continue;}
                        }
                        let expedite = self.queue_ready() && !ended && prio == Some(MessagePriority::Now);
                        // A CLI on an account now at its usage cap takes nothing more: a queued message waits for a turn
                        // of its own, which `session_login` starts on another account.
                        let capped_cli = self.unsteered(&steered).is_some()
                            && self.account_capped(account.as_ref().map(|(id,_)|id.as_str()),fable_turn).await.is_some();
                        // By id, not by position: after Send now, entries a Stop paused stand ahead of ones already pushed.
                        while let Some(at)=self.unsteered(&steered){
                            let Some(steer_id)=self.queue[at].1["id"].as_str().map(str::to_owned) else {break};
                            let candidate = &self.queue[at].0;
                            // A `later` message waits for the running turn to end, never for its background tasks.
                            if !ended && MessagePriority::of_message(candidate) == Some(MessagePriority::Later) { break; }
                            // A native push inherits this CLI's permission mode. Start a fresh
                            // turn for a mode change instead of running it with the old grant. Compared as the CLI would
                            // run it (`cli_permission_mode`): an Assistant's or a tool-policy chat's CLI is never in the
                            // chat's own mode, and a typed message must still join it.
                            let requested=candidate["permissionMode"].as_str().unwrap_or(mode);
                            // While a turn runs, nothing joins it across owners (TS: behind a running turn that is not the
                            // extension's own, its message waits). Once the turn is over the CLI is idle and the message opens a
                            // turn of its own, unless it asks for other picks than the CLI was started with.
                            let owners_differ = is_extension_turn || candidate["_extension"].is_string();
                            // Other picks than the chat's were let in only with nothing left in this CLI: it goes first.
                            let own_picks = candidate["_picksDiffer"] == true;
                            if cli_permission_mode(restricted,policy_bound,requested)!=mode || capped_cli || (!ended && owners_differ) || (ended && own_picks) {break;}
                            let next=candidate.clone();
                            self.trace_message(&next);
                            let steer_ctx = self.prepare_shared_context(&next, design, ext_bound, self.live_ppm_servers()).await;
                            let mut content = json!(super::shared_context::with_shared_context(
                                next["content"].as_str().unwrap_or(""),
                                steer_ctx.as_deref(),
                            ));
                            content = claude_user_content(content, &next["images"]);
                            let frame=json!({"type":"user","uuid":steer_id,"session_id":self.id,"parent_tool_use_id":null,"message":{"role":"user","content":content},"priority":"next"});
                            let pushed=super::steered::Steered{sent_as:steer_id.clone(),id:steer_id,msg:next,frame};
                            // A steered message follows the prompt in the transcript: a retry no longer rewinds it.
                            attempt_mark=None;
                            // A refused CLI takes nothing more; the one that replaces it is sent this with the rest.
                            if retry_at.is_none(){
                                if host_turns{super::prompt_turn_binder::register(&self.id,&super::prompt_turn_binder::frame_text(&pushed.frame),Some(&pushed.client()));}
                                conn.send(&pushed.frame).await?;
                            }
                            steered.push_back(pushed);
                        }
                        if retry_at.is_some(){continue;}
                        if expedite && steered.is_empty() {
                            // Switching grants needs a new process. Interrupt before opening it
                            // so the old CLI cannot execute the follow-up under its grant.
                            if !interrupted_for_queue {
                                interrupted_for_queue=true;
                                conn.send(&json!({"type":"control_request","request_id":uuid::Uuid::new_v4().to_string(),"request":{"subtype":"interrupt"}})).await?;
                            }
                        } else if expedite && background_request.is_none() {
                            let id=uuid::Uuid::new_v4().to_string();
                            conn.send(&json!({"type":"control_request","request_id":id,"request":{"subtype":"background_tasks"}})).await?;
                            background_request=Some(id);
                            grace=Some(tokio::time::Instant::now()+std::time::Duration::from_millis(1500));
                        }
                    },
                    Some("queue_take_back")=>{
                        // TS `takeBackQueued`: an entry pushed into the CLI comes back only if the CLI cancels it
                        // (`cancelAsyncMessage`), i.e. it has not started reading it; one PPM holds comes back at once.
                        let id=v["id"].as_str().unwrap_or("").to_owned();
                        // Nor is a refused CLI asked: the message will not be in the one that replaces it.
                        let sent_as=steered.iter().find(|s|s.id==id).map(|s|s.sent_as.clone());
                        if let Some(reply)=self.edit_refused(&v) {
                            self.reply_take_back(&v,reply);
                        } else if let Some(sent_as)=sent_as.filter(|_|retry_at.is_none()) {
                            let request_id=uuid::Uuid::new_v4().to_string();
                            conn.send(&json!({"type":"control_request","request_id":request_id,"request":{"subtype":"cancel_async_message","message_uuid":sent_as}})).await?;
                            take_backs.insert(request_id,(id,v));
                        } else {
                            steered.retain(|s|s.id!=id);
                            self.take_back_held(&v);
                        }
                    },
                    // Editing a message the CLI holds asks for it back first, as Edit's take-back does; one PPM holds is
                    // marked at once.
                    Some("queue_edit_start")=>{
                        let id=v["id"].as_str().unwrap_or("").to_owned();
                        let mine=self.queue.iter().any(|(_,e)|e["id"]==id.as_str() && e["from"]==super::queue_sender::USER);
                        let sent_as=steered.iter().find(|s|s.id==id).map(|s|s.sent_as.clone()).filter(|_|retry_at.is_none());
                        if let Some(sent_as)=sent_as.filter(|_|mine) {
                            let request_id=uuid::Uuid::new_v4().to_string();
                            conn.send(&json!({"type":"control_request","request_id":request_id,"request":{"subtype":"cancel_async_message","message_uuid":sent_as}})).await?;
                            take_backs.insert(request_id,(id,v));
                        } else {
                            self.queue_edit(&v);
                        }
                    },
                    Some("queue_edit_cancel"|"queue_edit_release")=>{self.queue_edit(&v);},_=>{}
                }},
                frame=conn.receive(),if retry_at.is_none()=>{let f=match frame{
                    Ok(f)=>f,
                    // PPM ended the SDK host itself while the answered turn only waited on its background work: nothing
                    // failed and nothing was being said, so the turn ends here without a red line.
                    Err(_) if ends_without_error(conn.ended_on_purpose()||test_host_ends_on_purpose(&self.cwd),ended,self.preview.lock().unwrap().background_followup_active)=>{
                        {
                            let mut p=self.preview.lock().unwrap();
                            p.warm=false;
                            p.teardown_reason=Some("host_ended".into());
                            p.trace_run_ended=true;
                            p.running_tasks.clear();
                            p.background_followup_active=false;
                        }
                        if let Some(spy) = nested_spy.as_mut() {
                            for child in spy.stop_all() { self.emit(child); }
                        }
                        // The turn the CLI opened for a task's end had started showing, so the chat reads working: it
                        // ends here, as a Stop ends it, or the chat would stay working with nothing running and every
                        // wake, schedule and waiting message would wait on it.
                        if !ended && self.state.lock().unwrap()["phase"]!="idle" {self.stopped_done(last_assistant_uuid.take());}
                        return Ok(());
                    }
                    Err(e)=>return Err(e),
                };
                    if !matches!(f["type"].as_str(),Some("control_request"|"control_response")){self.trace.lock().unwrap().heard();}
                    // The turn the CLI opened for a task's end shows the chat working from its first block, not from the
                    // notification: a CLI that never opens it leaves the chat idle.
                    if notification_turn && matches!(f["type"].as_str(),Some("stream_event"|"assistant")) && f["parent_tool_use_id"].as_str().is_none_or(str::is_empty) {
                        self.queued_turn_started();
                    }
                    // The turn's first frame ends `connecting`: any system frame (init, a hook, a status) moves it to
                    // `thinking` while a turn is in flight (TS: a system event promotes it only off `idle`, so a CLI's
                    // between-turns chatter never strands the chat non-idle); the first content frame does as well.
                    if connecting.is_some()
                        && matches!(f["type"].as_str(),Some("system"|"assistant"|"stream_event"|"user"|"result"))
                        && f["parent_tool_use_id"].as_str().is_none_or(str::is_empty)
                    {
                        connecting=None;
                        if self.state.lock().unwrap()["phase"]!="idle"{self.emit(json!({"type":"phase_changed","phase":"thinking"}));}
                    }
                    // A turn with no PPM account (the CLI's own sign-in, a key) still waits out a rate limit or a server
                    // error 15/30/60 s, as TS does whatever the account; there is just no account to switch to or mark.
                    // A long-context refusal goes again without 1M whatever the login, so it is handled with none too.
                    let unaccounted_wait=account.is_none() && f["type"]=="assistant"
                        && matches!(crate::accounts::retry::classify(&f),Some(crate::accounts::retry::Failure::Transient|crate::accounts::retry::Failure::Overloaded|crate::accounts::retry::Failure::LongContext));
                    if let Some(id)=account.clone().map(|(id,_)|id).or_else(||unaccounted_wait.then(String::new)){
                        {
                            use crate::accounts::retry::{self,Failure};
                            // Another account takes the turn at once: the same message is sent again on it.
                            macro_rules! switch_to {($exclude:expr,$reason:expr)=>{
                                if !retry::can_switch(max_account_retries,account_switches) { false }
                                else if let Some((next,token,event))=retry::switch(self.server.clone(),self.id.clone(),$exclude,id.clone(),$reason,fable_turn).await.map_err(|e|io::Error::other(e.1))?{
                                    account_switches+=1;
                                    login.token=Some(token.clone());account=Some((next,token));
                                    self.emit(event);retry_at=Some(tokio::time::Instant::now());true
                                }else{false}
                            }}
                            if let Some(failure)=retry::classify(&f){ 'rejection: {
                                let mut message=match failure{
                                    Failure::Auth=>{
                                        // First the account's own token is renewed; then the turn moves to another account.
                                        if auth_retries==0{
                                            if let Ok((token,event))=retry::renew(self.server.clone(),id.clone(),login.token.as_deref().unwrap_or("")).await{
                                                auth_retries=1;login.token=Some(token.clone());account=Some((id.clone(),token));
                                                self.emit(event);retry_at=Some(tokio::time::Instant::now());continue 'frames;
                                            }
                                        }
                                        if auth_retries<2{
                                            retry::auth_failed(self.server.clone(),id.clone()).await.map_err(|e|io::Error::other(e.1))?;
                                            if switch_to!(Vec::new(),"Switching account"){auth_retries+=1;continue 'frames;}
                                        }
                                        if f["type"]=="result" {break 'rejection;}
                                        "API authentication failed. Check your account credentials in Settings → Accounts.".to_owned()
                                    }
                                    Failure::Limit(ref text,at)=>{
                                        retry::park(self.server.clone(),id.clone(),at,retry::hold_reason(&f)).await.map_err(|e|io::Error::other(e.1))?;
                                        if !usage_limited.contains(&id){usage_limited.push(id.clone());}
                                        if switch_to!(usage_limited.clone(),"Usage limit reached — switching account"){continue 'frames;}
                                        format!("All accounts have hit their usage limit. Resets {text}. Add another account in Settings → Accounts or wait for the reset.")
                                    }
                                    Failure::LongContext=>{
                                        // The account has no long-context access: no cooldown and no switch (another account
                                        // of the pool would most likely refuse it the same way). It is kept off 1M for a
                                        // while, and this turn goes again once, on the same account, without 1M.
                                        retry::mark_no_long_context(&id);
                                        // Once only (`take`), and only for a turn that asked for 1M. The CLI started
                                        // again is parked under its real 200K fingerprint: the account's next turn (held
                                        // off 1M) takes it, a turn that should get 1M starts its own.
                                        if let Some((args,env,print))=fallback.take(){
                                            retry_args=args;
                                            claude_env=env;
                                            warm_print=print;
                                            if let Some(options)=host_options.as_mut(){super::claude_spawn::host_options_without_1m(options);}
                                            let lookup=id.clone();
                                            let label=if lookup.is_empty(){"the same account".to_owned()}else{
                                                api::db(self.server.clone(),move|db|Ok(crate::accounts::store::account(db,"claude",&lookup)?
                                                    .and_then(|a|a["label"].as_str().or(a["email"].as_str()).map(str::to_owned)))).await.ok().flatten()
                                                    .unwrap_or_else(||"the same account".to_owned())
                                            };
                                            log_info!("accounts","session={} account {id:?} has no long-context access: the turn goes again without 1M",self.id);
                                            let mut event=json!({"type":"account_retry","reason":retry::LONG_CONTEXT_FALLBACK,"accountLabel":label});
                                            if !id.is_empty(){event["accountId"]=json!(id);}
                                            self.emit(event);
                                            retry_at=Some(tokio::time::Instant::now());continue 'frames;
                                        }
                                        retry::LONG_CONTEXT_REFUSED.to_owned()
                                    }
                                    Failure::Transient|Failure::Overloaded=>{
                                        // A server error is Anthropic's, not the account's: it waits on the same account.
                                        if matches!(failure,Failure::Transient) && account.is_some() {
                                            retry::rate_limited(self.server.clone(),id.clone()).await.map_err(|e|io::Error::other(e.1))?;
                                            if !rate_limited.contains(&id){rate_limited.push(id.clone());}
                                            if switch_to!(rate_limited.clone(),"Rate limited — switching account"){continue 'frames;}
                                        }
                                        // Waiting only helps a lone account: with several, every one has now said no.
                                        if matches!(failure,Failure::Overloaded) || rate_limited.len()<=1 {
                                            if let Some(delay)=[15,30,60].get(retries){
                                                retries+=1;self.emit(json!({"type":"status_update","phase":"retrying","message":format!("Đang thử lại ({retries}/3)...")}));
                                                retry_at=Some(tokio::time::Instant::now()+std::time::Duration::from_secs(*delay));
                                                // Left running, it would go on to the messages behind this turn unread.
                                                if !steered.is_empty(){conn.stop();grace=None;}
                                                continue 'frames;
                                            }
                                        }
                                        if matches!(failure,Failure::Overloaded){"Anthropic API server error. Retried 3 times without success."}
                                        else{"All accounts are rate limited right now. Add another account in Settings → Accounts, or wait for the limit to reset."}.to_owned()
                                    }
                                };
                                if !matches!(failure,Failure::Overloaded|Failure::LongContext) && !retry::can_switch(max_account_retries,account_switches) {
                                    message=format!("Stopped after {account_switches} account switches, the configured retry limit. Change Max Retry in Settings → Accounts or choose an account for the next message.");
                                }
                                self.last_error=Some(message.clone());self.emit(json!({"type":"error","message":message}));
                                if matches!(failure, Failure::Overloaded) && f["type"]=="assistant" { turn_ended_in_error=true; continue 'frames; }
                                let mut done=json!({"type":"done","sessionId":self.id});
                                if !(matches!(failure,Failure::Transient) && f["type"]=="result") {done["resultSubtype"]=json!("error_during_execution");}
                                self.record_provider_stop(&message,done["resultSubtype"].as_str()).await?;
                                // A turn refused after it showed output still keeps that output, as an ended turn does.
                                if !answer.is_empty() || !tools.is_empty() {
                                    let (id,user,recorded_turn,answer,tools)=(self.id.clone(),std::mem::take(&mut active_content),turn.clone(),std::mem::take(&mut answer),std::mem::take(&mut tools));
                                    api::db(self.server.clone(),move|db|{super::recovery::record(db,&id,&recorded_turn,&user,&answer,&tools)?;Ok(())}).await.map_err(|e|io::Error::other(e.1))?;
                                }
                                if let Some(spy) = nested_spy.as_mut() {
                                    for child in spy.stop_all() { self.emit(child); }
                                }
                                self.claude_done(done);return Ok(()) }
                            }
                        }
                    }
                    // A block the CLI never finished (its own retry, a replaced CLI) is closed as thinking before the next
                    // one streams, so that a sentence's marker cannot take it along.
                    if thinking_open && f["type"]=="stream_event" && f["parent_tool_use_id"].as_str().is_none_or(str::is_empty)
                        && matches!(f["event"]["type"].as_str(),Some("message_start"|"content_block_start"))
                    {
                        thinking_open=false;
                        self.emit(crate::basic::thinking_block::plain_end());
                    }
                    match f["type"].as_str(){
                    Some("control_response") if background_request.is_some() && f["response"]["request_id"].as_str()==background_request.as_deref()=>{
                        if f["response"]["subtype"]!="success" || f["response"]["response"]["backgrounded"]==false {grace=Some(tokio::time::Instant::now());}
                    }
                    Some("control_response") if f["response"]["request_id"].as_str().is_some_and(|r|take_backs.contains_key(r))=>{
                        let (id,cmd)=take_backs.remove(f["response"]["request_id"].as_str().unwrap()).unwrap();
                        let cancelled=f["response"]["subtype"]=="success" && f["response"]["response"]["cancelled"]==true;
                        let at=steered.iter().position(|s|s.id==id);
                        match (cancelled,at,self.queue.iter().position(|(_,e)|e["id"]==id.as_str())) {
                            (true,Some(at),Some(queued))=>{
                                steered.remove(at);
                                let reply=if cmd["type"]=="queue_edit_start" {self.mark_editing(queued,&cmd)} else {self.remove_queued(queued,&cmd)};
                                self.reply_take_back(&cmd,reply);
                            }
                            _ if cmd["type"]=="queue_edit_start"=>self.reply_take_back(&cmd,json!({"type":"queue_edit_started","id":id,"error":ALREADY_READING})),
                            _=>self.reply_take_back(&cmd,take_back_refused(&id)),
                        }
                    }
                    Some("command_lifecycle") if f["state"]=="started"=>{
                        // Another session's message: read into the running turn, or about to open one. Whatever the turn was,
                        // it is not only the user's from here on. The CLI's word is all there is to go by: one that does not
                        // announce a message it reads mid-turn cannot be told from one that read none.
                        if f["command_uuid"].as_str().is_some_and(|id|!conn.wrote(id)) {self.turn_without_user(&mut turn_origin);}
                        if steered.front().is_some_and(|s|f["command_uuid"]==s.sent_as){
                            grace=None;background_request=None;
                            if !interrupted_for_queue || ended {
                                let begun=steered.pop_front().unwrap();
                                last_client=begun.client();
                                let super::steered::Steered{id,msg,frame,..}=begun;
                                last_frame=frame;
                                self.take_queued_id(&id);
                                if ended {self.last_error=None;}
                                self.queued_turn_started();
                                self.store_steered_mode(&msg,mode_switchable).await?;
                                (is_extension_turn, turn_budget) = self.steered_turn_owner(&msg);
                                turn_origin = crate::assistant::full_mode::TurnOrigin::of_message(&msg);
                                self.preview.lock().unwrap().origin = Some(turn_origin);
                                turn=id; active_content=msg["content"].as_str().unwrap_or("").to_owned();ended=false;notification_turn=false;image_removed=None;
                                if !host_turns{
                                crate::accounts::session_status::resumed(self.server.clone(),self.id.clone()).await;
        self.emit(json!({"type":"turn_started","turnId":turn,"clientMessageId":msg["clientMessageId"]}));
                                self.trace.lock().unwrap().observe(&json!({"type":"turn_started","turnId":uuid::Uuid::new_v4().to_string(),"clientMessageId":msg["clientMessageId"]}));
                                }
                            }
                        }
                    }
                    Some("system") if matches!(f["subtype"].as_str(),Some("task_started"|"task_updated"|"task_notification"))=>{
                        let subtype = f["subtype"].as_str().unwrap_or("");
                        let task_id = f["task_id"].as_str();
                        let status = task_status(&f);
                        let terminal = is_terminal_task_status(status);
                        // As the reference's provider yields it: the restart news reads from these rows which chats had
                        // background work running (`assistant::restart_scan`). The browser is told by other events.
                        self.trace.lock().unwrap().observe(&json!({"type":"system","subtype":subtype,"taskId":f["task_id"],
                            "taskToolUseId":f["tool_use_id"],"taskStatus":status,"outputFile":f["output_file"]}));
                        note_task_event(&mut live_tasks, subtype, task_id, status);
                        if let Some(id)=task_id.filter(|_|subtype=="task_started") {
                            let (theirs,not_theirs)=if turn_origin.is_user() {(&mut users_tasks,&mut others_tasks)} else {(&mut others_tasks,&mut users_tasks)};
                            theirs.insert(id.to_owned());
                            not_theirs.remove(id);
                        }
                        if terminal {
                            owed=true;
                            owed_to_others|=!task_id.is_some_and(|id|users_tasks.contains(id));
                            // Its result is read into the turn that runs, as a message is.
                            if !ended && task_id.is_some_and(|id|others_tasks.contains(id)) {self.turn_without_user(&mut turn_origin);}
                        }
                        let task_ended = {
                            let mut p = self.preview.lock().unwrap();
                            let changed = note_task_event(&mut p.running_tasks, subtype, task_id, status);
                            if subtype == "task_notification" && terminal && ended {
                                p.background_followup_active = true;
                            }
                            changed && terminal
                        };
                        // TS: a task's end marks its shell stopped and ends its spy, and one the discovery missed is registered
                        // from the event's output file; the bar is sent on every event that names a task.
                        if let Some(task_id)=task_id.filter(|t|!t.is_empty()) {
                            {
                                let mut p=self.preview.lock().unwrap();
                                let output_file=f["output_file"].as_str().unwrap_or("");
                                if p.shells.get(task_id).is_none() && !output_file.is_empty() {
                                    let tool_use_id=f["tool_use_id"].as_str().unwrap_or("");
                                    p.shells.register(super::background_shells::NewShell{shell_id:task_id,command:"",output_path:output_file,tool_use_id},jiff::Timestamp::now().as_millisecond());
                                }
                                if terminal && p.shells.set_status(task_id,"stopped") {
                                    // TS: the shell's spy ends with its task.
                                    if let Some(tool_use)=p.shells.get(task_id).map(|s|s.tool_use_id.clone()) { p.bash_spies.stop(&tool_use); }
                                }
                                // Kept for PPM's own note, should this CLI not get to answer the end itself (ppm/371).
                                if subtype == "task_notification" && terminal {
                                    note_task_end(&mut p,&f);
                                }
                            }
                            send_shells(&self.preview,&self.events,&self.id);
                        }
                        // Its notification goes to the CLI, which should open a turn to answer it: one that never comes is told to the chat's manager.
                        if task_ended {
                            let (sid,command)={let p=self.preview.lock().unwrap();(p.canonical.clone().unwrap_or_else(||self.id.clone()),task_id.and_then(|t|p.shells.get(t)).map(|s|s.command.clone()))};
                            crate::tasks::child_alerts::background_task_ended(sid,task_id.unwrap_or(""),command.as_deref(),status.unwrap_or(""));
                        }
                        if subtype == "task_notification" && terminal {
                            if let Some(access)=&design_access{access.schedule_snapshot(&self.server,&self.cwd);}
                            if let Some(uid)=f["tool_use_id"].as_str().filter(|s|!s.is_empty()){
                                self.server.memory_heavy_gate.task_ended(&self.id, uid);
                                if let Some(spy)=nested_spy.as_mut(){
                                    for child in spy.stop_card(uid){self.emit(child);}
                                }
                                self.emit(json!({"type":"subagent_status","toolUseId":uid,"status":status}));
                            }
                            if ended {
                                // The CLI is about to answer this notification in a turn of its own, on the account it was
                                // started with. That turn cannot move to another account, so on an account now at its
                                // usage cap this CLI is closed before it spends and the chat goes on with another account
                                // (`move_capped_own_turn`), or is stopped when none can take it.
                                if let Some((label,block))=self.account_capped(account.as_ref().map(|(id,_)|id.as_str()),fable_turn).await {
                                    self.stop_capped_own_turn(conn,&label,&block,fable_turn,nested_spy.as_mut()).await?;
                                    return Ok(());
                                }
                                if owed_to_others {self.turn_without_user(&mut turn_origin);}
                                followup_ids=self.preview.lock().unwrap().task_ends.iter().map(|e|e.task_id.clone()).collect();
                                (turn,before_own_turn)=self.open_cli_turn(); ended=false; notification_turn=true;
                            }
                        }
                    }
                    // Every live background task, replacing the last list (a level, not an edge): the footer's Tasks tab.
                    Some("system") if f["subtype"]=="background_tasks_changed"=>{
                        let tasks=super::live_tasks::live_tasks_from(&f["tasks"]);
                        self.preview.lock().unwrap().live_tasks=tasks.clone();
                        let _=self.events.send(super::live_tasks::frame(&self.id,&tasks));
                    }
                    Some("system") if f["subtype"]=="status" && f["status"]=="compacting"=>{
                        self.emit(json!({"type":"system","subtype":"compacting"}));
                    }
                    Some("system") if f["subtype"]=="compact_boundary"=>{
                        call_facts.compacted(jiff::Timestamp::now().as_millisecond());
                        self.emit(json!({"type":"system","subtype":"compact_done"}));
                    }
                    Some("system") if f["subtype"]=="init"=>{
                        // An `init` with no turn running and nothing of PPM's on its way in is a turn the CLI opens by
                        // itself. A Monitor's event opens one with no `task_notification` before it: taken for no turn at
                        // all, a 401 in it restarted the CLI with nothing to go on with, and the chat stood still (ppm/200).
                        if ended && steered.is_empty() {
                            // Behind a task of the user's own it goes on with the user's work; with nothing to explain it, or
                            // somebody else's task, it does not.
                            if !owed || owed_to_others {self.turn_without_user(&mut turn_origin);}
                            (turn,before_own_turn)=self.open_cli_turn(); ended=false; notification_turn=true;
                        }
                        let needs_auth:Vec<_>=f["mcp_servers"].as_array().into_iter().flatten()
                            .filter(|entry|entry["status"]=="needs-auth")
                            .filter_map(|entry|entry["name"].as_str()).collect();
                        // TS runs internal turns (group, schedule, proxy) outside `activeSessions`: their `init` is no chat's list.
                        if self.preview.lock().unwrap().origin!=Some(crate::assistant::full_mode::TurnOrigin::Internal){
                            self.state.lock().unwrap()["mcpNeedsAuth"]=json!(needs_auth);
                        }
                        self.emit(json!({"type":"mcp_status","needsAuth":needs_auth}));
                        if let Some(servers)=f["mcp_servers"].as_array(){
                            // Only what the calls see: no notice at init for a server that lost its sign-in (TS dropped
                            // `serversThatLostSignIn`); a notice comes when the chat calls one of its tools and is refused.
                            let mut connected:Vec<String>=Vec::new();
                            for name in servers.iter().filter(|e|e["status"]=="connected").filter_map(|e|e["name"].as_str()).filter(|n|!n.is_empty()){
                                if !connected.iter().any(|c|c==name){connected.push(name.to_owned());}
                            }
                            let mut preview=self.preview.lock().unwrap();
                            preview.mcp_calls.needs_auth=needs_auth.iter().map(|n|n.to_string()).collect();
                            preview.mcp_calls.connected=connected;
                        }
                        {
                            // The reference's SDK answers the CLI's prompt hook as soon as it reads it, ahead of the
                            // `init` message still queued for the stream's reader: the turn's id is written first.
                            let mut trace=self.trace.lock().unwrap();
                            if let Some(started)=trace_turn_started.take(){
                                // TS `waitForTurnBinding` resolves here: the CLI's prompt hook names the turn.
                                if let Some(client)=started["clientMessageId"].as_str(){super::turn_bindings::bound(client);}
                                trace.observe(&started);
                            }
                            let mut init=json!({"type":"system","subtype":"init"});
                            if f["mcp_servers"].is_array(){init["mcpServers"]=f["mcp_servers"].clone();}
                            trace.observe(&init);
                        }
                        {
                            // Working in one of the project's worktrees: record it (the transcript now lives under the worktree's
                            // folder) and tell the chat which branch it is on. TS records for any run and says so to the chat's own.
                            let project=self.cwd.to_string_lossy().into_owned();
                            if let Some(wt)=super::session_worktree::of_cwd(&project,f["cwd"].as_str()){
                                let (id,recorded,at)=(self.id.clone(),wt.clone(),project.clone());
                                let first=api::db(self.server.clone(),move|db|{
                                    if super::session_worktree::get(db,&id)?.is_some(){return Ok(false)}
                                    super::session_worktree::record(db,&id,&at,&recorded)?;
                                    Ok(true)
                                }).await.unwrap_or(false);
                                if first{
                                    tokio::spawn({let project=project.clone();async move{super::session_worktree::exclude_from_git(&project).await}});
                                    log_info!("chat", "session={} runs in worktree {} ({})",self.id,wt["path"].as_str().unwrap_or(""),wt["branch"].as_str().unwrap_or(""));
                                }
                                if self.preview.lock().unwrap().origin!=Some(crate::assistant::full_mode::TurnOrigin::Internal){
                                    {let mut p=self.preview.lock().unwrap();p.worktree=Some(wt.clone());p.worktree_request=None;}
                                    let _=self.events.send(super::session_worktree::frame(&self.id,&wt));
                                }
                            }
                        }
                        {
                            // The window the CLI measures against can be set below the model's, and the meter has to
                            // agree with its `/context`: asked once per CLI and model, in the background (`learnCliContextWindow`).
                            let model=f["model"].as_str().map(str::to_owned);
                            if self.preview.lock().unwrap().context.should_ask(model.as_deref()){
                                let (control,preview)=(conn.controller(),self.preview.clone());
                                tokio::spawn(async move{
                                    let view=super::claude_live::read_context_usage(&control,"summary").await;
                                    let max=(!view.is_null()).then(||view["maxTokens"].as_f64().unwrap_or(0.0));
                                    preview.lock().unwrap().context.learned(model.as_deref(),max);
                                });
                            }
                        }
                        if self.preview.lock().unwrap().origin!=Some(crate::assistant::full_mode::TurnOrigin::Internal){
                            // TS `refreshEffortStatus`, not awaited: the turn goes on while the CLI says what effort it
                            // really sends; a changed answer is told to the chat's sockets and kept for its greetings. An
                            // internal turn runs outside the chat's entry there, as for `mcpNeedsAuth` above.
                            let requested=retry_args.iter().position(|a|a=="--effort").and_then(|i|retry_args.get(i+1)).cloned();
                            let (control,preview,events,session)=(conn.controller(),self.preview.clone(),self.events.clone(),self.id.clone());
                            tokio::spawn(async move{
                                let ask=async{
                                    let answer=control.request(json!({"subtype":"get_settings"}),false).await.ok()?;
                                    Some(answer)
                                };
                                let Ok(Some(answer))=tokio::time::timeout(std::time::Duration::from_secs(5),ask).await else{return};
                                let changed={
                                    let mut p=preview.lock().unwrap();
                                    let status=super::effort::status_from_cli(&answer,&p.cli_models,requested.as_deref());
                                    let changed=p.effort_status.as_ref()!=Some(&status);
                                    p.effort_status=Some(status.clone());
                                    changed.then_some(status)
                                };
                                if let Some(status)=changed{
                                    if let Some(line)=super::effort::override_log_line(&status){log_info!("chat", "session={session} {line}");}
                                    let _=events.send(json!({"type":"effort_status","status":status}));
                                }
                            });
                        }
                        if self.started {continue;}

                        let id=self.id.clone();
                        api::db(self.server.clone(),move|db|{
                            db.execute("INSERT OR IGNORE INTO claude_started_sessions(id) VALUES (?)",[&id])?;
                            // The reference keeps the opening title of a chat's first message beside the conversation (a rename wins).
                            db.execute("INSERT OR IGNORE INTO session_titles(session_id,title) SELECT id,title FROM chat_sessions WHERE id=? AND title<>'New Chat'",[&id])?;
                            Ok(())
                        }).await.map_err(|e|io::Error::other(e.1))?;
                        self.started=true;
                    }
                    Some("stream_event") if f["event"]["delta"]["type"]=="text_delta"=>{
                        let parent_id = f["parent_tool_use_id"].as_str().filter(|s| !s.is_empty());
                        if parent_id.is_none() {
                            if let Some(delta)=f["event"]["delta"]["text"].as_str(){answer.push_str(delta);}
                            self.emit(json!({"type":"phase_changed","phase":"streaming"}));
                        }
                        let mut ev = json!({"type":"text","content":f["event"]["delta"]["text"]});
                        if let Some(pid) = parent_id { ev["parentToolUseId"] = json!(pid); }
                        self.emit(ev);
                    }
                    Some("stream_event") if f["event"]["delta"]["type"]=="thinking_delta"=>{
                        // TS yields each non-empty `thinking_delta` as a `thinking` event, as it streams.
                        if let Some(delta)=f["event"]["delta"]["thinking"].as_str().filter(|t|!t.is_empty()){
                            let parent_id = f["parent_tool_use_id"].as_str().filter(|s| !s.is_empty());
                            let mut ev = json!({"type":"thinking","content":delta});
                            if let Some(pid) = parent_id { ev["parentToolUseId"] = json!(pid); }
                            thinking_open |= parent_id.is_none();
                            self.emit_thinking(ev, parent_id.is_none());
                        }
                    }
                    Some("control_request")=>{
                        let id=f["request_id"].as_str().unwrap_or("");
                        // Every hook of one tool call is decided in one mode, the one its first hook got: a mode changed
                        // between two of them must not leave both standing aside (ppm/295).
                        let call_id=f["request"]["input"]["tool_use_id"].as_str().or(f["request"]["tool_use_id"].as_str());
                        let mode:&'static str=self.preview.lock().unwrap().mode_for_call(call_id,mode);
                        let design_policy=design_capable && mode=="acceptEdits";
                        smart_chat.mode=Some(mode);
                        if f["request"]["subtype"]=="hook_callback" && f["request"]["callback_id"]==crate::claude_host::PROMPT_TURN_HOOK {
                            // TS `userPromptSubmitHook`: the CLI is starting a turn for a prompt; its `prompt_id` is the turn's id.
                            if let Some((turn_id,client_id))=super::prompt_turn_binder::bind(&self.id,&f["request"]["input"]["prompt_id"],&f["request"]["input"]["prompt"]){
                                let mut started=json!({"type":"turn_started","turnId":turn_id});
                                if let Some(client)=&client_id{started["clientMessageId"]=json!(client);}
                                // TS `waitForTurnBinding` resolves here.
                                if let Some(client)=client_id.as_deref(){super::turn_bindings::bound(client);}
                                self.trace.lock().unwrap().observe(&started);
                                crate::accounts::session_status::resumed(self.server.clone(),self.id.clone()).await;
                                if client_id.is_some() {self.emit(started);} else {self.open_turn_without_message(started);self.queued_turn_started();}
                            }
                            conn.send(&json!({"type":"control_response","response":{"subtype":"success","request_id":id,"response":{}}})).await?;
                            continue;
                        }
                        if f["request"]["subtype"]=="hook_callback" && f["request"]["callback_id"]=="capture-write" {
                            let server=self.server.clone();let session=self.id.clone();let cwd=self.cwd.clone();let input=f["request"]["input"].clone();
                            let _=tokio::task::spawn_blocking(move||crate::basic::file_changes::capture::observe(&server,&session,std::path::Path::new(&cwd),&input)).await;
                            conn.send(&json!({"type":"control_response","response":{"subtype":"success","request_id":id,"response":{}}})).await?;
                            continue;
                        }
                        if f["request"]["subtype"]=="hook_callback" && f["request"]["callback_id"]==crate::basic::file_changes::shell::END_CALLBACK {
                            // TS `shellCommandHook` after the call: what the command changed goes into the review.
                            crate::basic::file_changes::shell::observe_end(&self.server,&self.id,&f["request"]["input"]).await;
                            conn.send(&json!({"type":"control_response","response":{"subtype":"success","request_id":id,"response":{}}})).await?;
                            continue;
                        }
                        if f["request"]["subtype"]=="hook_callback" && f["request"]["callback_id"]==crate::basic::file_changes::capture::MACHINE_GUARD_CALLBACK {
                            // The machine guard, in every mode: a refusal is a deny, which wins over the other hooks' allow.
                            let input=&f["request"]["input"];
                            let cwd=input["cwd"].as_str().filter(|c|!c.is_empty()).map(std::path::PathBuf::from).unwrap_or_else(||std::path::PathBuf::from(&self.cwd));
                            let response=match crate::machine_guard::refusal_for(&self.server,input["tool_name"].as_str().unwrap_or(""),&input["tool_input"],&cwd).await{
                                Some(refusal)=>{
                                    log_warn!("machine-guard","session={} refused a {} call ({})",self.id,input["tool_name"].as_str().unwrap_or(""),refusal.rule());
                                    self.note_paper_refusal(input["tool_name"].as_str().unwrap_or(""),&input["tool_input"],&refusal.message());
                                    json!({"hookSpecificOutput":{"hookEventName":"PreToolUse","permissionDecision":"deny","permissionDecisionReason":refusal.message()}})
                                }
                                None=>json!({}),
                            };
                            conn.send(&json!({"type":"control_response","response":{"subtype":"success","request_id":id,"response":response}})).await?;
                            continue;
                        }
                        if f["request"]["subtype"]=="hook_callback" && f["request"]["callback_id"]=="heavy-gate" {
                            let tool = &f["request"]["input"];
                            let tool_name = tool["tool_name"].as_str().unwrap_or("");
                            // Registered in every mode, since the mode can change while the CLI runs: outside Bypass the
                            // permission hook (`approve-write`) holds a heavy command itself, once the call is allowed.
                            // A call Bypass's hard-limit hook stops on a card is held by the gate once that card is
                            // approved (`GateComplete::UserApproved`), not here: a lease taken now would hold the
                            // machine's slot while the user decides, and the second check would wait behind it.
                            let to_card = mode == "bypassPermissions"
                                && super::smart::limits_in_bypass(&self.server, design)
                                && !super::smart::fixed_hard_limits(&self.server, tool_name, &tool["tool_input"], &cwd_str, tool["cwd"].as_str()).is_empty();
                            if mode == "bypassPermissions" && !to_card && crate::memory_guard::heavy_gate::is_shell_tool(tool_name) {
                                if let Some(cmd_str) = crate::memory_guard::heavy_queue::shell_request(&tool["tool_input"], tool["tool_use_id"].as_str(), &self.cwd, tool["cwd"].as_str(), &self.id, &self.project, "claude")
                                {
                                    let srv = self.server.clone();
                                    let tx = gate_tx.clone();
                                    let cancel = gate_cancel_rx.clone();
                                    let req_gen = gate_gen;
                                    let req_id = id.to_owned();
                                    tokio::spawn(async move {
                                        let deny_reason = srv.memory_heavy_gate.check(&srv, cmd_str, cancel).await;
                                        let _ = tx.send((req_gen, GateComplete::Bypass { id: req_id, deny_reason }));
                                    });
                                    continue;
                                }
                            }
                            conn.send(&json!({"type":"control_response","response":{"subtype":"success","request_id":id,"response":{}}})).await?;
                            continue;
                        }
                        let hook=f["request"]["subtype"]=="hook_callback" && f["request"]["input"]["hook_event_name"]=="PreToolUse";
                        if let Some(policy)=policy.filter(|_|hook || f["request"]["subtype"]=="can_use_tool"){
                            let (name,input)=if hook{(&f["request"]["input"]["tool_name"],&f["request"]["input"]["tool_input"])}else{(&f["request"]["tool_name"],&f["request"]["input"])};
                            let decision=match crate::extensions::ready(&self.server).await{
                                Ok(host)=>host.call("ppm:toolDecision",json!([name,input,policy,self.cwd])).await.ok(),
                                Err(_)=>None
                            }.unwrap_or(Value::Null);
                            let allow=decision["decision"]=="allow";
                            let reason=decision["reason"].as_str().unwrap_or("Extension tool policy");
                            let response=if hook{json!({"hookSpecificOutput":{"hookEventName":"PreToolUse","permissionDecision":if allow{"allow"}else{"deny"},"permissionDecisionReason":reason}})}
                                else if allow{json!({"behavior":"allow","updatedInput":input})}else{json!({"behavior":"deny","message":reason})};
                            conn.send(&json!({"type":"control_response","response":{"subtype":"success","request_id":id,"response":response}})).await?;
                            continue;
                        }
                        if f["request"]["subtype"]=="can_use_tool"{
                            let tool_name = f["request"]["tool_name"].as_str().unwrap_or("");
                            let design_allowed = !design_policy
                                || design_check_tool == Some(tool_name)
                                || crate::design_mcp::allow_file_tool(&self.cwd, tool_name, &f["request"]["input"]);
                            if !restricted && design_allowed && tool_name != "AskUserQuestion" {
                                conn.send(&json!({"type":"control_response","response":{"subtype":"success","request_id":id,"response":{"behavior":"allow","updatedInput":f["request"]["input"]}}})).await?;
                                continue;
                            }
                            if restricted && tool_name != "AskUserQuestion" {
                                let call_id = f["request"]["tool_use_id"].as_str();
                                match decide_assistant_claude(&self.server, &self.id, &turn, turn_origin, &self.cwd, tool_name, &f["request"]["input"], None, call_id).await? {
                                    crate::assistant::shell_decision::AssistantDecision::Ask(_) => {}
                                    decision => {
                                        if matches!(decision, crate::assistant::shell_decision::AssistantDecision::AllowReadonly(_)) {
                                            if let Some(uid) = call_id { auto_approved_readonly.insert(uid.to_owned()); }
                                        }
                                        conn.send(&json!({"type":"control_response","response":{"subtype":"success","request_id":id,"response":{"behavior":"allow","updatedInput":f["request"]["input"]}}})).await?;
                                        continue;
                                    }
                                }
                            }
                            if turn_origin.is_unattended() {
                                self.refuse_unattended_card(tool_name, &f["request"]["input"]);
                                let message = if tool_name == "AskUserQuestion" { "User skipped the question" } else { "Denied by user" };
                                conn.send(&json!({"type":"control_response","response":{"subtype":"success","request_id":id,"response":{"behavior":"deny","message":message}}})).await?;
                                continue;
                            }
                            let internal = turn_origin == crate::assistant::full_mode::TurnOrigin::Internal;
                            let legacy_rule = if !restricted && !internal && tool_name != "AskUserQuestion" {
                                if self.server.chat_approval_rules.saved_approval(
                                    &self.server.home, &self.id, Some(&cwd_str), tool_name, &f["request"]["input"],
                                ).is_some() {
                                    conn.send(&json!({"type":"control_response","response":{"subtype":"success","request_id":id,"response":{"behavior":"allow","updatedInput":f["request"]["input"]}}})).await?;
                                    continue;
                                }
                                super::approval_rules::approval_rule_for(tool_name, &f["request"]["input"])
                            } else {
                                None
                            };
                            if !restricted && !internal && tool_name != "AskUserQuestion" {
                                if let Some(matched) = super::remembered_approvals::rule_for(
                                    &self.server,
                                    tool_name,
                                    &f["request"]["input"],
                                    &cwd_str,
                                    &self.project,
                                    is_extension_turn,
                                )
                                .await
                                {
                                    conn.send(&json!({"type":"control_response","response":{"subtype":"success","request_id":id,"response":{"behavior":"allow","updatedInput":f["request"]["input"]}}})).await?;
                                    self.emit(json!({"type":"auto_approved","requestId":id,"tool":tool_name,"ruleId":matched.id,"label":matched.label}));
                                    continue;
                                }
                            }
                            let remember = if !restricted && !internal && tool_name != "AskUserQuestion" {
                                super::remembered_approvals::offer_for(
                                    &self.server,
                                    tool_name,
                                    &f["request"]["input"],
                                    &cwd_str,
                                    &self.project,
                                )
                                .await
                            } else {
                                None
                            };
                            pending.insert(id.to_owned(), PendingClaudeApproval {
                                hook: false,
                                tool: tool_name.to_owned(),
                                input: f["request"]["input"].clone(),
                                rule: legacy_rule.clone(),
                                hard_limits: Vec::new(),
                                limit_hook: false,
                                call_id: f["request"]["tool_use_id"].as_str().filter(|s| !s.is_empty()).map(str::to_owned),
                            });
                            // A provider's own card carries no `origin` (TS strips it); only PPM's own cards say "ppm".
                            let mut ev = json!({"type":"approval_request","requestId":id,"tool":f["request"]["tool_name"],"input":f["request"]["input"]});
                            if let Some(rule) = legacy_rule {
                                ev["rule"] = json!({"label":rule.label,"project":!cwd_str.is_empty()});
                            }
                            if tool_name == "AskUserQuestion" {
                                ev["questions"] = json!(crate::assistant::telegram::questions::normalize_claude(&f["request"]["input"]));
                            }
                            if let Some(rem) = remember {
                                ev["remember"] = rem;
                            }
                            self.approval(ev, is_extension_turn);
                        }else if f["request"]["subtype"]=="hook_callback" && matches!(f["request"]["callback_id"].as_str(), Some("approve-write" | "hard-limit")) && f["request"]["input"]["hook_event_name"]=="PreToolUse"{
                            let tool=&f["request"]["input"];
                            let tool_name = tool["tool_name"].as_str().unwrap_or("");
                            // Bypass's one check (`hardLimitHook`): a call that hits a hard limit goes
                            // through the pipeline below with no saved-rule pass and no legacy rule;
                            // everything else runs as Bypass always has. Turned off mid-chat, it stands aside.
                            let limit_hook = f["request"]["callback_id"] == "hard-limit";
                            // A chat working for an Overnight night (ppm/162): its fence comes before everything,
                            // Bypass included, because nobody is awake to answer a card.
                            if !limit_hook {
                                if let Some(reason) = crate::overnight::hook::check_claude(&self.server, &self.id, tool_name, &tool["tool_input"], tool["cwd"].as_str()).await {
                                    self.note_paper_refusal(tool_name, &tool["tool_input"], &reason);
                                    conn.send(&json!({"type":"control_response","response":{"subtype":"success","request_id":id,"response":{"hookSpecificOutput":{"hookEventName":"PreToolUse","permissionDecision":"deny","permissionDecisionReason":reason}}}})).await?;
                                    continue;
                                }
                            }
                            let mut limit_hits = None;
                            if limit_hook {
                                // Bypass's check only: outside Bypass the permission hook covers the hard limits, and with the
                                // switch off (read per call) it asks about nothing.
                                if mode != "bypassPermissions" || tool_name.is_empty() || tool_name == "AskUserQuestion" || !super::smart::limits_in_bypass(&self.server,design) {
                                    conn.send(&json!({"type":"control_response","response":{"subtype":"success","request_id":id,"response":{}}})).await?;
                                    continue;
                                }
                                let hits = super::smart::fixed_hard_limits(&self.server, tool_name, &tool["tool_input"], &cwd_str, tool["cwd"].as_str());
                                if hits.is_empty() {
                                    conn.send(&json!({"type":"control_response","response":{"subtype":"success","request_id":id,"response":{}}})).await?;
                                    continue;
                                }
                                limit_hits = Some(hits);
                            } else if tool_name == "AskUserQuestion" {
                                // Questions need can_use_tool to display the card and supply the user's answers.
                                conn.send(&json!({"type":"control_response","response":{"subtype":"success","request_id":id,"response":{}}})).await?;
                                continue;
                            } else if mode == "bypassPermissions" {
                                // An empty hook result defers to the CLI's local/skill permission checks.
                                // Explicitly honor Bypass here; machine and hard-limit hooks still run independently.
                                conn.send(&json!({"type":"control_response","response":{"subtype":"success","request_id":id,"response":{"hookSpecificOutput":{"hookEventName":"PreToolUse","permissionDecision":"allow"}}}})).await?;
                                continue;
                            }
                            // A signed paper this chat presented for exactly this call (`paper_use`): it runs without a card,
                            // and without the refusal a turn PPM opened on its own gets, once the machine guard and the
                            // Overnight fence above let it. A merge runs pinned to the commit PPM checked (`updatedInput`). A
                            // command that may be heavy keeps the ordinary road, so it still waits for the machine's queue.
                            let may_be_heavy = crate::memory_guard::heavy_gate::is_shell_tool(tool_name)
                                && crate::memory_guard::heavy_queue::shell_request(&tool["tool_input"], tool["tool_use_id"].as_str(), &self.cwd, tool["cwd"].as_str(), &self.id, &self.project, "claude").is_some();
                            if !may_be_heavy && tool_name != "AskUserQuestion" {
                                if let Some(spent) = crate::papers::gate::spend_for_call(&self.server, &self.id, tool_name, &tool["tool_input"], crate::papers::conditions::Pin::Command).await {
                                    let mut out = json!({"hookEventName":"PreToolUse","permissionDecision":"allow","permissionDecisionReason":format!("Signed paper {}", spent.paper)});
                                    if spent.updated_command.is_some() {
                                        out["updatedInput"] = crate::papers::gate::updated_input(&tool["tool_input"], &spent);
                                    }
                                    conn.send(&json!({"type":"control_response","response":{"subtype":"success","request_id":id,"response":{"hookSpecificOutput":out}}})).await?;
                                    self.emit(crate::papers::gate::auto_approved_event(id, tool_name, &spent));
                                    continue;
                                }
                            }
                            if !limit_hook && super::allowed_tools::is_preapproved_ppm_mcp_tool(tool_name, attached_ppm_mcp) {
                                conn.send(&json!({"type":"control_response","response":{"subtype":"success","request_id":id,"response":{"hookSpecificOutput":{"hookEventName":"PreToolUse","permissionDecision":"allow"}}}})).await?;
                                continue;
                            }
                            if restricted && !limit_hook {
                                let call_id = tool["tool_use_id"].as_str();
                                match decide_assistant_claude(&self.server, &self.id, &turn, turn_origin, &self.cwd, tool_name, &tool["tool_input"], tool["cwd"].as_str(), call_id).await? {
                                    crate::assistant::shell_decision::AssistantDecision::Ask(_) => {}
                                    decision => {
                                        if matches!(decision, crate::assistant::shell_decision::AssistantDecision::AllowReadonly(_)) {
                                            if let Some(uid) = call_id { auto_approved_readonly.insert(uid.to_owned()); }
                                        }
                                        if crate::memory_guard::heavy_gate::is_shell_tool(tool_name) {
                                            if let Some(cmd_str) = crate::memory_guard::heavy_queue::shell_request(&tool["tool_input"], tool["tool_use_id"].as_str(), &self.cwd, tool["cwd"].as_str(), &self.id, &self.project, "claude")
                                            {
                                                let srv = self.server.clone();
                                                let tx = gate_tx.clone();
                                                let cancel = gate_cancel_rx.clone();
                                                let req_gen = gate_gen;
                                                let req_id = id.to_owned();
                                                tokio::spawn(async move {
                                                    let deny_reason = srv.memory_heavy_gate.check(&srv, cmd_str, cancel).await;
                                                    let _ = tx.send((req_gen, GateComplete::AutoAllow { id: req_id, deny_reason, auto_approved: None }));
                                                });
                                                continue;
                                            }
                                        }
                                        conn.send(&json!({"type":"control_response","response":{"subtype":"success","request_id":id,"response":{"hookSpecificOutput":{"hookEventName":"PreToolUse","permissionDecision":"allow"}}}})).await?;
                                        continue;
                                    }
                                }
                            } else if design_policy && !limit_hook {
                                if crate::design_mcp::allow_file_tool(&self.cwd, tool_name, &tool["tool_input"]) {
                                    conn.send(&json!({"type":"control_response","response":{"subtype":"success","request_id":id,"response":{"hookSpecificOutput":{"hookEventName":"PreToolUse","permissionDecision":"allow"}}}})).await?;
                                    continue;
                                }
                            }
                            // A call that hits a Smart hard limit is never let through by the read-only
                            // pass or a saved rule, nor offers one: only a remembered waiver of exactly its
                            // limits passes, below.
                            let fixed_limits = if let Some(hits) = limit_hits {
                                hits
                            } else if restricted || design_policy {
                                Vec::new()
                            } else {
                                super::smart::fixed_hard_limits(&self.server, tool_name, &tool["tool_input"], &cwd_str, tool["cwd"].as_str())
                            };
                            if !restricted && !design_policy && fixed_limits.is_empty() && super::allowed_tools::is_read_only_tool(tool_name) {
                                // Read-only tools: always allow, unless what they read is a hard limit (a credential file).
                                conn.send(&json!({"type":"control_response","response":{"subtype":"success","request_id":id,"response":{}}})).await?;
                                continue;
                            }
                            // A turn TS runs outside the chat socket gets none of what the socket adds: no saved or
                            // remembered rule, no Smart answer, no waiver. Its card waits, as TS's does.
                            let internal = turn_origin == crate::assistant::full_mode::TurnOrigin::Internal;
                            let ruled = !restricted && !internal && fixed_limits.is_empty();
                            if ruled
                                && self.server.chat_approval_rules.saved_approval(
                                    &self.server.home,
                                    &self.id,
                                    Some(&cwd_str),
                                    tool_name,
                                    &tool["tool_input"],
                                ).is_some()
                            {
                                if crate::memory_guard::heavy_gate::is_shell_tool(tool_name) {
                                    if let Some(cmd_str) = crate::memory_guard::heavy_queue::shell_request(&tool["tool_input"], tool["tool_use_id"].as_str(), &self.cwd, tool["cwd"].as_str(), &self.id, &self.project, "claude")
                                    {
                                        let srv = self.server.clone();
                                        let tx = gate_tx.clone();
                                        let cancel = gate_cancel_rx.clone();
                                        let req_gen = gate_gen;
                                        let req_id = id.to_owned();
                                        tokio::spawn(async move {
                                            let deny_reason = srv.memory_heavy_gate.check(&srv, cmd_str, cancel).await;
                                            let _ = tx.send((req_gen, GateComplete::AutoAllow { id: req_id, deny_reason, auto_approved: None }));
                                        });
                                        continue;
                                    }
                                }
                                conn.send(&json!({"type":"control_response","response":{"subtype":"success","request_id":id,"response":{"hookSpecificOutput":{"hookEventName":"PreToolUse","permissionDecision":"allow"}}}})).await?;
                                continue;
                            }
                            // In Bypass the heavy-command gate is a hook of its own.
                            let heavy = if !limit_hook && crate::memory_guard::heavy_gate::is_shell_tool(tool_name) {
                                crate::memory_guard::heavy_queue::shell_request(&tool["tool_input"], tool["tool_use_id"].as_str(), &self.cwd, tool["cwd"].as_str(), &self.id, &self.project, "claude")
                            } else {
                                None
                            };
                            let legacy_rule = if ruled {
                                super::approval_rules::approval_rule_for(tool_name, &tool["tool_input"])
                            } else {
                                None
                            };
                            let mut ev = json!({"type":"approval_request","requestId":id,"tool":tool["tool_name"],"input":tool["tool_input"]});
                            if let Some(ref r) = legacy_rule {
                                ev["rule"] = json!({"label": r.label, "project": !cwd_str.is_empty()});
                            }
                            if turn_origin.is_unattended() {
                                self.refuse_unattended_card(tool_name, &tool["tool_input"]);
                                conn.send(&json!({"type":"control_response","response":{"subtype":"success","request_id":id,"response":{"hookSpecificOutput":{"hookEventName":"PreToolUse","permissionDecision":"deny","permissionDecisionReason":"User denied tool execution"}}}})).await?;
                                continue;
                            }
                            // PPM's approval pipeline (`ws/chat.ts`). Smart approvals first: what the fixed
                            // rules and the chat's mode say before any card. A watch turn and an extension's
                            // turn nobody watches are refused before Smart in the reference, so Smart never
                            // runs a call for them.
                            let smart = super::smart::smart_decision_for(&self.server, &smart_chat, tool_name, &tool["tool_input"]);
                            let acting = !turn_origin.is_unattended()
                                && !internal
                                && !(is_extension_turn && self.events.receiver_count() == 0);
                            if acting {
                                if let Some(crate::smart_approval::decision::SmartDecision::Allow { source, reason }) = &smart {
                                    self.trace_approval_request(&ev);
                                    self.trace_auto_answer(id, &format!("smart:{}", source.as_str()));
                                    super::smart::log_smart_approved(&self.id, tool_name, source.as_str(), reason);
                                    if let Some(cmd_str) = heavy {
                                        let srv = self.server.clone();
                                        let tx = gate_tx.clone();
                                        let cancel = gate_cancel_rx.clone();
                                        let req_gen = gate_gen;
                                        let req_id = id.to_owned();
                                        tokio::spawn(async move {
                                            let deny_reason = srv.memory_heavy_gate.check(&srv, cmd_str, cancel).await;
                                            let _ = tx.send((req_gen, GateComplete::AutoAllow { id: req_id, deny_reason, auto_approved: None }));
                                        });
                                        continue;
                                    }
                                    conn.send(&json!({"type":"control_response","response":{"subtype":"success","request_id":id,"response":{"hookSpecificOutput":{"hookEventName":"PreToolUse","permissionDecision":"allow"}}}})).await?;
                                    continue;
                                }
                            }
                            // A kind of request the user chose to have approved without a card. A
                            // hard-limited request matches only a waiver of exactly its limits.
                            let asked = super::smart::asked_limits(smart.as_ref());
                            let remembering = !restricted && !internal && tool_name != "AskUserQuestion";
                            if remembering {
                                if let Some(matched) = super::remembered_approvals::rule_for_limits(
                                    &self.server,
                                    tool_name,
                                    &tool["tool_input"],
                                    &cwd_str,
                                    &self.project,
                                    is_extension_turn,
                                    &super::smart::categories(&asked),
                                )
                                .await
                                {
                                    self.trace_approval_request(&ev);
                                    self.trace_auto_answer(id, &format!("remembered_rule:{}", matched.id));
                                    let auto_ev = json!({"type":"auto_approved","requestId":id,"tool":tool_name,"source":"rule","ruleId":matched.id,"label":matched.label});
                                    if let Some(cmd_str) = heavy {
                                        let srv = self.server.clone();
                                        let tx = gate_tx.clone();
                                        let cancel = gate_cancel_rx.clone();
                                        let req_gen = gate_gen;
                                        let req_id = id.to_owned();
                                        tokio::spawn(async move {
                                            let deny_reason = srv.memory_heavy_gate.check(&srv, cmd_str, cancel).await;
                                            let _ = tx.send((req_gen, GateComplete::AutoAllow { id: req_id, deny_reason, auto_approved: Some(auto_ev) }));
                                        });
                                        continue;
                                    }
                                    conn.send(&json!({"type":"control_response","response":{"subtype":"success","request_id":id,"response":{"hookSpecificOutput":{"hookEventName":"PreToolUse","permissionDecision":"allow"}}}})).await?;
                                    self.emit(auto_ev);
                                    continue;
                                }
                            }
                            // A shell command Smart's wider read-only check can prove only reads runs in
                            // every mode; then Smart's in-between call goes to the judge. Until either
                            // answers, the CLI simply waits, as it would for a card.
                            let judge = matches!(smart, Some(crate::smart_approval::decision::SmartDecision::Judge { .. }));
                            let shell_ask = matches!(&smart, Some(crate::smart_approval::decision::SmartDecision::Ask { hard_limits, .. }) if hard_limits.is_empty())
                                && crate::memory_guard::heavy_gate::is_shell_tool(tool_name);
                            if acting && (judge || shell_ask) {
                                self.trace_approval_request(&ev);
                                let job = super::smart::SmartJob {
                                    server: self.server.clone(),
                                    session_id: self.id.clone(),
                                    request_id: id.to_owned(),
                                    tool: tool_name.to_owned(),
                                    input: tool["tool_input"].clone(),
                                    project_path: cwd_str.clone(),
                                    project_name: self.project.clone(),
                                    judge,
                                    request: self.preview.lock().unwrap().requests.for_judge(),
                                    extension_turn: is_extension_turn,
                                };
                                let tx = gate_tx.clone();
                                let cancel = gate_cancel_rx.clone();
                                let req_gen = gate_gen;
                                let request = ev;
                                let call_id = tool["tool_use_id"].as_str().filter(|s| !s.is_empty()).map(str::to_owned);
                                tokio::spawn(async move {
                                    let srv = job.server.clone();
                                    let outcome = super::smart::shell_check_then_answer(job).await;
                                    let deny_reason = match (&outcome.answer, heavy) {
                                        (super::smart::SmartAnswer::Card { .. }, _) | (_, None) => None,
                                        (_, Some(cmd_str)) => srv.memory_heavy_gate.check(&srv, cmd_str, cancel).await,
                                    };
                                    let _ = tx.send((req_gen, GateComplete::Smart { request, outcome, deny_reason, call_id }));
                                });
                                continue;
                            }
                            let remember = if remembering {
                                super::remembered_approvals::offer_for_limits(
                                    &self.server,
                                    tool_name,
                                    &tool["tool_input"],
                                    &cwd_str,
                                    &self.project,
                                    &super::smart::categories(&asked),
                                )
                                .await
                            } else {
                                None
                            };
                            if let Some(rem) = remember {
                                ev["remember"] = rem;
                            }
                            if !asked.is_empty() {
                                ev["hardLimits"] = json!(asked);
                            }
                            pending.insert(id.to_owned(), PendingClaudeApproval {
                                hook: true,
                                tool: tool_name.to_owned(),
                                input: tool["tool_input"].clone(),
                                rule: legacy_rule,
                                hard_limits: asked,
                                limit_hook,
                                call_id: tool["tool_use_id"].as_str().filter(|s| !s.is_empty()).map(str::to_owned),
                            });
                            self.approval(ev, is_extension_turn);
                        }else{conn.send(&json!({"type":"control_response","response":{"request_id":id,"subtype":"error","error":"Unsupported control request"}})).await?;}
                    }
                    Some(kind@("assistant"|"user"))=>{
                        let parent_id = f["parent_tool_use_id"].as_str().filter(|s| !s.is_empty());
                        // G20: the API refused an image the transcript replays every turn, so retrying the same bytes
                        // cannot succeed. The retry that follows closes the CLI, takes images out of the transcript pass
                        // by pass and sends the turn again (`image_strip`); when none can go it says so and ends the turn.
                        // Checked before `progressed`: the refusal is no progress, so a turn it opens is sent again with
                        // its prompt, not the nudge (TS `buildRetryMsg`, ppm/79).
                        if kind=="assistant" && crate::accounts::retry::is_image_limit_rejection(&f){
                            strip_pending=true;retry_at=Some(tokio::time::Instant::now());
                            continue 'frames;
                        }
                        if kind=="assistant" && parent_id.is_none() && f["error"].is_null(){progressed=true;image_removed=None;}
                        if kind=="assistant" && parent_id.is_none(){if let Some(uuid)=f["uuid"].as_str(){last_assistant_uuid=Some(uuid.to_owned());}}
                        if kind=="assistant" && parent_id.is_none(){warm_window.saw(&f);call_facts.saw_call(&f);self.preview.lock().unwrap().context.saw_call(&f);}
                        // An API error the account path above did not take (`billing_error`, `invalid_request`, a
                        // refusal, anything on a turn with no PPM account): TS shows its hint and ends the turn in
                        // error, and skips the frame's own text.
                        if let Some(code)=f["error"].as_str().filter(|c| kind=="assistant" && parent_id.is_none() && !c.is_empty()){
                            let cwd=if self.cwd.exists(){self.cwd.clone()}else{std::env::var_os("HOME").map(PathBuf::from).unwrap_or_default()};
                            let hint=crate::accounts::retry::api_error_hint(code,&f,&cwd,account.is_none() && login.token.is_none());
                            if crate::accounts::retry::image_removed_and_resumed(&f){
                                log_info!("chat","session={} the CLI removed an image the API refused and goes on",self.id);
                                self.emit(super::image_strip::removed_by_cli_event());
                                image_removed=Some(hint);continue 'frames;
                            }
                            self.last_error=Some(hint.clone());self.emit(json!({"type":"error","message":hint}));
                            turn_ended_in_error=true;
                            continue 'frames;
                        }
                        if thinking_open && kind=="assistant" && parent_id.is_none() {
                            if let Some(marker)=crate::basic::thinking_block::live_end(&f){thinking_open=false;self.emit(marker);}
                        }
                        for block in f["message"]["content"].as_array().into_iter().flatten(){match block["type"].as_str(){
                        Some("tool_use")=>{
                            let name = block["name"].as_str().unwrap_or("");
                            let uid = block["id"].as_str().unwrap_or("");
                            if parent_id.is_none() {
                                if !name.is_empty() {
                                    tools.push(name.to_owned());
                                }
                                if matches!(name, "Agent" | "Task") && !uid.is_empty() {
                                    if let Some(spy) = nested_spy.as_mut() { spy.start_card(uid); }
                                }
                            }
                            turn_tool_uses.called(name, uid);
                            self.note_background_shell(name, uid, &block["input"]);
                            let mut ev = json!({"type":"tool_use","tool":block["name"],"input":block["input"],"toolUseId":block["id"]});
                            if let Some(pid) = parent_id { ev["parentToolUseId"] = json!(pid); }
                            self.emit(ev);
                        },
                        Some("tool_result")=>{
                            let uid = block["tool_use_id"].as_str().unwrap_or("");
                            // The heavy-job queue lets this call's lease go (a background command's waits for its task).
                            self.server.memory_heavy_gate.call_finished(&self.id, uid);
                            // As text, as TS sends it: an MCP tool's block array reached the tool card as an array.
                            let output = crate::basic::jsonl_parse::tool_result_output(block);
                            if parent_id.is_none() && !uid.is_empty() {
                                let content = &block["content"];
                                let out_text = content.as_str().map(str::to_owned).or_else(|| {
                                    content.as_array().map(|arr| {
                                        arr.iter().filter_map(|b| b["text"].as_str()).collect::<Vec<_>>().join("")
                                    })
                                });
                                if !crate::basic::subagent_merge::is_async_agent_launch_ack(out_text.as_deref()) {
                                    if let Some(spy) = nested_spy.as_mut() {
                                        for child in spy.stop_card(uid) { self.emit(child); }
                                    }
                                }
                            }
                            // TS: a command's spy ends with its result, unless the command runs on in the background.
                            if !uid.is_empty() { self.preview.lock().unwrap().bash_spies.stop_foreground(uid); }
                            let mut ev = json!({"type":"tool_result","output":output,"isError":block["is_error"]==true,"toolUseId":block["tool_use_id"]});
                            if let Some(pid) = parent_id { ev["parentToolUseId"] = json!(pid); }
                            if auto_approved_readonly.remove(uid) {
                                ev["autoApproved"] = json!("readonly");
                            }
                            self.emit(ev);
                        },_=>{}
                    }}},
                    // Arrives after the turn's `result`: read here while a background task keeps the loop going, and
                    // from the parked CLI otherwise (`next_idle_command`). Never a turn.
                    Some("prompt_suggestion")=>self.native_suggestion(&f),
                    Some("result")=>{
                        // TS (`claude-agent-sdk.ts`, "ignoring empty task-notification result"): a CLI closes a
                        // background delivery that ran no turn with a result of its own, above all the orphaned tasks a
                        // resumed CLI reports before it reads the prompt. Taken as the end of the user's turn, it sent
                        // `done` with 0 turns, parked the CLI mid-answer and the answer was lost (ppm/62: a "Token
                        // refreshed" retry of a chat whose background shell died with the old CLI). Text from before such
                        // a restart is the old CLI's: TS clears it, PPM keeps it for the recovery record and looks past it.
                        let empty_delivery=f["origin"]["kind"]=="task-notification" && f["num_turns"].as_u64().unwrap_or(0)==0 && answer.len()==answer_mark;
                        if !notification_turn && empty_delivery {
                            continue 'frames;
                        }
                        // The turn is over, finished or interrupted: its foreground calls are too, whether or not the
                        // CLI sent their results. Background commands that run on keep theirs until their task ends.
                        self.server.memory_heavy_gate.turn_ended(&self.id);
                        // The CLI answered the task ends itself: nothing is left for PPM's own note (ppm/371).
                        // A task that ended during this turn may still get a follow-up of its own: it is kept.
                        if notification_turn {self.preview.lock().unwrap().task_ends.retain(|e|!followup_ids.contains(&e.task_id));}
                        answer_mark=0;
                        // What ended during the turn was the turn's to read; only a task that ends after it explains a turn the
                        // CLI then opens by itself (with no 2 s wait here, a task the turn read too late counts as nobody's,
                        // which only asks more).
                        owed=false;owed_to_others=false;
                        if let Some(hint)=image_removed.take().filter(|_|f["subtype"]=="success" && !turn_ended_in_error){
                            self.last_error=Some(hint.clone());self.emit(json!({"type":"error","message":hint}));
                            turn_ended_in_error=true;
                        }
                        let notification_done=notification_turn;
                        notification_turn=false;
                        grace=None;background_request=None;progressed=false;
                        if let Some((error,stop))=before_own_turn.take() {
                            if empty_delivery {self.last_error=self.last_error.take().or(error);}
                            else {self.forget_stop(stop);}
                        }
                        let ended_in_error=std::mem::take(&mut turn_ended_in_error);
                        let queue_interrupt=std::mem::take(&mut interrupted_for_queue) && f["subtype"]=="error_during_execution";
                        // A turn the account served resets its refusal count, as the reference's onSuccess does.
                        if f["subtype"]=="success" {account_switches=0;if let Some((id,_))=&account{self.server.account_retries.reset(id);}}

                        let id=self.id.clone();let user=std::mem::take(&mut active_content);
                        let recorded_turn=turn.clone();let answer=std::mem::take(&mut answer);let tools=std::mem::take(&mut tools);
                        api::db(self.server.clone(),move|db|{super::recovery::record(db,&id,&recorded_turn,&user,&answer,&tools)?;Ok(())}).await.map_err(|e|io::Error::other(e.1))?;
                        self.server.usage.add_cost(f["total_cost_usd"].as_f64());
                        let turn_usage = {
                            // The turn's token split, kept for the session's usage list and attached to `done`.
                            let (id, result) = (self.id.clone(), f.clone());
                            let mut facts = crate::basic::turn_usage::TurnFacts {
                                cold_reason: cold_reason.take(),
                                account_id: account.as_ref().map(|(id, _)| id.clone()),
                                account_label: None,
                                context_tokens: call_facts.context_tokens(),
                                cache_ttl_ms: call_facts.cache_ttl_ms(),
                                compacted_at: call_facts.compacted_at(),
                            };
                            api::db(self.server.clone(), move |db| {
                                // `account.label ?? account.email`, as the reference labels the row.
                                if let Some(account) = facts.account_id.as_deref() {
                                    let record = crate::accounts::store::account(db, "claude", account)?.unwrap_or(Value::Null);
                                    facts.account_label = record["label"].as_str().or(record["email"].as_str()).map(str::to_owned);
                                }
                                Ok(crate::basic::turn_usage::record(db, &id, &result, &facts)?)
                            })
                            .await
                            .ok()
                            .flatten()
                        };
                        if f["subtype"]!="success" && !queue_interrupt{
                            let subtype=f["subtype"].as_str().unwrap_or("error_during_execution");
                            let mut message=match subtype{
                                "error_max_turns"=>"Agent reached maximum turn limit.".into(),
                                "error_max_budget_usd"=>"Agent reached budget limit.".into(),
                                "error_during_execution"=>"Agent encountered an error during execution.".into(),
                                other=>format!("Agent stopped: {other}")
                            };
                            for error in f["errors"].as_array().into_iter().flatten().filter_map(Value::as_str){message.push('\n');message.push_str(error);}
                            if matches!(crate::accounts::retry::classify(&f),Some(crate::accounts::retry::Failure::Auth)){
                                message.push_str("\n\nHint: Authentication failed. Try re-adding your account in Settings → Accounts.");
                            }
                            self.emit(json!({"type":"error","message":message}));
                            self.record_provider_stop(&message,Some(subtype)).await?;
                        }
                        if let Some(access)=&design_access{access.schedule_snapshot(&self.server,&self.cwd);}
                        // `costUsd` is Claude's `total_cost_usd`: the chat's running total, not this turn's. The turn's own figures are `usage`.
                        let mut done=json!({"type":"done","sessionId":self.id,"resultSubtype":f["subtype"],"numTurns":f["num_turns"],"costUsd":f["total_cost_usd"]});
                        if f["subtype"]=="success" && (ended_in_error || f["is_error"]==true) {
                            done["resultSubtype"]=json!("error_during_execution");
                            let message=self.last_error.clone().unwrap_or_else(||"Agent encountered an error during execution.".into());
                            self.record_provider_stop(&message,Some("error_during_execution")).await?;
                        }
                        if let Some(usage) = turn_usage {
                            done["usage"] = usage;
                        }
                        // How full the context is: the chip beside the usage rings (`contextWindowPct`).
                        let context_pct=self.preview.lock().unwrap().context.pct(&f);
                        if let Some(pct)=context_pct{done["contextWindowPct"]=json!(pct);}
                        // The last top-level assistant message of the turn, as the reference's done names it.
                        if let Some(uuid)=last_assistant_uuid.take(){done["lastMessageUuid"]=json!(uuid);}
                        // Warm before the chat shows idle: a mode picked right then goes to the CLI that is kept (ppm/190).
                        self.preview.lock().unwrap().warm=true;
                        self.claude_done(done);
                        cli_turn_done=true;
                        turn_budget=None;
                        drop(first_slot.take());
                        // The messages taken so far were answered by turns that are over, so their senders hear it now and not
                        // when a background task lets the whole run go: the next message is taken only below. A turn the CLI
                        // opened for a task's end answers none of them, and the one that opened this run may still be ahead.
                        if !notification_done {self.settle_collab_waits(None,&[]);}
                        if let Some(begun)=steered.pop_front(){
                            last_client=begun.client();
                            let super::steered::Steered{id:next_id,msg:next,frame,..}=begun;
                            last_frame=frame;
                            self.take_queued_id(&next_id);
                            self.last_error=None;
                            self.queued_turn_started();
                            self.store_steered_mode(&next,mode_switchable).await?;
                            (is_extension_turn, turn_budget) = self.steered_turn_owner(&next);
                            turn_origin = crate::assistant::full_mode::TurnOrigin::of_message(&next);
                            {
                                let mut p = self.preview.lock().unwrap();
                                p.origin = Some(turn_origin);
                                // If the turn that ended was one the CLI had opened, this one is not.
                                p.background_followup_active = false;
                            }
                            turn=next_id;active_content=next["content"].as_str().unwrap_or("").to_owned();ended=false;
                            if !host_turns{
                            crate::accounts::session_status::resumed(self.server.clone(),self.id.clone()).await;
        self.emit(json!({"type":"turn_started","turnId":turn,"clientMessageId":next["clientMessageId"]}));
                            self.trace.lock().unwrap().observe(&json!({"type":"turn_started","turnId":uuid::Uuid::new_v4().to_string(),"clientMessageId":next["clientMessageId"]}));
                            }
                            continue;
                        }
                        ended=true;
                        {
                            // Set warm before the idle went out (above); a restart decided since may have marked it cold.
                            let mut p = self.preview.lock().unwrap();
                            p.background_followup_active = false;
                        }
                        if !live_tasks.is_empty(){send_queued=self.queue_ready();continue;}
                        if let Some(spy) = nested_spy.as_mut() {
                            for child in spy.stop_all() { self.emit(child); }
                        }
                        self.server.chats.restart_if_idle(&self.server, &self.project, &self.id);
                        if self.preview.lock().unwrap().warm {
                            // Kept for the next turn, with everything it was started with.
                            let keep=warm_keep.take().unwrap_or_else(||{
                                let mut keep=super::claude_warm::Keep::new();
                                keep.hold(extension_access);keep.hold(spec_access);keep.hold(db_access);keep.hold(design_access);
                                keep.hold(tab_access);keep.hold(assistant_access);keep.hold(Some(chat_token));keep.hold(_spawn_guard.take());
                                keep
                            });
                            let ttl=warm_window.ttl(provider,login.token.as_deref());
                            // The CLI of the turn it opened by itself goes back as what it was started with (ppm/285).
                            let (print,args)=own_turn_print.take().unwrap_or_else(||(warm_print.digest(login.token.as_deref()),retry_args));
                            let mut parked=super::claude_warm::Parked::new(conn,keep,print,args,warm_window.started,ttl).with_call_facts(call_facts);
                            // A turn it opens by itself later runs on the account it is signed in to, as nobody's user turn.
                            parked.account=account;
                            parked.origin=Some(turn_origin);
                            self.park_warm_claude(parked);
                            return Ok(());
                        }
                        let _=conn.finish().await;return Ok(())},
                    _=>{}
                }}
            }
        }
    }
}
/// Records the end a terminal `task_notification` reports, with what the shell bar knows of its command (ppm/371).
fn note_task_end(p:&mut Preview,f:&Value){
    let task_id=f["task_id"].as_str().unwrap_or("");
    let (command,known)=p.shells.get(task_id).map(|s|(s.command.clone(),s.output_path.clone())).unzip();
    if let Some(end)=super::background_wake::task_end_of(f,command.as_deref(),known.as_deref(),jiff::Timestamp::now().as_millisecond()){
        super::background_wake::note(&mut p.task_ends,end);
    }
}
/// The mode an Antigravity turn runs in: the message's, else the chat's stored one (or its project's for a new chat), else
/// the provider's default. Never the mode `agy` last ran in: it stays up between turns, and a change made since (a
/// lowering from Bypass above all) is only stored, so a message that names no mode (another chat's, a schedule's, PPM's
/// own continue) would run on in the old one (ppm/190).
fn antigravity_turn_mode(message: Option<&str>, stored: Option<String>, configured: Option<String>) -> Option<String> {
    message.map(str::to_owned).or(stored).or(configured)
}

#[cfg(test)]
#[test]
fn an_antigravity_turn_that_names_no_mode_runs_in_the_chats_own() {
    // Lowered from Bypass while `agy` was up: the stored mode, not the one it last ran in.
    assert_eq!(antigravity_turn_mode(None, Some("default".into()), Some("bypassPermissions".into())).as_deref(), Some("default"));
    // A message's own mode wins.
    assert_eq!(antigravity_turn_mode(Some("plan"), Some("default".into()), None).as_deref(), Some("plan"));
    // Nothing stored: the provider's default.
    assert_eq!(antigravity_turn_mode(None, None, Some("bypassPermissions".into())).as_deref(), Some("bypassPermissions"));
}

/// The end of a CLI's output is no error when PPM ended its SDK host on purpose and the turn had been answered: only
/// background work, or the CLI's own follow-up turn that has not written yet, was left to read.
fn ends_without_error(host_ended_on_purpose:bool,answered:bool,background_followup_active:bool)->bool{
    host_ended_on_purpose&&(answered||background_followup_active)
}
async fn run(
    server:Server,
    project:String,
    started:bool,
    provider:Provider,
    id: String,
    cwd: PathBuf,
    mut rx: CommandInbox,
    events: broadcast::Sender<Value>,
    state: Arc<Mutex<Value>>,
    preview:Arc<Mutex<Preview>>,
    cards:Arc<Mutex<Cards>>,
    acks: AckMap,
    deleted: Arc<std::sync::atomic::AtomicBool>,
    delete_scope: DeleteScope,
) {
    let (trace_home,trace_session,names_home,names_db,trace_scrubber)=((*server.home).clone(),id.clone(),server.home.clone(),server.db_id,server.vault.scrubber.clone());
    let mut turn = Turn {
        provider,
        acp: None,
        claude_warm: None,
        cancel_origin:None,
        last_error:None,
        cards,
        acks,
        preview,
        id,
        cwd,
        events,
        state,
        deleted,
        delete_scope,
        server,
        project,
        started,
        queue: Default::default(),
        held_cards:Vec::new(),
        trace:Arc::new(Mutex::new(crate::session_trace::Recorder::new(trace_home,trace_session,provider.as_str(),trace_scrubber,Box::new(move||{
            crate::storage::open_known(&names_home,Some(names_db)).ok().and_then(|db|{
                let mut q=db.prepare("SELECT name FROM vault_items").ok()?;
                let names=q.query_map([],|r|r.get::<_,String>(0)).ok()?.filter_map(Result::ok).collect();
                Some(names)
            }).unwrap_or_default()
        })))),
        bash_spy_tasks: Default::default(),
    };
    {
        // ppm/154: each finished turn is graded and stored (`learn::scorecard`).
        let sink = crate::learn::chat_sink(
            turn.server.clone(),
            turn.project.clone(),
            turn.provider.as_str(),
            turn.id.clone(),
            turn.events.clone(),
            turn.state.clone(),
        );
        turn.trace.lock().unwrap().set_scores(sink);
    }
    rx.requests = Some(turn.preview.clone());
    rx.state = Some(turn.state.clone());
    loop {
        if rx.is_deleted() {
            turn.queue.clear();
            turn.held_cards.clear();
            turn.drop_warm_claude("deleted");
            if let Some(live) = turn.acp.take() {
                live.client.close().await;
            }
            break;
        }
        turn.drop_withdrawn(None);
        // What PPM holds goes out as one message when a turn ends (TS `dispatchQueued`); a Stop holds it until Send now.
        let queued=turn.take_queued_batch();
        // A Codex turn stopped for a new permission mode with nothing queued behind it: PPM goes on in the new mode.
        let queued=match queued {Some(msg)=>Some(msg),None=>turn.take_mode_continue()};
        let mut accepted=queued.is_some();
        let msg=match queued {Some(msg)=>msg,None=>match turn.next_idle_command(&mut rx).await {Some(msg)=>msg,None=>break}};
        if msg["type"]=="message" && !accepted && turn.drop_withdrawn(Some(&msg)) {continue;}
        if rx.is_deleted() {
            if msg["type"] == "message" {
                turn.refuse_deleted_message(&msg);
            }
            turn.queue.clear();
            turn.held_cards.clear();
            turn.drop_warm_claude("deleted");
            if let Some(live) = turn.acp.take() {
                live.client.close().await;
            }
            break;
        }
        if msg["_providerContinue"] == true { accepted = true; }
        if msg["type"]=="queue_send_now" {turn.resume_queue();continue;}
        // Between turns every entry is PPM's: a Stop paused them, and the CLI's own queue went with it (TS `pauseQueue`).
        if msg["type"]=="queue_take_back" {turn.take_back_held(&msg);continue;}
        // An edit given up or timed out puts its message back: the loop's next round sends it.
        if turn.queue_edit(&msg) {continue;}
        // The person's edit of a message still queued between turns takes that message's place and goes out from the queue.
        if msg["type"]=="message" && !accepted && msg["replacesQueued"].is_string() {
            match turn.accept_queued(&msg).await {
                Ok(true)=>turn.enqueue(msg),
                Ok(false)=>{}
                Err(e)=>log_warn!("chat","session={} could not take an edited queued message: {e}",turn.id),
            }
            continue;
        }
        if msg["type"]=="approval_response" {
            let ack = turn.take_ack(&msg);
            if rx.is_deleted() {
                let _ = send_ack(ack, ApprovalAck::Failed);
                continue;
            }
            let (Some(id), Some(token)) = (msg["requestId"].as_str(), msg["_claimToken"].as_u64()) else {
                let _ = send_ack(ack, ApprovalAck::Stale);
                continue;
            };
            let Some(_dispatch) = DispatchGuard::begin(&turn.cards, id, token) else {
                let _ = send_ack(ack, ApprovalAck::Failed);
                continue;
            };
            let by = msg["_answerBy"].as_str().map(str::to_owned).or_else(|| (msg["_fromUserSocket"] == true).then(|| "ws".into()));
            if let Err(ack) = turn.answer_held_card(id, msg["approved"] == true, by, ack, &msg).await {
                turn.finish_provider_card(id, Some(ResolvedCard::ended(false, "request_ended", true)));
                let _ = send_ack(ack, ApprovalAck::Stale);
            }
            continue;
        }
        if msg["type"]=="cancel" {
            // A stop between turns tears the warm CLI down too (`cancelTurnCore` → `abortQuery`).
            turn.release_warm_claude("ws_cancel", true);
            if let Some(live) = turn.acp.take() {
                live.client.close().await;
            }
            continue;
        }
        if msg["type"]=="release_idle" {
            // Whoever sent it already marked the session cold and said why.
            turn.drop_warm_claude(msg["reason"].as_str().unwrap_or("release_idle"));
            if let Some(live) = turn.acp.take() {
                live.client.close().await;
            }
            continue;
        }

        if msg["type"] == "message" {
            let canonical_at_start = turn.preview.lock().unwrap().canonical.clone();
            let Some(turn_guard) = turn
                .server
                .chats
                .begin_turn_for_handle(
                    &turn.id,
                    canonical_at_start.as_deref(),
                    &turn.deleted,
                    turn.delete_scope.epoch(),
                )
                .await
            else {
                turn.refuse_deleted_message(&msg);
                break;
            };
            let supersede = msg["_supersedeApproval"] == true;
            if crate::assistant::full_mode::TurnOrigin::of_message(&msg).is_user() || supersede {
                turn.release_held_cards();
            }
            if supersede {
                turn.cancel_ppm_approvals(PPM_APPROVAL_SUPERSEDED);
                let mut state = turn.state.lock().unwrap();
                turn.cards.lock().unwrap().clear_all(&mut state, &turn.events, "superseded_by_message", true);
            }
            let delivery=msg["clientMessageId"].as_str().unwrap_or("").to_owned();
            let merged_ids:Vec<String>=msg["_mergedClientIds"].as_array().into_iter().flatten().filter_map(Value::as_str).map(str::to_owned).collect();
            let own_turn=turn.claude_warm.as_ref().filter(|p|p.own_turn).map(own_turn_origin);
            turn.turn_begins(&msg,&delivery,own_turn);
            // Every turn runs on the chat's picks (TS `entry.model`, `getSessionEffort`), whoever sent the message.
            let mut msg=msg;
            // A mode picked while the message waited wins over the one it was sent with: its turn runs in the chat's mode and
            // stores nothing over the pick (ppm/297). The provider reads the chat's stored mode when the message names none.
            if picked_since(&msg, turn.preview.lock().unwrap().mode_picks) {
                if let Some(obj)=msg.as_object_mut(){obj.remove("permissionMode");}
            }
            {
                let id=turn.id.clone();
                // A Claude message whose own picks were let in keeps them for the chat now (TS `persistHeadlessTurnOverrides`).
                let own=(msg["_picksDiffer"]==true).then(||msg.clone());
                match api::db(turn.server.clone(),move|db|{
                    if let Some(own)=own{super::session_picks::store_from_message(db,&id,&own)?;}
                    Ok(super::session_picks::stored(db,&id)?)
                }).await{
                    Ok((model,effort))=>super::session_picks::apply_to_turn(&mut msg,model,effort),
                    Err(e)=>log_warn!("chat", "session={} could not read its model and effort picks: {}",turn.id,e.1),
                }
            }
            let owner=msg["_extension"].as_str().map(str::to_owned);
            // PPM's own continue after a mode stop: if it cannot start, nothing goes on in the old mode (`continue_failure`).
            let was_mode_continue=msg["_modeContinue"]==true;
            let budget=msg["timeoutMs"].as_u64().unwrap_or(1_800_000);
            let execute=async{match provider {
                Provider::Codex => turn.execute_codex(msg,accepted,&mut rx).await,
                Provider::Antigravity => turn.execute_antigravity(msg,accepted,&mut rx).await,
                Provider::Cursor => turn.execute_cursor(msg,accepted,&mut rx).await,
                Provider::Claude => turn.execute(msg,accepted,&mut rx).await,
            }};
            let result=if let Some(owner)=owner{
                // Claude's budget runs inside the turn (`turn_budget`), since one CLI can carry turns of several owners.
                // Claude gives the place back itself, when the message's turn ends.
                let result=if provider==Provider::Claude {Ok(execute.await)} else {
                    let result=tokio::time::timeout(std::time::Duration::from_millis(budget),execute).await;
                    turn.server.headless.release(&owner,&turn.id);
                    result
                };
                result.unwrap_or_else(|_|Err(io::Error::other(format!("Headless turn cancelled: exceeded the {}s wall-clock budget",budget/1000))))
            }else{execute.await};
            // The turn is over however it ended (TS empties `turnEvents` when its consumer ends too).
            turn.cards.lock().unwrap().replay.clear();
            turn.server.spawn_slots.finish(&turn.project,&turn.id);
            turn.settle_collab_waits(own_turn.is_none().then_some(delivery.as_str()),&merged_ids);
            turn.server.assistant_approvals.withdraw_session(&turn.id,crate::assistant::approval_broker::TURN_ENDED);
            turn.server.full_mode.turn_ended(&turn.id);
            // A paper presented in this turn (`paper_use`) never carries into the next one.
            turn.server.paper_holds.turn_ended(&turn.id);
            if let Some(canonical) = turn.preview.lock().unwrap().canonical.clone() {
                turn.server.full_mode.turn_ended(&canonical);
                turn.server.paper_holds.turn_ended(&canonical);
            }
            let failed = result.is_err();
            // What the model was sent stays sent after a Stop (TS `chatService.sendMessage` forgets it only on an error,
            // an error result or a compaction); a stopped first turn that left no transcript is forgotten below.
            if failed {
                let canonical = turn.preview.lock().unwrap().canonical.clone();
                turn.server.shared_context.invalidate(provider.as_str(), &turn.id);
                if let Some(ref c) = canonical {
                    turn.server.shared_context.invalidate(provider.as_str(), c);
                }
            }
            // The init event can precede the first transcript write. A failed or cancelled first
            // turn then has nothing for --resume to load on the next send.
            if provider == Provider::Claude && turn.started && (failed || turn.cancel_origin.is_some()) {
                let missing = super::history::transcript_path(&turn.cwd.to_string_lossy(),&turn.id)
                    .ok().is_some_and(|p|p.symlink_metadata().is_err_and(|e|e.kind()==io::ErrorKind::NotFound));
                if missing {
                    // Nothing for --resume to load: the context went nowhere.
                    turn.server.shared_context.invalidate(provider.as_str(), &turn.id);
                    let id=turn.id.clone();
                    if api::db(turn.server.clone(),move|db|{db.execute("DELETE FROM claude_started_sessions WHERE id=?",[id])?;Ok(())}).await.is_ok(){
                        turn.started=false;
                    }
                }
            }
            if let Err(e) = result {
                turn.trace.lock().unwrap().fail(&e.to_string());
                // Fail closed: the app-server the continue needed could not be opened for the new mode, so the chat is told and
                // closed instead of going on set up for the old one; the next message opens a fresh one in the new mode.
                let shown=match super::live_mode::continue_failure(was_mode_continue,true){
                    Some(text)=>{
                        let mut p=turn.preview.lock().unwrap();
                        p.warm=false;
                        p.teardown_reason=Some("mode_change_failed".into());
                        text.to_owned()
                    }
                    None=>e.to_string(),
                };
                let shown=if crate::claude_host::is_startup_timeout(&e) {format!("{shown} Queued messages are paused; Send now resumes.")} else {shown};
                turn.last_error=Some(shown.clone());
                if crate::claude_host::is_startup_timeout(&e) {
                    turn.pause_queue();
                    let _=turn.record_provider_stop(&shown,Some("error_startup_timeout")).await;
                    let _=crate::accounts::session_status::waiting(&turn.server,&turn.project,&turn.id,&shown,"error_startup_timeout").await;
                }
                turn.emit(json!({"type":"error","message":shown}));
                let done=json!({"type":"done","sessionId":turn.id,"resultSubtype":"error"});
                turn.claude_done(done);
            } else {
                turn.trace.lock().unwrap().end_if_unfinished();
            }
            {
                let mut preview = turn.preview.lock().unwrap();
                let p = &mut *preview;
                p.is_extension = false;
                p.extension_owner = None;
                p.notify_on_done = false;
                if !turn.queue_ready() {
                    p.origin = None;
                    p.next_origin = None;
                } else {
                    crate::assistant::full_mode::TurnOrigin::after_turn(&mut p.origin, &mut p.next_origin);
                }
            }
            drop(turn_guard);
            if provider == Provider::Codex {
                turn.hide_codex_vault_values();
            }
        }
    }
    turn.trace.lock().unwrap().end(false);
    turn.drop_warm_claude("chat_closed");
    if let Some(live) = turn.acp.take() {
        live.client.close().await;
    }
}

/// Whether a mode was picked for the chat after `msg` was stamped as it waited (`_modePicks`, ppm/297). A message that
/// never waited carries no stamp and was sent with the chat's latest pick in view.
fn picked_since(msg: &Value, picks_now: u64) -> bool {
    msg["_modePicks"].as_u64().is_some_and(|stamped| stamped < picks_now)
}

#[cfg(test)]
#[test]
fn a_mode_picked_while_a_message_waits_wins_over_its_own() {
    assert!(picked_since(&json!({"permissionMode":"bypassPermissions","_modePicks":2}), 3));
    assert!(!picked_since(&json!({"permissionMode":"bypassPermissions","_modePicks":3}), 3), "nothing picked since");
    assert!(!picked_since(&json!({"permissionMode":"bypassPermissions"}), 3), "a message that never waited");
}

/// Who a turn a parked CLI opened by itself belongs to. Its background work had ended before it was put away, so another
/// session's message opened it: never the user, whatever that CLI ran last, nor the extension, whose owner and budget
/// ended with its own turn.
fn own_turn_origin(parked: &super::claude_warm::Parked) -> crate::assistant::full_mode::TurnOrigin {
    use crate::assistant::full_mode::TurnOrigin;
    match parked.origin {
        None | Some(TurnOrigin::Extension) => TurnOrigin::Session,
        Some(origin) => origin.without_user(),
    }
}

impl Turn {
    /// A run of the CLI is over: every sender waiting (`send_to_session` with `wait`) on a message this run took is told its
    /// turn ended. That is the message that opened the run (`delivery`, none for a turn the CLI opened itself), the ones
    /// queued together with it (`merged`) and each one pushed into the CLI while it ran, which it read into the running
    /// turn or in a turn it rolled on to without the run ever starting again. Matching `delivery` alone left those
    /// senders waiting for a turn end that was never recorded for their message.
    fn settle_collab_waits(&self, delivery: Option<&str>, merged: &[String]) {
        let taken = std::mem::take(&mut self.preview.lock().unwrap().taken_since_settled);
        let mut seen = std::collections::HashSet::new();
        for id in delivery.into_iter().chain(merged.iter().map(String::as_str)).chain(taken.iter().map(String::as_str)) {
            if !id.is_empty() && seen.insert(id) {
                self.server.collab_waits.turn_ended(&self.id, id);
            }
        }
    }
    /// The chat's state as `msg`'s turn starts. `own` is whose turn it is when no message opens it but the parked CLI did
    /// (`Idle::OwnTurn`): the failure before it stays the chat's last until it shows it is a turn, and there is no
    /// message for a tab that reconnects to draw.
    fn turn_begins(&mut self, msg: &Value, delivery: &str, own: Option<crate::assistant::full_mode::TurnOrigin>) {
        use crate::assistant::full_mode::TurnOrigin;
        self.cancel_origin=None;
        if own.is_none() {self.last_error=None;}
        {
            let mut preview=self.preview.lock().unwrap();
            let origin=own.unwrap_or_else(||TurnOrigin::of_message(msg));
            preview.origin=Some(origin);
            preview.is_extension=origin==TurnOrigin::Extension;
            preview.extension_owner=msg["_extension"].as_str().map(str::to_owned);
            preview.notify_on_done=msg["_notifyOnDone"]==true;
            preview.next_origin=None;
            preview.turn_client_ids = if delivery.is_empty() { Vec::new() } else { vec![delivery.to_owned()] };
            // The message that opens a turn is one of those its end settles the senders' waits for.
            if own.is_none() && !delivery.is_empty() { preview.taken_since_settled.push(delivery.to_owned()); }
            // A Send now that carried several queued messages: each is part of this turn.
            for id in msg["_mergedClientIds"].as_array().into_iter().flatten().filter_map(Value::as_str) {
                if !preview.turn_client_ids.iter().any(|c| c == id) { preview.turn_client_ids.push(id.to_owned()); }
            }
            preview.reset_answer();
            // Task ends before this message are this turn's to see, or were told already (ppm/371). The CLI's own turn has
            // no message, so what it did not answer is still PPM's to tell.
            if own.is_none() {preview.task_ends.clear();}
        }
        {
            let mut cards=self.cards.lock().unwrap();
            cards.replay.clear();
            cards.replay.user_message = own.is_none().then(|| msg["content"].clone());
            cards.replay.client_message_id = (!delivery.is_empty()).then(|| delivery.to_owned());
        }
        if own.is_some() {return;}
        self.server.collab_unread.taken(delivery);
        for id in msg["_mergedClientIds"].as_array().into_iter().flatten().filter_map(Value::as_str).filter(|id| *id != delivery) {
            self.server.collab_unread.taken(id);
        }
    }
    /// Whether the account a parked CLI is signed in to is gone from PPM, signed out or switched off. A CLI with no PPM
    /// account runs on the machine's own sign-in, which PPM does not manage.
    async fn parked_account_gone(&self) -> bool {
        let Some(id)=self.claude_warm.as_ref().and_then(|p|p.account.as_ref()).map(|(id,_)|id.clone()) else {return false};
        api::db(self.server.clone(),move|db|crate::accounts::store::account(db,"claude",&id)).await
            .is_ok_and(|a|a.is_none_or(|a|a["status"]=="disabled" || a["reauthRequired"]==true))
    }
    /// The parked CLI, when this turn would spawn exactly that process; otherwise it goes and the turn's cold start
    /// says why (a restart or a release that marked the session cold keeps the reason it gave).
    /// Takes the fields it needs rather than `self`: the turn's arguments still borrow the chat's id.
    fn take_warm_claude(
        slot: &mut Option<super::claude_warm::Parked>,
        preview: &Mutex<Preview>,
        events: &broadcast::Sender<Value>,
        id: &str,
        print: &str,
        kept_picks: Option<&str>,
        args: &[String],
    ) -> Option<super::claude_warm::Parked> {
        // A pick changed since the kept CLI started is the chat's now, not that CLI's: it is reused only as it is.
        let stale = std::mem::take(&mut preview.lock().unwrap().picks_stale);
        let kept_picks = kept_picks.filter(|_| !stale);
        let parked = slot.take()?;
        let warm = preview.lock().unwrap().warm;
        if warm && (parked.fingerprint == print || kept_picks == Some(parked.fingerprint.as_str())) {
            return Some(parked);
        }
        let why = if warm { super::claude_warm::mismatch_reason(&parked.args, args) } else { "released" };
        preview.lock().unwrap().teardown_reason.get_or_insert_with(|| why.into());
        parked.close(id, why);
        end_live_tasks(preview, events, id);
        None
    }
    /// Keeps this turn's CLI for the next one.
    fn park_warm_claude(&mut self, parked: super::claude_warm::Parked) {
        self.claude_warm = Some(parked);
        self.check_warm_claude();
    }
    /// Ends the parked CLI, if any, and its control channel with it.
    fn drop_warm_claude(&mut self, why: &str) {
        if let Some(parked) = self.claude_warm.take() {
            self.preview.lock().unwrap().claude_control = None;
            parked.close(&self.id, why);
            end_live_tasks(&self.preview, &self.events, &self.id);
        }
    }
    /// PPM closed or cut this chat's CLI while it was answering the end of a background task (ppm/371): the chat is told
    /// itself, with what ended and the last lines of its output, behind any running turn. At most
    /// `MAX_BACKGROUND_WAKES_PER_HOUR` a chat; past it the wake is only logged and the chat's manager hears of the
    /// unanswered end through the chat alerts.
    /// `capped_account`: the label of the account at its usage cap that `why == "account_capped"` moved the chat off.
    fn wake_for_task_ends(&self, why: &str, capped_account: Option<&str>) {
        use super::background_wake as bw;
        let (ends, session) = {
            let mut p = self.preview.lock().unwrap();
            (std::mem::take(&mut p.task_ends), p.canonical.clone().unwrap_or_else(|| self.id.clone()))
        };
        if ends.is_empty() {
            // The CLI started a turn of its own for something else PPM did not hear of: nothing true to tell the chat.
            log_info!("chat", "session={session} CLI closed ({why}) with no background task end heard: no note sent");
            return;
        }
        let now = jiff::Timestamp::now().as_millisecond();
        let reason_text: String = match why {
            "idle_output" => "your CLI could not answer it: PPM had already set your CLI aside between turns and closed it when it started a turn of its own".into(),
            "account_capped" => format!(
                "the account your CLI ran on ({}) reached its usage cap, so PPM closed that CLI before it answered it, and any other background task of that CLI stopped with it; this turn runs on another account",
                capped_account.unwrap_or("its account")
            ),
            _ => "PPM had to close your CLI while it was opening a turn to answer it".into(),
        };
        let what: Vec<String> = ends.iter().map(|e| format!("{} {}", e.task_id, e.status)).collect();
        let reason = if what.is_empty() { format!("background task ended ({why})") } else { format!("background task ended ({why}): {}", what.join(", ")) };
        if !bw::background_wake_allowed(&bw::recent(), &session, now) {
            log_warn!("chat", "session={session} background wake skipped: {} a chat per hour already sent", bw::MAX_BACKGROUND_WAKES_PER_HOUR);
            bw::record(bw::WakeRecord { at: now, session_id: session.clone(), kind: "background", reason, outcome: "skipped: hourly cap".into() });
            for e in &ends {
                crate::tasks::child_alerts::background_task_ended(session.clone(), &e.task_id, Some(e.command.as_str()).filter(|c| !c.is_empty()), &e.status);
            }
            return;
        }
        let text = bw::background_message(&ends, &reason_text, bw::read_tail);
        let (server, project, id) = (self.server.clone(), self.project.clone(), self.id.clone());
        // A chat moved off a capped account whose note cannot be delivered is stopped for want of one, as before the move.
        let moved_off = (why == "account_capped").then(|| (capped_account.unwrap_or("its account").to_owned(), server.clone(), project.clone(), id.clone()));
        tokio::spawn(async move {
            let sent = deliver_system_note(server, project, id, "claude".into(), text).await;
            if let (Err(e), Some((label, server, project, id))) = (&sent, &moved_off) {
                for end in &ends {
                    crate::tasks::child_alerts::background_task_ended(session.clone(), &end.task_id, Some(end.command.as_str()).filter(|c| !c.is_empty()), &end.status);
                }
                let message = format!("{label} reached its usage cap, and PPM could not hand this chat on to another account: {}.\nSend a message, or press Continue, to go on.", e.1);
                if let Err(w) = crate::accounts::session_status::waiting(server, project, id, &message, crate::accounts::usage_caps::STOP_SUBTYPE).await {
                    log_warn!("chat", "session={session} hold report failed: {}", w.1);
                }
                crate::tasks::child_alerts::chat_held_by_account(&session, message.lines().next().unwrap_or(""));
            }
            // A wake no turn answers is told to the chat's manager, as the memory guard's is.
            if let (Ok(queued), Some(ports)) = (&sent, crate::assistant::telegram::ports::get()) {
                let _ = ports.lifecycle.send(crate::assistant::telegram::ports::Lifecycle::Woken {
                    session_id: session.clone(),
                    by: crate::assistant::telegram::ports::WokenBy::Background,
                    detail: format!("PPM told it {}", reason.trim_start_matches("background task ended ")),
                    queued: *queued,
                    sent_at: Some(now),
                });
            }
            let outcome = match sent {
                Ok(true) => "queued".to_owned(),
                Ok(false) => "delivered".to_owned(),
                Err(e) => format!("failed: {}", e.1),
            };
            log_info!("chat", "session={session} background wake {outcome} ({} task ends)", ends.len());
            bw::record(bw::WakeRecord { at: now, session_id: session, kind: "background", reason, outcome });
        });
    }
    /// The parked CLI goes for `why` and the session's warm state with it, as a TS teardown does: the next turn starts
    /// cold saying why, and its trace opens a new run. `aborted` records it as PPM's stop (`traceAbort`).
    fn release_warm_claude(&mut self, why: &str, aborted: bool) {
        if self.claude_warm.is_none() {
            return;
        }
        let trace_id = {
            let mut p = self.preview.lock().unwrap();
            p.warm = false;
            p.teardown_reason = Some(why.into());
            p.trace_run_ended = true;
            p.canonical.clone().unwrap_or_else(|| self.id.clone())
        };
        if aborted {
            crate::session_trace::record_server_event(&self.server, &trace_id, None, "server", "ws", Some(self.provider.as_str()),
                "turn_aborted", &json!({"type": "turn_aborted", "reason": why}));
        }
        self.drop_warm_claude(why);
    }
    /// A parked CLI's second: a session torn down elsewhere drops it, the last tab leaving applies the warm idle cap,
    /// and with no tab watching it goes once its prompt cache has lapsed (`scheduleSubprocessRelease`).
    fn check_warm_claude(&mut self) {
        let Some(parked) = self.claude_warm.as_mut() else { return };
        if !self.preview.lock().unwrap().warm {
            self.drop_warm_claude("released");
            return;
        }
        let tabless = self.events.receiver_count() == 0;
        let newly_tabless = tabless && !parked.tabless;
        parked.tabless = tabless;
        if tabless && jiff::Timestamp::now().as_millisecond() >= parked.cache_expires_ms() {
            self.release_warm_claude("cache_expired", true);
        } else if newly_tabless {
            self.server.chats.enforce_warm_idle_cap(&self.server);
        }
    }
    async fn next_idle_command(&mut self, rx: &mut CommandInbox) -> Option<Value> {
        use crate::antigravity::{
            acp::{map_acp_update, AcpIncoming},
            background_watch::{
                AUTO_CONTINUE_PROMPT, OUT_OF_TURN_CONTINUE_PROMPT, OUT_OF_TURN_MAX_EVENTS,
                OUT_OF_TURN_SETTLE_MS,
            },
            models::remember_agy_commands,
        };

        loop {
            if let Some(parked) = self.claude_warm.as_mut() {
                use super::claude_warm::Idle;
                match super::claude_warm::idle_wait(parked, rx.recv(self.queue.is_empty())).await {
                    Idle::Command(cmd) => return cmd,
                    Idle::Gone(why) => {
                        self.release_warm_claude(why, false);
                        // A parked CLI writes turn output only when it opened a turn of its own: the answer to a
                        // background task's end. It went with the CLI, so PPM tells the chat instead (ppm/371).
                        if why == "idle_output" {
                            self.wake_for_task_ends(why, None);
                        }
                    }
                    Idle::Tick => self.check_warm_claude(),
                    Idle::OwnTurn => {
                        // A restart decided while the chat sat idle (new permissions, another extension binding) comes before
                        // a turn under what the CLI was started with.
                        self.server.chats.restart_if_idle(&self.server, &self.project, &self.id);
                        if !self.preview.lock().unwrap().warm {
                            self.drop_warm_claude("released");
                        } else if self.parked_account_gone().await {
                            self.release_warm_claude("account_gone", false);
                        } else if let Some(parked) = self.claude_warm.as_mut() {
                            parked.own_turn = true;
                            return Some(json!({"type":"message","content":""}));
                        }
                    }
                    Idle::Frame(frame) => {
                        if frame["type"] == "system" && frame["subtype"] == "task_notification" {
                            if is_terminal_task_status(task_status(&frame)) {
                                note_task_end(&mut self.preview.lock().unwrap(), &frame);
                            }
                        } else {
                            self.native_suggestion(&frame);
                        }
                        self.check_warm_claude();
                    }
                }
                continue;
            }
            if self.acp.is_none() {
                return rx.recv(self.queue.is_empty()).await;
            }
            let queue_empty = self.queue.is_empty();
            let mut live = self.acp.take().unwrap();
            let has_watch = live.task_watch.is_some();
            let oot_deadline = live.out_of_turn_deadline;

            let action: Result<Option<Value>, bool> = tokio::select! {
                cmd = rx.recv(queue_empty) => Ok(cmd),
                fired = async {
                    live.task_watch.as_mut().unwrap().wait().await
                }, if has_watch => {
                    live.task_watch = None;
                    if fired && !live.continue_asked {
                        live.continue_asked = true;
                        live.out_of_turn_deadline = None;
                        self.open_turn_without_message(json!({"type": "user_message", "content": AUTO_CONTINUE_PROMPT}));
                        Ok(Some(json!({
                            "type": "message",
                            "content": AUTO_CONTINUE_PROMPT,
                            "clientMessageId": uuid::Uuid::new_v4().to_string(),
                            "_providerContinue": true,
                        })))
                    } else {
                        Err(true)
                    }
                }
                _ = async {
                    tokio::time::sleep_until(oot_deadline.unwrap()).await;
                }, if oot_deadline.is_some() => {
                    live.out_of_turn_deadline = None;
                    if !live.continue_asked && !live.out_of_turn.is_empty() {
                        live.continue_asked = true;
                        live.task_watch = None;
                        self.open_turn_without_message(json!({"type": "user_message", "content": OUT_OF_TURN_CONTINUE_PROMPT}));
                        Ok(Some(json!({
                            "type": "message",
                            "content": OUT_OF_TURN_CONTINUE_PROMPT,
                            "clientMessageId": uuid::Uuid::new_v4().to_string(),
                            "_providerContinue": true,
                        })))
                    } else {
                        Err(true)
                    }
                }
                ev = live.client.incoming.recv() => {
                    match ev {
                        Some(AcpIncoming::Notification { method, params }) if method == "session/update" => {
                            let update = &params["update"];
                            match update.get("sessionUpdate").and_then(Value::as_str) {
                                Some("available_commands_update") => {
                                    let cmds = update["availableCommands"].clone();
                                    let cwd_save = self.cwd.to_string_lossy().into_owned();
                                    let _ = api::db(self.server.clone(), move |db| {
                                        remember_agy_commands(db, &cwd_save, &cmds);
                                        Ok(())
                                    })
                                    .await;
                                }
                                Some("session_info_update") => {
                                    if let Some(title) = update
                                        .get("title")
                                        .and_then(Value::as_str)
                                        .map(str::trim)
                                        .filter(|t| !t.is_empty())
                                    {
                                        let short: String = title.chars().take(80).collect();
                                        self.state.lock().unwrap()["sessionTitle"] = json!(short);
                                    }
                                }
                                _ => {
                                    let mapped = map_acp_update(update, &mut live.out_of_turn_tools);
                                    if !mapped.is_empty() {
                                        let room = OUT_OF_TURN_MAX_EVENTS.saturating_sub(live.out_of_turn.len());
                                        live.out_of_turn.extend(mapped.into_iter().take(room));
                                        if !live.continue_asked && live.out_of_turn_deadline.is_none() {
                                            live.out_of_turn_deadline = Some(
                                                tokio::time::Instant::now()
                                                    + std::time::Duration::from_millis(OUT_OF_TURN_SETTLE_MS),
                                            );
                                        }
                                    }
                                }
                            }
                            Err(true)
                        }
                        Some(AcpIncoming::Request { id, method, .. }) => {
                            if method == "session/request_permission" {
                                let _ = live
                                    .client
                                    .rpc
                                    .respond(id, json!({"outcome": {"outcome": "cancelled"}}))
                                    .await;
                            } else {
                                live.client
                                    .rpc
                                    .respond_error(id, -32601, &format!("Method not found: {method}"))
                                    .await;
                            }
                            Err(true)
                        }
                        Some(AcpIncoming::Closed { .. }) | None => {
                            Err(false)
                        }
                        _ => Err(true),
                    }
                }
            };

            match action {
                Ok(cmd) => {
                    self.acp = Some(live);
                    return cmd;
                }
                Err(true) => {
                    self.acp = Some(live);
                }
                Err(false) => {
                    live.client.close().await;
                }
            }
        }
    }

    async fn execute_codex(&mut self,msg:Value,accepted:bool,rx:&mut CommandInbox)->io::Result<()> {
        if !is_valid_provider_session_id(Provider::Codex, &self.id) {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "Invalid session id"));
        }
        use rusqlite::OptionalExtension;
        let id=self.id.clone();let project=self.project.clone();
        let (mode,codex_model,codex_effort,thread,design,extension,sessions_on,tabs_on,assistant_cfg,codex_summary)=api::db(self.server.clone(),move|db|{
            db.execute("DELETE FROM chat_turn_stops WHERE id=?",[&id])?;
            let ai:Option<String>=db.query_row("SELECT value FROM settings WHERE key='ai'",[],|r|r.get(0)).optional()?;
            let mut ai:Value=serde_json::from_str(ai.as_deref().unwrap_or("{}"))?;
            // The chat's own thinking pick wins over the provider's budget (TS `opts?.thinkingBudget ?? configuredThinking`).
            super::session_thinking::apply(&mut ai,"codex",super::session_thinking::stored(db,&id)?);
            let thread:Option<String>=db.query_row("SELECT thread_id FROM codex_sessions WHERE id=? AND EXISTS(SELECT 1 FROM chat_sessions WHERE id=?1 AND project IS nullif(?2,'__assistant__') AND id NOT IN (SELECT id FROM internal_chats))",rusqlite::params![id,project],|r|r.get(0)).optional()?.flatten();
            let design=db.query_row("SELECT EXISTS(SELECT 1 FROM session_designs WHERE session_id=?)",[&id],|r|r.get::<_,bool>(0))?;
            let extension=db.query_row("SELECT EXISTS(SELECT 1 FROM extension_sessions WHERE id=?)",[&id],|r|r.get::<_,bool>(0))?;
            let assistant_cfg = if project == "__assistant__" {
                crate::assistant::settings::current(db)?
            } else {
                Value::Null
            };
            Ok((
                // The project's mode for new chats comes before the provider's default (`chatService.sendMessage`).
                match super::permission_mode::project_default_mode_for_session(db,&id){
                    Some(mode)=>Some(mode),
                    None=>super::prepare::config(db)?["providers"]["codex"]["permission_mode"].as_str().map(str::to_owned),
                },
                ai["providers"]["codex"]["model"].as_str().filter(|s| !s.is_empty()).map(str::to_owned),
                ai["providers"]["codex"]["effort"].as_str().filter(|s| !s.is_empty()).map(str::to_owned),
                thread,
                design,
                extension,
                // The session tools also carry the vault's, org's, and task-create's, as a Claude chat's do.
                crate::org::enabled(db).unwrap_or(false)
                    || crate::collab::any_enabled(&ai)
                    || (project != "__assistant__" && crate::collab::schedules::any_enabled(&ai))
                    || crate::vault::tools::any_enabled(&ai, project=="__assistant__", extension)
                    || crate::tasks::mcp_create::attach_for(db, &ai, &project, design, extension),
                crate::tab_tools::any_on(&ai),
                assistant_cfg,
                // TS `sendMessage`: a budget of 0 turns the summary off, anything else asks for it in full.
                if ai["providers"]["codex"]["thinking_budget_tokens"].as_f64()==Some(0.0) {"none"} else {"detailed"},
            ))
        }).await.map_err(|e|io::Error::other(e.1))?;
        let is_assistant = self.project == "__assistant__";
        let (assistant_model, assistant_effort) = if is_assistant {
            crate::assistant::persona::provider_defaults(&assistant_cfg, "codex")
        } else {
            (None, None)
        };
        let effective_codex_model = [msg["model"].as_str(), assistant_model.as_deref(), codex_model.as_deref()]
            .into_iter().flatten().map(str::trim)
            .find(|m| !m.is_empty() && !m.to_ascii_lowercase().starts_with("claude"))
            .map(str::to_owned);
        let effective_codex_effort = msg["effort"]
            .as_str()
            .filter(|s| !s.is_empty())
            .or(assistant_effort.as_deref())
            .or(codex_effort.as_deref())
            .map(str::to_owned);
        let mode=self.state.lock().unwrap()["permissionMode"].as_str().map(str::to_owned).or(mode);
        let active_mode=msg["permissionMode"].as_str().or(mode.as_deref()).unwrap_or("bypassPermissions");
        if msg["_collabExpectedMode"].as_str().is_some_and(|m|m!=active_mode){return Err(io::Error::other("The target permission mode changed before delivery"))}
        self.preview.lock().unwrap().start_turn_mode(live_mode_of(&self.project,active_mode));
        // Bypass brings its commands to PPM for the hard limits only while the switch is on when the thread starts.
        let codex_limits_in_bypass = super::smart::limits_in_bypass(&self.server, design);
        // The machine guard needs Codex's commands brought to PPM in Bypass too; when only the guard brings them, a
        // command it lets through is accepted at once, as Bypass would have run it.
        let codex_guard_on = crate::machine_guard::settings_now(&self.server).any_on();
        let codex_guard_only = codex_guard_on && !codex_limits_in_bypass && active_mode=="bypassPermissions" && self.project!="__assistant__";
        let mut params=match crate::codex::permission(msg.get("permissionMode"),mode.as_deref(),self.project=="__assistant__",codex_limits_in_bypass||codex_guard_on){
            Ok(v)=>v, Err(e)=>{self.emit(json!({"type":"error","message":e.1}));return Ok(());}
        };
        // Codex offers its blocking `request_user_input` only in Plan mode unless the thread turns this on; PPM never
        // starts Plan mode, so without it a chat could not ask the user with a card (`buildThreadParams`).
        params["config"][super::codex_user_input::DEFAULT_MODE_FLAG]=json!(true);
        // The policy this turn runs under: codex fixes it when the turn starts, and a mode change mid-turn stops the turn at a
        // safe point to go on in the new one (`CodexModeState`).
        let turn_policy=json!({"sandbox":params["sandbox"],"approvalPolicy":params["approvalPolicy"]});
        let mut mode_state=super::live_mode::CodexModeState::new(turn_policy.clone());
        let client=msg["clientMessageId"].as_str().unwrap_or("");
        if !accepted && !self.accept(&msg, false).await? {return Ok(());}
        self.state.lock().unwrap()["turnStop"]=Value::Null;
        self.trace_message(&msg);
        let initial_ctx = self.prepare_shared_context(&msg, design, extension, None).await;
        let mut initial_input = codex_turn_input(&msg, initial_ctx.as_deref());
        self.preview.lock().unwrap().teardown_reason = None;
        self.emit(json!({"type":"phase_changed","phase":"initializing"}));
        // TS `dailyGuardError`: a chat whose app-server the reference still holds (warm) checks its own account's daily
        // guard before every turn, and refuses the turn rather than moving to another account as a connect would.
        if self.preview.lock().unwrap().warm {
            if let Some(message) = crate::accounts::codex_turn_guard(self.server.clone(), self.id.clone()).await.map_err(|e| io::Error::other(e.1))? {
                let session = thread.clone().unwrap_or_else(|| self.id.clone());
                self.last_error = Some(message.clone());
                self.emit(json!({"type":"error","message":message}));
                self.record_provider_stop(&message, Some("error_during_execution")).await?;
                self.claude_done(json!({"type":"done","sessionId":session,"resultSubtype":"error_during_execution"}));
                return Ok(());
            }
        }
        // A chat the user opened is never held back by the Codex reserve; once a day it is told its account is past the line.
        if let Some(note) = crate::accounts::codex_reserve_notice(self.server.clone(), self.id.clone()).await {
            self.emit(json!({"type":"status_update","phase":"notice","message":note}));
        }
        let spec_access = if self.project == "__assistant__" {
            Some(crate::specs::mcp::Access::new_scoped(&self.server, &self.project, &self.id, false, true)?)
        } else if !design && !extension {
            Some(crate::specs::mcp::Access::new(&self.server, &self.project, &self.id,sessions_on)?)
        } else { None };
        if let Some(access) = &spec_access {
            if access.has_sessions() {params["config"]["mcp_servers.ppm_sessions"] = access.sessions_config();}
            if access.has_specs() {params["config"]["mcp_servers.ppm_specs"] = access.thread_config();}
        }
        let assistant_access=if self.project=="__assistant__"{Some(crate::assistant::mcp::Access::new(&self.server,&self.id)?)}else{None};
        if let Some(access)=&assistant_access{
            params["config"]["mcp_servers.ppm_assistant"]=access.config();
            params["developerInstructions"]=json!(crate::assistant::persona::build_instructions(&assistant_cfg, true));
        }
        let db_access = if spec_access.as_ref().is_some_and(|a| a.has_specs()) {crate::database::mcp::Access::offered(&self.server,&self.project,&self.id).await?} else {None};
        if let Some(access)=&db_access { params["config"]["mcp_servers.ppm_db"]=access.thread_config(); }
        let design_access=if design && !extension && self.project!="__assistant__"{Some(crate::design_mcp::Access::new(&self.server,&self.project,&self.id).await?)}else{None};
        if let Some(access)=&design_access{params["config"]["mcp_servers.ppm_design"]=access.thread_config();params["developerInstructions"]=json!(access.instructions);}
        let tab_access=if tabs_on && !design && !extension && self.project!="__assistant__"{Some(crate::tab_tools::Access::remote(&self.server,&self.id))}else{None};
        if let Some(access)=&tab_access{params["config"]["mcp_servers.ppm_tabs"]=access.thread_config();}
        self.preview.lock().unwrap().ppm_servers=Some(super::feature_hints::Attached{
            tabs:tab_access.is_some(),
            sessions:spec_access.as_ref().is_some_and(|a|a.has_sessions()),
            db:db_access.is_some(),
        });
        let mut account=match crate::accounts::session_login(self.server.clone(),self.id.clone(),"codex").await{
            Ok(account)=>account,
            Err(e) if crate::accounts::usage_caps::is_refusal(&e)=>{let session=thread.clone().unwrap_or_else(||self.id.clone());return self.refuse_capped(e.1,session).await;}
            Err(e)=>return Err(io::Error::other(e.1)),
        };
        let home=account.as_ref().map(|(_,home)|home.clone());
        if let (Some(dir),Some(id))=(&home,&thread){
            let (server,dir,cwd,id)=(self.server.clone(),std::path::PathBuf::from(dir),self.cwd.clone(),id.clone());
            tokio::task::spawn_blocking(move||super::rollout::localize(&server,&dir,&cwd,&id)).await.map_err(io::Error::other)??;
        }
        // The chat's token for the `ppm` its shells run, held as long as this turn's app-server runs.
        let chat_token = self.server.chat_cli_tokens.open(&self.id, &self.project);
        let mut codex_env = self.server.chat_child_env(&self.project);
        codex_env.push(chat_token.env());
        #[cfg(test)]
        let fake_cli=test_cli_for(&self.cwd);
        #[cfg(not(test))]
        let fake_cli:Option<std::ffi::OsString>=None;
        let selected_cli = match fake_cli { Some(cli) => cli, None => crate::codex::managed::resolve(&self.server).await? };
        let mut rpc=crate::codex::Client::open_with_cli_env(&selected_cli,&self.cwd,home.as_deref().map(std::path::Path::new),&codex_env).await?;
        if msg["mediaPaths"].as_array().is_some_and(|p| !p.is_empty()) {
            let cfg = crate::codex::managed::settings(&self.server).await?;
            if cfg["codex_media_enabled"] == false { return Err(io::Error::other("Audio/video attachments are disabled in Settings")); }
            let schema = crate::codex::managed::audio_schema(&selected_cli, &self.server.home).await?;
            let catalog = rpc.request("model/list", json!({})).await?;
            let audio = schema && super::media::model_audio(&catalog, effective_codex_model.as_deref().unwrap_or(""));
            let cap = cfg["codex_media_frame_cap"].as_u64().unwrap_or(40).clamp(1,120) as usize;
            let media = super::media::inputs(&self.server.home, &msg["mediaPaths"], audio, cap).await?;
            for item in media.iter().filter(|item|item["type"]=="text") {
                if let Some(note) = item["text"].as_str().filter(|s|s.starts_with("[Media attachment:")) {
                    self.emit(json!({"type":"status_update","phase":"media","message":note}));
                }
            }
            initial_input.as_array_mut().expect("Codex input array").extend(media);
        }
        if self.project!="__assistant__" {
            if let Err(refused)=super::codex_mcp_approval::plan_prompts(&mut rpc,&self.cwd,&mut params).await {
                rpc.close().await;
                return Err(io::Error::other(refused.refusal()));
            }
        }
        params["cwd"]=json!(self.cwd);
        if let Some(ref m) = effective_codex_model {params["model"]=json!(m);}
        // PPM reads history from the rollout; with it, the answer's one line can pass `codex.rs`'s limit.
        let method=if let Some(t)=&thread {params["threadId"]=json!(t);params["excludeTurns"]=json!(true);"thread/resume"}else{"thread/start"};
        let response=rpc.request(method,params.clone()).await?;
        self.preview.lock().unwrap().model=effective_codex_model.clone().or_else(||response["model"].as_str().map(str::to_owned));
        let canonical=response["thread"]["id"].as_str().ok_or_else(||io::Error::other("Codex returned no thread id"))?.to_owned();
        self.preview.lock().unwrap().canonical=Some(canonical.clone());
        // From here this turn's app-server holds the thread: a name sent to the chat reaches `thread/name/set` (`setThreadName`).
        let (name_tx,mut name_rx)=mpsc::unbounded_channel::<()>();
        self.preview.lock().unwrap().codex_name=Some(name_tx);
        let _name_slot=CodexNameSlot(self.preview.clone());
        let mut name_calls=std::collections::HashSet::<u64>::new();
        // A name given while no turn held the thread (or one that ended before reading it) goes now: the thread exists
        // here, and the app-server is the one this turn runs on.
        let held_name=self.preview.lock().unwrap().codex_name_held.take();
        if let Some(name)=held_name{
            if let Err(e)=rpc.request("thread/name/set",json!({"threadId":canonical,"name":name})).await{
                plog!(Warn, "codex", "[WARN] ", "thread={canonical} could not be named: {e}");
            }
        }
        // Mode changes for this turn (`Chats::follow_mode_live`), answered by the loop below, which owns the tool calls and the
        // approvals a safe point is judged by. Taken away, and a mode it was stopping for put in force, when the turn ends.
        let (mode_tx,mut mode_rx)=mpsc::unbounded_channel::<super::live_mode::CodexModeRequest>();
        self.preview.lock().unwrap().codex_mode=Some(mode_tx);
        let _mode_slot=CodexModeSlot(self.preview.clone());
        if self.id!=canonical{
            self.server.devices.rekey(&self.id,&canonical);
            if self.project=="__assistant__"{
                self.server.assistant_provenance.migrated(&self.id,&canonical);
                self.server.full_mode.migrated(&self.id,&canonical);
                self.server.sent_file_grants.migrated(&self.id,&canonical);
            }
        }
        if thread.is_none(){
            let project=self.project.clone();let id=self.id.clone();let target=canonical.clone();
            api::db(self.server.clone(),move|db|{
                let tx=db.transaction()?;
                tx.execute("INSERT OR IGNORE INTO chat_sessions(id,project,title,created) VALUES (?1,CASE WHEN ?2 IN ('__assistant__','__internal__') THEN NULL ELSE ?2 END,coalesce((SELECT title FROM assistant_sessions WHERE id=?1),'New Chat'),strftime('%Y-%m-%dT%H:%M:%fZ','now'))",rusqlite::params![id,project])?;
                let owner:String=tx.query_row("SELECT coalesce(project,CASE WHEN id IN (SELECT id FROM internal_chats) THEN '__internal__' ELSE '__assistant__' END) FROM chat_sessions WHERE id=?",[&id],|r|r.get(0))?;
                if owner!=project{return Err(api::Failure(StatusCode::NOT_FOUND,"Session not found".into()));}
                tx.execute("INSERT INTO codex_sessions VALUES (?,?) ON CONFLICT(id) DO UPDATE SET thread_id=excluded.thread_id",rusqlite::params![id,target])?;
                tx.commit()?;Ok(())
            }).await.map_err(|e|io::Error::other(e.1))?;
            self.emit(json!({"type":"session_migrated","oldSessionId":self.id,"newSessionId":canonical}));
        }
        self.store_mode(&msg).await?;
        // A refusal to act on before reading on: an `error` notification's params, or turn/start's own
        // error (then `true`), which the reference treats the same way.
        let codex_turn_origin = crate::assistant::full_mode::TurnOrigin::of_message(&msg);
        let mut refusal=None::<(Value,bool)>;
        let mut turn=String::new();
        let mut turn_params = json!({"threadId":canonical,"input":initial_input.clone()});
        if let Some(ref model) = effective_codex_model { turn_params["model"] = json!(model); }
        if let Some(ref effort) = effective_codex_effort {
            // A saved effort the model lacks (Max on a model topping out at High) runs at the nearest one it takes.
            turn_params["effort"] = json!(crate::chat::codex_catalog::fit_effort_cached(&self.server, effective_codex_model.as_deref().unwrap_or(""), effort));
        }
        turn_params["summary"] = json!(codex_summary);
        if is_assistant {
            let (switches, project_roots) = load_assistant_policy_inputs(&self.server).await?;
            let places = crate::assistant::private_paths::Places::live_for_cli(&self.server.home, false);
            let writable = (switches.act_on_own && codex_turn_origin.is_user())
                .then(|| crate::assistant::tool_policy::assistant_writable_roots(&project_roots, &places));
            let (approval_policy, sandbox_policy) =
                crate::assistant::shell_decision::assistant_turn_policy(writable.as_deref());
            turn_params["approvalPolicy"] = json!(approval_policy);
            turn_params["sandboxPolicy"] = sandbox_policy;
        }
        match rpc.request("turn/start", turn_params).await{
            Ok(start)=>{
                turn=start["turn"]["id"].as_str().ok_or_else(||io::Error::other("Codex returned no turn id"))?.to_owned();
                crate::accounts::session_status::resumed(self.server.clone(),self.id.clone()).await;
        self.emit(json!({"type":"turn_started","turnId":turn,"clientMessageId":client}));
                // TS `rememberTurnBinding` runs on every provider's `turn_started`: `waitForTurnBinding` resolves.
                super::turn_bindings::bound(client);
            }
            Err(e)=>refusal=Some((json!({"error":{"message":e.to_string()}}),true)),
        }
        self.emit(json!({"type":"phase_changed","phase":"thinking"}));
        struct PendingCodexApproval {
            rpc_id: Value,
            answer: super::codex_mcp_approval::CodexApprovalAnswer,
            tool: String,
            input: Value,
            /// The Smart hard limits the card showed.
            hard_limits: Vec<crate::smart_approval::types::HardLimitHit>,
        }
        let mut pending: HashMap<String, PendingCodexApproval> = HashMap::new();
        let cwd_str = self.cwd.to_string_lossy().into_owned();
        let is_extension_turn = msg["_extension"].is_string();
        // Smart approvals on this thread: the mode it started in, the requests waiting on the wider
        // read check or the judge (dropped when the turn is cancelled or the app-server replaced), and
        // the turn's tool calls, which the judge's marks name.
        let smart_project = self.project.clone();
        let smart_mode = active_mode.to_owned();
        let smart_chat = super::smart::SmartChat {
            provider: "codex",
            project_path: &cwd_str,
            project_name: &smart_project,
            mode: Some(&smart_mode),
            design,
            bound_by_extension: extension,
        };
        let (smart_tx, mut smart_rx) = mpsc::unbounded_channel::<(Value, super::smart::SmartOutcome)>();
        let mut smart_waiting: HashMap<String, (Value, super::codex_mcp_approval::CodexApprovalAnswer)> = HashMap::new();
        // Commands Bypass would run at once that wait in the machine's heavy-job queue first: the request's key, then
        // the queue's answer (a refusal, or None to run) and the call's item id.
        let (heavy_tx, mut heavy_rx) = mpsc::unbounded_channel::<(String, Option<String>, Option<String>)>();
        let mut heavy_waiting: HashMap<String, (Value, super::codex_mcp_approval::CodexApprovalAnswer)> = HashMap::new();
        let (heavy_cancel_tx, heavy_cancel_rx) = tokio::sync::watch::channel(false);
        struct CancelOnDrop(tokio::sync::watch::Sender<bool>);
        impl Drop for CancelOnDrop {
            fn drop(&mut self) {
                let _ = self.0.send(true);
            }
        }
        let _heavy_cancel = CancelOnDrop(heavy_cancel_tx);
        let _heavy_leases = crate::memory_guard::heavy_queue::SessionLeases {
            gate: self.server.memory_heavy_gate.clone(),
            session_id: self.id.clone(),
        };
        let mut turn_tool_uses = super::smart::TurnToolUses::default();
        let mut auto_approved_items = std::collections::HashSet::<String>::new();
        // The tool call each open approval request is about, by request id: a call only waiting for its card has not started,
        // so it does not hold a mode stop back (`atSafePoint`).
        let mut approval_items = HashMap::<String, String>::new();
        let mut usage=None;
        // Follow-ups steered into this turn, which a replay on another account is steered again, and
        // the turn/steer calls still waiting for an answer (the message, prepared input, and whether it is a replay).
        let mut steered_inputs=Vec::<(Value,Value)>::new();
        // A Stop was asked for: the interrupted turn ends with no `done` (TS kills the app-server and closes the channel).
        let mut stopped=false;
        let mut steer_calls=HashMap::<u64,(Value,Value,bool)>::new();
        // An `error` notification that is neither a refusal nor a retry notice is shown as the reference's mapper shows it.
        // `turn_error` is the error standing as the turn's last word (output after it clears it): the turn's stop at
        // `turn/completed`, as the reference's turn-stop reader reads an error row with no output after it before `done`.
        let mut turn_error=None::<String>;
        let mut visible_work = false;
        loop {
            if let Some((p,from_start))=refusal.take(){
                if let Some((id,_))=account.clone() {
                    let depleted = crate::accounts::codex_credit_hold::observe(&self.server,&id,&canonical,&p).await.map_err(|e|io::Error::other(e.1))?;
                    let refused = if depleted {
                        let lookup = id.clone();
                        let record = api::db(self.server.clone(),move |db| Ok(crate::accounts::store::account(db,"codex",&lookup)?.unwrap_or_default())).await.map_err(|e|io::Error::other(e.1))?;
                        Some(crate::accounts::codex_credit_hold::message(&record))
                    } else { crate::accounts::retry::codex_rejection(&self.server,&id,&p).await.map_err(|e|io::Error::other(e.1))? };
                    // The refused account is replaced: a new app-server on another account resumes
                    // the thread and is sent the same turn. The old one's remaining events are dropped.
                    if let Some(reason)=crate::accounts::retry::codex_refusal(&p).filter(|_| !visible_work) {
                        if let Some((next,dir,event))=crate::accounts::retry::codex_switch(self.server.clone(),canonical.clone(),id.clone(),reason).await.map_err(|e|io::Error::other(e.1))? {
                            self.emit(event);
                            let (server,path,cwd,thread)=(self.server.clone(),std::path::PathBuf::from(&dir),self.cwd.clone(),canonical.clone());
                            tokio::task::spawn_blocking(move||super::rollout::localize(&server,&path,&cwd,&thread)).await.map_err(io::Error::other)??;
                            rpc.close().await;
                            // The same Codex the turn opened with (the managed one, or a test's stand-in).
                            rpc=crate::codex::Client::open_with_cli_env(&selected_cli,&self.cwd,Some(std::path::Path::new(&dir)),&codex_env).await?;
                            // The new app-server loads the new account's config: its MCP servers are read again.
                            if !is_assistant {
                                if let Err(refused)=super::codex_mcp_approval::plan_prompts(&mut rpc,&self.cwd,&mut params).await {
                                    rpc.close().await;
                                    return Err(io::Error::other(refused.refusal()));
                                }
                            }
                            account=Some((next,dir));
                            pending.clear();steer_calls.clear();name_calls.clear();smart_waiting.clear();heavy_waiting.clear();turn_error=None;
                            // The replaced app-server's commands end with it: no `item/completed` will let their leases go.
                            self.server.memory_heavy_gate.release_session(&self.id, "Codex app-server replaced");
                            params["threadId"]=json!(canonical);
                            // Set here too: a new chat's turn opened with `thread/start`, whose params have none.
                            params["excludeTurns"]=json!(true);
                            rpc.request("thread/resume",params.clone()).await?;
                            let mut turn_params = json!({"threadId":canonical,"input":initial_input.clone()});
                            if let Some(ref model) = effective_codex_model {
                                turn_params["model"] = json!(model);
                            }
                            if let Some(ref effort) = effective_codex_effort {
                                turn_params["effort"] = json!(crate::chat::codex_catalog::fit_effort_cached(&self.server, effective_codex_model.as_deref().unwrap_or(""), effort));
                            }
                            turn_params["summary"] = json!(codex_summary);
                            if is_assistant {
                                let (switches, project_roots) = load_assistant_policy_inputs(&self.server).await?;
                                let places = crate::assistant::private_paths::Places::live_for_cli(&self.server.home, false);
                                let writable = (switches.act_on_own && codex_turn_origin.is_user())
                                    .then(|| crate::assistant::tool_policy::assistant_writable_roots(&project_roots, &places));
                                let (approval_policy, sandbox_policy) =
                                    crate::assistant::shell_decision::assistant_turn_policy(writable.as_deref());
                                turn_params["approvalPolicy"] = json!(approval_policy);
                                turn_params["sandboxPolicy"] = sandbox_policy;
                            }
                            match rpc.request("turn/start", turn_params).await{
                                Ok(start)=>{
                                    turn=start["turn"]["id"].as_str().ok_or_else(||io::Error::other("Codex returned no turn id"))?.to_owned();
                                    crate::accounts::session_status::resumed(self.server.clone(),self.id.clone()).await;
        self.emit(json!({"type":"turn_started","turnId":turn,"clientMessageId":client}));
                                    // TS `rememberTurnBinding` runs on every provider's `turn_started`: `waitForTurnBinding` resolves.
                                    super::turn_bindings::bound(client);
                                    // What was steered into the refused turn is steered into its replay.
                                    for (next, next_input) in std::mem::take(&mut steered_inputs){
                                        let call=rpc.call("turn/steer",json!({"threadId":canonical,"expectedTurnId":turn,"input":next_input.clone()})).await?;
                                        steer_calls.insert(call,(next,next_input,true));
                                    }
                                }
                                Err(e)=>refusal=Some((json!({"error":{"message":e.to_string()}}),true)),
                            }
                            continue;
                        }
                    }
                    if let Some(message)=refused {
                        self.last_error=Some(message.clone());
                        self.emit(json!({"type":"error","message":message}));
                        self.record_provider_stop(&message,Some("error_during_execution")).await?;
                        self.claude_done(json!({"type":"done","sessionId":canonical,"resultSubtype":"error_during_execution"}));
                        break;
                    }
                }
                if from_start {return Err(io::Error::other(p["error"]["message"].as_str().unwrap_or("Codex request failed").to_owned()));}
                if p["willRetry"]==true {self.emit(json!({"type":"status_update","phase":"retrying","message":super::codex_events::error_text(&p,256)}));}
                else {
                    // Not an account refusal (a model the account cannot use, a bad request): the turn fails with it.
                    let message=super::codex_events::error_text(&p,1024);
                    self.last_error.get_or_insert_with(||message.clone());
                    self.emit(json!({"type":"error","message":message}));
                    turn_error=Some(message);
                }
                continue;
            }
            // A new mode waits for the turn to reach a safe point: no tool call running (one only waiting for its card has not
            // started). Then the turn is interrupted, what is still open is declined and withdrawn, and the chat goes on in the
            // new mode once codex reports the turn over (`mode_continue`).
            let waiting_items:std::collections::HashSet<String>=approval_items.iter()
                .filter(|(request,_)|pending.contains_key(*request)||smart_waiting.contains_key(*request))
                .map(|(_,item)|item.clone()).collect();
            if !turn.is_empty() && mode_state.stop_due(&waiting_items) {
                log_info!("codex", "thread={canonical} safe point reached: stopping the turn for a new permission mode");
                // A call still waiting for its card is declined with the turn: its card leaves the slot and every device (the
                // chat asks again in the new mode, not behind a dead card), and a check Smart approvals still run for one finds
                // nothing to answer, so shows no card for it.
                let (cards,checking)=super::live_mode::drain_open(&mut pending,&mut smart_waiting);
                mode_state.withdraw(cards.iter().map(|(id,_)|id.clone()).chain(checking.iter().map(|(id,_)|id.clone())));
                let declines=cards.into_iter().map(|(id,entry)|(id,json!({"id":entry.rpc_id,"result":entry.answer.result(false)}))).collect::<Vec<_>>();
                decline_owned(declines,|frame|rpc.send_owned(&frame),Some(&self.trace),&self.live_card(),"mode_changed",OnFailure::Stop).await?;
                for (_,(rpc_id,answer)) in checking {
                    rpc.send(&json!({"id":rpc_id,"result":answer.result(false)})).await?;
                }
                rpc.call("turn/interrupt",json!({"threadId":canonical,"turnId":turn})).await?;
            }
            tokio::select!{
                command=rx.recv(false)=>{let Some(cmd)=command else{break;};match cmd["type"].as_str(){
                    Some("cancel")=>{
                        self.trace.lock().unwrap().server(json!({"type":"turn_aborted","reason":"ws_cancel"}));
                        self.pause_queue();
                        self.server.vault.broker.cancel_session(&self.id, "The call was cancelled before the user answered.");
                        self.cancel_db_changes();
                        let by = cmd["_cancelBy"].as_str().unwrap_or_else(|| if cmd["_fromUserSocket"] == true { "ws" } else { "user" });
                        self.cancel_origin=Some(by.to_owned());
                        {let mut state=self.state.lock().unwrap();self.cards.lock().unwrap().clear_all(&mut state,&self.events,"cancelled",true);}
                        pending.clear();
                        smart_waiting.clear();
                        stopped=true;
                        // A stop already sent for a mode change ends the turn: a second one could only come back as an error.
                        // One still waiting for its safe point is never sent now, the user's own interrupt standing for it.
                        if mode_state.user_stop() {
                            rpc.call("turn/interrupt",json!({"threadId":canonical,"turnId":turn})).await?;
                        }
                    }
                    Some("message"|"queue_send_now")=>{
                        use crate::assistant::full_mode::MessagePriority;
                        if cmd["type"]=="queue_send_now"{self.resume_queue();}
                        let explicit_now = cmd["type"] == "message" && cmd["priority"] == "now";
                        let prio = if cmd["type"] == "message" { MessagePriority::of_message(&cmd) } else { Some(MessagePriority::Now) };
                        if cmd["type"]=="message" {
                            if let Err(error) = crate::codex::permission(cmd.get("permissionMode"), mode.as_deref(), self.project=="__assistant__", false) {
                                self.emit(json!({"type":"error","message":error.1}));
                                continue;
                            }
                            if !self.accept_queued(&cmd).await? { continue; }
                            let supersede = cmd["_supersedeApproval"] == true;
                            if supersede {
                                self.cancel_ppm_approvals(PPM_APPROVAL_SUPERSEDED);
                                self.release_held_cards();
                                // FORCED-DECLINE: Codex's superseded cards.
                                let declines = pending.drain().map(|(id, entry)| {
                                    (id, json!({"id":entry.rpc_id,"result":entry.answer.result(false)}))
                                }).collect::<Vec<_>>();
                                decline_owned(declines, |frame| rpc.send_owned(&frame), Some(&self.trace), &self.live_card(), "superseded_by_message", OnFailure::Stop).await?;
                                let mut state = self.state.lock().unwrap();
                                self.cards.lock().unwrap().clear_all(&mut state, &self.events, "superseded_by_message", true);
                            }
                            self.enqueue(cmd);
                            if !pending.is_empty() || !matches!(prio, Some(MessagePriority::Now | MessagePriority::Next)) { continue; }
                            if explicit_now {
                                rpc.call("turn/interrupt",json!({"threadId":canonical,"turnId":turn})).await?;
                                continue;
                            }
                        }
                        while let Some((next,_))=self.unpaused_at(0){
                            if MessagePriority::of_message(next) == Some(MessagePriority::Later) { break; }
                            // A stop for a new mode is on its way (or sent): the message waits and opens the next turn, in the new mode,
                            // rather than being steered into a turn that is about to end in the old one.
                            if mode_state.stopping() { break; }
                            if next["mediaPaths"].as_array().is_some_and(|p| !p.is_empty()) || next["_extension"].is_string() || msg["_extension"].is_string() || next["permissionMode"].as_str().is_some_and(|m|m!=active_mode){
                                rpc.call("turn/interrupt",json!({"threadId":canonical,"turnId":turn})).await?;
                                break;
                            }
                            let next=self.take_queued().expect("queue front exists");
                            self.preview.lock().unwrap().origin=Some(crate::assistant::full_mode::TurnOrigin::of_message(&next));
                            self.trace_message(&next);
                            let steer_ctx = self.prepare_shared_context(&next, design, extension, self.live_ppm_servers()).await;
                            let steer_input = codex_turn_input(&next, steer_ctx.as_deref());
                            let call=rpc.call("turn/steer",json!({"threadId":canonical,"expectedTurnId":turn,"input":steer_input.clone()})).await?;
                            steer_calls.insert(call,(next,steer_input,false));
                        }}
                    // Codex is never given a queued entry before it is steered or the turn ends (TS: not native).
                    Some("queue_take_back")=>self.take_back_held(&cmd),
                    Some("queue_edit_start"|"queue_edit_cancel"|"queue_edit_release")=>{self.queue_edit(&cmd);}
                    Some("approval_response")=>{
                        let ack = self.take_ack(&cmd);
                        if rx.is_deleted(){
                            pending.clear();
                            let _ = send_ack(ack, ApprovalAck::Failed);
                        }else if let (Some(req_id), Some(token)) = (cmd["requestId"].as_str(), cmd["_claimToken"].as_u64()) {
                            let dispatch = DispatchGuard::begin(&self.cards, req_id, token);
                            if dispatch.is_none() {
                                let _ = send_ack(ack, ApprovalAck::Failed);
                            } else if let Some(entry) = pending.remove(req_id) {
                                let approved=cmd["approved"]==true;
                                let by = cmd["_answerBy"].as_str().map(str::to_owned)
                                    .or_else(|| (cmd["_fromUserSocket"] == true).then(|| "ws".into()))
                                    .or_else(|| is_extension_turn.then(|| "extension".into()));
                                let remember = (cmd["_recordRemember"] != false && !is_assistant && entry.tool != "AskUserQuestion")
                                    .then(|| {
                                        // Remembered only as a waiver of exactly the limits the card showed,
                                        // else the fixed rules' own (`rememberRequest`).
                                        let hard_limits = if entry.hard_limits.is_empty() {
                                            let smart = super::smart::smart_decision_for(&self.server, &smart_chat, &entry.tool, &entry.input);
                                            super::smart::asked_limits(smart.as_ref())
                                        } else {
                                            entry.hard_limits.clone()
                                        };
                                        RememberAnswer::new(
                                            &entry.tool,
                                            &entry.input,
                                            &cwd_str,
                                            &self.project,
                                            approved,
                                            cmd["_allowRemember"] == true,
                                            by.as_deref().unwrap_or("extension"),
                                        )
                                        .with_hard_limits(super::smart::categories(&hard_limits))
                                    });
                                let (trace, handoff, req, answered, data) =
                                    (self.trace.clone(), self.live_card(), req_id.to_owned(), cmd.clone(), cmd.get("data").cloned());
                                let frame = json!({"id":entry.rpc_id,"result":entry.answer.result_for(approved, &cmd)});
                                let dispatch = dispatch.expect("checked above");
                                // The write, its flush and the hand-off run in one task the actor cannot cancel (Hold 11).
                                let decided = send_decision(rpc.send_owned(&frame), dispatch, ack, move |ack| {
                                    // PROVIDER-ACCEPTED: the provider took the decision; no await before the hand-off (source-checked).
                                    trace.lock().unwrap().approval(&req, approved, data.as_ref());
                                    handoff.hand_off(&req, approved, by, None, remember, ack, &answered)
                                });
                                match decided.await {
                                    Ok(Ok((handed, _dispatch))) => self.finish_handed_off(handed).await,
                                    Ok(Err(e)) => {
                                        pending.insert(req_id.to_owned(), entry);
                                        return Err(e);
                                    }
                                    Err(_) => {
                                        pending.insert(req_id.to_owned(), entry);
                                        return Err(io::Error::other("the decision writer stopped"));
                                    }
                                }
                            } else {
                                self.finish_provider_card(req_id, Some(ResolvedCard::ended(false, "request_ended", true)));
                                let _ = send_ack(ack, ApprovalAck::Stale);
                            }
                        } else {
                            let _ = send_ack(ack, ApprovalAck::Stale);
                        }
                    },_=>{}
                }},
                Some(request)=mode_rx.recv()=>{
                    // The chat's mode changed while this turn runs: codex fixes a turn's policy when it starts, so the turn is
                    // stopped at the first safe point (checked at the top of the loop) and the chat goes on in the new mode.
                    use super::live_mode::{LiveSwitch,TakesEffect};
                    let policy=crate::codex::permission(Some(&json!(request.mode)),None,false,super::smart::limits_in_bypass(&self.server,design)||crate::machine_guard::settings_now(&self.server).any_on());
                    let waiting_items:std::collections::HashSet<String>=approval_items.iter()
                        .filter(|(request,_)|pending.contains_key(*request)||smart_waiting.contains_key(*request))
                        .map(|(_,item)|item.clone()).collect();
                    let answer=match policy {
                        // The user's Stop already ends this turn with no continue: the mode is the next message's.
                        Ok(_) if stopped=>LiveSwitch::next_turn(),
                        Ok(policy)=>{
                            if super::live_mode::needs_respawn_for_mode(&turn_policy,&policy) {
                                log_info!("codex", "thread={canonical} permission mode {} changes how the user's MCP servers are set up: the continue opens its app-server for it",request.mode);
                            }
                            mode_state.request(&request.mode,&policy,&waiting_items)
                        }
                        Err(e)=>LiveSwitch::Refused(e.1),
                    };
                    // A spawned agent holds the safe point back for as long as it runs: interrupting the turn could cut the agent's
                    // own command. Said as it is, to the caller and on the chat's status line.
                    if matches!(answer,LiveSwitch::Taken{takes_effect:TakesEffect::SafePoint,waiting_for_agent:true}) {
                        self.emit(json!({"type":"status_update","phase":"switching","message":"The new mode applies once the running agent finishes; until then this turn keeps its old mode."}));
                    }
                    let _=request.reply.send(answer);
                }
                Some(())=name_rx.recv()=>{
                    let held_name=self.preview.lock().unwrap().codex_name_held.take();
                    if let Some(name)=held_name{
                        match rpc.call("thread/name/set",json!({"threadId":canonical,"name":name})).await{
                            Ok(call)=>{name_calls.insert(call);}
                            Err(e)=>plog!(Warn, "codex", "[WARN] ", "thread={canonical} could not be named: {e}"),
                        }
                    }
                }
                Some((key, deny, item))=heavy_rx.recv()=>{
                    // The app-server that asked is gone (replaced on another account): a lease taken for it goes too.
                    let Some((rpc_id, answer)) = heavy_waiting.remove(&key) else {
                        if let Some(item) = item { self.server.memory_heavy_gate.call_finished(&self.id, &item); }
                        continue;
                    };
                    match deny {
                        None => rpc.send(&json!({"id":rpc_id,"result":answer.result(true)})).await?,
                        Some(reason) => {
                            log_warn!("heavy-gate", "session={} held a codex command", self.id);
                            rpc.send(&json!({"id":rpc_id,"result":answer.result(false)})).await?;
                            if !turn.is_empty() {
                                let text = format!("[PPM memory guard] Your last command was declined. {reason}");
                                rpc.call("turn/steer", json!({"threadId":canonical,"expectedTurnId":turn,"input":[{"type":"text","text":text,"text_elements":[]}]})).await?;
                            }
                        }
                    }
                },
                Some((mut request, outcome))=smart_rx.recv()=>{
                    let key = request["requestId"].as_str().unwrap_or("").to_owned();
                    // Withdrawn while it was checked (the turn was stopped for a new mode): its card is never shown.
                    if mode_state.is_withdrawn(&key) { continue; }
                    // The turn that asked is gone (cancelled, or its app-server replaced): nothing to answer.
                    let Some((rpc_id, answer)) = smart_waiting.remove(&key) else { continue; };
                    let tool_name = request["tool"].as_str().unwrap_or("").to_owned();
                    if let Some(row) = outcome.judgement {
                        self.trace.lock().unwrap().server(row);
                    }
                    let accept = json!({"id":rpc_id,"result":answer.result(true)});
                    match outcome.answer {
                        super::smart::SmartAnswer::Allow { source, reason } => {
                            rpc.send(&accept).await?;
                            self.trace_auto_answer(&key, &format!("smart:{source}"));
                            super::smart::log_smart_approved(&self.id, &tool_name, source, &reason);
                            if source == "judge" {
                                let call = turn_tool_uses.mark(&tool_name);
                                let (event, trace) = super::smart::judge_marks(&key, &tool_name, &reason, call.as_deref());
                                self.emit(event);
                                if let Some(row) = trace {
                                    self.trace.lock().unwrap().server(row);
                                }
                            }
                        }
                        super::smart::SmartAnswer::Rule(matched) => {
                            rpc.send(&accept).await?;
                            self.trace_auto_answer(&key, &format!("remembered_rule:{}", matched.id));
                            self.emit(json!({"type":"auto_approved","requestId":key,"tool":tool_name,"source":"rule","ruleId":matched.id,"label":matched.label}));
                        }
                        super::smart::SmartAnswer::Card { hard_limits, remember } => {
                            if let Some(rem) = remember {
                                request["remember"] = rem;
                            }
                            if !hard_limits.is_empty() {
                                request["hardLimits"] = json!(hard_limits);
                            }
                            pending.insert(key.clone(), PendingCodexApproval {
                                rpc_id,
                                answer,
                                tool: tool_name,
                                input: request["input"].clone(),
                                hard_limits,
                            });
                            self.approval_with(request, is_extension_turn, false);
                        }
                    }
                },
                frame=rpc.read()=>{let f=frame?;let p=&f["params"];let method=f["method"].as_str().unwrap_or("");
                    // Ahead of the guards below (`recordFileChangeBaselines`): a patch codex finished is on disk whatever becomes
                    // of the turn, and a spawned agent's patches belong to this session's review too.
                    if method=="item/completed"{
                        crate::basic::file_changes::codex_patch::record_file_change_baselines(&self.server,&canonical,&p["item"],&self.cwd);
                        // A command that waited in the heavy-job queue lets its lease go when it ends.
                        if let Some(item)=p["item"]["id"].as_str(){self.server.memory_heavy_gate.call_finished(&self.id,item);}
                    }
                    if let Some(foreign)=p["threadId"].as_str(){if foreign!=canonical{if method=="item/agentMessage/delta"{self.emit(json!({"type":"text","content":p["delta"],"parentToolUseId":format!("subagent-{foreign}")}));}if let Some(mut ev)=super::codex_events::reasoning_event(method,p){ev["parentToolUseId"]=json!(format!("subagent-{foreign}"));self.emit(ev);}if f.get("id").is_some(){rpc.send(&json!({"id":f["id"],"error":{"code":-32602,"message":"Unknown thread"}})).await?;}continue;}}
                    if f.get("id").is_some() && !method.is_empty(){
                        match method{
                            "execCommandApproval"|"applyPatchApproval"|"item/commandExecution/requestApproval"|"item/fileChange/requestApproval"|"mcpServer/elicitation/request"|"item/tool/requestUserInput"=>{
                                use super::codex_mcp_approval::CodexApprovalAnswer;
                                let legacy = method=="execCommandApproval"||method=="applyPatchApproval";
                                // An MCP tool asking to run (the user's servers are set to prompt) goes through the same
                                // pipeline as a command; any other elicitation is refused as before.
                                let answer = match super::codex_mcp_approval::codex_mcp_approval(method, p) {
                                    Some(approval) => CodexApprovalAnswer::Mcp(Box::new(approval)),
                                    // The model asking the user (`request_user_input`): PPM's question card, in every mode. It
                                    // skips the approval pipeline — a question is nothing Smart or a rule may answer.
                                    None if method == "item/tool/requestUserInput" => {
                                        let questions = super::codex_user_input::normalize_request(p);
                                        if questions.is_empty() {
                                            log_warn!("codex", "session={} request_user_input held no readable question; refused", self.id);
                                            rpc.send(&json!({"id":f["id"],"error":{"code":-32602,"message":super::codex_user_input::UNREADABLE_REQUEST}})).await?;
                                            continue;
                                        }
                                        let key=uuid::Uuid::new_v4().to_string();
                                        if let Some(item)=p["itemId"].as_str().filter(|item|!item.is_empty()){approval_items.insert(key.clone(),item.to_owned());}
                                        let input=json!({"questions":questions});
                                        let ev=json!({"type":"approval_request","requestId":key,"tool":"AskUserQuestion","input":input,"questions":questions});
                                        pending.insert(key, PendingCodexApproval {
                                            rpc_id: f["id"].clone(),
                                            answer: CodexApprovalAnswer::Questions(questions),
                                            tool: "AskUserQuestion".to_owned(),
                                            input,
                                            hard_limits: Vec::new(),
                                        });
                                        self.approval(ev, is_extension_turn);
                                        continue;
                                    }
                                    None if method.starts_with("mcpServer/") => {
                                        rpc.send(&json!({"id":f["id"],"error":{"code":-32601,"message":"Unsupported approval request"}})).await?;
                                        continue;
                                    }
                                    None if legacy => CodexApprovalAnswer::Legacy,
                                    None => CodexApprovalAnswer::V2,
                                };
                                let tool_label_owned = match &answer {
                                    CodexApprovalAnswer::Mcp(approval) => approval.tool().to_owned(),
                                    _ if method.contains("ommand") => crate::assistant::shell_decision::codex_shell_tool_name(&p["command"]).to_owned(),
                                    _ => "Edit".to_owned(),
                                };
                                let tool_label = tool_label_owned.as_str();
                                // The machine guard first, for every chat: a command this machine never runs is declined, and
                                // the reason is steered into the turn so the model learns the right way.
                                if method.contains("ommand") {
                                    let cwd = p["cwd"].as_str().filter(|c| !c.is_empty()).map(std::path::PathBuf::from).unwrap_or_else(|| std::path::PathBuf::from(&self.cwd));
                                    let line = crate::machine_guard::codex_command_line(&p["command"]);
                                    if let Some(refusal) = crate::machine_guard::refusal_for(&self.server, "Bash", &json!({"command": line}), &cwd).await {
                                        log_warn!("machine-guard", "session={} refused a codex command ({})", self.id, refusal.rule());
                                        self.note_paper_refusal(crate::assistant::shell_decision::codex_shell_tool_name(&p["command"]), &json!({"command": line}), &refusal.message());
                                        rpc.send(&json!({"id":f["id"],"result":answer.result(false)})).await?;
                                        if !turn.is_empty() {
                                            let text = format!("[PPM machine guard] Your last command was declined. {}", refusal.message());
                                            rpc.call("turn/steer", json!({"threadId":canonical,"expectedTurnId":turn,"input":[{"type":"text","text":text,"text_elements":[]}]})).await?;
                                        }
                                        continue;
                                    }
                                }
                                // A signed paper this chat presented for exactly this command (`paper_use`), once the machine
                                // guard let it: it runs without a card or the refusal a turn PPM opened on its own gets. Codex's
                                // answer cannot change the command, so a merge paper is used here only when the signed command
                                // pins its commit (`--match-head-commit`). A command that may be heavy keeps the ordinary road.
                                // A raw word list is never matched: joined back into one line, its words could read as a
                                // different command than the one that runs. Bypass runs the command anyway: no use is spent.
                                let paper_command = match crate::assistant::shell_decision::unwrap_codex_command(&p["command"]) {
                                    Some(u) => Some((if matches!(u.shell, crate::assistant::shell_decision::ShellKind::PowerShell) { "PowerShell" } else { "Bash" }, u.script)),
                                    None => p["command"].as_str().map(|c| (crate::assistant::shell_decision::codex_shell_tool_name(&p["command"]), c.to_owned())),
                                };
                                if let (Some((paper_tool, paper_command)), true, false) = (paper_command, method.contains("ommand") && !matches!(answer, CodexApprovalAnswer::Mcp(_)), codex_guard_only) {
                                    let paper_input = json!({"command": paper_command});
                                    let may_be_heavy = crate::memory_guard::heavy_queue::shell_request(&paper_input, None, &self.cwd, p["cwd"].as_str(), &self.id, &self.project, "codex").is_some();
                                    if !may_be_heavy {
                                        if let Some(spent) = crate::papers::gate::spend_for_call(&self.server, &self.id, paper_tool, &paper_input, crate::papers::conditions::Pin::None).await {
                                            rpc.send(&json!({"id":f["id"],"result":answer.result(true)})).await?;
                                            let request = p["itemId"].as_str().or(p["callId"].as_str()).unwrap_or("").to_owned();
                                            self.emit(crate::papers::gate::auto_approved_event(&request, paper_tool, &spent));
                                            continue;
                                        }
                                    }
                                }
                                if codex_guard_only && !matches!(answer, CodexApprovalAnswer::Mcp(_)) {
                                    // A heavy command waits its turn in the machine's queue before Bypass runs it.
                                    if method.contains("ommand") {
                                        let line = crate::machine_guard::codex_command_line(&p["command"]);
                                        let item = p["itemId"].as_str().or(p["callId"].as_str()).filter(|i| !i.is_empty()).map(str::to_owned);
                                        if let Some(req) = crate::memory_guard::heavy_queue::shell_request(&json!({"command": line}), item.as_deref(), &self.cwd, p["cwd"].as_str(), &self.id, &self.project, "codex") {
                                            let key = uuid::Uuid::new_v4().to_string();
                                            heavy_waiting.insert(key.clone(), (f["id"].clone(), answer));
                                            let (srv, tx, cancel) = (self.server.clone(), heavy_tx.clone(), heavy_cancel_rx.clone());
                                            tokio::spawn(async move {
                                                let deny = srv.memory_heavy_gate.check(&srv, req, cancel).await;
                                                let _ = tx.send((key, deny, item));
                                            });
                                            continue;
                                        }
                                    }
                                    rpc.send(&json!({"id":f["id"],"result":answer.result(true)})).await?;
                                    continue;
                                }
                                if is_assistant && !matches!(answer, CodexApprovalAnswer::Mcp(_)) {
                                    let (switches, project_roots) = load_assistant_policy_inputs(&self.server).await?;
                                    let places = crate::assistant::private_paths::Places::live_for_cli(&self.server.home, false);
                                    // Files the user sent this session from Telegram: a command reading one of them is a read.
                                    let granted = self.server.sent_file_grants.for_sessions(&[canonical.as_str()]);
                                    let (judged_method, judged_params, user_started) = (method.to_owned(), p.clone(), codex_turn_origin.is_user());
                                    // Off the async threads: a PowerShell command waits on PowerShell's own parser.
                                    let verdict = tokio::task::spawn_blocking(move || crate::assistant::shell_decision::codex_assistant_approval_answer(
                                        &judged_method,
                                        &judged_params,
                                        switches,
                                        user_started,
                                        project_roots,
                                        places,
                                        granted,
                                    )).await.unwrap_or_else(|e| crate::assistant::shell_decision::CodexApprovalAnswer::Card { reason: format!("the read-only check failed: {e}") });
                                    match verdict {
                                        crate::assistant::shell_decision::CodexApprovalAnswer::Accept { reason, item_id } => {
                                            if let Some(ref uid) = item_id {
                                                auto_approved_items.insert(uid.clone());
                                            }
                                            let decision = if legacy { "approved" } else { "accept" };
                                            rpc.send(&json!({"id":f["id"],"result":{"decision":decision}})).await?;
                                            record_assistant_auto_allow(
                                                &self.server,
                                                &canonical,
                                                (!turn.is_empty()).then_some(turn.as_str()),
                                                codex_turn_origin.channel(),
                                                "codex",
                                                tool_label,
                                                "readonly",
                                                &reason,
                                                item_id.as_deref(),
                                            );
                                            continue;
                                        }
                                        crate::assistant::shell_decision::CodexApprovalAnswer::Decline { .. } => {
                                            let decision = if legacy { "denied" } else { "decline" };
                                            rpc.send(&json!({"id":f["id"],"result":{"decision":decision}})).await?;
                                            continue;
                                        }
                                        crate::assistant::shell_decision::CodexApprovalAnswer::Card { .. } => {}
                                    }
                                }
                                let card_input = match &answer {
                                    CodexApprovalAnswer::Mcp(approval) => approval.card_input(),
                                    _ => super::remembered_approvals::codex_approval_input(method, p),
                                };
                                let key=uuid::Uuid::new_v4().to_string();
                                if let Some(item)=p["itemId"].as_str().filter(|item|!item.is_empty()){approval_items.insert(key.clone(),item.to_owned());}
                                let mut ev = json!({"type":"approval_request","requestId":key,"tool":tool_label,"input":card_input});
                                if codex_turn_origin.is_unattended() {
                                    self.refuse_unattended_card(tool_label, &card_input);
                                    rpc.send(&json!({"id":f["id"],"result":answer.result(false)})).await?;
                                    continue;
                                }
                                // PPM's approval pipeline (`ws/chat.ts`), as for Claude: Smart first, then a
                                // remembered rule, then the wider read check or the judge, then the card. An
                                // extension's turn nobody watches gets no Smart answer either: its card is
                                // declined at once.
                                let smart = if is_assistant {
                                    None
                                } else {
                                    super::smart::smart_decision_for(&self.server, &smart_chat, tool_label, &card_input)
                                };
                                let acting = !(is_extension_turn && self.events.receiver_count() == 0);
                                if acting {
                                    if let Some(crate::smart_approval::decision::SmartDecision::Allow { source, reason }) = &smart {
                                        rpc.send(&json!({"id":f["id"],"result":answer.result(true)})).await?;
                                        self.trace_approval_request(&ev);
                                        self.trace_auto_answer(&key, &format!("smart:{}", source.as_str()));
                                        super::smart::log_smart_approved(&self.id, tool_label, source.as_str(), reason);
                                        continue;
                                    }
                                }
                                let asked = super::smart::asked_limits(smart.as_ref());
                                if !is_assistant {
                                    if let Some(matched) = super::remembered_approvals::rule_for_limits(
                                        &self.server,
                                        tool_label,
                                        &card_input,
                                        &cwd_str,
                                        &self.project,
                                        is_extension_turn,
                                        &super::smart::categories(&asked),
                                    )
                                    .await
                                    {
                                        rpc.send(&json!({"id":f["id"],"result":answer.result(true)})).await?;
                                        self.trace_approval_request(&ev);
                                        self.trace_auto_answer(&key, &format!("remembered_rule:{}", matched.id));
                                        self.emit(json!({"type":"auto_approved","requestId":key,"tool":tool_label,"source":"rule","ruleId":matched.id,"label":matched.label}));
                                        continue;
                                    }
                                }
                                let judge = matches!(smart, Some(crate::smart_approval::decision::SmartDecision::Judge { .. }));
                                let shell_ask = matches!(&smart, Some(crate::smart_approval::decision::SmartDecision::Ask { hard_limits, .. }) if hard_limits.is_empty())
                                    && crate::memory_guard::heavy_gate::is_shell_tool(tool_label);
                                if acting && (judge || shell_ask) {
                                    self.trace_approval_request(&ev);
                                    let job = super::smart::SmartJob {
                                        server: self.server.clone(),
                                        session_id: self.id.clone(),
                                        request_id: key.clone(),
                                        tool: tool_label.to_owned(),
                                        input: card_input.clone(),
                                        project_path: cwd_str.clone(),
                                        project_name: self.project.clone(),
                                        judge,
                                        request: self.preview.lock().unwrap().requests.for_judge(),
                                        extension_turn: is_extension_turn,
                                    };
                                    smart_waiting.insert(key.clone(), (f["id"].clone(), answer));
                                    let tx = smart_tx.clone();
                                    tokio::spawn(async move {
                                        let outcome = super::smart::shell_check_then_answer(job).await;
                                        let _ = tx.send((ev, outcome));
                                    });
                                    continue;
                                }
                                let remember = if !is_assistant {
                                    super::remembered_approvals::offer_for_limits(
                                        &self.server,
                                        tool_label,
                                        &card_input,
                                        &cwd_str,
                                        &self.project,
                                        &super::smart::categories(&asked),
                                    )
                                    .await
                                } else {
                                    None
                                };
                                pending.insert(key.clone(), PendingCodexApproval {
                                    rpc_id: f["id"].clone(),
                                    answer,
                                    tool: tool_label.to_owned(),
                                    input: card_input.clone(),
                                    hard_limits: asked.clone(),
                                });
                                if let Some(rem) = remember {
                                    ev["remember"] = rem;
                                }
                                if !asked.is_empty() {
                                    ev["hardLimits"] = json!(asked);
                                }
                                self.approval(ev, is_extension_turn);
                            },_=>rpc.send(&json!({"id":f["id"],"error":{"code":-32601,"message":"Unsupported approval request"}})).await?
                        }
                        continue;
                    }

                    match method{
                        "account/rateLimits/updated"=>{
                            if let Some((id,_))=&account {
                                crate::accounts::codex_usage_cache::observe(&self.server,id,p).await;
                                crate::accounts::codex_credit_hold::observe(&self.server,id,&canonical,p).await.map_err(|e|io::Error::other(e.1))?;
                            }
                        }
                        "thread/tokenUsage/updated"=>{usage=super::codex_usage::turn(p,msg["model"].as_str().or(response["model"].as_str()).unwrap_or(""));}
                        "thread/compacted"=>{self.emit(json!({"type":"system","subtype":"compact_done"}));}
                        "item/started"|"item/completed"=>if let Some(mut ev)=super::codex_events::item_event(method,&p["item"]){
                            if ev["type"]=="tool_result" && ev["toolUseId"].as_str().is_some_and(|uid| auto_approved_items.remove(uid)) {
                                ev["autoApproved"] = json!("readonly");
                            }
                            if ev["type"]=="tool_use" {
                                visible_work = true;
                                turn_tool_uses.called(ev["tool"].as_str().unwrap_or(""), ev["toolUseId"].as_str().unwrap_or(""));
                                turn_error=None;
                            }
                            // The calls that have started and not finished: a mode stop waits for them (a spawned agent too).
                            // An inline async question is no call in flight: it never gets a result to finish it.
                            match (ev["type"].as_str(),ev["toolUseId"].as_str()) {
                                (Some("tool_use"),_) if ev["tool"]=="RequestUserInput" => {}
                                (Some("tool_use"),Some(id))=>mode_state.tool_started(id),
                                (Some("tool_result"),Some(id))=>mode_state.tool_finished(id),
                                _=>{}
                            }
                            self.emit(ev);
                        },
                        "item/agentMessage/delta"=>{visible_work=true;turn_error=None;self.emit(json!({"type":"phase_changed","phase":"streaming"}));self.emit(json!({"type":"text","content":p["delta"]}));}
                        "item/reasoning/textDelta"|"item/reasoning/summaryTextDelta"|"item/reasoning/summaryPartAdded"=>{
                            if let Some(ev)=super::codex_events::reasoning_event(method,p){self.emit_thinking(ev,true);}
                        }
                        "turn/completed"=>{
                            // Some app-server versions report depletion only on the terminal event.
                            if account.is_some() && crate::accounts::codex_credit_hold::depletion(&p["turn"]).is_some() {
                                refusal=Some((p["turn"].clone(),false));
                                continue;
                            }
                            // The turn is over, finished or interrupted: its commands are too, whether or not an
                            // `item/completed` said so.
                            self.server.memory_heavy_gate.turn_ended(&self.id);
                            // A failed turn's own error is shown, picked and redacted as a notification's is, unless it repeats the
                            // error still standing as the turn's last word (deviation: the reference never reads `turn.error`).
                            if p["turn"]["error"]["message"].is_string() {
                                let err=super::codex_events::error_text(&p["turn"],1024);
                                if turn_error.as_deref()!=Some(err.as_str()) {self.last_error=Some(err.clone());self.emit(json!({"type":"error","message":err}));turn_error=Some(err);}
                            }
                            // `done` stays `success`, as the reference's mapper sends it: the error before it is what fails the turn.
                            if let Some(err)=turn_error.take(){self.record_provider_stop(&err,Some("success")).await?;}
                            else if !stopped && p["turn"]["status"]=="completed" { self.clear_provider_stop().await?; self.last_error=None; }
                            let mut done=json!({"type":"done","sessionId":canonical,"resultSubtype":"success"});
                            if let Some(value)=usage.take(){
                                let (thread,mut row,account_id)=(canonical.clone(),value.clone(),account.as_ref().map(|(id,_)|id.clone()));
                                let recorded=api::db(self.server.clone(),move|db|{
                                    if let Some(id)=account_id{
                                        let record=crate::accounts::store::account(db,"codex",&id)?.unwrap_or(Value::Null);
                                        row["accountId"]=json!(id);
                                        if let Some(label)=record["label"].as_str(){row["accountLabel"]=json!(label);}
                                    }
                                    Ok(crate::basic::turn_usage::insert(db,&thread,&row)?)
                                }).await;
                                if let Err(e)=recorded{log_warn!("usage","session={canonical} failed to persist codex usage: {}",e.1);}
                                done["usage"]=value;
                            }
                            if let Some(access)=&design_access{access.schedule_snapshot(&self.server,&self.cwd);}
                            // Warm before the idle phase goes out: a mode picked the moment the chat shows idle must find a chat
                            // that keeps its subprocess for the next turn, or it is dropped (ppm/189).
                            self.preview.lock().unwrap().warm = true;
                            if stopped {self.stopped_idle();} else {self.claude_done(done);}
                            // The turn that kept the old policy is over, whichever way it ended: the mode a stop was asked for is in
                            // force now (`mode_applied`). A turn really interrupted for it is continued in it, unless the user's own
                            // message is queued behind it (that one continues the chat, in the new mode).
                            let mode_end=mode_state.turn_over();
                            {
                                let mut preview=self.preview.lock().unwrap();
                                if mode_end.applied.is_some() {preview.mode_applied();}
                                if let Some(next)=mode_end.stopped_for.filter(|_|!stopped && self.queue.is_empty()) {preview.mode_continue=Some(next);}
                            }
                            self.server.chats.restart_if_idle(&self.server, &self.project, &self.id);
                            break;}
                        "error"=>refusal=Some((p.clone(),false)),
                        // A steered message joins the running turn once Codex takes it: the turn is named
                        // for it, as for a message of its own. A replay's steer names nothing.
                        // `thread/name/set`'s answer: a codex build that lacks the method is a warning, never a chat error.
                        "" if f["id"].as_u64().is_some_and(|id|name_calls.contains(&id))=>{
                            name_calls.remove(&f["id"].as_u64().unwrap());
                            if let Some(error)=f.get("error"){plog!(Warn, "codex", "[WARN] ", "thread={canonical} could not be named: {}",error["message"].as_str().unwrap_or("Codex request failed"));}
                        }
                        "" if f["id"].as_u64().is_some_and(|id|steer_calls.contains_key(&id))=>{
                            let (next,next_input,replay)=steer_calls.remove(&f["id"].as_u64().unwrap()).unwrap();
                            if let Some(error)=f.get("error"){self.emit(json!({"type":"error","message":error["message"]}));}
                            else{
                                if !replay{
                                    crate::accounts::session_status::resumed(self.server.clone(),self.id.clone()).await;
        self.emit(json!({"type":"turn_started","turnId":turn,"clientMessageId":next["clientMessageId"]}));
                                    if let Some(client)=next["clientMessageId"].as_str(){super::turn_bindings::bound(client);}
                                }
                                steered_inputs.push((next,next_input));
                            }
                        }
                        "" if f.get("error").is_some()=>self.emit(json!({"type":"error","message":f["error"]["message"]})),_=>{}
                    }
                }
            }
        }
        rpc.close().await; Ok(())
    }

    async fn execute_antigravity(
        &mut self,
        msg: Value,
        accepted: bool,
        rx: &mut CommandInbox,
    ) -> io::Result<()> {
        if !is_valid_provider_session_id(Provider::Antigravity, &self.id) {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "Invalid session id"));
        }
        use crate::antigravity::{
            acp::{
                acp_mode_for, acp_prompt_blocks, acp_system_prompt_append, acp_tool_card,
                acp_turn_usage, agy_store_args, is_compact_command, map_acp_update,
                permission_outcome, stop_reason_events, AcpClient, AcpIncoming, AcpToolState,
                LiveAcp, ACP_CONTROL_TIMEOUT_MS, ACP_LOAD_TIMEOUT_MS, CANCEL_GRACE_MS,
            },
            history::{all_brain_dirs, find_transcript_path},
            models::{
                parse_agy_models, remember_agy_commands, remember_agy_models, resolve_model_id,
                stored_agy_models,
            },
        };
        use rusqlite::OptionalExtension;

        if let Some(explicit) = msg.get("permissionMode").filter(|v| !v.is_null()) {
            if !matches!(
                explicit.as_str(),
                Some("default" | "acceptEdits" | "plan" | "bypassPermissions")
            ) {
                self.emit(json!({"type": "error", "message": "Invalid permission mode"}));
                return Ok(());
            }
        }

        let client_id = msg["clientMessageId"].as_str().unwrap_or("").to_owned();
        if !accepted && !self.accept(&msg, false).await? {
            return Ok(());
        }
        self.trace_message(&msg);
        self.emit(json!({"type": "phase_changed", "phase": "initializing"}));

        let id = self.id.clone();
        let project = self.project.clone();
        let ppm_home = self.server.home.clone();
        let (ai, cfg, known_acp_id, brain_dirs, stored_models, design, extension, org_on, task_attach) = api::db(self.server.clone(), move |db| {
            db.execute(
                "INSERT INTO chat_sessions(id,project,title,created) VALUES (?1,CASE WHEN ?2 IN ('__assistant__','__internal__') THEN NULL ELSE ?2 END,'New Chat',strftime('%Y-%m-%dT%H:%M:%fZ','now')) ON CONFLICT(id) DO NOTHING",
                rusqlite::params![id, project],
            )?;
            let owner: String = db.query_row(
                "SELECT coalesce(project,CASE WHEN id IN (SELECT id FROM internal_chats) THEN '__internal__' ELSE '__assistant__' END) FROM chat_sessions WHERE id=?",
                [&id],
                |r| r.get(0),
            )?;
            if owner != project {
                return Err(api::Failure(StatusCode::NOT_FOUND, "Session not found".into()));
            }
            db.execute(
                "INSERT OR IGNORE INTO other_chat_providers(id,provider) VALUES(?,'antigravity')",
                [&id],
            )?;
            db.execute(
                "INSERT OR IGNORE INTO antigravity_sessions(id) VALUES(?)",
                [&id],
            )?;
            db.execute("DELETE FROM chat_turn_stops WHERE id=?", [&id])?;
            let ai = super::prepare::config(db)?;
            let acp_id: Option<String> = db
                .query_row(
                    "SELECT acp_id FROM antigravity_sessions WHERE id=?",
                    [&id],
                    |r| r.get(0),
                )
                .optional()?
                .flatten();
            let design = db.query_row(
                "SELECT EXISTS(SELECT 1 FROM session_designs WHERE session_id=?)",
                [&id],
                |r| r.get::<_, bool>(0),
            )?;
            let extension = db.query_row(
                "SELECT EXISTS(SELECT 1 FROM extension_sessions WHERE id=?)",
                [&id],
                |r| r.get::<_, bool>(0),
            )?;
            let org_on = crate::org::enabled(db).unwrap_or(false);
            let task_attach = crate::tasks::mcp_tools::attach_for(db, &ai, &project, design, extension);
            let dirs = all_brain_dirs(db, &ppm_home);
            let stored = stored_agy_models(db);
            let mut cfg = ai["providers"]["antigravity"].clone();
            // The project's mode for new chats comes before the provider's default (`chatService.sendMessage`).
            if let Some(mode) = super::permission_mode::project_default_mode_for_session(db, &id) {
                cfg["permission_mode"] = json!(mode);
            }
            Ok((ai, cfg, acp_id, dirs, stored, design, extension, org_on, task_attach))
        })
        .await
        .map_err(|e| io::Error::other(e.1))?;

        // A warm ACP session has the servers it was opened with; a new one gets what the settings give.
        let live_servers = if self.acp.is_some() { self.live_ppm_servers() } else { None };
        let initial_ctx = self.prepare_shared_context(&msg, design, extension, live_servers).await;

        self.state.lock().unwrap()["turnStop"] = Value::Null;
        self.store_mode(&msg).await?;

        // Drop a warm ACP client if it died while idle between turns.
        if let Some(ref mut live) = self.acp {
            live.task_watch = None;
            live.out_of_turn_deadline = None;
            let mut dead = live.client.rpc.is_closed();
            while let Ok(ev) = live.client.incoming.try_recv() {
                match ev {
                    AcpIncoming::Closed { .. } => {
                        dead = true;
                        break;
                    }
                    AcpIncoming::Notification { method, params }
                        if method == "session/update"
                            && params.pointer("/update/sessionUpdate").and_then(Value::as_str)
                                == Some("available_commands_update") =>
                    {
                        let cmds = params["update"]["availableCommands"].clone();
                        let cwd_str = self.cwd.to_string_lossy().into_owned();
                        let _ = api::db(self.server.clone(), move |db| {
                            remember_agy_commands(db, &cwd_str, &cmds);
                            Ok(())
                        })
                        .await;
                    }
                    _ => {}
                }
            }
            if dead {
                self.acp.take();
            }
        }

        // The model this turn runs on names the quota group whose usage caps apply (the message's, else the chat's own).
        let turn_model: Option<String> = {
            let given = super::session_picks::given_model(&msg["model"]).map(str::to_owned);
            let id = self.id.clone();
            api::db(self.server.clone(), move |db| Ok(given.or(super::session_picks::stored(db, &id)?.0))).await.ok().flatten()
        };
        // A warm `agy acp` keeps its account until it closes, so a cap reached since is checked here, at the turn's start:
        // the process is closed and the account chosen again (an account that holds this chat's history refuses instead).
        if self.acp.is_some() && self.agy_account_capped(turn_model.as_deref()).await {
            if let Some(mut live) = self.acp.take() {
                live.client.close().await;
            }
        }

        // Open a fresh `agy acp` process if none is warm.
        if self.acp.is_none() {
            let target_id = known_acp_id.clone().unwrap_or_else(|| self.id.clone());
            let existing = find_transcript_path(&target_id, &brain_dirs);
            let account = match crate::antigravity::resolve_account_for_session(
                &self.server,
                &self.id,
                existing.as_ref().map(|e| e.brain_dir.as_path()),
                turn_model.as_deref(),
            )
            .await
            {
                Ok(account) => account,
                Err(message) => {
                    let session = self.id.clone();
                    return self.refuse_capped(message, session).await;
                }
            };
            if let Some(ref acc) = account {
                self.emit(json!({
                    "type": "account_info",
                    "accountId": acc["id"],
                    "accountLabel": crate::antigravity::format_label(acc),
                }));
            }
            let acct_home = account
                .as_ref()
                .and_then(|a| a["home"].as_str())
                .filter(|h| !h.is_empty())
                .map(PathBuf::from);
            let effective_home = acct_home
                .clone()
                .or_else(|| std::env::var_os("HOME").map(PathBuf::from))
                .unwrap_or_default();
            let store_args = agy_store_args(
                &effective_home,
                existing.as_ref().map(|e| e.brain_dir.as_path()),
            );

            // The chat's token for the `ppm` its shells run, kept with the ACP process (`LiveAcp`).
            let chat_token = self.server.chat_cli_tokens.open(&self.id, &self.project);
            let mut agy_env = self.server.chat_child_env(&self.project);
            agy_env.push(chat_token.env());
            #[cfg(test)]
            let fake_cli = test_cli_for(&self.cwd).map(PathBuf::from);
            #[cfg(not(test))]
            let fake_cli: Option<PathBuf> = None;
            let mut client = match AcpClient::spawn_with_env(
                fake_cli.as_deref(),
                &self.cwd,
                acct_home.as_deref(),
                acct_home.is_some(),
                &store_args,
                &agy_env,
            ) {
                Ok(c) => c,
                Err(e) => {
                    let message = format!("Antigravity connection failed: {e}");
                    self.last_error = Some(message.clone());
                    self.emit(json!({"type": "error", "message": message}));
                    self.claude_done(json!({
                        "type": "done",
                        "sessionId": target_id,
                        "resultSubtype": "error_during_execution",
                    }));
                    return Ok(());
                }
            };

            let init_res = client
                .rpc
                .request(
                    "initialize",
                    json!({
                        "protocolVersion": 1,
                        "clientCapabilities": {
                            "fs": {"readTextFile": false, "writeTextFile": false},
                            "terminal": false
                        },
                        "clientInfo": {"name": "ppm", "version": "0.0.0"}
                    }),
                    Some(ACP_CONTROL_TIMEOUT_MS),
                )
                .await;
            if let Err(e) = init_res {
                client.close().await;
                let message = format!("Antigravity connection failed: {e}");
                self.last_error = Some(message.clone());
                self.emit(json!({"type": "error", "message": message}));
                self.claude_done(json!({
                    "type": "done",
                    "sessionId": target_id,
                    "resultSubtype": "error_during_execution",
                }));
                return Ok(());
            }

            let ppm_tools = !design && !extension && self.project != "__assistant__";
            let specs_on = ppm_tools && crate::specs::mcp::any_spec_enabled(&ai);
            let sessions_on = super::claude_spawn::antigravity_sessions_on(&ai, ppm_tools, org_on, task_attach, &self.project, extension);
            let mut spec_access = if specs_on || sessions_on {
                Some(crate::specs::mcp::Access::new_scoped(
                    &self.server,
                    &self.project,
                    &self.id,
                    specs_on,
                    sessions_on,
                )?)
            } else {
                None
            };
            let db_access = if ppm_tools {
                crate::database::mcp::Access::offered(&self.server, &self.project, &self.id)
                    .await?
            } else {
                None
            };
            let tab_access = if ppm_tools && crate::tab_tools::any_on(&ai) {
                Some(crate::tab_tools::Access::remote(&self.server, &self.id))
            } else {
                None
            };
            // The ACP session keeps these servers for as long as it stays warm, whatever the settings say later.
            self.preview.lock().unwrap().ppm_servers = Some(super::feature_hints::Attached {
                tabs: tab_access.is_some(),
                sessions: spec_access.as_ref().is_some_and(|a| a.has_sessions()),
                db: db_access.is_some(),
            });
            let mut mcp_list: Vec<Value> = Vec::new();
            if let Some(ref tab_acc) = tab_access {
                mcp_list.push(tab_acc.acp_descriptor());
            }
            if let Some(ref db_acc) = db_access {
                mcp_list.push(db_acc.acp_descriptor());
            }
            if let Some(ref spec_acc) = spec_access {
                spec_acc.mark_antigravity();
                mcp_list.extend(spec_acc.acp_descriptors());
            }
            let mcp_servers = Value::Array(mcp_list);
            let opened_at_ms = jiff::Timestamp::now().as_millisecond();
            let cwd_str = self.cwd.to_string_lossy().into_owned();
            let open_res: Result<(String, Value), String> = if existing.is_some() {
                // Run session/load while draining and dropping all replayed session/update events!
                let rpc = client.rpc.clone();
                let load_params = json!({
                    "sessionId": target_id,
                    "cwd": cwd_str,
                    "mcpServers": mcp_servers,
                });
                let mut load_fut = Box::pin(rpc.request(
                    "session/load",
                    load_params,
                    Some(ACP_LOAD_TIMEOUT_MS),
                ));
                let loaded = loop {
                    tokio::select! {
                        biased;
                        ev = client.incoming.recv() => {
                            match ev {
                                Some(AcpIncoming::Notification { method, params })
                                    if method == "session/update" =>
                                {
                                    if params.pointer("/update/sessionUpdate").and_then(Value::as_str)
                                        == Some("available_commands_update")
                                    {
                                        let cmds = params["update"]["availableCommands"].clone();
                                        let cwd_save = cwd_str.clone();
                                        let _ = api::db(self.server.clone(), move |db| {
                                            remember_agy_commands(db, &cwd_save, &cmds);
                                            Ok(())
                                        })
                                        .await;
                                    }
                                    // Replay notifications during session/load are intentionally dropped.
                                }
                                Some(AcpIncoming::Request { id: req_id, method, .. }) => {
                                    client
                                        .rpc
                                        .respond_error(req_id, -32601, &format!("Method not found: {method}"))
                                        .await;
                                }
                                Some(AcpIncoming::Closed { .. }) | None => {
                                    break Err("agy exited".into());
                                }
                                _ => {}
                            }
                        }
                        res = &mut load_fut => {
                            // Drain any remaining replay notifications queued ahead of the session/load response.
                            while let Ok(ev) = client.incoming.try_recv() {
                                if let AcpIncoming::Notification { method, params } = ev {
                                    if method == "session/update"
                                        && params.pointer("/update/sessionUpdate").and_then(Value::as_str)
                                            == Some("available_commands_update")
                                    {
                                        let cmds = params["update"]["availableCommands"].clone();
                                        let cwd_save = cwd_str.clone();
                                        let _ = api::db(self.server.clone(), move |db| {
                                            remember_agy_commands(db, &cwd_save, &cmds);
                                            Ok(())
                                        })
                                        .await;
                                    }
                                }
                            }
                            break res;
                        }
                    }
                };
                loaded.map(|v| (target_id.clone(), v))
            } else {
                let mut params = json!({
                    "cwd": cwd_str,
                    "mcpServers": mcp_servers,
                });
                if let Some(append) = acp_system_prompt_append(
                    cfg["system_prompt"].as_str(),
                    initial_ctx.as_deref(),
                    None,
                ) {
                    params["_meta"] = json!({"antigravity": {"systemPrompt": {"append": append}}});
                }
                let rpc = client.rpc.clone();
                let mut new_fut =
                    Box::pin(rpc.request("session/new", params, Some(ACP_CONTROL_TIMEOUT_MS)));
                let created = loop {
                    tokio::select! {
                        biased;
                        ev = client.incoming.recv() => {
                            match ev {
                                Some(AcpIncoming::Notification { method, params })
                                    if method == "session/update"
                                        && params.pointer("/update/sessionUpdate").and_then(Value::as_str)
                                            == Some("available_commands_update") =>
                                {
                                    let cmds = params["update"]["availableCommands"].clone();
                                    let cwd_save = cwd_str.clone();
                                    let _ = api::db(self.server.clone(), move |db| {
                                        remember_agy_commands(db, &cwd_save, &cmds);
                                        Ok(())
                                    })
                                    .await;
                                }
                                Some(AcpIncoming::Request { id: req_id, method, .. }) => {
                                    client
                                        .rpc
                                        .respond_error(req_id, -32601, &format!("Method not found: {method}"))
                                        .await;
                                }
                                Some(AcpIncoming::Closed { .. }) | None => {
                                    break Err("agy exited".into());
                                }
                                _ => {}
                            }
                        }
                        res = &mut new_fut => {
                            while let Ok(ev) = client.incoming.try_recv() {
                                if let AcpIncoming::Notification { method, params } = ev {
                                    if method == "session/update"
                                        && params.pointer("/update/sessionUpdate").and_then(Value::as_str)
                                            == Some("available_commands_update")
                                    {
                                        let cmds = params["update"]["availableCommands"].clone();
                                        let cwd_save = cwd_str.clone();
                                        let _ = api::db(self.server.clone(), move |db| {
                                            remember_agy_commands(db, &cwd_save, &cmds);
                                            Ok(())
                                        })
                                        .await;
                                    }
                                }
                            }
                            break res;
                        }
                    }
                };
                match created {
                    Ok(opened) => match opened
                        .get("sessionId")
                        .and_then(Value::as_str)
                        .filter(|s| !s.is_empty())
                    {
                        Some(sid) => Ok((sid.to_owned(), opened)),
                        None => Err("agy opened no session.".into()),
                    },
                    Err(e) => Err(e),
                }
            };

            let (acp_session_id, opened) = match open_res {
                Ok(v) => v,
                Err(e) => {
                    client.close().await;
                    let message = format!("Antigravity connection failed: {e}");
                    self.last_error = Some(message.clone());
                    self.emit(json!({"type": "error", "message": message}));
                    self.claude_done(json!({
                        "type": "done",
                        "sessionId": target_id,
                        "resultSubtype": "error_during_execution",
                    }));
                    return Ok(());
                }
            };

            if existing.is_none() {
                let models_val = opened["models"].clone();
                let caller_id = self.id.clone();
                let new_id = acp_session_id.clone();
                let acct_id = account.as_ref().and_then(|a| a["id"].as_str()).map(str::to_owned);
                let _ = api::db(self.server.clone(), move |db| {
                    remember_agy_models(db, &models_val);
                    db.execute(
                        "INSERT INTO antigravity_sessions(id,acp_id) VALUES(?1,?2) ON CONFLICT(id) DO UPDATE SET acp_id=excluded.acp_id",
                        rusqlite::params![caller_id, new_id],
                    )?;
                    if let Some(aid) = acct_id {
                        let _ = crate::accounts::orphans::bind_if_account_exists(db, &new_id, "antigravity", &aid);
                    }
                    Ok(())
                })
                .await;
                if acp_session_id != self.id {
                    if let Some(ref mut sa) = spec_access {
                        sa.rekey_session(&acp_session_id);
                    }
                    if let Some(ref da) = db_access {
                        da.rekey_session(&acp_session_id);
                    }
                    if let Some(ref ta) = tab_access {
                        ta.rekey_session(&acp_session_id, &self.id);
                    }
                    chat_token.rekey_session(&acp_session_id, &self.id);
                    self.server.devices.rekey(&self.id, &acp_session_id);
                    self.preview.lock().unwrap().canonical = Some(acp_session_id.clone());
                    self.emit(json!({
                        "type": "session_migrated",
                        "oldSessionId": self.id,
                        "newSessionId": acp_session_id,
                    }));
                }
            } else {
                if acp_session_id != self.id {
                    if let Some(ref mut sa) = spec_access {
                        sa.rekey_session(&acp_session_id);
                    }
                    if let Some(ref da) = db_access {
                        da.rekey_session(&acp_session_id);
                    }
                    if let Some(ref ta) = tab_access {
                        ta.rekey_session(&acp_session_id, &self.id);
                    }
                    chat_token.rekey_session(&acp_session_id, &self.id);
                    self.server.devices.rekey(&self.id, &acp_session_id);
                }
                self.preview.lock().unwrap().canonical = Some(acp_session_id.clone());
            }

            let model_id = opened
                .pointer("/models/currentModelId")
                .and_then(Value::as_str)
                .map(str::to_owned);
            let agy_models = parse_agy_models(&opened["models"]);
            let mode_id = opened
                .pointer("/modes/currentModeId")
                .and_then(Value::as_str)
                .map(str::to_owned);

            self.acp = Some(LiveAcp {
                client,
                acp_session_id,
                model_id,
                agy_models,
                mode_id,
                permission_mode: None,
                context_in_system_prompt: existing.is_none() && initial_ctx.is_some(),
                opened_at_ms,
                out_of_turn: Vec::new(),
                out_of_turn_tools: AcpToolState::default(),
                out_of_turn_deadline: None,
                continue_asked: false,
                task_watch: None,
                _spec_access: spec_access,
                _db_access: db_access,
                _tab_access: tab_access,
                _chat_token: chat_token,
            });
        }

        // Apply permission mode & model/mode settings before sending the prompt.
        let stored_perm = self.state.lock().unwrap()["permissionMode"]
            .as_str()
            .map(str::to_owned);
        let cfg_perm = cfg["permission_mode"]
            .as_str()
            .map(str::to_owned)
            .or_else(|| Some("bypassPermissions".into()));
        let cfg_model = cfg["model"].as_str().map(str::to_owned);
        let cfg_effort = cfg["effort"].as_str().map(str::to_owned);

        let (acp_session_id, active_model, rpc) = {
            let live = self.acp.as_mut().unwrap();
            let chosen_perm = antigravity_turn_mode(msg["permissionMode"].as_str(), stored_perm, cfg_perm);
            self.preview.lock().unwrap().live_mode = chosen_perm.as_deref().map(|m| live_mode_of(&self.project, m));
            live.permission_mode = chosen_perm;

            let agy_ref = live.agy_models.as_ref().or(stored_models.as_ref());
            let wanted_model = resolve_model_id(
                msg["model"].as_str().filter(|s| !s.is_empty()).or(cfg_model.as_deref()),
                msg["effort"].as_str().filter(|s| !s.is_empty()).or(cfg_effort.as_deref()),
                agy_ref,
            );
            if let Some(ref m) = wanted_model {
                if live.model_id.as_deref() != Some(m.as_str()) {
                    if live
                        .client
                        .rpc
                        .request(
                            "session/set_model",
                            json!({"sessionId": live.acp_session_id, "modelId": m}),
                            Some(ACP_CONTROL_TIMEOUT_MS),
                        )
                        .await
                        .is_ok()
                    {
                        live.model_id = Some(m.clone());
                    }
                }
            }
            let wanted_mode = acp_mode_for(live.permission_mode.as_deref());
            if live.mode_id.is_some() && live.mode_id.as_deref() != Some(wanted_mode) {
                if live
                    .client
                    .rpc
                    .request(
                        "session/set_mode",
                        json!({"sessionId": live.acp_session_id, "modeId": wanted_mode}),
                        Some(ACP_CONTROL_TIMEOUT_MS),
                    )
                    .await
                    .is_ok()
                {
                    live.mode_id = Some(wanted_mode.to_owned());
                }
            }
            (
                live.acp_session_id.clone(),
                live.model_id
                    .clone()
                    .unwrap_or_else(|| "antigravity".into()),
                live.client.rpc.clone(),
            )
        };

        self.preview.lock().unwrap().model = Some(active_model.clone());
        let turn_id = uuid::Uuid::new_v4().to_string();
        let content = msg["content"].as_str().unwrap_or("");
        let compacting = is_compact_command(content);
        if compacting {
            self.emit(json!({"type": "compact_status", "status": "compacting"}));
        }

        let (prompt_tx, mut prompt_rx) = mpsc::unbounded_channel::<(bool, Result<Value, String>)>();
        let spawn_prompt = |rpc_c: crate::antigravity::acp::AcpRpc,
                            sid: String,
                            text: String,
                            imgs: Option<Vec<Value>>,
                            is_cmp: bool,
                            tx: mpsc::UnboundedSender<(bool, Result<Value, String>)>| {
            tokio::spawn(async move {
                let blocks = acp_prompt_blocks(&text, imgs.as_deref());
                let res = rpc_c
                    .request(
                        "session/prompt",
                        json!({"sessionId": sid, "prompt": blocks}),
                        None,
                    )
                    .await;
                let _ = tx.send((is_cmp, res));
            });
        };

        let prompt_ctx = {
            let live = self.acp.as_mut().unwrap();
            if live.context_in_system_prompt {
                live.context_in_system_prompt = false;
                None
            } else {
                initial_ctx.as_deref()
            }
        };
        let prompt_text = super::shared_context::with_shared_context(content, prompt_ctx);
        spawn_prompt(
            rpc.clone(),
            acp_session_id.clone(),
            prompt_text,
            msg["images"].as_array().cloned(),
            compacting,
            prompt_tx.clone(),
        );
        let mut in_flight: usize = 1;
        let mut live = self.acp.take().unwrap();
        // The turn's store scrub is scheduled however the turn is left (`store_scrub.fire()` at its end, the guard's drop
        // on any early `?` exit), ppm/142.
        let mut store_scrub = crate::vault::agy_store::TurnScrub::new(&self.server.vault.redactor, &self.id, &live.acp_session_id, &brain_dirs);
        live.continue_asked = false;
        live.out_of_turn_deadline = None;
        live.task_watch = None;
        let held_events: Vec<Value> = live.out_of_turn.drain(..).collect();
        let mut tools = std::mem::take(&mut live.out_of_turn_tools);
        let mut turn_usage: Option<Value> = None;
        let mut pending_perms: HashMap<String, PendingAgyApproval> = HashMap::new();
        let cwd_str = self.cwd.to_string_lossy().into_owned();
        let is_extension_turn = msg["_extension"].is_string();
        let unattended_turn = crate::assistant::full_mode::TurnOrigin::of_message(&msg).is_unattended();
        let is_assistant = self.project == "__assistant__";

        self.emit(json!({"type": "turn_started", "turnId": turn_id, "clientMessageId": client_id}));
        // TS `rememberTurnBinding` runs on every provider's `turn_started`: `waitForTurnBinding` resolves (ppm/81).
        super::turn_bindings::bound(&client_id);
        self.emit(json!({"type": "phase_changed", "phase": "thinking"}));
        for ev in held_events {
            if ev["type"] == "text" {
                self.emit(json!({"type": "phase_changed", "phase": "streaming"}));
            }
            if ev["type"] == "thinking" {
                self.emit_thinking(ev, true);
            } else {
                self.emit(ev);
            }
        }

        let mut keep_alive = true;
        'turn: loop {
            tokio::select! {
                biased;
                ev = live.client.incoming.recv() => {
                    match ev {
                        Some(AcpIncoming::Notification { method, params }) => {
                            if method != "session/update" {
                                continue;
                            }
                            let update = &params["update"];
                            match update.get("sessionUpdate").and_then(Value::as_str) {
                                Some("available_commands_update") => {
                                    let cmds = update["availableCommands"].clone();
                                    let cwd_save = self.cwd.to_string_lossy().into_owned();
                                    let _ = api::db(self.server.clone(), move |db| {
                                        remember_agy_commands(db, &cwd_save, &cmds);
                                        Ok(())
                                    })
                                    .await;
                                }
                                Some("session_info_update") => {
                                    if let Some(title) = update
                                        .get("title")
                                        .and_then(Value::as_str)
                                        .map(str::trim)
                                        .filter(|t| !t.is_empty())
                                    {
                                        let short: String = title.chars().take(80).collect();
                                        self.state.lock().unwrap()["sessionTitle"] = json!(short);
                                    }
                                }
                                _ => {
                                    for ev in map_acp_update(update, &mut tools) {
                                        if ev["type"] == "text" {
                                            self.emit(json!({"type": "phase_changed", "phase": "streaming"}));
                                        }
                                        if ev["type"] == "thinking" {
                                            self.emit_thinking(ev, true);
                                        } else {
                                            self.emit(ev);
                                        }
                                    }
                                }
                            }
                        }
                        Some(AcpIncoming::Request { id: req_id, method, params }) => {
                            if method != "session/request_permission" {
                                live.client
                                    .rpc
                                    .respond_error(req_id, -32601, &format!("Method not found: {method}"))
                                    .await;
                                continue;
                            }
                            let options = params
                                .get("options")
                                .and_then(Value::as_array)
                                .cloned()
                                .unwrap_or_default();
                            let (tool, input) = acp_tool_card(&params["toolCall"]);
                            // The machine guard first, in every mode (Bypass too), as for Claude's PreToolUse and Codex's
                            // command approvals: a command this machine never runs is rejected before a card or an auto-allow.
                            {
                                let (guard_tool, guard_input) = crate::machine_guard::acp_call(&tool, &input);
                                if let Some(refusal) = crate::machine_guard::refusal_for(&self.server, &guard_tool, &guard_input, &self.cwd).await {
                                    log_warn!("machine-guard", "session={} refused an antigravity {} call ({})", self.id, guard_tool, refusal.rule());
                                    self.note_paper_refusal(&guard_tool, &guard_input, refusal.message());
                                    if live.client.rpc.respond(req_id, permission_outcome(&options, false)).await.is_err() {
                                        keep_alive = false;
                                    }
                                    continue;
                                }
                            }
                            // The stricter of the turn's mode and the chat's: a lowering made while `agy` runs holds for its next
                            // call at once, a raise only from the next turn (ppm/297).
                            let chat_mode = self.state.lock().unwrap()["permissionMode"].as_str().map(str::to_owned);
                            let judged = match (live.permission_mode.as_deref(), chat_mode.as_deref()) {
                                (Some(turn_mode), Some(chat_mode)) => Some(super::permission_mode::stricter(turn_mode, chat_mode)),
                                (turn_mode, chat_mode) => turn_mode.or(chat_mode),
                            };
                            if judged == Some("bypassPermissions") {
                                if live.client.rpc.respond(req_id, permission_outcome(&options, true)).await.is_err() {
                                    keep_alive = false;
                                }
                                continue;
                            }
                            if unattended_turn {
                                self.refuse_unattended_card(&tool, &input);
                                if live.client.rpc.respond(req_id, permission_outcome(&options, false)).await.is_err() {
                                    keep_alive = false;
                                }
                                continue;
                            }
                            let key = uuid::Uuid::new_v4().to_string();
                            if !is_assistant && tool != "AskUserQuestion" {
                                if let Some(matched) = super::remembered_approvals::rule_for(
                                    &self.server,
                                    &tool,
                                    &input,
                                    &cwd_str,
                                    &self.project,
                                    is_extension_turn,
                                )
                                .await
                                {
                                    if live
                                        .client
                                        .rpc
                                        .respond(req_id, permission_outcome(&options, true))
                                        .await
                                        .is_err()
                                    {
                                        keep_alive = false;
                                        continue;
                                    }
                                    self.emit(json!({
                                        "type": "auto_approved",
                                        "requestId": key,
                                        "tool": tool,
                                        "ruleId": matched.id,
                                        "label": matched.label,
                                    }));
                                    continue;
                                }
                            }
                            let remember = if !is_assistant && tool != "AskUserQuestion" {
                                super::remembered_approvals::offer_for(
                                    &self.server,
                                    &tool,
                                    &input,
                                    &cwd_str,
                                    &self.project,
                                )
                                .await
                            } else {
                                None
                            };
                            pending_perms.insert(
                                key.clone(),
                                PendingAgyApproval {
                                    rpc_id: req_id,
                                    options,
                                    tool: tool.clone(),
                                    input: input.clone(),
                                },
                            );
                            let mut ev = json!({
                                "type": "approval_request",
                                "requestId": key,
                                "tool": tool,
                                "input": input,
                            });
                            if let Some(rem) = remember {
                                ev["remember"] = rem;
                            }
                            self.approval(ev, is_extension_turn);
                        }
                        Some(AcpIncoming::Closed { code, last_stderr }) => {
                            keep_alive = false;
                            let code_str = code.map_or_else(|| "unknown".into(), |c| c.to_string());
                            let detail = if last_stderr.is_empty() {
                                String::new()
                            } else {
                                format!(": {last_stderr}")
                            };
                            let message = format!(
                                "Antigravity stopped unexpectedly (exit code {code_str}){detail}. Send the message again to continue."
                            );
                            self.last_error = Some(message.clone());
                            self.emit(json!({"type": "error", "message": message}));
                            let _ = self.record_provider_stop(&message, Some("error_during_execution")).await;
                            self.claude_done(json!({
                                "type": "done",
                                "sessionId": acp_session_id,
                                "resultSubtype": "error_during_execution",
                            }));
                            break 'turn;
                        }
                        None => {
                            keep_alive = false;
                            break 'turn;
                        }
                    }
                }
                done = prompt_rx.recv() => {
                    // Drain any session/update notifications queued on stdout before the prompt response.
                    while let Ok(ev) = live.client.incoming.try_recv() {
                        if let AcpIncoming::Notification { method, params } = ev {
                            if method == "session/update" {
                                let update = &params["update"];
                                match update.get("sessionUpdate").and_then(Value::as_str) {
                                    Some("available_commands_update") => {
                                        let cmds = update["availableCommands"].clone();
                                        let cwd_save = self.cwd.to_string_lossy().into_owned();
                                        let _ = api::db(self.server.clone(), move |db| {
                                            remember_agy_commands(db, &cwd_save, &cmds);
                                            Ok(())
                                        })
                                        .await;
                                    }
                                    Some("session_info_update") => {
                                        if let Some(title) = update
                                            .get("title")
                                            .and_then(Value::as_str)
                                            .map(str::trim)
                                            .filter(|t| !t.is_empty())
                                        {
                                            let short: String = title.chars().take(80).collect();
                                            self.state.lock().unwrap()["sessionTitle"] = json!(short);
                                        }
                                    }
                                    _ => {
                                        for ev in map_acp_update(update, &mut tools) {
                                            if ev["type"] == "text" {
                                                self.emit(json!({"type": "phase_changed", "phase": "streaming"}));
                                            }
                                            if ev["type"] == "thinking" {
                                                self.emit_thinking(ev, true);
                                            } else {
                                                self.emit(ev);
                                            }
                                        }
                                    }
                                }
                            }
                        } else if let AcpIncoming::Closed { .. } = ev {
                            keep_alive = false;
                        }
                    }
                    let Some((was_compact, res)) = done else { break 'turn; };
                    in_flight = in_flight.saturating_sub(1);
                    match res {
                        Ok(val) => {
                            if was_compact && val["stopReason"] == "end_turn" {
                                self.emit(json!({"type": "compact_status", "status": "done"}));
                            }
                            if let Some(u) = acp_turn_usage(val.get("usage"), &active_model) {
                                turn_usage = Some(u);
                            }
                            if in_flight == 0 {
                                for ev in stop_reason_events(
                                    val["stopReason"].as_str(),
                                    &acp_session_id,
                                    turn_usage.as_ref(),
                                ) {
                                    if ev["type"] == "error" {
                                        self.last_error = ev["message"].as_str().map(str::to_owned);
                                        self.emit(ev);
                                    } else if ev["type"] == "done" {
                                        self.claude_done(ev);
                                    } else {
                                        self.emit(ev);
                                    }
                                }
                                break 'turn;
                            }
                        }
                        Err(err) => {
                            if live.client.rpc.is_closed() {
                                keep_alive = false;
                            }
                            let message = format!("Antigravity: {err}");
                            self.last_error = Some(message.clone());
                            self.emit(json!({"type": "error", "message": message}));
                            if in_flight == 0 {
                                self.claude_done(json!({
                                    "type": "done",
                                    "sessionId": acp_session_id,
                                    "resultSubtype": "error_during_execution",
                                }));
                                break 'turn;
                            }
                        }
                    }
                }
                cmd = rx.recv(false) => {
                    let Some(v) = cmd else {
                        keep_alive = false;
                        break 'turn;
                    };
                    match v["type"].as_str() {
                        Some("approval_response") => {
                            let ack = self.take_ack(&v);
                            if rx.is_deleted() {
                                pending_perms.clear();
                                let _ = send_ack(ack, ApprovalAck::Failed);
                                continue;
                            }
                            if let (Some(req_id), Some(token)) = (v["requestId"].as_str(), v["_claimToken"].as_u64()) {
                                let approved = v["approved"] == true;
                                let by = v["_answerBy"].as_str().map(str::to_owned)
                                    .or_else(|| (v["_fromUserSocket"] == true).then(|| "ws".into()))
                                    .or_else(|| is_extension_turn.then(|| "extension".into()));
                                let record = v["_recordRemember"] != false && !is_assistant;
                                let allow = v["_allowRemember"] == true;
                                let (handoff, req, cwd, project, answered) =
                                    (self.live_card(), req_id.to_owned(), cwd_str.clone(), self.project.clone(), v.clone());
                                match dispatch_acp_permission_response(
                                    &live.client.rpc,
                                    &self.cards,
                                    &mut pending_perms,
                                    req_id,
                                    token,
                                    approved,
                                    ack,
                                    move |entry, ack| {
                                        // PROVIDER-ACCEPTED: the provider took the decision; no await before the hand-off (source-checked).
                                        let remember = (record && entry.tool != "AskUserQuestion").then(|| RememberAnswer::new(
                                            &entry.tool,
                                            &entry.input,
                                            &cwd,
                                            &project,
                                            approved,
                                            allow,
                                            by.as_deref().unwrap_or("extension"),
                                        ));
                                        handoff.hand_off(&req, approved, by, None, remember, ack, &answered)
                                    },
                                )
                                .await
                                {
                                    Ok(AcpDispatch::Sent(_entry, handed, _dispatch)) => self.finish_handed_off(handed).await,
                                    Ok(AcpDispatch::Cancelled(ack)) => {
                                        let _ = send_ack(ack, ApprovalAck::Failed);
                                    }
                                    Ok(AcpDispatch::Missing(ack)) => {
                                        self.finish_provider_card(req_id, Some(ResolvedCard::ended(false, "request_ended", true)));
                                        let _ = send_ack(ack, ApprovalAck::Stale);
                                    }
                                    // The writer already acked `Failed`.
                                    Err(_) => keep_alive = false,
                                }
                            } else {
                                let _ = send_ack(ack, ApprovalAck::Stale);
                            }
                        }
                        Some("cancel") => {
                            self.trace.lock().unwrap().server(json!({"type":"turn_aborted","reason":"ws_cancel"}));
                            keep_alive = false;
                            self.pause_queue();
                            let by = v["_cancelBy"].as_str().unwrap_or_else(|| if v["_fromUserSocket"] == true { "ws" } else { "user" });
                            self.cancel_origin = Some(by.to_owned());
                            // FORCED-DECLINE: Antigravity's requests a cancel answers.
                            // Each request's `cancelled` answer and its card's end are owned like any forced decline. Every
                            // request is answered on its own, as before: one failed write does not keep the others from theirs,
                            // and leaves its own card to the `clear_all` below.
                            let declines = pending_perms.drain().map(|(id, entry)| (id, entry.rpc_id)).collect::<Vec<_>>();
                            let rpc = live.client.rpc.clone();
                            let _ = decline_owned(
                                declines,
                                |rpc_id| {
                                    let answered = rpc.respond_owned(rpc_id, json!({"outcome": {"outcome": "cancelled"}}));
                                    async move { answered.await.map_err(io::Error::other) }
                                },
                                None,
                                &self.live_card(),
                                "cancelled",
                                OnFailure::Continue,
                            )
                            .await;
                            live.client
                                .rpc
                                .notify("session/cancel", json!({"sessionId": acp_session_id}))
                                .await;
                            let _ = tokio::time::timeout(
                                std::time::Duration::from_millis(CANCEL_GRACE_MS),
                                prompt_rx.recv(),
                            )
                            .await;
                            // "Chat stopped" and the turn's end go out below (`stopped_idle`).
                            {
                                let id_c = self.id.clone();
                                let _ = api::db(self.server.clone(), move |db| {
                                    db.execute(
                                        "INSERT OR REPLACE INTO chat_cancels VALUES (?,?)",
                                        rusqlite::params![id_c, jiff::Timestamp::now().as_millisecond()],
                                    )?;
                                    Ok(())
                                })
                                .await;
                            }
                            {
                                let mut state = self.state.lock().unwrap();
                                self.cards.lock().unwrap().clear_all(&mut state, &self.events, "cancelled", true);
                            }
                            // TS closes the session's channel first, so the cancelled prompt's `done` never reaches the chat.
                            self.stopped_idle();
                            break 'turn;
                        }
                        // Like Codex, an agy entry stays PPM's until it is sent (TS: not native).
                        Some("queue_take_back") => self.take_back_held(&v),
                        Some("queue_edit_start" | "queue_edit_cancel" | "queue_edit_release") => {
                            self.queue_edit(&v);
                        }
                        Some("message" | "queue_send_now") => {
                            use crate::assistant::full_mode::MessagePriority;
                            if v["type"] == "queue_send_now" {
                                self.resume_queue();
                            }
                            let prio = if v["type"] == "message" { MessagePriority::of_message(&v) } else { Some(MessagePriority::Now) };
                            let send_now = v["type"] == "queue_send_now";
                            if v["type"] == "message" {
                                if !self.accept_queued(&v).await? {
                                    continue;
                                }
                                self.enqueue(v);
                                if !matches!(prio, Some(MessagePriority::Now | MessagePriority::Next)) {
                                    continue;
                                }
                            }
                            if self.unpaused_at(0).is_some_and(|(m, _)| MessagePriority::of_message(m) != Some(MessagePriority::Later)) {
                                // Send now hands over everything that can go together (TS `sendQueuedNow`), not one message.
                                let next = if send_now { self.take_queued_batch() } else { self.take_queued() };
                                if let Some(next) = next {
                                    self.trace_message(&next);
                                    let next_ctx = self.prepare_shared_context(&next, design, extension, self.live_ppm_servers()).await;
                                    let next_text = next["content"].as_str().unwrap_or("").to_owned();
                                    let next_cmp = is_compact_command(&next_text);
                                    if next_cmp {
                                        self.emit(json!({"type": "compact_status", "status": "compacting"}));
                                    }
                                    let next_prompt = super::shared_context::with_shared_context(
                                        &next_text,
                                        next_ctx.as_deref(),
                                    );
                                    spawn_prompt(
                                        live.client.rpc.clone(),
                                        acp_session_id.clone(),
                                        next_prompt,
                                        next["images"].as_array().cloned(),
                                        next_cmp,
                                        prompt_tx.clone(),
                                    );
                                    in_flight += 1;
                                }
                            }
                        }
                        _ => {}
                    }
                }
            }
        }

        // A vault value handed to this chat is taken out of agy's own store (transcripts, both databases and the
        // summaries files) once the turn has settled, as Claude's and Codex's transcripts are (ppm/92).
        store_scrub.fire();
        if keep_alive {
            let sys_dir = find_transcript_path(&live.acp_session_id, &brain_dirs)
                .map(|loc| loc.brain_dir.join(&live.acp_session_id).join(".system_generated"))
                .or_else(|| {
                    brain_dirs
                        .iter()
                        .map(|d| d.join(&live.acp_session_id).join(".system_generated"))
                        .find(|p| p.is_dir())
                });
            if let Some(dir) = sys_dir {
                live.task_watch = crate::antigravity::background_watch::watch_background_tasks(
                    dir,
                    live.acp_session_id.clone(),
                    live.opened_at_ms,
                    None,
                );
            }
            self.acp = Some(live);
        } else {
            live.client.close().await;
        }
        Ok(())
    }

    async fn execute_cursor(
        &mut self,
        msg: Value,
        accepted: bool,
        rx: &mut CommandInbox,
    ) -> io::Result<()> {
        if !is_valid_provider_session_id(Provider::Cursor, &self.id) {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "Invalid session id"));
        }
        use crate::cursor::{
            build_args, extract_session_id, find_store_db, map_cursor_event, resolve_cursor_exe,
        };
        use rusqlite::OptionalExtension;
        use std::process::Stdio;
        use tokio::io::{AsyncBufReadExt, AsyncReadExt, BufReader};

        if let Some(explicit) = msg.get("permissionMode").filter(|v| !v.is_null()) {
            if !matches!(
                explicit.as_str(),
                Some("default" | "acceptEdits" | "plan" | "bypassPermissions")
            ) {
                self.emit(json!({"type": "error", "message": "Invalid permission mode"}));
                return Ok(());
            }
        }

        let client_id = msg["clientMessageId"].as_str().unwrap_or("").to_owned();
        if !accepted && !self.accept(&msg, false).await? {
            return Ok(());
        }
        self.trace_message(&msg);
        self.emit(json!({"type": "phase_changed", "phase": "initializing"}));

        let id = self.id.clone();
        let project = self.project.clone();
        let (ai, cfg, known_cli_id, design, extension) = api::db(self.server.clone(), move |db| {
            db.execute(
                "INSERT INTO chat_sessions(id,project,title,created) VALUES (?1,CASE WHEN ?2 IN ('__assistant__','__internal__') THEN NULL ELSE ?2 END,'New Chat',strftime('%Y-%m-%dT%H:%M:%fZ','now')) ON CONFLICT(id) DO NOTHING",
                rusqlite::params![id, project],
            )?;
            let owner: String = db.query_row(
                "SELECT coalesce(project,CASE WHEN id IN (SELECT id FROM internal_chats) THEN '__internal__' ELSE '__assistant__' END) FROM chat_sessions WHERE id=?",
                [&id],
                |r| r.get(0),
            )?;
            if owner != project {
                return Err(api::Failure(StatusCode::NOT_FOUND, "Session not found".into()));
            }
            db.execute(
                "INSERT OR IGNORE INTO other_chat_providers(id,provider) VALUES(?,'cursor')",
                [&id],
            )?;
            db.execute(
                "INSERT OR IGNORE INTO cursor_sessions(id) VALUES(?)",
                [&id],
            )?;
            db.execute("DELETE FROM chat_turn_stops WHERE id=?", [&id])?;
            let ai = super::prepare::config(db)?;
            let cli_id: Option<String> = db
                .query_row(
                    "SELECT cli_id FROM cursor_sessions WHERE id=?",
                    [&id],
                    |r| r.get(0),
                )
                .optional()?
                .flatten();
            let design = db.query_row(
                "SELECT EXISTS(SELECT 1 FROM session_designs WHERE session_id=?)",
                [&id],
                |r| r.get::<_, bool>(0),
            )?;
            let extension = db.query_row(
                "SELECT EXISTS(SELECT 1 FROM extension_sessions WHERE id=?)",
                [&id],
                |r| r.get::<_, bool>(0),
            )?;
            let mut cfg = ai["providers"]["cursor"].clone();
            // The project's mode for new chats comes before the provider's default (`chatService.sendMessage`).
            if let Some(mode) = super::permission_mode::project_default_mode_for_session(db, &id) {
                cfg["permission_mode"] = json!(mode);
            }
            Ok((ai, cfg, cli_id, design, extension))
        })
        .await
        .map_err(|e| io::Error::other(e.1))?;

        self.state.lock().unwrap()["turnStop"] = Value::Null;
        self.store_mode(&msg).await?;

        let cwd_str = self.cwd.to_string_lossy().into_owned();
        let is_resume = known_cli_id.is_some() || find_store_db(&self.id, Some(&cwd_str)).is_some();
        let target_id = known_cli_id.unwrap_or_else(|| self.id.clone());

        let stored_perm = self.state.lock().unwrap()["permissionMode"]
            .as_str()
            .map(str::to_owned);
        let perm = msg["permissionMode"]
            .as_str()
            .filter(|s| !s.is_empty())
            .or(stored_perm.as_deref())
            .or(cfg["permission_mode"].as_str())
            .or(Some("bypassPermissions"));
        self.preview.lock().unwrap().live_mode = perm.map(|m| live_mode_of(&self.project, m));
        let model = cfg["model"].as_str().filter(|s| !s.is_empty());
        let initial_ctx = self.prepare_shared_context(&msg, design, extension, None).await;
        let content = msg["content"].as_str().unwrap_or("");
        let wrapped_content = super::shared_context::with_shared_context(content, initial_ctx.as_deref());
        let args = build_args(
            is_resume.then_some(target_id.as_str()),
            &wrapped_content,
            model,
            perm,
            is_resume,
        );

        let ppm_tools = !design && !extension && self.project != "__assistant__";
        let specs_on = ppm_tools && crate::specs::mcp::any_spec_enabled(&ai);
        let mut spec_access = if specs_on {
            Some(crate::specs::mcp::Access::new_scoped(
                &self.server,
                &self.project,
                &self.id,
                true,
                false,
            )?)
        } else {
            None
        };

        #[cfg(test)]
        let fake_cli = test_cli_for(&self.cwd).map(PathBuf::from);
        #[cfg(not(test))]
        let fake_cli: Option<PathBuf> = None;
        let Some(exe) = fake_cli.or_else(resolve_cursor_exe) else {
            let message = "spawn cursor-agent ENOENT".to_owned();
            self.last_error = Some(message.clone());
            self.emit(json!({"type": "error", "message": message}));
            self.claude_done(json!({
                "type": "done",
                "sessionId": target_id,
                "resultSubtype": "error_during_execution",
            }));
            return Ok(());
        };

        let mut cmd = tokio::process::Command::new(&exe);
        cmd.args(&args)
            .current_dir(&self.cwd)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        // The chat's token for the `ppm` its shells run, held until this turn's cursor-agent has exited (the end of
        // this function, which waits for it).
        let chat_token = self.server.chat_cli_tokens.open(&self.id, &self.project);
        crate::cursor::chat_env::configure(&mut cmd, &self.server.chat_child_env(&self.project), Some(&chat_token));
        if let Some(ref sa) = spec_access {
            sa.configure_cursor_child(&mut cmd);
        }

        let mut child = match cmd.spawn() {
            Ok(c) => c,
            Err(e) => {
                let message = e.to_string();
                self.last_error = Some(message.clone());
                self.emit(json!({"type": "error", "message": message}));
                self.claude_done(json!({
                    "type": "done",
                    "sessionId": target_id,
                    "resultSubtype": "error_during_execution",
                }));
                return Ok(());
            }
        };
        #[cfg(windows)]
        let mut cli_tree = crate::win_proc_tree::CliProcessTree::attach(child.id());

        if let Some(mut stderr) = child.stderr.take() {
            tokio::spawn(async move {
                let mut buf = [0u8; 4096];
                while let Ok(n) = stderr.read(&mut buf).await {
                    if n == 0 {
                        break;
                    }
                }
            });
        }

        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| io::Error::other("cursor-agent stdout unavailable"))?;
        let mut lines = BufReader::new(stdout).lines();

        let turn_id = uuid::Uuid::new_v4().to_string();
        self.emit(json!({"type": "turn_started", "turnId": turn_id, "clientMessageId": client_id}));
        // TS `rememberTurnBinding` runs on every provider's `turn_started`: `waitForTurnBinding` resolves (ppm/103).
        super::turn_bindings::bound(&client_id);
        self.emit(json!({"type": "phase_changed", "phase": "thinking"}));

        let mut captured_id: Option<String> = is_resume.then(|| target_id.clone());
        let mut cancelled = false;

        loop {
            tokio::select! {
                line_res = lines.next_line() => {
                    match line_res {
                        Ok(Some(line)) => {
                            let trimmed = line.trim();
                            if trimmed.is_empty() {
                                continue;
                            }
                            let Ok(raw) = serde_json::from_str::<Value>(trimmed) else {
                                continue;
                            };
                            if captured_id.is_none() {
                                if let Some(extracted) = extract_session_id(&raw) {
                                    captured_id = Some(extracted.clone());
                                    let caller_id = self.id.clone();
                                    let new_id = extracted.clone();
                                    let _ = api::db(self.server.clone(), move |db| {
                                        db.execute(
                                            "INSERT INTO cursor_sessions(id,cli_id) VALUES(?1,?2) ON CONFLICT(id) DO UPDATE SET cli_id=excluded.cli_id",
                                            rusqlite::params![caller_id, new_id],
                                        )?;
                                        Ok(())
                                    })
                                    .await;
                                    if extracted != self.id {
                                        if let Some(ref mut sa) = spec_access {
                                            sa.rekey_session(&extracted);
                                        }
                                        self.preview.lock().unwrap().canonical = Some(extracted.clone());
                                        self.emit(json!({
                                            "type": "session_migrated",
                                            "oldSessionId": self.id,
                                            "newSessionId": extracted,
                                        }));
                                    }
                                }
                            }
                            for ev in map_cursor_event(&raw) {
                                if ev["type"] == "text" {
                                    self.emit(json!({"type": "phase_changed", "phase": "streaming"}));
                                }
                                if ev["type"] == "thinking" {
                                    self.emit_thinking(ev, true);
                                } else {
                                    self.emit(ev);
                                }
                            }
                        }
                        Ok(None) | Err(_) => break,
                    }
                }
                cmd = rx.recv(false) => {
                    let Some(v) = cmd else {
                        cancelled = true;
                        break;
                    };
                    match v["type"].as_str() {
                        Some("cancel") => {
                            self.trace.lock().unwrap().server(json!({"type":"turn_aborted","reason":"ws_cancel"}));
                            cancelled = true;
                            self.pause_queue();
                            let by = v["_cancelBy"].as_str().unwrap_or_else(|| if v["_fromUserSocket"] == true { "ws" } else { "user" });
                            self.cancel_origin = Some(by.to_owned());
                            #[cfg(windows)]
                            {
                                cli_tree.terminate();
                                if tokio::time::timeout(
                                    std::time::Duration::from_secs(2),
                                    child.wait(),
                                )
                                .await
                                .is_err()
                                {
                                    let _ = child.kill().await;
                                    let _ = child.wait().await;
                                }
                            }
                            #[cfg(not(windows))]
                            {
                                if let Some(pid) = child.id().and_then(crate::platform::ProcessId::from_u32) {
                                    let _ = crate::platform::terminate_pid(pid);
                                }
                                let exited = tokio::time::timeout(
                                    std::time::Duration::from_secs(2),
                                    child.wait(),
                                )
                                .await;
                                if exited.is_err() {
                                    let _ = child.kill().await;
                                    let _ = child.wait().await;
                                }
                            }
                            {
                            let (canonical_id, final_text, is_extension, notify_on_done, due) = {
                                let st = self.state.lock().unwrap();
                                let card = self.held_cards.iter().any(|id| st["pendingApproval"]["requestId"] == id.as_str());
                                let p = self.preview.lock().unwrap();
                                (
                                    p.canonical.clone().unwrap_or_else(|| self.id.clone()),
                                    (!p.final_text.is_empty()).then(|| p.final_text.clone()),
                                    p.is_extension,
                                    p.notify_on_done,
                                    p.done_gate.at_turn_end(crate::notifications::chat_notify::TurnEnd {
                                        queued: self.queue_ready(),
                                        background: !p.running_tasks.is_empty(),
                                        card,
                                        stopped: false,
                                    }),
                                )
                            };
                            crate::notifications::chat_notify::on_chat_done(
                                self.server.clone(),
                                self.project.clone(),
                                canonical_id,
                                self.provider.as_str().to_owned(),
                                final_text,
                                None,
                                is_extension,
                                notify_on_done,
                                due,
                            );
                        }
                        self.publish_end("stopped",None);
                            {
                                let id_c = self.id.clone();
                                let _ = api::db(self.server.clone(), move |db| {
                                    db.execute(
                                        "INSERT OR REPLACE INTO chat_cancels VALUES (?,?)",
                                        rusqlite::params![id_c, jiff::Timestamp::now().as_millisecond()],
                                    )?;
                                    Ok(())
                                })
                                .await;
                            }
                            {
                                let mut state = self.state.lock().unwrap();
                                self.cards.lock().unwrap().clear_all(&mut state, &self.events, "cancelled", true);
                            }
                            self.emit(json!({"type": "phase_changed", "phase": "idle"}));
                            break;
                        }
                        Some("message") => {
                            if self.accept_queued(&v).await? {
                                self.enqueue(v);
                            }
                        }
                        Some("queue_take_back") => self.take_back_held(&v),
                        Some("queue_edit_start" | "queue_edit_cancel" | "queue_edit_release") => {
                            self.queue_edit(&v);
                        }
                        _ => {}
                    }
                }
            }
        }

        if cancelled {
            #[cfg(windows)]
            cli_tree.terminate();
            let _ = child.kill().await;
            let _ = child.wait().await;
            return Ok(());
        }

        #[cfg(windows)]
        let leftovers = cli_tree.snapshot_leftovers();
        let status = child.wait().await;
        #[cfg(windows)]
        cli_tree.finish_and_reap(self.id.clone(), leftovers);
        let exit_ok = status.as_ref().is_ok_and(|s| s.success());
        let final_sid = captured_id.unwrap_or(target_id);
        {
            let caller_id = self.id.clone();
            let cli_id = final_sid.clone();
            let _ = api::db(self.server.clone(), move |db| {
                db.execute(
                    "INSERT INTO cursor_sessions(id,cli_id) VALUES(?1,?2) ON CONFLICT(id) DO UPDATE SET cli_id=excluded.cli_id",
                    rusqlite::params![caller_id, cli_id],
                )?;
                Ok(())
            })
            .await;
        }
        self.claude_done(json!({
            "type": "done",
            "sessionId": final_sid,
            "resultSubtype": if exit_ok { "success" } else { "error_during_execution" },
        }));
        Ok(())
    }
}

#[cfg(test)]
#[test]
fn canonical_of_never_waits_on_a_chat_that_another_thread_is_reading_its_status() {
    let (commands, _commands_rx) = mpsc::channel(1);
    let (wakes, _wakes_rx) = mpsc::channel(1);
    let preview:Arc<Mutex<Preview>>=Default::default();
    preview.lock().unwrap().canonical=Some("thread".into());
    let chats=Chats::default();
    let delete_scope=chats.begin_scope();
    let handle=Handle{server:std::sync::Weak::new(),project:"app".into(),project_path:PathBuf::from("/tmp/app"),provider:Provider::Codex,wakes,deleted_signal:tokio::sync::watch::channel(false).0,acks:Default::default(),ack_timeout:std::time::Duration::from_secs(10),cards:Default::default(),tab_results:broadcast::channel(1).0,preview,commands,events:broadcast::channel(1).0,
        state:Arc::new(Mutex::new(json!({"sessionId":"start","phase":"idle","pendingApproval":null}))),
        deleted:Arc::new(std::sync::atomic::AtomicBool::new(false)),delete_scope};
    chats.0.lock().unwrap().insert("app/start".into(),handle);
    let (done,finished)=std::sync::mpsc::channel();
    // Four threads each ask for the chat's status (state, then preview) and for its canonical id, for a bounded number of rounds.
    let threads:Vec<_>=(0..4).map(|n|{let chats=chats.clone();let done=done.clone();std::thread::spawn(move||{
        for _ in 0..2_000{
            if n%2==0 {let _=chats.collab_status("app","start");} else {assert_eq!(chats.canonical_of("start"),"thread");assert_eq!(chats.canonical_of("thread"),"thread");}
        }
        done.send(()).unwrap();
    })}).collect();
    for _ in 0..4{finished.recv_timeout(std::time::Duration::from_secs(20)).expect("a status read and canonical_of deadlocked");}
    for t in threads{t.join().unwrap();}
    assert_eq!(chats.canonical_of("nobody"),"nobody");
}

#[cfg(test)]
fn live_chat_for_title_test(chats: &Chats, project: &str, id: &str, canonical: Option<&str>, title: Option<&str>) {
    let (commands, _commands_rx) = mpsc::channel(1);
    let (wakes, _wakes_rx) = mpsc::channel(1);
    let preview: Arc<Mutex<Preview>> = Default::default();
    preview.lock().unwrap().canonical = canonical.map(str::to_owned);
    let delete_scope = chats.begin_scope();
    let handle = Handle{server:std::sync::Weak::new(),project:project.into(),project_path:PathBuf::from("/tmp/app"),provider:Provider::Claude,wakes,deleted_signal:tokio::sync::watch::channel(false).0,acks:Default::default(),ack_timeout:std::time::Duration::from_secs(10),cards:Default::default(),tab_results:broadcast::channel(1).0,preview,commands,events:broadcast::channel(1).0,
        state:Arc::new(Mutex::new(idle_session_state(id, title, None, None))),
        deleted:Arc::new(std::sync::atomic::AtomicBool::new(false)),delete_scope};
    chats.0.lock().unwrap().insert(format!("{project}/{id}"), handle);
}

/// A tab that reconnects or reloads is greeted with the live chat's `sessionTitle`; that state is built when the chat is first
/// opened, so a rename must reach it or the tab shows the title the chat had then (here: its first message, a link).
#[test]
fn a_rename_reaches_the_title_a_live_chat_greets_with() {
    let chats = Chats::default();
    live_chat_for_title_test(&chats, "app", "c1", None, Some("https://nxsys-tech.slack.com/archives/x"));
    live_chat_for_title_test(&chats, "app", "c2", None, Some("Other chat"));
    live_chat_for_title_test(&chats, "other", "c1", None, Some("Same id, other project"));
    live_chat_for_title_test(&chats, "app", "thread-1", Some("c3"), Some("Codex first prompt"));

    chats.retitle("app", "c1", "Slack triage");
    chats.retitle("app", "c3", "Renamed by canonical id");

    let title = |key: &str| chats.handle(key).unwrap().state.lock().unwrap()["sessionTitle"].clone();
    assert_eq!(title("app/c1"), "Slack triage");
    assert_eq!(title("app/thread-1"), "Renamed by canonical id");
    assert_eq!(title("app/c2"), "Other chat", "another chat is left alone");
    assert_eq!(title("other/c1"), "Same id, other project", "another project's chat of the same id is left alone");
}

/// The lookups that hold a chat's `state` while they take its `preview` let go of the chats map first (lock order at the top of
/// the file): a turn ending holds its state and then reads the map (`done_suppressed` → `assistant_canonical`), so a lookup
/// waiting on that state with the map held deadlocks against it. Each lookup runs on a thread while this one holds the chat's
/// `preview`; once the lookup holds the state (so `try_lock` on it fails) it waits for the preview, and the map must be free.
#[cfg(test)]
#[test]
fn chats_lookups_let_go_of_the_map_before_they_take_a_chats_state() {
    let (commands, _commands_rx) = mpsc::channel(4);
    let (wakes, _wakes_rx) = mpsc::channel(1);
    let chats=Chats::default();
    let delete_scope=chats.begin_scope();
    let handle=Handle{server:std::sync::Weak::new(),project:"app".into(),project_path:PathBuf::from("/tmp/app"),provider:Provider::Codex,wakes,cards:Default::default(),tab_results:broadcast::channel(1).0,preview:Default::default(),commands,events:broadcast::channel(1).0,
        state:Arc::new(Mutex::new(json!({"sessionId":"start","phase":"running","pendingApproval":null}))),
        deleted:Arc::new(std::sync::atomic::AtomicBool::new(false)),delete_scope,
        deleted_signal:tokio::sync::watch::channel(false).0,acks:Default::default(),ack_timeout:std::time::Duration::from_secs(10)};
    chats.0.lock().unwrap().insert("app/start".into(),handle.clone());
    type Lookup=Box<dyn Fn(&Chats)+Send>;
    let lookups:Vec<(&str,Lookup)>=vec![
        ("card_place",Box::new(|c|{c.card_place("start");})),
        ("session_live",Box::new(|c|{c.session_live("start");})),
        ("live_stop_info",Box::new(|c|{c.live_stop_info("start");})),
        ("is_any_running",Box::new(|c|{c.is_any_running("app",&["start".to_owned()]);})),
        ("cancel_any",Box::new(|c|c.cancel_any("app",&["start".to_owned()]))),
        ("try_begin_assistant_delete",Box::new(|c|{let _=c.try_begin_assistant_delete("app",&["start".to_owned()],true);})),
    ];
    for (name,lookup) in lookups{
        let preview=handle.preview.lock().unwrap();
        let reader={let chats=chats.clone();std::thread::spawn(move||lookup(&chats))};
        while handle.state.try_lock().is_ok(){std::thread::yield_now();}
        let map_free=chats.0.try_lock().is_ok();
        drop(preview);
        reader.join().unwrap();
        assert!(map_free,"{name} held the chats map while it took a chat's state");
    }
    // `delete_session` by an alias (the canonical id, which the map's key does not name) finds the chat by its state and
    // preview, taken one after the other. With the chat's state held here, the delete waits on it, and must do so with the
    // map free: the old lookup held the map across that wait, which is the inversion a turn ending (state, then map) meets.
    handle.preview.lock().unwrap().canonical=Some("thread".into());
    let state=handle.state.lock().unwrap();
    let deleter={let chats=chats.clone();std::thread::spawn(move||{
        tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap().block_on(chats.delete_session("app","thread"));
    })};
    std::thread::sleep(std::time::Duration::from_millis(200));
    let map_free=chats.0.try_lock().is_ok();
    drop(state);
    deleter.join().unwrap();
    assert!(map_free,"delete_session held the chats map while it took a chat's state");
    assert!(chats.0.lock().unwrap().is_empty(),"the chat deleted by its alias is gone");
    assert!(handle.is_deleted());
}

#[cfg(test)]
#[tokio::test]
async fn answer_provider_approval_matches_canonical_id_and_answers_once() {
    let (commands, mut commands_rx) = mpsc::channel(4);
    let (wakes, _wakes_rx) = mpsc::channel(1);
    let preview: Arc<Mutex<Preview>> = Default::default();
    preview.lock().unwrap().canonical = Some("canonical-thread".into());
    let events = broadcast::channel(8).0;
    let cards: Arc<Mutex<Cards>> = Default::default();
    let acks: AckMap = Default::default();
    let state = Arc::new(Mutex::new(json!({"sessionId":"orig-id","phase":"waiting_approval","pendingApproval":null})));
    {
        let mut s = state.lock().unwrap();
        cards.lock().unwrap().offer(
            &mut s,
            &events,
            json!({"type":"approval_request","requestId":"req-1","tool":"Bash","input":{"command":"printf ok"}}),
        );
    }
    let tmp = tempfile::tempdir().unwrap();
    let server = crate::test_server(tmp.path());
    let handle = Handle {
        server: std::sync::Weak::new(),
        project: "app".into(),
        project_path: PathBuf::from("/tmp/app"),
        provider: Provider::Codex,
        wakes,
        deleted_signal: tokio::sync::watch::channel(false).0,
        deleted: Arc::new(std::sync::atomic::AtomicBool::new(false)),
        delete_scope: Chats::default().begin_scope(),
        acks: acks.clone(),
        ack_timeout: std::time::Duration::from_secs(10),
        cards: cards.clone(),
        tab_results: broadcast::channel(1).0,
        preview,
        commands,
        events: events.clone(),
        state: state.clone(),
    };
    let chats = Chats::default();
    chats.0.lock().unwrap().insert("app/orig-id".into(), handle);

    let (canon, found) = chats.find_pending_card("canonical-thread", "req-1").unwrap();
    assert_eq!(canon, "canonical-thread");
    assert_eq!(found.unwrap()["tool"], "Bash");
    assert!(chats.find_pending_card("absent", "req-1").is_none());

    let acks_actor = acks.clone();
    let cards_actor = cards.clone();
    let state_actor = state.clone();
    let events_actor = events.clone();
    let actor = tokio::spawn(async move {
        let dispatched = commands_rx.recv().await.unwrap();
        let tok = dispatched["_claimToken"].as_u64().unwrap();
        assert!(cards_actor.lock().unwrap().begin_dispatch("req-1", tok));
        let mut st = state_actor.lock().unwrap();
        cards_actor.lock().unwrap().finish(&mut st, &events_actor, "req-1", None);
        let _ = send_ack(take_ack_from(&acks_actor, &dispatched), ApprovalAck::Answered);
        (dispatched, commands_rx)
    });
    assert_eq!(
        chats.answer_approval(&server, "canonical-thread", "req-1", &json!({"approved": true}), "assistant_card").await,
        Some("answered".into())
    );
    // Second answer for the already-finished provider request is definitively stale.
    assert_eq!(
        chats.answer_approval(&server, "orig-id", "req-1", &json!({"approved": false}), "assistant_card").await,
        Some("stale".into())
    );
    let (dispatched, mut commands_rx) = actor.await.unwrap();
    assert_eq!(dispatched["type"], "approval_response");
    assert_eq!(dispatched["requestId"], "req-1");
    assert_eq!(dispatched["approved"], true);
    assert_eq!(dispatched["_answerBy"], "assistant_card");
    assert!(commands_rx.try_recv().is_err());
}

#[cfg(test)]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_ws_and_http_claims_yield_single_winner_and_matching_command() {
    let tmp = tempfile::tempdir().unwrap();
    let server = crate::test_server(tmp.path());
    let barrier_arc = Arc::new(tokio::sync::Barrier::new(2));
    for trial in 0..32 {
        let (commands, mut commands_rx) = mpsc::channel(8);
        let (wakes, _wakes_rx) = mpsc::channel(1);
        let preview: Arc<Mutex<Preview>> = Default::default();
        let events = broadcast::channel(8).0;
        let cards: Arc<Mutex<Cards>> = Default::default();
        let acks: AckMap = Default::default();
        let state = Arc::new(Mutex::new(json!({"sessionId":"race-sess","phase":"waiting_approval","pendingApproval":null})));
        cards.lock().unwrap().offer(
            &mut state.lock().unwrap(),
            &events,
            json!({"type":"approval_request","requestId":"req-race","tool":"Bash","input":{"command":"printf race"}}),
        );
        let handle = Handle {
            server: std::sync::Weak::new(),
            project: "app".into(),
            project_path: PathBuf::from("/tmp/app"),
            provider: Provider::Codex,
            wakes,
            deleted_signal: tokio::sync::watch::channel(false).0,
            deleted: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            delete_scope: Chats::default().begin_scope(),
            acks: acks.clone(),
            ack_timeout: std::time::Duration::from_secs(10),
            cards: cards.clone(),
            tab_results: broadcast::channel(1).0,
            preview,
            commands: commands.clone(),
            events: events.clone(),
            state: state.clone(),
        };
        let chats = Arc::new(Chats::default());
        chats.0.lock().unwrap().insert("app/race-sess".into(), handle);

        let acks_actor = acks.clone();
        let cards_actor = cards.clone();
        let state_actor = state.clone();
        let events_actor = events.clone();
        let actor = tokio::spawn(async move {
            let delivered = commands_rx.recv().await.expect("winner must enqueue exactly one decision");
            let tok = delivered["_claimToken"].as_u64().unwrap();
            assert!(cards_actor.lock().unwrap().begin_dispatch("req-race", tok));
            let mut st = state_actor.lock().unwrap();
            cards_actor.lock().unwrap().finish(&mut st, &events_actor, "req-race", None);
            let _ = send_ack(take_ack_from(&acks_actor, &delivered), ApprovalAck::Answered);
            (delivered, commands_rx)
        });

        let b_ws = barrier_arc.clone();
        let ws_state = state.clone();
        let ws_cards = cards.clone();
        let ws_cmd = commands.clone();
        let ws_approved = trial % 2 == 0;
        let ws_task = tokio::spawn(async move {
            b_ws.wait().await;
            let token = {
                let st = ws_state.lock().unwrap();
                match ws_cards.lock().unwrap().claim(&st, "req-race") {
                    ClaimOutcome::Claimed { token, .. } => Some(token),
                    ClaimOutcome::Busy | ClaimOutcome::Missing => None,
                }
            };
            if let Some(tok) = token {
                ws_cmd.send(json!({"type":"approval_response","requestId":"req-race","approved":ws_approved,"_fromUserSocket":true,"_claimToken":tok})).await.unwrap();
                true
            } else {
                false
            }
        });

        let b_http = barrier_arc.clone();
        let http_chats = chats.clone();
        let http_server = server.clone();
        let http_approved = !ws_approved;
        let http_task = tokio::spawn(async move {
            b_http.wait().await;
            http_chats.answer_approval(&http_server, "race-sess", "req-race", &json!({"approved": http_approved}), "assistant_card").await
        });

        let ws_won = ws_task.await.unwrap();
        let http_outcome = http_task.await.unwrap();
        let http_won = http_outcome.as_deref() == Some("answered");
        assert_ne!(ws_won, http_won, "exactly one of WS or HTTP must claim req-race (trial {trial})");
        if !http_won {
            assert!(
                matches!(http_outcome.as_deref(), Some("busy" | "stale")),
                "losing HTTP must be busy (in-flight) or stale (post-finish), got {http_outcome:?}"
            );
        }
        let (delivered, mut commands_rx) = actor.await.unwrap();
        assert!(commands_rx.try_recv().is_err(), "loser must never enqueue a second decision");
        assert_eq!(delivered["approved"], if http_won { http_approved } else { ws_approved });
    }
}

#[cfg(test)]
#[tokio::test]
async fn ws_handoff_aborted_during_actor_shutdown_leaves_card_open_and_unclaimed() {
    let db = crate::assistant::card_store::memory_db();
    db.execute(
        "INSERT INTO assistant_cards(id, kind, project_key, session_id, title, body, status, payload_json, created_at, updated_at) \
         VALUES('card-shutdown', 'approval', '/proj', 'sess-shutdown', 'Run command', 'Body', 'open', ?1, 100, 100)",
        [json!({"requestId":"req-shutdown"}).to_string()],
    )
    .unwrap();

    // Fill the mailbox to capacity (1) so WS handoff must await capacity on `commands.send(v).await`.
    let (commands_tx, commands_rx) = mpsc::channel(1);
    commands_tx.try_send(json!({"type": "noop"})).unwrap();
    let events = broadcast::channel(8).0;
    let cards = Arc::new(Mutex::new(Cards::default()));
    let state = Arc::new(Mutex::new(json!({"sessionId":"sess-shutdown","phase":"waiting_approval","pendingApproval":null})));
    cards.lock().unwrap().offer(
        &mut state.lock().unwrap(),
        &events,
        json!({"type":"approval_request","requestId":"req-shutdown","tool":"Bash","input":{"command":"printf shutdown"}}),
    );

    let (deleted_tx, _deleted_rx) = tokio::sync::watch::channel(false);
    let st_task = state.clone();
    let cards_task = cards.clone();
    let tx_task = commands_tx.clone();
    let del_task = deleted_tx.clone();
    let handoff = tokio::spawn(async move {
        dispatch_ws_provider_approval(
            &st_task,
            &cards_task,
            &tx_task,
            &del_task,
            "req-shutdown",
            json!({"type":"approval_response","requestId":"req-shutdown","approved":true,"_fromUserSocket":true}),
        )
        .await
    });

    // Wait until the handoff task has claimed the card and is awaiting the full mailbox.
    for _ in 0..50 {
        if cards.lock().unwrap().claim_phase("req-shutdown").is_some() {
            break;
        }
        tokio::task::yield_now().await;
    }
    // While awaiting capacity, another concurrent WS caller sees Busy (NOT Stale) and DB card is untouched (`open`).
    assert_eq!(
        dispatch_ws_provider_approval(
            &state,
            &cards,
            &commands_tx,
            &deleted_tx,
            "req-shutdown",
            json!({"type":"approval_response","requestId":"req-shutdown","approved":false}),
        )
        .await,
        WsApprovalHandoff::Busy
    );
    assert_eq!(crate::assistant::card_store::read(&db, "card-shutdown").unwrap().unwrap()["status"], "open");

    // Actor shuts down before reading the queued approval.
    drop(commands_rx);

    assert_eq!(handoff.await.unwrap(), WsApprovalHandoff::Closed);
    // In-memory claim was released AND the DB card remained `open` (never marked resolved for an undispatched decision).
    assert!(matches!(cards.lock().unwrap().claim(&state.lock().unwrap(), "req-shutdown"), ClaimOutcome::Claimed { .. }));
    let persisted = crate::assistant::card_store::read(&db, "card-shutdown").unwrap().unwrap();
    assert_eq!(persisted["status"], "open");
    assert!(persisted["answer"].is_null());
}

/// The stdin of a child that has exited, for a test whose write must fail. The child exiting is not yet "no reader": a
/// process another test spawned at the same moment holds a copy of the pipe's read end until its exec finishes, and on
/// macOS that exec waits out the first-run check of a fresh executable (hundreds of ms under a full run). Until that
/// copy closes a write lands in the pipe and succeeds, so this waits until a probe write itself fails; the probe's
/// bytes go nowhere either way.
#[cfg(test)]
async fn stdin_of_an_exited_child() -> tokio::process::ChildStdin {
    let mut child = tokio::process::Command::new("sh")
        .args(["-c", "exit 0"])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .unwrap();
    let stdin = child.stdin.take().unwrap();
    let _ = child.wait().await;
    #[cfg(unix)]
    {
        use std::io::Write as _;
        use std::os::fd::AsFd as _;
        let mut probe = std::fs::File::from(stdin.as_fd().try_clone_to_owned().unwrap());
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while probe.write(b"\n").is_ok() {
            assert!(std::time::Instant::now() < deadline, "the exited child's stdin still has a reader after 10s");
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
    }
    stdin
}

#[cfg(test)]
#[tokio::test]
async fn acp_failed_permission_write_leaves_card_open_and_unanswered() {
    use std::process::Stdio;
    let db = crate::assistant::card_store::memory_db();
    db.execute(
        "INSERT INTO assistant_cards(id, kind, project_key, session_id, title, body, status, payload_json, created_at, updated_at) \
         VALUES('card-acp-fail', 'approval', '/proj', 'sess-acp', 'Run command', 'Body', 'open', ?1, 100, 100)",
        [json!({"requestId":"req-acp"}).to_string()],
    )
    .unwrap();

    let events = broadcast::channel(8).0;
    let mut events_rx = events.subscribe();
    let cards = Arc::new(Mutex::new(Cards::default()));
    let state = Arc::new(Mutex::new(json!({"sessionId":"sess-acp","phase":"waiting_approval","pendingApproval":null})));
    cards.lock().unwrap().offer(
        &mut state.lock().unwrap(),
        &events,
        json!({"type":"approval_request","requestId":"req-acp","tool":"Bash","input":{"command":"printf acp"}}),
    );
    // Drain the initial approval_request broadcast.
    let _ = events_rx.try_recv();

    let options = vec![
        json!({"optionId":"allow-once","kind":"allow_once"}),
        json!({"optionId":"reject-once","kind":"reject_once"}),
    ];

    // Case 1: closed/absent stdin returns Err, restores pending_perms, unclaims card, and leaves DB card open.
    let mut pending_perms: HashMap<String, PendingAgyApproval> = HashMap::new();
    pending_perms.insert(
        "req-acp".into(),
        PendingAgyApproval {
            rpc_id: json!(7),
            options: options.clone(),
            tool: "Bash".into(),
            input: json!({"command":"printf acp"}),
        },
    );
    let tok1 = match cards.lock().unwrap().claim(&state.lock().unwrap(), "req-acp") {
        ClaimOutcome::Claimed { token, .. } => token,
        other => panic!("expected Claimed, got {other:?}"),
    };
    let closed_rpc = crate::antigravity::acp::AcpRpc::from_stdin_for_test(None, false);
    let err = dispatch_acp_permission_response(&closed_rpc, &cards, &mut pending_perms, "req-acp", tok1, true, None, |_, _| ())
        .await
        .expect_err("closed ACP stdin must return Err");
    assert!(err.contains("not running"), "unexpected err: {err}");
    assert!(pending_perms.contains_key("req-acp"), "failed write must restore pending_perms");
    assert!(events_rx.try_recv().is_err(), "failed write must not broadcast approval_resolved");
    assert_eq!(state.lock().unwrap()["pendingApproval"]["requestId"], "req-acp");
    let persisted = crate::assistant::card_store::read(&db, "card-acp-fail").unwrap().unwrap();
    assert_eq!(persisted["status"], "open");
    assert!(persisted["answer"].is_null());

    // Case 2: real broken-pipe ChildStdin (child exits immediately before write) also fails cleanly and releases dispatch.
    let broken_stdin = stdin_of_an_exited_child().await;
    let tok2 = match cards.lock().unwrap().claim(&state.lock().unwrap(), "req-acp") {
        ClaimOutcome::Claimed { token, .. } => token,
        other => panic!("expected Claimed after release_dispatch, got {other:?}"),
    };
    let broken_rpc = crate::antigravity::acp::AcpRpc::from_stdin_for_test(Some(broken_stdin), false);
    let pipe_err = dispatch_acp_permission_response(&broken_rpc, &cards, &mut pending_perms, "req-acp", tok2, true, None, |_, _| ())
        .await
        .expect_err("broken pipe ACP write must return Err");
    assert!(pipe_err.contains("write failed"), "unexpected broken pipe err: {pipe_err}");
    assert!(pending_perms.contains_key("req-acp"));
    // Claim was released so a valid retry can still claim the card.
    let tok3 = match cards.lock().unwrap().claim(&state.lock().unwrap(), "req-acp") {
        ClaimOutcome::Claimed { token, .. } => token,
        other => panic!("expected Claimed for retry, got {other:?}"),
    };
    assert!(events_rx.try_recv().is_err());
    let persisted2 = crate::assistant::card_store::read(&db, "card-acp-fail").unwrap().unwrap();
    assert_eq!(persisted2["status"], "open");
    assert!(persisted2["answer"].is_null());

    // Case 3: live stdin pipe succeeds and delivers the exact JSON-RPC permission response to the provider.
    let mut live_child = tokio::process::Command::new("cat")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let live_stdin = live_child.stdin.take().unwrap();
    let live_rpc = crate::antigravity::acp::AcpRpc::from_stdin_for_test(Some(live_stdin), false);
    let dispatched = dispatch_acp_permission_response(&live_rpc, &cards, &mut pending_perms, "req-acp", tok3, true, None, |_, _| ())
        .await
        .expect("live ACP pipe write must succeed");
    assert!(matches!(dispatched, AcpDispatch::Sent(..)));
    assert!(!pending_perms.contains_key("req-acp"));
    live_rpc.close_stdin().await;
    let output = live_child.wait_with_output().await.unwrap();
    let written: Value = serde_json::from_slice(&output.stdout).expect("provider must receive valid JSON-RPC line");
    assert_eq!(written["id"], json!(7));
    assert_eq!(written["result"]["outcome"]["optionId"], "allow-once");
}

#[cfg(test)]
#[tokio::test]
async fn delete_session_under_saturated_mailbox_invalidates_queued_allow_and_cancels_actor() {
    let tmp = tempfile::tempdir().unwrap();
    let server = crate::test_server(tmp.path());
    let (commands, commands_rx) = mpsc::channel(1);
    let (wakes, wakes_rx) = mpsc::channel(1);
    let (deleted, deleted_rx) = tokio::sync::watch::channel(false);
    let acks: AckMap = Default::default();
    let events = broadcast::channel(8).0;
    let cards: Arc<Mutex<Cards>> = Default::default();
    let state = Arc::new(Mutex::new(json!({"sessionId":"sess-sat","phase":"waiting_approval","pendingApproval":null})));
    cards.lock().unwrap().offer(
        &mut state.lock().unwrap(),
        &events,
        json!({"type":"approval_request","requestId":"req-sat","tool":"Bash","input":{"command":"printf danger"}}),
    );

    let handle = Handle {
        server: std::sync::Weak::new(),
        project: "proj".into(),
        project_path: PathBuf::from("/tmp/proj"),
        provider: Provider::Codex,
        wakes,
        deleted_signal: deleted,
        deleted: Arc::new(std::sync::atomic::AtomicBool::new(false)),
        delete_scope: server.chats.begin_scope(),
        acks: acks.clone(),
        ack_timeout: std::time::Duration::from_secs(10),
        cards: cards.clone(),
        tab_results: broadcast::channel(1).0,
        preview: Default::default(),
        commands: commands.clone(),
        events,
        state: state.clone(),
    };
    let chats = Arc::new(Chats::default());
    chats.0.lock().unwrap().insert("proj/sess-sat".into(), handle);

    // Spawn a live actor that is busy until released, then reads from CommandInbox like the real provider loops.
    let gate = Arc::new(tokio::sync::Notify::new());
    let actor_gate = gate.clone();
    let actor_acks = acks.clone();
    let actor_task = tokio::spawn(async move {
        let mut rx = CommandInbox::new(commands_rx, wakes_rx, deleted_rx, actor_acks);
        actor_gate.notified().await;
        let mut received = Vec::new();
        // Active turn loop (`idle = false`)
        while let Some(cmd) = rx.recv(false).await {
            let kind = cmd["type"].as_str().unwrap_or("").to_owned();
            received.push(cmd);
            if kind == "cancel" {
                break;
            }
        }
        // Idle loop (`idle = true`) must immediately observe deletion and exit without dispatching anything.
        assert!(rx.recv(true).await.is_none());
        received
    });

    // Saturate the 1-slot mailbox with an `allow` decision awaiting actor ack BEFORE deletion happens.
    let chats_ans = chats.clone();
    let srv_ans = server.clone();
    let answer_task = tokio::spawn(async move {
        chats_ans.answer_approval(&srv_ans, "sess-sat", "req-sat", &json!({"approved": true}), "assistant_card").await
    });
    for _ in 0..50 {
        if commands.capacity() == 0 {
            break;
        }
        tokio::task::yield_now().await;
    }
    assert!(
        matches!(commands.try_send(json!({"type":"cancel"})), Err(mpsc::error::TrySendError::Full(_))),
        "mailbox must be completely saturated before delete_session"
    );

    // Start deletion while the mailbox is 100% saturated and the actor has not drained it yet.
    let chats_del = chats.clone();
    let delete_task = tokio::spawn(async move {
        chats_del.delete_session("proj", "sess-sat").await;
    });
    tokio::task::yield_now().await;
    // Release the actor to poll its inbox after deletion was triggered.
    gate.notify_one();

    tokio::time::timeout(std::time::Duration::from_secs(2), delete_task)
        .await
        .expect("delete_session must coordinate shutdown without stalling")
        .unwrap();
    // The caller awaiting actor ack MUST see delivery failure (`"failed"`), NEVER `"answered"`.
    assert_eq!(answer_task.await.unwrap(), Some("failed".into()));
    let received = actor_task.await.unwrap();

    // The pre-queued `allow` decision must NEVER reach the actor/provider; only delete-cancel does.
    assert!(
        !received.iter().any(|c| c["type"] == "approval_response"),
        "queued allow leaked to actor after deletion: {received:?}"
    );
    assert_eq!(received, vec![json!({"type": "cancel", "_cancelBy": "delete"})]);
    assert!(commands.is_closed(), "actor must exit and drop its command receiver");
    assert!(chats.find_pending_card("sess-sat", "req-sat").is_none());
    assert_eq!(
        chats.answer_approval(&server, "sess-sat", "req-sat", &json!({"approved": true}), "assistant_card").await,
        Some("stale".into())
    );
    assert!(state.lock().unwrap()["pendingApproval"].is_null());
}

#[cfg(test)]
#[tokio::test]
async fn http_card_answer_carries_actor_ack_for_failed_write_queued_delete_stale_and_success() {
    use axum::body::{to_bytes, Body};
    use axum::http::{Request, StatusCode};
    use axum::Router;
    use std::process::Stdio;
    use tower::ServiceExt;

    let tmp = tempfile::tempdir().unwrap();
    let server = crate::test_server(tmp.path().to_path_buf());
    let app = crate::assistant::cards::routes().with_state(server.clone());

    let insert_card = |id: &str, session_id: &str, request_id: &str| {
        let db = crate::storage::open_known(&server.home, Some(server.db_id)).unwrap();
        db.execute(
            "INSERT INTO assistant_cards(id, kind, project_key, session_id, title, body, status, payload_json, created_at, updated_at) \
             VALUES(?1, 'approval', '/proj', ?2, 'Run command', 'Body', 'open', ?3, 100, 100)",
            rusqlite::params![
                id,
                session_id,
                json!({
                    "projectName": "proj",
                    "requestId": request_id,
                    "deciding": { "kind": "command", "title": "Bash", "facts": [], "text": "printf ok", "complete": true }
                })
                .to_string()
            ],
        )
        .unwrap();
    };
    let read_card = |id: &str| {
        let db = crate::storage::open_known(&server.home, Some(server.db_id)).unwrap();
        crate::assistant::card_store::read(&db, id).unwrap().unwrap()
    };
    async fn post_answer(router: Router, card_id: &str, body: Value) -> (StatusCode, Value) {
        let req = Request::builder()
            .method("POST")
            .uri(format!("/api/assistant/cards/{card_id}/answer"))
            .header("content-type", "application/json")
            .body(Body::from(body.to_string()))
            .unwrap();
        let resp = router.oneshot(req).await.unwrap();
        let status = resp.status();
        let bytes = to_bytes(resp.into_body(), 1024 * 1024).await.unwrap();
        let json: Value = serde_json::from_slice(&bytes).unwrap();
        (status, json)
    }
    let drain_events = |rx: &mut broadcast::Receiver<String>| -> Vec<Value> {
        let mut out = Vec::new();
        while let Ok(s) = rx.try_recv() {
            if let Ok(v) = serde_json::from_str::<Value>(&s) {
                out.push(v);
            }
        }
        out
    };
    let options = vec![
        json!({"optionId":"allow-once","kind":"allow_once"}),
        json!({"optionId":"reject-once","kind":"reject_once"}),
    ];

    // 1. Real HTTP + broken-pipe ACP write: HTTP returns 502 (not 200 answered or 200 stale),
    //    DB card remains open with null answer, and zero server/chat events are emitted.
    {
        let cid = "00000000-0000-4000-8000-000000009001";
        insert_card(cid, "sess-http-acp", "req-http-acp");
        let (commands, commands_rx) = mpsc::channel(4);
        let (wakes, wakes_rx) = mpsc::channel(1);
        let (deleted, deleted_rx) = tokio::sync::watch::channel(false);
        let acks: AckMap = Default::default();
        let chat_events = broadcast::channel(8).0;
        let mut chat_events_rx = chat_events.subscribe();
        let cards: Arc<Mutex<Cards>> = Default::default();
        let state = Arc::new(Mutex::new(json!({"sessionId":"sess-http-acp","phase":"waiting_approval","pendingApproval":null})));
        cards.lock().unwrap().offer(
            &mut state.lock().unwrap(),
            &chat_events,
            json!({"type":"approval_request","requestId":"req-http-acp","tool":"Bash","input":{"command":"printf ok"}}),
        );
        let _ = chat_events_rx.try_recv();

        server.chats.0.lock().unwrap().insert(
            "proj/sess-http-acp".into(),
            Handle {
                server: server.weak.clone(),
                project: "proj".into(),
                project_path: PathBuf::from("/tmp/proj"),
                provider: Provider::Antigravity,
                wakes,
                deleted_signal: deleted,
                deleted: Arc::new(std::sync::atomic::AtomicBool::new(false)),
                delete_scope: server.chats.begin_scope(),
                acks: acks.clone(),
                ack_timeout: std::time::Duration::from_secs(10),
                cards: cards.clone(),
                tab_results: broadcast::channel(1).0,
                preview: Default::default(),
                commands,
                events: chat_events,
                state: state.clone(),
            },
        );

        let broken_stdin = stdin_of_an_exited_child().await;
        let broken_rpc = crate::antigravity::acp::AcpRpc::from_stdin_for_test(Some(broken_stdin), false);

        let cards_actor = cards.clone();
        let acks_actor = acks.clone();
        let opts_actor = options.clone();
        let actor = tokio::spawn(async move {
            let mut rx = CommandInbox::new(commands_rx, wakes_rx, deleted_rx, acks_actor.clone());
            let mut pending_perms = HashMap::new();
            pending_perms.insert(
                "req-http-acp".to_owned(),
                PendingAgyApproval {
                    rpc_id: json!(11),
                    options: opts_actor,
                    tool: "Bash".into(),
                    input: json!({"command":"printf ok"}),
                },
            );
            let cmd = rx.recv(false).await.unwrap();
            let ack = take_ack_from(&acks_actor, &cmd);
            let tok = cmd["_claimToken"].as_u64().unwrap();
            let res = dispatch_acp_permission_response(&broken_rpc, &cards_actor, &mut pending_perms, "req-http-acp", tok, true, None, |_, _| ()).await;
            assert!(res.is_err());
            let _ = send_ack(ack, ApprovalAck::Failed);
            pending_perms
        });

        let mut srv_events = server.events.subscribe();
        let (status, body) = post_answer(app.clone(), cid, json!({"decision":"allow"})).await;
        assert_eq!(status, StatusCode::BAD_GATEWAY, "failed ACP write must return 502: {body}");
        assert_eq!(body["ok"], false);
        let persisted = read_card(cid);
        assert_eq!(persisted["status"], "open", "failed ACP write must keep DB card open");
        assert!(persisted["answer"].is_null());
        assert!(drain_events(&mut srv_events).is_empty(), "failed ACP write must emit zero server card events");
        assert!(chat_events_rx.try_recv().is_err(), "failed ACP write must emit zero approval_resolved events");
        let pending_perms = actor.await.unwrap();
        assert!(pending_perms.contains_key("req-http-acp"));
        assert!(matches!(cards.lock().unwrap().claim(&state.lock().unwrap(), "req-http-acp"), ClaimOutcome::Claimed { .. }), "claim must be released for retry");
    }

    // 2. Real HTTP + queued allow in saturated mailbox, then session deleted before actor writes:
    //    HTTP returns 502 (never 200 answered), DB card stays open, zero server card events emitted,
    //    and the actor never receives the queued `allow` decision.
    {
        let cid = "00000000-0000-4000-8000-000000009002";
        insert_card(cid, "sess-http-del", "req-http-del");
        let (commands, commands_rx) = mpsc::channel(1);
        let (wakes, wakes_rx) = mpsc::channel(1);
        let (deleted, deleted_rx) = tokio::sync::watch::channel(false);
        let acks: AckMap = Default::default();
        let chat_events = broadcast::channel(8).0;
        let mut chat_events_rx = chat_events.subscribe();
        let cards: Arc<Mutex<Cards>> = Default::default();
        let state = Arc::new(Mutex::new(json!({"sessionId":"sess-http-del","phase":"waiting_approval","pendingApproval":null})));
        cards.lock().unwrap().offer(
            &mut state.lock().unwrap(),
            &chat_events,
            json!({"type":"approval_request","requestId":"req-http-del","tool":"Bash","input":{"command":"printf ok"}}),
        );
        let _ = chat_events_rx.try_recv();

        server.chats.0.lock().unwrap().insert(
            "proj/sess-http-del".into(),
            Handle {
                server: server.weak.clone(),
                project: "proj".into(),
                project_path: PathBuf::from("/tmp/proj"),
                provider: Provider::Codex,
                wakes,
                deleted_signal: deleted,
                deleted: Arc::new(std::sync::atomic::AtomicBool::new(false)),
                delete_scope: server.chats.begin_scope(),
                acks: acks.clone(),
                ack_timeout: std::time::Duration::from_secs(10),
                cards: cards.clone(),
                tab_results: broadcast::channel(1).0,
                preview: Default::default(),
                commands: commands.clone(),
                events: chat_events,
                state: state.clone(),
            },
        );

        let gate = Arc::new(tokio::sync::Notify::new());
        let actor_gate = gate.clone();
        let actor_acks = acks.clone();
        let actor = tokio::spawn(async move {
            let mut rx = CommandInbox::new(commands_rx, wakes_rx, deleted_rx, actor_acks);
            actor_gate.notified().await;
            let mut seen = Vec::new();
            while let Some(cmd) = rx.recv(false).await {
                let kind = cmd["type"].as_str().unwrap_or("").to_owned();
                seen.push(cmd);
                if kind == "cancel" {
                    break;
                }
            }
            assert!(rx.recv(true).await.is_none());
            seen
        });

        let mut srv_events = server.events.subscribe();
        let app_req = app.clone();
        let http_task = tokio::spawn(async move { post_answer(app_req, cid, json!({"decision":"allow"})).await });
        for _ in 0..200 {
            if commands.capacity() == 0 {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
        assert_eq!(commands.capacity(), 0, "HTTP allow must be queued in the saturated mailbox");

        let srv_del = server.clone();
        let del_task = tokio::spawn(async move { srv_del.chats.delete_session("proj", "sess-http-del").await });
        tokio::task::yield_now().await;
        gate.notify_one();

        del_task.await.unwrap();
        let (status, body) = http_task.await.unwrap();
        assert_eq!(status, StatusCode::BAD_GATEWAY, "deleted-while-queued HTTP answer must return 502: {body}");
        assert_eq!(body["ok"], false);
        let persisted = read_card(cid);
        assert_eq!(persisted["status"], "open", "deleted-while-queued HTTP answer must not mark card answered");
        assert!(persisted["answer"].is_null());
        assert!(drain_events(&mut srv_events).is_empty(), "failed HTTP delivery must emit zero server card events");
        let seen = actor.await.unwrap();
        assert!(!seen.iter().any(|c| c["type"] == "approval_response"), "queued allow must never reach actor: {seen:?}");
        assert_eq!(seen, vec![json!({"type": "cancel", "_cancelBy": "delete"})]);
        // Any chat WS event from deletion must never carry approved=true.
        while let Ok(ev) = chat_events_rx.try_recv() {
            assert_ne!(ev["approved"], true, "deleted session must never announce approved=true: {ev}");
        }
    }

    // 3. Real HTTP definitive stale: no live chat waiting -> 200 stale:true, DB card closed as resolved,
    //    and server emits assistant:card (status: resolved) + assistant:waiting_changed.
    {
        let cid = "00000000-0000-4000-8000-000000009003";
        insert_card(cid, "sess-missing", "req-missing");
        let mut srv_events = server.events.subscribe();
        let (status, body) = post_answer(app.clone(), cid, json!({"decision":"allow"})).await;
        assert_eq!(status, StatusCode::OK, "definitive stale must return 200 stale:true: {body}");
        assert_eq!(body["data"]["stale"], true);
        assert_eq!(body["data"]["card"]["status"], "resolved");
        assert_eq!(body["data"]["card"]["answer"]["note"], "No longer waiting");
        let persisted = read_card(cid);
        assert_eq!(persisted["status"], "resolved");
        let evs = drain_events(&mut srv_events);
        assert!(evs.iter().any(|e| e["type"] == "assistant:card" && e["card"]["id"] == cid && e["card"]["status"] == "resolved"));
    }

    // 4. Real HTTP + live ACP write success: HTTP returns 200 answered ONLY AFTER child receives JSON-RPC line,
    //    DB card becomes answered, and server emits assistant:card (status: answered).
    {
        let cid = "00000000-0000-4000-8000-000000009004";
        insert_card(cid, "sess-http-ok", "req-http-ok");
        let (commands, commands_rx) = mpsc::channel(4);
        let (wakes, wakes_rx) = mpsc::channel(1);
        let (deleted, deleted_rx) = tokio::sync::watch::channel(false);
        let acks: AckMap = Default::default();
        let chat_events = broadcast::channel(8).0;
        let cards: Arc<Mutex<Cards>> = Default::default();
        let state = Arc::new(Mutex::new(json!({"sessionId":"sess-http-ok","phase":"waiting_approval","pendingApproval":null})));
        cards.lock().unwrap().offer(
            &mut state.lock().unwrap(),
            &chat_events,
            json!({"type":"approval_request","requestId":"req-http-ok","tool":"Bash","input":{"command":"printf ok"}}),
        );
        server.chats.0.lock().unwrap().insert(
            "proj/sess-http-ok".into(),
            Handle {
                server: server.weak.clone(),
                project: "proj".into(),
                project_path: PathBuf::from("/tmp/proj"),
                provider: Provider::Antigravity,
                wakes,
                deleted_signal: deleted,
                deleted: Arc::new(std::sync::atomic::AtomicBool::new(false)),
                delete_scope: server.chats.begin_scope(),
                acks: acks.clone(),
                ack_timeout: std::time::Duration::from_secs(10),
                cards: cards.clone(),
                tab_results: broadcast::channel(1).0,
                preview: Default::default(),
                commands,
                events: chat_events.clone(),
                state: state.clone(),
            },
        );

        let mut live_child = tokio::process::Command::new("cat")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let live_stdin = live_child.stdin.take().unwrap();
        let live_rpc = crate::antigravity::acp::AcpRpc::from_stdin_for_test(Some(live_stdin), false);

        let cards_actor = cards.clone();
        let state_actor = state.clone();
        let acks_actor = acks.clone();
        let opts_actor = options.clone();
        let actor = tokio::spawn(async move {
            let mut rx = CommandInbox::new(commands_rx, wakes_rx, deleted_rx, acks_actor.clone());
            let mut pending_perms = HashMap::new();
            pending_perms.insert(
                "req-http-ok".to_owned(),
                PendingAgyApproval {
                    rpc_id: json!(19),
                    options: opts_actor,
                    tool: "Bash".into(),
                    input: json!({"command":"printf ok"}),
                },
            );
            let cmd = rx.recv(false).await.unwrap();
            let ack = take_ack_from(&acks_actor, &cmd);
            let tok = cmd["_claimToken"].as_u64().unwrap();
            let ok = dispatch_acp_permission_response(&live_rpc, &cards_actor, &mut pending_perms, "req-http-ok", tok, true, None, |_, _| ())
                .await
                .unwrap();
            assert!(matches!(ok, AcpDispatch::Sent(..)));
            {
                let mut st = state_actor.lock().unwrap();
                cards_actor.lock().unwrap().finish(
                    &mut st,
                    &chat_events,
                    "req-http-ok",
                    Some(ResolvedCard::answered(true, Some("assistant_card".into()), None)),
                );
            }
            let _ = send_ack(ack, ApprovalAck::Answered);
            live_rpc.close_stdin().await;
            live_child.wait_with_output().await.unwrap()
        });

        let mut srv_events = server.events.subscribe();
        let (status, body) = post_answer(app.clone(), cid, json!({"decision":"allow"})).await;
        assert_eq!(status, StatusCode::OK, "live ACP write must return 200 answered: {body}");
        assert!(body["data"].get("stale").is_none());
        assert_eq!(body["data"]["card"]["status"], "answered");
        assert_eq!(body["data"]["card"]["answer"]["approved"], true);
        let persisted = read_card(cid);
        assert_eq!(persisted["status"], "answered");
        assert_eq!(persisted["answer"]["approved"], true);
        let evs = drain_events(&mut srv_events);
        assert!(evs.iter().any(|e| e["type"] == "assistant:card" && e["card"]["id"] == cid && e["card"]["status"] == "answered"));
        let output = actor.await.unwrap();
        let written: Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(written["id"], json!(19));
        assert_eq!(written["result"]["outcome"]["optionId"], "allow-once");
    }
}

#[cfg(test)]
#[tokio::test]
async fn http_card_answer_delayed_actor_timeout_cancel_and_retry_never_double_dispatches() {
    use super::approval_queue::ClaimPhase;
    use axum::body::{to_bytes, Body};
    use axum::http::{Request, StatusCode};
    use axum::Router;
    use std::process::Stdio;
    use tower::ServiceExt;

    let tmp = tempfile::tempdir().unwrap();
    let server = crate::test_server(tmp.path().to_path_buf());
    let app = crate::assistant::cards::routes().with_state(server.clone());

    let insert_card = |id: &str, session_id: &str, request_id: &str| {
        let db = crate::storage::open_known(&server.home, Some(server.db_id)).unwrap();
        db.execute(
            "INSERT INTO assistant_cards(id, kind, project_key, session_id, title, body, status, payload_json, created_at, updated_at) \
             VALUES(?1, 'approval', '/proj', ?2, 'Run command', 'Body', 'open', ?3, 100, 100)",
            rusqlite::params![
                id,
                session_id,
                json!({
                    "projectName": "proj",
                    "requestId": request_id,
                    "deciding": { "kind": "command", "title": "Bash", "facts": [], "text": "printf ok", "complete": true }
                })
                .to_string()
            ],
        )
        .unwrap();
    };
    let read_card = |id: &str| {
        let db = crate::storage::open_known(&server.home, Some(server.db_id)).unwrap();
        crate::assistant::card_store::read(&db, id).unwrap().unwrap()
    };
    async fn post_answer(router: Router, card_id: &str, body: Value) -> (StatusCode, Value) {
        let req = Request::builder()
            .method("POST")
            .uri(format!("/api/assistant/cards/{card_id}/answer"))
            .header("content-type", "application/json")
            .body(Body::from(body.to_string()))
            .unwrap();
        let resp = router.oneshot(req).await.unwrap();
        let status = resp.status();
        let bytes = to_bytes(resp.into_body(), 1024 * 1024).await.unwrap();
        let json: Value = serde_json::from_slice(&bytes).unwrap();
        (status, json)
    }
    let options = vec![
        json!({"optionId":"allow-once","kind":"allow_once"}),
        json!({"optionId":"reject-once","kind":"reject_once"}),
    ];

    // (a1) Delayed actor BEFORE dispatch + timeout + retry:
    //      Call 1 (`allow`) times out while still `Queued(t1)` -> atomically cancelled to `Open`.
    //      Retry Call 2 (`deny`) claims `Queued(t2)`. When delayed actor drains BOTH queued commands,
    //      `t1` is dropped by `begin_dispatch` (0 writes) and ONLY `t2` (`reject-once`) reaches the provider.
    {
        let cid = "00000000-0000-4000-8000-000000009101";
        insert_card(cid, "sess-delay-pre", "req-delay-pre");
        let (commands, commands_rx) = mpsc::channel(8);
        let (wakes, wakes_rx) = mpsc::channel(1);
        let (deleted, deleted_rx) = tokio::sync::watch::channel(false);
        let acks: AckMap = Default::default();
        let chat_events = broadcast::channel(8).0;
        let cards: Arc<Mutex<Cards>> = Default::default();
        let state = Arc::new(Mutex::new(json!({"sessionId":"sess-delay-pre","phase":"waiting_approval","pendingApproval":null})));
        cards.lock().unwrap().offer(
            &mut state.lock().unwrap(),
            &chat_events,
            json!({"type":"approval_request","requestId":"req-delay-pre","tool":"Bash","input":{"command":"printf ok"}}),
        );
        server.chats.0.lock().unwrap().insert(
            "proj/sess-delay-pre".into(),
            Handle {
                server: server.weak.clone(),
                project: "proj".into(),
                project_path: PathBuf::from("/tmp/proj"),
                provider: Provider::Antigravity,
                wakes,
                deleted_signal: deleted,
                deleted: Arc::new(std::sync::atomic::AtomicBool::new(false)),
                delete_scope: server.chats.begin_scope(),
                acks: acks.clone(),
                ack_timeout: std::time::Duration::from_millis(60),
                cards: cards.clone(),
                tab_results: broadcast::channel(1).0,
                preview: Default::default(),
                commands,
                events: chat_events.clone(),
                state: state.clone(),
            },
        );

        let mut live_child = tokio::process::Command::new("cat")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let live_stdin = live_child.stdin.take().unwrap();
        let live_rpc = crate::antigravity::acp::AcpRpc::from_stdin_for_test(Some(live_stdin), false);

        let release_actor = Arc::new(tokio::sync::Notify::new());
        let actor_release = release_actor.clone();
        let cards_actor = cards.clone();
        let state_actor = state.clone();
        let acks_actor = acks.clone();
        let opts_actor = options.clone();
        let actor = tokio::spawn(async move {
            let mut rx = CommandInbox::new(commands_rx, wakes_rx, deleted_rx, acks_actor.clone());
            let mut pending_perms = HashMap::new();
            pending_perms.insert(
                "req-delay-pre".to_owned(),
                PendingAgyApproval {
                    rpc_id: json!(101),
                    options: opts_actor,
                    tool: "Bash".into(),
                    input: json!({"command":"printf ok"}),
                },
            );
            actor_release.notified().await;
            let mut outcomes = Vec::new();
            for _ in 0..2 {
                let cmd = rx.recv(false).await.unwrap();
                let ack = take_ack_from(&acks_actor, &cmd);
                let tok = cmd["_claimToken"].as_u64().unwrap();
                let approved = cmd["approved"] == true;
                match dispatch_acp_permission_response(&live_rpc, &cards_actor, &mut pending_perms, "req-delay-pre", tok, approved, None, |_, _| ()).await.unwrap() {
                    AcpDispatch::Sent(..) => {
                        {
                            let mut st = state_actor.lock().unwrap();
                            cards_actor.lock().unwrap().finish(
                                &mut st,
                                &chat_events,
                                "req-delay-pre",
                                Some(ResolvedCard::answered(approved, Some("assistant_card".into()), None)),
                            );
                        }
                        let _ = send_ack(ack, ApprovalAck::Answered);
                        outcomes.push(("sent", approved));
                    }
                    AcpDispatch::Cancelled(_) => {
                        let _ = send_ack(ack, ApprovalAck::Failed);
                        outcomes.push(("cancelled", approved));
                    }
                    AcpDispatch::Missing(_) => {
                        let _ = send_ack(ack, ApprovalAck::Stale);
                        outcomes.push(("missing", approved));
                    }
                }
            }
            live_rpc.close_stdin().await;
            (outcomes, live_child.wait_with_output().await.unwrap())
        });

        // Call 1 (`allow`) times out after 60ms while actor is blocked before reading mailbox.
        let (s1, b1) = post_answer(app.clone(), cid, json!({"decision":"allow"})).await;
        assert_eq!(s1, StatusCode::BAD_GATEWAY, "timed-out call 1 must return 502: {b1}");
        assert_eq!(read_card(cid)["status"], "open", "timed-out call 1 must leave DB card open");
        assert_eq!(cards.lock().unwrap().claim_phase("req-delay-pre"), None, "pre-dispatch timeout must atomically cancel Queued claim");

        // Launch retry Call 2 (`deny`), then release the delayed actor.
        let app2 = app.clone();
        let retry_task = tokio::spawn(async move { post_answer(app2, cid, json!({"decision":"deny"})).await });
        for _ in 0..100 {
            if cards.lock().unwrap().claim_phase("req-delay-pre").is_some() {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(2)).await;
        }
        release_actor.notify_one();

        let (s2, b2) = retry_task.await.unwrap();
        assert_eq!(s2, StatusCode::OK, "retry call 2 must succeed: {b2}");
        assert_eq!(b2["data"]["card"]["status"], "answered");
        assert_eq!(b2["data"]["card"]["answer"]["approved"], false);
        let persisted = read_card(cid);
        assert_eq!(persisted["status"], "answered");
        assert_eq!(persisted["answer"]["approved"], false);

        let (outcomes, output) = actor.await.unwrap();
        assert_eq!(outcomes, vec![("cancelled", true), ("sent", false)]);
        let stdout = String::from_utf8(output.stdout).unwrap();
        let lines: Vec<&str> = stdout.lines().collect();
        assert_eq!(lines.len(), 1, "provider must receive EXACTLY ONE action (timed-out call 1 must never execute): {stdout}");
        let written: Value = serde_json::from_str(lines[0]).unwrap();
        assert_eq!(written["id"], json!(101));
        assert_eq!(written["result"]["outcome"]["optionId"], "reject-once");
    }

    // (a2) Delayed actor ALREADY in `Dispatching(t1)` + timeout + retry + late actor completion:
    //      Call 1 (`allow`) times out after actor entered `Dispatching(t1)` -> ownership stays with actor!
    //      Retry Call 2 (`deny`) during slow dispatch gets 409 `approval_in_progress` (DB stays open, 0 enqueue).
    //      Delayed actor then finishes Call 1's `allow` write, sees caller ack closed, and persists DB card
    //      as `answered (approved: true)`. Post-completion Retry Call 3 gets 409 `already_answered`.
    //      Provider receives EXACTLY ONE action (`allow-once`), and DB matches it.
    {
        let cid = "00000000-0000-4000-8000-000000009102";
        insert_card(cid, "sess-delay-mid", "req-delay-mid");
        let (commands, commands_rx) = mpsc::channel(8);
        let (wakes, wakes_rx) = mpsc::channel(1);
        let (deleted, deleted_rx) = tokio::sync::watch::channel(false);
        let acks: AckMap = Default::default();
        let chat_events = broadcast::channel(8).0;
        let cards: Arc<Mutex<Cards>> = Default::default();
        let state = Arc::new(Mutex::new(json!({"sessionId":"sess-delay-mid","phase":"waiting_approval","pendingApproval":null})));
        cards.lock().unwrap().offer(
            &mut state.lock().unwrap(),
            &chat_events,
            json!({"type":"approval_request","requestId":"req-delay-mid","tool":"Bash","input":{"command":"printf ok"}}),
        );
        server.chats.0.lock().unwrap().insert(
            "proj/sess-delay-mid".into(),
            Handle {
                server: server.weak.clone(),
                project: "proj".into(),
                project_path: PathBuf::from("/tmp/proj"),
                provider: Provider::Antigravity,
                wakes,
                deleted_signal: deleted,
                deleted: Arc::new(std::sync::atomic::AtomicBool::new(false)),
                delete_scope: server.chats.begin_scope(),
                acks: acks.clone(),
                ack_timeout: std::time::Duration::from_millis(60),
                cards: cards.clone(),
                tab_results: broadcast::channel(1).0,
                preview: Default::default(),
                commands,
                events: chat_events.clone(),
                state: state.clone(),
            },
        );

        let mut live_child = tokio::process::Command::new("cat")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let live_stdin = live_child.stdin.take().unwrap();
        let live_rpc = crate::antigravity::acp::AcpRpc::from_stdin_for_test(Some(live_stdin), false);

        let entered_dispatch = Arc::new(tokio::sync::Notify::new());
        let finish_write = Arc::new(tokio::sync::Notify::new());
        let actor_entered = entered_dispatch.clone();
        let actor_finish = finish_write.clone();
        let cards_actor = cards.clone();
        let state_actor = state.clone();
        let acks_actor = acks.clone();
        let srv_actor = server.clone();
        let opts_actor = options.clone();
        let actor = tokio::spawn(async move {
            let mut rx = CommandInbox::new(commands_rx, wakes_rx, deleted_rx, acks_actor.clone());
            let cmd = rx.recv(false).await.unwrap();
            let ack = take_ack_from(&acks_actor, &cmd);
            let tok = cmd["_claimToken"].as_u64().unwrap();
            let approved = cmd["approved"] == true;
            assert!(cards_actor.lock().unwrap().begin_dispatch("req-delay-mid", tok));
            actor_entered.notify_one();
            // Simulate slow provider write outlasting Call 1's timeout AND Retry Call 2.
            actor_finish.notified().await;
            live_rpc
                .respond(json!(102), crate::antigravity::acp::permission_outcome(&opts_actor, approved))
                .await
                .unwrap();
            // Mirror `Turn::hand_off_answer` + `finish_handed_off`: durable answer, then the claim, then the (closed) ack.
            persist_answered_card(&srv_actor, &["sess-delay-mid".to_owned()], "req-delay-mid", approved, Some("assistant_card")).await.unwrap();
            {
                let mut st = state_actor.lock().unwrap();
                cards_actor.lock().unwrap().finish(
                    &mut st,
                    &chat_events,
                    "req-delay-mid",
                    Some(ResolvedCard::answered(approved, Some("assistant_card".into()), None)),
                );
            }
            let delivered = send_ack(ack, ApprovalAck::Answered);
            assert!(!delivered, "timed-out caller must have closed ack_rx before late write finished");
            live_rpc.close_stdin().await;
            live_child.wait_with_output().await.unwrap()
        });

        let app1 = app.clone();
        let call1 = tokio::spawn(async move { post_answer(app1, cid, json!({"decision":"allow"})).await });
        entered_dispatch.notified().await;
        // Wait for Call 1 to time out while actor is STILL in `Dispatching`.
        let (s1, b1) = call1.await.unwrap();
        assert_eq!(s1, StatusCode::BAD_GATEWAY, "timed-out call 1 during Dispatching must return 502: {b1}");
        assert!(matches!(cards.lock().unwrap().claim_phase("req-delay-mid"), Some(ClaimPhase::Dispatching(_))), "timeout during Dispatching must keep actor ownership");
        assert_eq!(read_card(cid)["status"], "open");

        // Retry Call 2 (`deny`) while actor is STILL in `Dispatching`: MUST get 409 busy, DB stays open!
        let (s2, b2) = post_answer(app.clone(), cid, json!({"decision":"deny"})).await;
        assert_eq!(s2, StatusCode::CONFLICT, "retry during Dispatching must return 409 busy: {b2}");
        assert_eq!(b2["error"], "approval_in_progress");
        assert_eq!(read_card(cid)["status"], "open");

        // Let the delayed actor finish writing Call 1's `allow`.
        finish_write.notify_one();
        let output = actor.await.unwrap();

        // DB row must now be `answered (approved: true)` matching the single provider write!
        let persisted = read_card(cid);
        assert_eq!(persisted["status"], "answered");
        assert_eq!(persisted["answer"]["approved"], true);

        // Retry Call 3 after late actor completion gets 409 already_answered (0 second provider action).
        let (s3, b3) = post_answer(app.clone(), cid, json!({"decision":"deny"})).await;
        assert_eq!(s3, StatusCode::CONFLICT, "post-completion retry must return 409 already_answered: {b3}");
        assert_eq!(b3["error"], "already_answered");
        assert_eq!(b3["data"]["card"]["status"], "answered");
        assert_eq!(b3["data"]["card"]["answer"]["approved"], true);

        let stdout = String::from_utf8(output.stdout).unwrap();
        let lines: Vec<&str> = stdout.lines().collect();
        assert_eq!(lines.len(), 1, "provider must receive EXACTLY ONE line: {stdout}");
        let written: Value = serde_json::from_str(lines[0]).unwrap();
        assert_eq!(written["id"], json!(102));
        assert_eq!(written["result"]["outcome"]["optionId"], "allow-once");
    }

    // (a3) Caller cancellation (HTTP future aborted mid-flight while `Queued(t1)`):
    //      ClaimGuard drop cancels `Queued(t1) -> Open`, so delayed actor drops `t1` and retry succeeds once.
    {
        let cid = "00000000-0000-4000-8000-000000009103";
        insert_card(cid, "sess-abort-pre", "req-abort-pre");
        let (commands, mut commands_rx) = mpsc::channel(8);
        let (wakes, _wakes_rx) = mpsc::channel(1);
        let (deleted, _deleted_rx) = tokio::sync::watch::channel(false);
        let acks: AckMap = Default::default();
        let chat_events = broadcast::channel(8).0;
        let cards: Arc<Mutex<Cards>> = Default::default();
        let state = Arc::new(Mutex::new(json!({"sessionId":"sess-abort-pre","phase":"waiting_approval","pendingApproval":null})));
        cards.lock().unwrap().offer(
            &mut state.lock().unwrap(),
            &chat_events,
            json!({"type":"approval_request","requestId":"req-abort-pre","tool":"Bash","input":{"command":"printf ok"}}),
        );
        server.chats.0.lock().unwrap().insert(
            "proj/sess-abort-pre".into(),
            Handle {
                server: server.weak.clone(),
                project: "proj".into(),
                project_path: PathBuf::from("/tmp/proj"),
                provider: Provider::Antigravity,
                wakes,
                deleted_signal: deleted,
                deleted: Arc::new(std::sync::atomic::AtomicBool::new(false)),
                delete_scope: server.chats.begin_scope(),
                acks: acks.clone(),
                ack_timeout: std::time::Duration::from_secs(10),
                cards: cards.clone(),
                tab_results: broadcast::channel(1).0,
                preview: Default::default(),
                commands,
                events: chat_events.clone(),
                state: state.clone(),
            },
        );

        let app1 = app.clone();
        let cancelled_call = tokio::spawn(async move { post_answer(app1, cid, json!({"decision":"allow"})).await });
        for _ in 0..200 {
            if cards.lock().unwrap().claim_phase("req-abort-pre").is_some() {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(2)).await;
        }
        assert!(matches!(cards.lock().unwrap().claim_phase("req-abort-pre"), Some(ClaimPhase::Queued(_))));
        cancelled_call.abort();
        let _ = cancelled_call.await;
        assert_eq!(cards.lock().unwrap().claim_phase("req-abort-pre"), None, "dropping HTTP future while Queued must cancel claim");
        assert_eq!(read_card(cid)["status"], "open");

        let dropped_cmd = commands_rx.recv().await.unwrap();
        let stale_tok = dropped_cmd["_claimToken"].as_u64().unwrap();
        assert!(!cards.lock().unwrap().begin_dispatch("req-abort-pre", stale_tok), "aborted queued command must be refused by begin_dispatch");
    }
}

#[cfg(test)]
#[tokio::test]
async fn http_card_answer_concurrent_loser_and_failed_winner_keep_db_card_open() {
    use axum::body::{to_bytes, Body};
    use axum::http::{Request, StatusCode};
    use axum::Router;
    use std::process::Stdio;
    use tower::ServiceExt;

    let tmp = tempfile::tempdir().unwrap();
    let server = crate::test_server(tmp.path().to_path_buf());
    let app = crate::assistant::cards::routes().with_state(server.clone());

    let insert_card = |id: &str, session_id: &str, request_id: &str| {
        let db = crate::storage::open_known(&server.home, Some(server.db_id)).unwrap();
        db.execute(
            "INSERT INTO assistant_cards(id, kind, project_key, session_id, title, body, status, payload_json, created_at, updated_at) \
             VALUES(?1, 'approval', '/proj', ?2, 'Run command', 'Body', 'open', ?3, 100, 100)",
            rusqlite::params![
                id,
                session_id,
                json!({
                    "projectName": "proj",
                    "requestId": request_id,
                    "deciding": { "kind": "command", "title": "Bash", "facts": [], "text": "printf ok", "complete": true }
                })
                .to_string()
            ],
        )
        .unwrap();
    };
    let read_card = |id: &str| {
        let db = crate::storage::open_known(&server.home, Some(server.db_id)).unwrap();
        crate::assistant::card_store::read(&db, id).unwrap().unwrap()
    };
    async fn post_answer(router: Router, card_id: &str, body: Value) -> (StatusCode, Value) {
        let req = Request::builder()
            .method("POST")
            .uri(format!("/api/assistant/cards/{card_id}/answer"))
            .header("content-type", "application/json")
            .body(Body::from(body.to_string()))
            .unwrap();
        let resp = router.oneshot(req).await.unwrap();
        let status = resp.status();
        let bytes = to_bytes(resp.into_body(), 1024 * 1024).await.unwrap();
        let json: Value = serde_json::from_slice(&bytes).unwrap();
        (status, json)
    }
    let options = vec![
        json!({"optionId":"allow-once","kind":"allow_once"}),
        json!({"optionId":"reject-once","kind":"reject_once"}),
    ];

    // (b1) HTTP winner (`allow`) enters actor; concurrent HTTP loser (`deny`) arrives while winner
    //      is in flight -> loser gets 409 `approval_in_progress` (NOT 200 stale!) and DB stays `open`.
    //      Winner's ACP write then fails (broken pipe) -> winner gets 502, DB STILL `open`, claim released,
    //      0 provider actions. A subsequent retry (`deny`) succeeds 200 answered on a live pipe!
    {
        let cid = "00000000-0000-4000-8000-000000009201";
        insert_card(cid, "sess-loser-fail", "req-loser-fail");
        let (commands, commands_rx) = mpsc::channel(8);
        let (wakes, wakes_rx) = mpsc::channel(1);
        let (deleted, deleted_rx) = tokio::sync::watch::channel(false);
        let acks: AckMap = Default::default();
        let chat_events = broadcast::channel(8).0;
        let cards: Arc<Mutex<Cards>> = Default::default();
        let state = Arc::new(Mutex::new(json!({"sessionId":"sess-loser-fail","phase":"waiting_approval","pendingApproval":null})));
        cards.lock().unwrap().offer(
            &mut state.lock().unwrap(),
            &chat_events,
            json!({"type":"approval_request","requestId":"req-loser-fail","tool":"Bash","input":{"command":"printf ok"}}),
        );
        server.chats.0.lock().unwrap().insert(
            "proj/sess-loser-fail".into(),
            Handle {
                server: server.weak.clone(),
                project: "proj".into(),
                project_path: PathBuf::from("/tmp/proj"),
                provider: Provider::Antigravity,
                wakes,
                deleted_signal: deleted,
                deleted: Arc::new(std::sync::atomic::AtomicBool::new(false)),
                delete_scope: server.chats.begin_scope(),
                acks: acks.clone(),
                ack_timeout: std::time::Duration::from_secs(10),
                cards: cards.clone(),
                tab_results: broadcast::channel(1).0,
                preview: Default::default(),
                commands,
                events: chat_events.clone(),
                state: state.clone(),
            },
        );

        let broken_stdin = stdin_of_an_exited_child().await;
        let broken_rpc = crate::antigravity::acp::AcpRpc::from_stdin_for_test(Some(broken_stdin), false);

        let mut live_child = tokio::process::Command::new("cat")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let live_stdin = live_child.stdin.take().unwrap();
        let live_rpc = crate::antigravity::acp::AcpRpc::from_stdin_for_test(Some(live_stdin), false);

        let release_winner = Arc::new(tokio::sync::Notify::new());
        let actor_release = release_winner.clone();
        let cards_actor = cards.clone();
        let state_actor = state.clone();
        let acks_actor = acks.clone();
        let opts_actor = options.clone();
        let actor = tokio::spawn(async move {
            let mut rx = CommandInbox::new(commands_rx, wakes_rx, deleted_rx, acks_actor.clone());
            let mut pending_perms = HashMap::new();
            pending_perms.insert(
                "req-loser-fail".to_owned(),
                PendingAgyApproval {
                    rpc_id: json!(201),
                    options: opts_actor,
                    tool: "Bash".into(),
                    input: json!({"command":"printf ok"}),
                },
            );
            // Winner command sits queued until loser has returned 409 busy; then winner fails on broken pipe.
            actor_release.notified().await;
            let cmd1 = rx.recv(false).await.unwrap();
            let ack1 = take_ack_from(&acks_actor, &cmd1);
            let tok1 = cmd1["_claimToken"].as_u64().unwrap();
            let err = dispatch_acp_permission_response(&broken_rpc, &cards_actor, &mut pending_perms, "req-loser-fail", tok1, true, None, |_, _| ()).await;
            assert!(err.is_err(), "winner broken-pipe write must fail");
            let _ = send_ack(ack1, ApprovalAck::Failed);

            // Next valid retry command succeeds on the live pipe.
            let cmd2 = rx.recv(false).await.unwrap();
            let ack2 = take_ack_from(&acks_actor, &cmd2);
            let tok2 = cmd2["_claimToken"].as_u64().unwrap();
            let approved2 = cmd2["approved"] == true;
            let ok = dispatch_acp_permission_response(&live_rpc, &cards_actor, &mut pending_perms, "req-loser-fail", tok2, approved2, None, |_, _| ()).await.unwrap();
            assert!(matches!(ok, AcpDispatch::Sent(..)));
            {
                let mut st = state_actor.lock().unwrap();
                cards_actor.lock().unwrap().finish(
                    &mut st,
                    &chat_events,
                    "req-loser-fail",
                    Some(ResolvedCard::answered(approved2, Some("assistant_card".into()), None)),
                );
            }
            let _ = send_ack(ack2, ApprovalAck::Answered);
            live_rpc.close_stdin().await;
            live_child.wait_with_output().await.unwrap()
        });

        // Start winner HTTP call (`allow`) and wait until it owns the claim.
        let mut srv_events = server.events.subscribe();
        let app_w = app.clone();
        let winner_task = tokio::spawn(async move { post_answer(app_w, cid, json!({"decision":"allow"})).await });
        for _ in 0..200 {
            if cards.lock().unwrap().claim_phase("req-loser-fail").is_some() {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(2)).await;
        }

        // Concurrent HTTP loser (`deny`) arrives while winner is in flight.
        let (s_loser, b_loser) = post_answer(app.clone(), cid, json!({"decision":"deny"})).await;
        assert_eq!(s_loser, StatusCode::CONFLICT, "concurrent loser must get 409 busy (not 200 stale): {b_loser}");
        assert_eq!(b_loser["error"], "approval_in_progress");
        assert_eq!(b_loser["data"]["card"]["status"], "open");
        assert_eq!(read_card(cid)["status"], "open", "concurrent loser must NOT resolve the open DB card");

        // Now let winner fail its broken-pipe ACP write.
        release_winner.notify_one();
        let (s_winner, b_winner) = winner_task.await.unwrap();
        assert_eq!(s_winner, StatusCode::BAD_GATEWAY, "failed winner must return 502: {b_winner}");
        // After BOTH loser and failed winner finished: DB card MUST still be `open` with null answer and 0 events!
        let persisted = read_card(cid);
        assert_eq!(persisted["status"], "open", "DB card must remain open after concurrent loser + failed winner");
        assert!(persisted["answer"].is_null());
        assert_eq!(cards.lock().unwrap().claim_phase("req-loser-fail"), None);
        assert!(srv_events.try_recv().is_err(), "zero card-change events may fire while card stays open");

        // Subsequent retry (`deny`) now succeeds cleanly and delivers ONE action to the live provider.
        let (s_retry, b_retry) = post_answer(app.clone(), cid, json!({"decision":"deny"})).await;
        assert_eq!(s_retry, StatusCode::OK, "retry after failed winner must succeed: {b_retry}");
        assert_eq!(b_retry["data"]["card"]["status"], "answered");
        assert_eq!(b_retry["data"]["card"]["answer"]["approved"], false);
        assert_eq!(read_card(cid)["status"], "answered");
        let output = actor.await.unwrap();
        let stdout = String::from_utf8(output.stdout).unwrap();
        let lines: Vec<&str> = stdout.lines().collect();
        assert_eq!(lines.len(), 1);
        let written: Value = serde_json::from_str(lines[0]).unwrap();
        assert_eq!(written["id"], json!(201));
        assert_eq!(written["result"]["outcome"]["optionId"], "reject-once");
    }

    // (b2) WS winner (`allow`) + concurrent HTTP loser (`deny`) + failed WS write -> DB card stays `open`!
    {
        let cid = "00000000-0000-4000-8000-000000009202";
        insert_card(cid, "sess-ws-loser", "req-ws-loser");
        let (commands, mut commands_rx) = mpsc::channel(8);
        let (wakes, _wakes_rx) = mpsc::channel(1);
        let (deleted, _deleted_rx) = tokio::sync::watch::channel(false);
        let acks: AckMap = Default::default();
        let chat_events = broadcast::channel(8).0;
        let cards: Arc<Mutex<Cards>> = Default::default();
        let state = Arc::new(Mutex::new(json!({"sessionId":"sess-ws-loser","phase":"waiting_approval","pendingApproval":null})));
        cards.lock().unwrap().offer(
            &mut state.lock().unwrap(),
            &chat_events,
            json!({"type":"approval_request","requestId":"req-ws-loser","tool":"Bash","input":{"command":"printf ok"}}),
        );
        server.chats.0.lock().unwrap().insert(
            "proj/sess-ws-loser".into(),
            Handle {
                server: server.weak.clone(),
                project: "proj".into(),
                project_path: PathBuf::from("/tmp/proj"),
                provider: Provider::Antigravity,
                wakes,
                deleted_signal: deleted.clone(),
                deleted: Arc::new(std::sync::atomic::AtomicBool::new(false)),
                delete_scope: server.chats.begin_scope(),
                acks,
                ack_timeout: std::time::Duration::from_secs(10),
                cards: cards.clone(),
                tab_results: broadcast::channel(1).0,
                preview: Default::default(),
                commands: commands.clone(),
                events: chat_events,
                state: state.clone(),
            },
        );

        // WS claims and enqueues `allow`.
        assert_eq!(
            dispatch_ws_provider_approval(
                &state,
                &cards,
                &commands,
                &deleted,
                "req-ws-loser",
                json!({"type":"approval_response","requestId":"req-ws-loser","approved":true,"_fromUserSocket":true}),
            )
            .await,
            WsApprovalHandoff::Dispatched
        );

        // Concurrent HTTP loser arrives before actor writes WS's decision: gets 409 busy, DB stays `open`.
        let (s_loser, b_loser) = post_answer(app.clone(), cid, json!({"decision":"deny"})).await;
        assert_eq!(s_loser, StatusCode::CONFLICT, "HTTP loser against in-flight WS winner must get 409 busy: {b_loser}");
        assert_eq!(b_loser["error"], "approval_in_progress");
        assert_eq!(read_card(cid)["status"], "open");

        // Actor tries to write WS's decision to a broken ACP pipe -> fails and restores claim to `Open`.
        let ws_cmd = commands_rx.recv().await.unwrap();
        let ws_tok = ws_cmd["_claimToken"].as_u64().unwrap();
        let closed_rpc = crate::antigravity::acp::AcpRpc::from_stdin_for_test(None, false);
        let mut pending_perms = HashMap::new();
        pending_perms.insert(
            "req-ws-loser".to_owned(),
            PendingAgyApproval {
                rpc_id: json!(202),
                options: options.clone(),
                tool: "Bash".into(),
                input: json!({"command":"printf ok"}),
            },
        );
        assert!(dispatch_acp_permission_response(&closed_rpc, &cards, &mut pending_perms, "req-ws-loser", ws_tok, true, None, |_, _| ()).await.is_err());

        // Card is STILL open in DB and unclaimed in `Cards`!
        assert_eq!(read_card(cid)["status"], "open");
        assert!(read_card(cid)["answer"].is_null());
        assert_eq!(cards.lock().unwrap().claim_phase("req-ws-loser"), None);
        assert!(pending_perms.contains_key("req-ws-loser"));
    }
}

/// Hold 6: once the provider took an HTTP answer, the chat's actor is the one owner of the card's durable answer. It
/// writes it before it lets the request go, whether the caller that sent the answer still waits, gave up, or another
/// caller arrives meanwhile, and the caller that still waits gets its normal 200.
#[cfg(test)]
#[tokio::test]
async fn http_card_answer_durable_success_is_owned_by_the_actor_after_provider_success() {
    use axum::body::{to_bytes, Body};
    use axum::http::{Request, StatusCode};
    use axum::Router;
    use super::approval_queue::ClaimPhase;
    use std::process::Stdio;
    use tokio::sync::Notify;
    use tower::ServiceExt;

    let tmp = tempfile::tempdir().unwrap();
    let server = crate::test_server(tmp.path().to_path_buf());
    let app = crate::assistant::cards::routes().with_state(server.clone());

    let insert_card = |id: &str, session_id: &str, request_id: &str| {
        let db = crate::storage::open_known(&server.home, Some(server.db_id)).unwrap();
        db.execute(
            "INSERT INTO assistant_cards(id, kind, project_key, session_id, title, body, status, payload_json, created_at, updated_at) \
             VALUES(?1, 'approval', '/proj', ?2, 'Run command', 'Body', 'open', ?3, 100, 100)",
            rusqlite::params![
                id,
                session_id,
                json!({
                    "projectName": "proj",
                    "requestId": request_id,
                    "deciding": { "kind": "command", "title": "Bash", "facts": [], "text": "printf ok", "complete": true }
                })
                .to_string()
            ],
        )
        .unwrap();
    };
    let read_card = |id: &str| {
        let db = crate::storage::open_known(&server.home, Some(server.db_id)).unwrap();
        crate::assistant::card_store::read(&db, id).unwrap().unwrap()
    };
    async fn post_answer(router: Router, card_id: &str, body: Value) -> (StatusCode, Value) {
        let req = Request::builder()
            .method("POST")
            .uri(format!("/api/assistant/cards/{card_id}/answer"))
            .header("content-type", "application/json")
            .body(Body::from(body.to_string()))
            .unwrap();
        let resp = router.oneshot(req).await.unwrap();
        let status = resp.status();
        let bytes = to_bytes(resp.into_body(), 1024 * 1024).await.unwrap();
        let json: Value = serde_json::from_slice(&bytes).unwrap();
        (status, json)
    }
    let options = vec![
        json!({"optionId":"allow-once","kind":"allow_once"}),
        json!({"optionId":"reject-once","kind":"reject_once"}),
    ];
    /// One live chat waiting on `request_id`, whose actor answers the provider, then stops at `provider_done` /
    /// `go_persist`, writes the durable answer, stops at `persisted` / `go_finish`, clears the claim and acks, in the
    /// order of `Turn::hand_off_answer` + `finish_handed_off`. Answers whether the ack reached a caller, and the provider's output.
    struct Barriers {
        provider_done: Arc<Notify>,
        go_persist: Arc<Notify>,
        persisted: Arc<Notify>,
        go_finish: Arc<Notify>,
    }
    let live_chat = |session_id: &'static str, request_id: &'static str| {
        let (commands, commands_rx) = mpsc::channel(8);
        let (wakes, wakes_rx) = mpsc::channel(1);
        let (deleted, deleted_rx) = tokio::sync::watch::channel(false);
        let acks: AckMap = Default::default();
        let chat_events = broadcast::channel(8).0;
        let cards: Arc<Mutex<Cards>> = Default::default();
        let state = Arc::new(Mutex::new(json!({"sessionId":session_id,"phase":"waiting_approval","pendingApproval":null})));
        cards.lock().unwrap().offer(
            &mut state.lock().unwrap(),
            &chat_events,
            json!({"type":"approval_request","requestId":request_id,"tool":"Bash","input":{"command":"printf ok"}}),
        );
        server.chats.0.lock().unwrap().insert(
            format!("proj/{session_id}"),
            Handle {
                server: server.weak.clone(),
                project: "proj".into(),
                project_path: PathBuf::from("/tmp/proj"),
                provider: Provider::Antigravity,
                wakes,
                deleted_signal: deleted,
                deleted: Arc::new(std::sync::atomic::AtomicBool::new(false)),
                delete_scope: server.chats.begin_scope(),
                acks: acks.clone(),
                ack_timeout: std::time::Duration::from_secs(10),
                cards: cards.clone(),
                tab_results: broadcast::channel(1).0,
                preview: Default::default(),
                commands,
                events: chat_events.clone(),
                state: state.clone(),
            },
        );
        let barriers = Barriers {
            provider_done: Arc::new(Notify::new()),
            go_persist: Arc::new(Notify::new()),
            persisted: Arc::new(Notify::new()),
            go_finish: Arc::new(Notify::new()),
        };
        let (provider_done, go_persist, persisted, go_finish) = (
            barriers.provider_done.clone(),
            barriers.go_persist.clone(),
            barriers.persisted.clone(),
            barriers.go_finish.clone(),
        );
        let (srv, cards_actor, opts) = (server.clone(), cards.clone(), options.clone());
        let actor = tokio::spawn(async move {
            let mut live_child = tokio::process::Command::new("cat")
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::null())
                .spawn()
                .unwrap();
            let live_rpc = crate::antigravity::acp::AcpRpc::from_stdin_for_test(live_child.stdin.take(), false);
            let mut rx = CommandInbox::new(commands_rx, wakes_rx, deleted_rx, acks.clone());
            let cmd = rx.recv(false).await.unwrap();
            let ack = take_ack_from(&acks, &cmd);
            let approved = cmd["approved"] == true;
            assert!(cards_actor.lock().unwrap().begin_dispatch(request_id, cmd["_claimToken"].as_u64().unwrap()));
            live_rpc.respond(json!(7), crate::antigravity::acp::permission_outcome(&opts, approved)).await.unwrap();
            provider_done.notify_one();
            go_persist.notified().await;
            persist_answered_card(&srv, &[session_id.to_owned()], request_id, approved, cmd["_answerBy"].as_str()).await.unwrap();
            persisted.notify_one();
            go_finish.notified().await;
            {
                let mut st = state.lock().unwrap();
                cards_actor.lock().unwrap().finish(
                    &mut st,
                    &chat_events,
                    request_id,
                    Some(ResolvedCard::answered(approved, cmd["_answerBy"].as_str().map(str::to_owned), None)),
                );
            }
            let delivered = send_ack(ack, ApprovalAck::Answered);
            live_rpc.close_stdin().await;
            (delivered, live_child.wait_with_output().await.unwrap())
        });
        (cards, barriers, actor)
    };
    let one_allow = |output: &std::process::Output| {
        let stdout = String::from_utf8(output.stdout.clone()).unwrap();
        let lines: Vec<&str> = stdout.lines().collect();
        assert_eq!(lines.len(), 1, "the provider must take exactly one answer: {stdout}");
        let written: Value = serde_json::from_str(lines[0]).unwrap();
        assert_eq!(written["result"]["outcome"]["optionId"], "allow-once");
    };

    // (a) A second caller while the first still waits: before the durable write it is 409 approval_in_progress with
    //     the card open; between the write and the claim's release it is 409 already_answered with the first answer.
    //     The first caller then gets its normal 200 with the card answered by its decision.
    {
        let cid = "00000000-0000-4000-8000-000000009301";
        insert_card(cid, "sess-hold6-second", "req-hold6-second");
        let (cards, b, actor) = live_chat("sess-hold6-second", "req-hold6-second");
        let app1 = app.clone();
        let first = tokio::spawn(async move { post_answer(app1, cid, json!({"decision":"allow"})).await });
        b.provider_done.notified().await;

        let (s2, b2) = post_answer(app.clone(), cid, json!({"decision":"deny"})).await;
        assert_eq!(s2, StatusCode::CONFLICT, "{b2}");
        assert_eq!(b2["error"], "approval_in_progress");
        assert_eq!(read_card(cid)["status"], "open");
        assert!(matches!(cards.lock().unwrap().claim_phase("req-hold6-second"), Some(ClaimPhase::Dispatching(_))));

        b.go_persist.notify_one();
        b.persisted.notified().await;
        let (s3, b3) = post_answer(app.clone(), cid, json!({"decision":"deny"})).await;
        assert_eq!(s3, StatusCode::CONFLICT, "{b3}");
        assert_eq!(b3["error"], "already_answered");
        assert_eq!(b3["data"]["card"]["answer"]["approved"], true);
        assert!(!first.is_finished(), "the first caller is answered only after the claim is released");

        b.go_finish.notify_one();
        let (s1, b1) = first.await.unwrap();
        assert_eq!(s1, StatusCode::OK, "the caller that waited gets its normal success: {b1}");
        assert_eq!(b1["data"]["card"]["status"], "answered");
        assert_eq!(b1["data"]["card"]["answer"]["approved"], true);
        let (delivered, output) = actor.await.unwrap();
        assert!(delivered, "the waiting caller receives the ack");
        assert_eq!(cards.lock().unwrap().claim_phase("req-hold6-second"), None);
        let persisted = read_card(cid);
        assert_eq!((persisted["status"].clone(), persisted["answer"]["approved"].clone()), (json!("answered"), json!(true)));
        one_allow(&output);
    }

    // (b) The first caller is dropped after the provider took its answer: the claim stays with the actor, which still
    //     writes the durable answer; a retry then finds the card answered and sends the provider nothing.
    {
        let cid = "00000000-0000-4000-8000-000000009302";
        insert_card(cid, "sess-hold6-dropped", "req-hold6-dropped");
        let (cards, b, actor) = live_chat("sess-hold6-dropped", "req-hold6-dropped");
        let app1 = app.clone();
        let first = tokio::spawn(async move { post_answer(app1, cid, json!({"decision":"allow"})).await });
        b.provider_done.notified().await;
        first.abort();
        assert!(first.await.unwrap_err().is_cancelled());
        assert!(
            matches!(cards.lock().unwrap().claim_phase("req-hold6-dropped"), Some(ClaimPhase::Dispatching(_))),
            "a dropped caller must leave the claim with the actor"
        );
        assert_eq!(read_card(cid)["status"], "open");

        b.go_persist.notify_one();
        b.persisted.notified().await;
        b.go_finish.notify_one();
        let (delivered, output) = actor.await.unwrap();
        assert!(!delivered, "nobody is left to ack");
        assert_eq!(cards.lock().unwrap().claim_phase("req-hold6-dropped"), None);
        let persisted = read_card(cid);
        assert_eq!(persisted["status"], "answered", "the actor writes the durable answer without its caller");
        assert_eq!(persisted["answer"]["approved"], true);

        let (s2, b2) = post_answer(app.clone(), cid, json!({"decision":"deny"})).await;
        assert_eq!(s2, StatusCode::CONFLICT, "{b2}");
        assert_eq!(b2["error"], "already_answered");
        assert_eq!(b2["data"]["card"]["answer"]["approved"], true);
        one_allow(&output);
    }

    // (b2) The first caller is dropped right after the actor acked (wherever its HTTP future then stands): the durable
    //      answer was written before the ack, so the card is answered whether or not the route got to run.
    {
        let cid = "00000000-0000-4000-8000-000000009303";
        insert_card(cid, "sess-hold6-acked", "req-hold6-acked");
        let (_cards, b, actor) = live_chat("sess-hold6-acked", "req-hold6-acked");
        let app1 = app.clone();
        let first = tokio::spawn(async move { post_answer(app1, cid, json!({"decision":"allow"})).await });
        b.provider_done.notified().await;
        b.go_persist.notify_one();
        b.persisted.notified().await;
        b.go_finish.notify_one();
        let (_, output) = actor.await.unwrap();
        first.abort();
        let _ = first.await;
        let persisted = read_card(cid);
        assert_eq!((persisted["status"].clone(), persisted["answer"]["approved"].clone()), (json!("answered"), json!(true)));
        let (s2, b2) = post_answer(app.clone(), cid, json!({"decision":"deny"})).await;
        assert_eq!(s2, StatusCode::CONFLICT, "{b2}");
        assert_eq!(b2["error"], "already_answered");
        one_allow(&output);
    }
}

/// Hold 7: a card write the database refuses after the provider took the answer. The decision is kept for a
/// persistence-only retry, so the provider gets exactly one write and the card ends answered with that decision:
/// whether the caller still waits (it then gets its normal 200), is gone, or retries while the database still refuses.
#[cfg(test)]
#[tokio::test]
async fn http_card_answer_survives_a_refused_card_write_after_provider_success() {
    use super::approval_queue::ClaimPhase;
    use crate::assistant::card_store::tests::fail_request_card_writes;
    use axum::body::{to_bytes, Body};
    use axum::http::{Request, StatusCode};
    use axum::Router;
    use std::process::Stdio;
    use tokio::sync::Notify;
    use tower::ServiceExt;

    let tmp = tempfile::tempdir().unwrap();
    let server = crate::test_server(tmp.path().to_path_buf());
    let app = crate::assistant::cards::routes().with_state(server.clone());
    let insert_card = |id: &str, session_id: &str, request_id: &str| {
        let db = crate::storage::open_known(&server.home, Some(server.db_id)).unwrap();
        db.execute(
            "INSERT INTO assistant_cards(id, kind, project_key, session_id, title, body, status, payload_json, created_at, updated_at) \
             VALUES(?1, 'approval', '/proj', ?2, 'Run command', 'Body', 'open', ?3, 100, 100)",
            rusqlite::params![id, session_id, json!({
                "projectName": "proj", "requestId": request_id,
                "deciding": { "kind": "command", "title": "Bash", "facts": [], "text": "printf ok", "complete": true }
            }).to_string()],
        )
        .unwrap();
    };
    let read_card = |id: &str| {
        let db = crate::storage::open_known(&server.home, Some(server.db_id)).unwrap();
        crate::assistant::card_store::read(&db, id).unwrap().unwrap()
    };
    async fn post_answer(router: Router, card_id: &str, body: Value) -> (StatusCode, Value) {
        let req = Request::builder()
            .method("POST")
            .uri(format!("/api/assistant/cards/{card_id}/answer"))
            .header("content-type", "application/json")
            .body(Body::from(body.to_string()))
            .unwrap();
        let resp = router.oneshot(req).await.unwrap();
        let status = resp.status();
        let bytes = to_bytes(resp.into_body(), 1024 * 1024).await.unwrap();
        (status, serde_json::from_slice(&bytes).unwrap())
    }
    let options = vec![
        json!({"optionId":"allow-once","kind":"allow_once"}),
        json!({"optionId":"reject-once","kind":"reject_once"}),
    ];
    // One live chat waiting on `request_id`, whose actor answers the provider, signals `provider_done`, waits for `go`,
    // then settles the answer the way the Turn does. Answers the provider's output.
    let live_chat = |session_id: &'static str, request_id: &'static str, provider_done: Arc<Notify>, go: Arc<Notify>| {
        let (commands, commands_rx) = mpsc::channel(8);
        let (wakes, wakes_rx) = mpsc::channel(1);
        let (deleted, deleted_rx) = tokio::sync::watch::channel(false);
        let acks: AckMap = Default::default();
        let chat_events = broadcast::channel(8).0;
        let cards: Arc<Mutex<Cards>> = Default::default();
        let state = Arc::new(Mutex::new(json!({"sessionId":session_id,"phase":"waiting_approval","pendingApproval":null})));
        cards.lock().unwrap().offer(
            &mut state.lock().unwrap(),
            &chat_events,
            json!({"type":"approval_request","requestId":request_id,"tool":"Bash","input":{"command":"printf ok"}}),
        );
        server.chats.0.lock().unwrap().insert(
            format!("proj/{session_id}"),
            Handle {
                server: server.weak.clone(),
                project: "proj".into(),
                project_path: PathBuf::from("/tmp/proj"),
                provider: Provider::Antigravity,
                wakes,
                deleted_signal: deleted,
                deleted: Arc::new(std::sync::atomic::AtomicBool::new(false)),
                delete_scope: server.chats.begin_scope(),
                acks: acks.clone(),
                ack_timeout: std::time::Duration::from_secs(10),
                cards: cards.clone(),
                tab_results: broadcast::channel(1).0,
                preview: Default::default(),
                commands,
                events: chat_events.clone(),
                state: state.clone(),
            },
        );
        let (srv, cards_actor, opts) = (server.clone(), cards.clone(), options.clone());
        let actor = tokio::spawn(async move {
            let mut live_child = tokio::process::Command::new("cat")
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::null())
                .spawn()
                .unwrap();
            let live_rpc = crate::antigravity::acp::AcpRpc::from_stdin_for_test(live_child.stdin.take(), false);
            let mut rx = CommandInbox::new(commands_rx, wakes_rx, deleted_rx, acks.clone());
            let cmd = rx.recv(false).await.unwrap();
            let ack = take_ack_from(&acks, &cmd);
            let approved = cmd["approved"] == true;
            let by = cmd["_answerBy"].as_str().map(str::to_owned);
            assert!(cards_actor.lock().unwrap().begin_dispatch(request_id, cmd["_claimToken"].as_u64().unwrap()));
            live_rpc.respond(json!(7), crate::antigravity::acp::permission_outcome(&opts, approved)).await.unwrap();
            provider_done.notify_one();
            go.notified().await;
            let resolved = ResolvedCard::answered(approved, by.clone(), None);
            let cards_f = cards_actor.clone();
            let finish: FinishLiveCard = Box::new(move |id| {
                let mut st = state.lock().unwrap();
                cards_f.lock().unwrap().finish(&mut st, &chat_events, id, Some(resolved));
            });
            accept_provider_answer(&srv, &cards_actor, vec![session_id.to_owned()], request_id, approved, by, decision_of_command(&cmd), None, ack, finish)
                .settle()
                .await;
            live_rpc.close_stdin().await;
            live_child.wait_with_output().await.unwrap()
        });
        (cards, actor)
    };
    let one_allow = |output: &std::process::Output| {
        let stdout = String::from_utf8(output.stdout.clone()).unwrap();
        let lines: Vec<&str> = stdout.lines().collect();
        assert_eq!(lines.len(), 1, "the provider must take exactly one answer: {stdout}");
        let written: Value = serde_json::from_str(lines[0]).unwrap();
        assert_eq!(written["result"]["outcome"]["optionId"], "allow-once");
    };
    let answered_true = |card: &Value| card["status"] == "answered" && card["answer"]["approved"] == true;
    async fn eventually(what: &str, mut check: impl FnMut() -> bool) {
        for _ in 0..400 {
            if check() {
                return;
            }
            tokio::time::sleep(std::time::Duration::from_millis(25)).await;
        }
        panic!("{what}");
    }

    // (a) The caller still waits: the actor's write is refused once, the retry writes it and acks, and the caller gets
    //     its normal 200 with the card answered by its decision.
    {
        let cid = "00000000-0000-4000-8000-000000009401";
        insert_card(cid, "sess-hold7-waits", "req-hold7-waits");
        fail_request_card_writes("req-hold7-waits", 1);
        let (provider_done, go) = (Arc::new(Notify::new()), Arc::new(Notify::new()));
        let (_cards, actor) = live_chat("sess-hold7-waits", "req-hold7-waits", provider_done.clone(), go.clone());
        let app1 = app.clone();
        let first = tokio::spawn(async move { post_answer(app1, cid, json!({"decision":"allow"})).await });
        provider_done.notified().await;
        go.notify_one();
        let (s1, b1) = first.await.unwrap();
        assert_eq!(s1, StatusCode::OK, "{b1}");
        assert!(answered_true(&b1["data"]["card"]), "{b1}");
        assert!(answered_true(&read_card(cid)));
        one_allow(&actor.await.unwrap());
    }

    // (b) The caller is gone when the write is refused, and the database keeps refusing for a while: the decision is
    //     kept (the live card and its claim are gone, nothing is stale), a retry meanwhile is 409 approval_in_progress
    //     with the card open and sends the provider nothing, and once the database takes writes again the card is
    //     answered with the provider's decision without any caller.
    {
        let cid = "00000000-0000-4000-8000-000000009402";
        insert_card(cid, "sess-hold7-gone", "req-hold7-gone");
        fail_request_card_writes("req-hold7-gone", u32::MAX);
        let (provider_done, go) = (Arc::new(Notify::new()), Arc::new(Notify::new()));
        let (cards, actor) = live_chat("sess-hold7-gone", "req-hold7-gone", provider_done.clone(), go.clone());
        let app1 = app.clone();
        let first = tokio::spawn(async move { post_answer(app1, cid, json!({"decision":"allow"})).await });
        provider_done.notified().await;
        first.abort();
        assert!(first.await.unwrap_err().is_cancelled());
        go.notify_one();
        let output = actor.await.unwrap();
        assert!(cards.lock().unwrap().persist_waiting("req-hold7-gone"), "the provider's decision must be kept");
        assert_eq!(cards.lock().unwrap().claim_phase("req-hold7-gone"), None::<ClaimPhase>);
        assert_eq!(read_card(cid)["status"], "open");

        let (s2, b2) = post_answer(app.clone(), cid, json!({"decision":"deny"})).await;
        assert_eq!(s2, StatusCode::CONFLICT, "{b2}");
        assert_eq!(b2["error"], "approval_in_progress", "a retry never marks the card stale: {b2}");
        assert_eq!(read_card(cid)["status"], "open");

        fail_request_card_writes("req-hold7-gone", 0);
        eventually("the retry must write the provider's decision once the database recovers", || answered_true(&read_card(cid))).await;
        eventually("the kept decision must go once written", || !cards.lock().unwrap().persist_waiting("req-hold7-gone")).await;
        let (s3, b3) = post_answer(app.clone(), cid, json!({"decision":"deny"})).await;
        assert_eq!(s3, StatusCode::CONFLICT, "{b3}");
        assert_eq!(b3["error"], "already_answered");
        assert_eq!(b3["data"]["card"]["answer"]["approved"], true);
        one_allow(&output);
    }

    // (c) HOLD 8: a caller that retries while the write is pending is dropped at its barrier — it has asked the writer to
    //     try again, that write was refused, and it is waiting for the outcome. It held nothing, so once the database
    //     takes writes again the writer stores the provider's original decision, the pending record goes, and the
    //     provider was written once.
    {
        let cid = "00000000-0000-4000-8000-000000009403";
        let req = "req-hold8-retry-dropped";
        insert_card(cid, "sess-hold8", req);
        fail_request_card_writes(req, u32::MAX);
        let (provider_done, go) = (Arc::new(Notify::new()), Arc::new(Notify::new()));
        let (cards, actor) = live_chat("sess-hold8", req, provider_done.clone(), go.clone());
        let app1 = app.clone();
        let first = tokio::spawn(async move { post_answer(app1, cid, json!({"decision":"allow"})).await });
        provider_done.notified().await;
        first.abort();
        assert!(first.await.unwrap_err().is_cancelled());
        go.notify_one();
        let output = actor.await.unwrap();
        assert!(cards.lock().unwrap().persist_waiting(req));

        let refused = crate::assistant::card_store::tests::refused_request_card_writes(req);
        let app2 = app.clone();
        let retry = tokio::spawn(async move { post_answer(app2, cid, json!({"decision":"deny"})).await });
        eventually("the retry's nudge must make the writer try again, and be refused", || {
            crate::assistant::card_store::tests::refused_request_card_writes(req) > refused
        })
        .await;
        retry.abort();
        assert!(retry.await.unwrap_err().is_cancelled(), "the retry must be dropped while it waits");
        assert!(cards.lock().unwrap().persist_waiting(req), "dropping a retry must not drop the decision");
        assert_eq!(read_card(cid)["status"], "open");

        fail_request_card_writes(req, 0);
        eventually("the writer must store the provider's decision without any caller", || answered_true(&read_card(cid))).await;
        eventually("the pending record must go once written", || !cards.lock().unwrap().persist_waiting(req)).await;
        assert_eq!(cards.lock().unwrap().claim_phase(req), None::<ClaimPhase>);
        let (s3, b3) = post_answer(app.clone(), cid, json!({"decision":"deny"})).await;
        assert_eq!(s3, StatusCode::CONFLICT, "{b3}");
        assert_eq!(b3["error"], "already_answered");
        assert_eq!(b3["data"]["card"]["answer"]["approved"], true, "the original decision, not the dropped retry's");
        one_allow(&output);
    }
}

/// Holds 9 and 10: once the provider took a decision, the actor may go away at any await that follows and nothing is
/// lost or left behind. The actor's arm is replayed from the provider write on (the same calls, in the same order, with
/// the turn's own `LiveCard` ending the card) and dropped after 0, 1 or 2 polls, with the decision's writer held before
/// remembering, before its first card write, or before a retry (the database refusing the first write). Every time:
/// the answer is remembered, the card is stored with the provider's decision, the caller hears `Answered` (never
/// before the rule exists), the claim and the pending write are gone, the request is `Missing` to any later claim, the
/// card queued behind it is shown, and `approval_resolved` for it went out exactly once.
#[cfg(test)]
#[tokio::test]
async fn a_decision_the_provider_took_survives_the_actor_dropped_at_every_await() {
    use crate::assistant::card_store::tests::{fail_request_card_writes, refused_request_card_writes};
    use std::future::Future;

    let tmp = tempfile::tempdir().unwrap();
    let server = crate::test_server(tmp.path().to_path_buf());
    let db = || crate::storage::open_known(&server.home, Some(server.db_id)).unwrap();
    db().execute(
        "INSERT INTO settings(key, value) VALUES('remembered_approvals', ?1) ON CONFLICT(key) DO UPDATE SET value=excluded.value",
        [json!({ "enabled": true }).to_string()],
    )
    .unwrap();
    let rules = |project: &str| -> i64 {
        db().query_row("SELECT COUNT(*) FROM approval_rules WHERE project_name = ?1", [project], |r| r.get(0)).unwrap()
    };
    async fn eventually(what: &str, mut check: impl FnMut() -> bool) {
        for _ in 0..400 {
            if check() {
                return;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        panic!("{what}");
    }

    let mut case = 0;
    for refused in [0u32, 1] {
        for steps in 0..=2usize {
            for polls in 0..=2usize {
                case += 1;
                let what = format!("refused {refused}, writer steps {steps}, actor polls {polls}");
                let (sid, rid, project) = (format!("sess-h9-{case}"), format!("req-h9-{case}"), format!("proj-h9-{case}"));
                let cid = format!("00000000-0000-4000-8000-{:012}", 9600 + case);
                db().execute(
                    "INSERT INTO assistant_cards(id, kind, project_key, session_id, title, body, status, payload_json, created_at, updated_at) \
                     VALUES(?1, 'approval', '/proj', ?2, 'Run command', 'Body', 'open', ?3, 100, 100)",
                    rusqlite::params![cid, sid, json!({
                        "projectName": "proj", "requestId": rid,
                        "deciding": { "kind": "command", "title": "Bash", "facts": [], "text": "printf ok", "complete": true }
                    }).to_string()],
                )
                .unwrap();
                let chat_events = broadcast::channel(32).0;
                let mut seen = chat_events.subscribe();
                let cards: Arc<Mutex<Cards>> = Default::default();
                let state = Arc::new(Mutex::new(json!({"sessionId":sid,"phase":"waiting_approval","pendingApproval":null})));
                let input = json!({"command":"printf ok"});
                let next = format!("{rid}-next");
                for request in [&rid, &next] {
                    cards.lock().unwrap().offer(
                        &mut state.lock().unwrap(),
                        &chat_events,
                        json!({"type":"approval_request","requestId":request,"tool":"Bash","input":input}),
                    );
                }
                let claimed = cards.lock().unwrap().claim(&state.lock().unwrap(), &rid);
                let ClaimOutcome::Claimed { token, .. } = claimed else { panic!("{what}: not claimed") };
                if refused > 0 {
                    fail_request_card_writes(&rid, refused);
                }
                let gate = gate_writer(&rid);
                let (ack_tx, mut ack_rx) = tokio::sync::oneshot::channel();

                // The actor's arm: the claim is dispatched, the provider takes the decision, and the very next
                // statement hands it off; what is left is the cancellable settling.
                let dispatch = DispatchGuard::begin(&cards, &rid, token).unwrap();
                // Answered on the Assistant's card, as `POST /api/assistant/cards/:id/answer` does.
                let by = "assistant_card";
                let remember = Some(RememberAnswer::new("Bash", &input, &format!("/tmp/{project}"), &project, true, true, by));
                let live = LiveCard {
                    server: server.clone(),
                    project: project.clone(),
                    chat: sid.clone(),
                    provider: Provider::Claude,
                    state: state.clone(),
                    cards: cards.clone(),
                    events: chat_events.clone(),
                    preview: Default::default(),
                };
                let finish: FinishLiveCard = Box::new(move |id| live.finish(id, Some(ResolvedCard::answered(true, Some(by.into()), None))));
                let cmd = json!({"approved": true, "_allowRemember": true});
                let accepted = accept_provider_answer(
                    &server, &cards, vec![sid.clone()], &rid, true, Some(by.into()), decision_of_command(&cmd), remember, Some(ack_tx), finish,
                );
                let mut actor = Box::pin(async move {
                    let _dispatch = dispatch;
                    accepted.settle().await;
                });

                // Let the writer through `steps` barriers, and wait until it stands at the next one.
                gate.add_permits(steps);
                if steps >= 1 {
                    eventually(&format!("{what}: remembered"), || rules(&project) == 1).await;
                }
                if steps >= 2 {
                    eventually(&format!("{what}: first write tried"), || {
                        refused_request_card_writes(&rid) >= refused && (refused > 0 || !cards.lock().unwrap().persist_waiting(&rid))
                    })
                    .await;
                }
                let mut finished = false;
                for _ in 0..polls {
                    finished = std::future::poll_fn(|cx| std::task::Poll::Ready(actor.as_mut().poll(cx).is_ready())).await;
                    if finished {
                        break;
                    }
                    tokio::task::yield_now().await;
                }
                if steps < 2 {
                    assert!(!finished, "{what}: the actor finished before the writer's first try");
                }
                drop(actor);

                gate.add_permits(1000);
                let heard = tokio::time::timeout(std::time::Duration::from_secs(5), &mut ack_rx).await;
                assert!(matches!(heard, Ok(Ok(ApprovalAck::Answered))), "{what}: the caller hears {heard:?}");
                assert_eq!(rules(&project), 1, "{what}: remembered before the caller hears");
                eventually(&format!("{what}: the write ends"), || !cards.lock().unwrap().persist_waiting(&rid)).await;
                let card = crate::assistant::card_store::read(&db(), &cid).unwrap().unwrap();
                assert_eq!((card["status"].clone(), card["answer"]["approved"].clone()), (json!("answered"), json!(true)), "{what}");
                assert_eq!(rules(&project), 1, "{what}: the answer is remembered");
                assert_eq!(cards.lock().unwrap().claim_phase(&rid), None, "{what}: the dispatch is released");
                let st = state.lock().unwrap().clone();
                assert!(matches!(cards.lock().unwrap().claim(&st, &rid), ClaimOutcome::Missing), "{what}: the request is gone");
                assert_eq!(st["pendingApproval"]["requestId"], json!(next), "{what}: the queued card is shown");
                let mut resolved = 0;
                while let Ok(event) = seen.try_recv() {
                    if event["type"] == "approval_resolved" && event["requestId"] == json!(rid) {
                        resolved += 1;
                    }
                }
                assert_eq!(resolved, 1, "{what}: approval_resolved went out once");
            }
        }
    }
}

/// Hold 10: a caller that finds a decision already taken (its card write pending) hears `answered` only when that
/// decision is its own: the opposite decision, or a question answered differently, is `answered_elsewhere` once the
/// card is stored, and `busy` while it is not, so Telegram never says "Denied." over a stored Allow.
#[cfg(test)]
#[tokio::test]
async fn a_retry_hears_answered_only_for_the_decision_the_provider_took() {
    let (commands, _commands_rx) = mpsc::channel(8);
    let (wakes, _wakes_rx) = mpsc::channel(1);
    let events = broadcast::channel(8).0;
    let cards: Arc<Mutex<Cards>> = Default::default();
    let state = Arc::new(Mutex::new(json!({"sessionId":"s-h10","phase":"waiting_approval","pendingApproval":null})));
    for rid in ["req-allow", "req-question"] {
        cards.lock().unwrap().offer(&mut state.lock().unwrap(), &events, json!({"requestId":rid,"tool":"Bash","input":{"command":"ls"}}));
    }
    let chats = Chats::default();
    let handle = Handle {
        server: std::sync::Weak::new(),
        project: "app".into(),
        project_path: PathBuf::from("/tmp/app"),
        provider: Provider::Claude,
        wakes,
        deleted_signal: tokio::sync::watch::channel(false).0,
        acks: Default::default(),
        ack_timeout: std::time::Duration::from_millis(300),
        cards: cards.clone(),
        tab_results: broadcast::channel(1).0,
        preview: Default::default(),
        commands,
        events,
        state,
        deleted: Arc::new(std::sync::atomic::AtomicBool::new(false)),
        delete_scope: chats.begin_scope(),
    };
    // Telegram pressed Allow; the provider took it and its card is being written.
    let allow = cards.lock().unwrap().hold_persist("req-allow", decision_of_command(&json!({"approved": true})));
    let picked = json!({"q1": ["Yes"]});
    let question =
        cards.lock().unwrap().hold_persist("req-question", decision_of_command(&json!({"approved": true, "answersById": picked})));
    let ask = |rid: &'static str, answer: Value| {
        let (chats, handle) = (chats.clone(), handle.clone());
        tokio::spawn(async move { chats.answer_provider_card(&handle, rid, &answer, "telegram").await })
    };

    // Not stored within the wait: busy, whichever decision.
    assert_eq!(ask("req-allow", json!({"approved": false})).await.unwrap(), "busy");
    assert_eq!(ask("req-allow", json!({"approved": true})).await.unwrap(), "busy");
    // Stored while the callers wait: the press that matches hears answered, the opposite one does not.
    let deny = ask("req-allow", json!({"approved": false}));
    let again = ask("req-allow", json!({"approved": true}));
    let remembering = ask("req-allow", json!({"approved": true, "remember": true}));
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    allow.written.send(true).unwrap();
    assert_eq!(deny.await.unwrap(), "answered_elsewhere");
    assert_eq!(again.await.unwrap(), "answered");
    assert_eq!(remembering.await.unwrap(), "answered_elsewhere", "an Allow that also asked to remember was not what ran");
    // A question: only the same answers are this caller's.
    question.written.send(true).unwrap();
    assert_eq!(ask("req-question", json!({"approved": true, "answersById": {"q1": ["No"]}})).await.unwrap(), "answered_elsewhere");
    assert_eq!(ask("req-question", json!({"approved": true, "answersById": picked})).await.unwrap(), "answered");
}

/// Hold 9 and 11: between the provider taking a decision and its hand-off there is no await in any provider arm, and
/// both run in the decision writer's task: each marked point sits in the `accepted` closure handed to `send_decision`
/// (directly, or through `dispatch_acp_permission_response`), with no await between that call and the marker. This
/// reads the source and checks both spans; the behaviour is pinned by `a_decision_write_settles_on_its_real_outcome`.
#[cfg(test)]
#[test]
fn nothing_awaits_between_a_provider_success_and_its_hand_off() {
    let src = include_str!("socket.rs");
    let marker = concat!("// PROVIDER", "-ACCEPTED:");
    let sites: Vec<usize> = src.match_indices(marker).map(|(at, _)| at).collect();
    assert_eq!(sites.len(), 3, "Claude, Codex and ACP each mark where the provider took the decision");
    for at in sites {
        let rest = &src[at..];
        let end = rest.find("handoff.hand_off(").expect("each marked arm hands the decision off");
        let span = &rest[..end];
        assert!(!span.contains(".await"), "an await between the provider's success and the hand-off:\n{span}");
        let before = &src[..at];
        let call = ["send_decision(", "dispatch_acp_permission_response("]
            .iter()
            .filter_map(|c| before.rfind(c))
            .max()
            .expect("each marked hand-off is passed to the decision writer");
        let lead = &before[call..];
        assert!(lead.len() < 2000 && !lead.contains(".await"), "the hand-off is not inside the decision writer's call:\n{lead}");
    }
}

/// A provider stdin as Windows' `io::Blocking` behaves: `poll_write` takes the bytes at once (`Ready(n)`, the frame is
/// delivered), and `poll_flush` waits at a gate the test opens, then reports the queued write's outcome.
#[cfg(test)]
struct GatedWriter {
    delivered: Arc<Mutex<Vec<u8>>>,
    flushing: Arc<tokio::sync::Notify>,
    gate: Arc<tokio::sync::Semaphore>,
    wait: Option<std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send>>>,
    outcome: GatedOutcome,
}

#[cfg(test)]
#[derive(Clone, Copy, Debug, PartialEq)]
enum GatedOutcome {
    Flushed,
    /// The queued write failed underneath; the flush reports it.
    FlushFails,
    /// The write itself is refused; nothing is delivered.
    WriteFails,
}

#[cfg(test)]
impl tokio::io::AsyncWrite for GatedWriter {
    fn poll_write(self: std::pin::Pin<&mut Self>, _: &mut std::task::Context<'_>, buf: &[u8]) -> std::task::Poll<io::Result<usize>> {
        if self.outcome == GatedOutcome::WriteFails {
            return std::task::Poll::Ready(Err(io::Error::new(io::ErrorKind::BrokenPipe, "write refused")));
        }
        self.delivered.lock().unwrap().extend_from_slice(buf);
        std::task::Poll::Ready(Ok(buf.len()))
    }
    fn poll_flush(mut self: std::pin::Pin<&mut Self>, cx: &mut std::task::Context<'_>) -> std::task::Poll<io::Result<()>> {
        if self.wait.is_none() {
            let gate = self.gate.clone();
            self.flushing.notify_one();
            self.wait = Some(Box::pin(async move { gate.acquire_owned().await.unwrap().forget() }));
        }
        std::task::ready!(self.wait.as_mut().unwrap().as_mut().poll(cx));
        self.wait = None;
        std::task::Poll::Ready(match self.outcome {
            GatedOutcome::Flushed => Ok(()),
            _ => Err(io::Error::new(io::ErrorKind::BrokenPipe, "the queued write failed")),
        })
    }
    fn poll_shutdown(self: std::pin::Pin<&mut Self>, _: &mut std::task::Context<'_>) -> std::task::Poll<io::Result<()>> {
        std::task::Poll::Ready(Ok(()))
    }
}

/// Hold 12 (2): deleting a chat while one of its card's decisions is in flight leaves that card to its owner. The
/// decision is written (frame delivered) and then either flushed, with its writer held at a barrier before its first
/// persist, or the flush fails; the chat is deleted there, then the writer or the flush goes on. Whatever else the
/// delete ended is `cancelled` at once, but the in-flight card is published exactly once and as it really ended:
/// `answered` with the caller hearing `Answered` and the stored card answered, or `cancelled` with `Failed` and the
/// stored card left open for the mirror. Nothing is shown in the deleted chat after it.
#[cfg(test)]
#[tokio::test]
async fn deleting_a_chat_leaves_an_in_flight_decision_to_its_owner() {
    use super::approval_queue::RESOLVED_LOG;
    let tmp = tempfile::tempdir().unwrap();
    let server = crate::test_server(tmp.path().to_path_buf());
    let db = || crate::storage::open_known(&server.home, Some(server.db_id)).unwrap();
    let log = |id: &str| RESOLVED_LOG.lock().unwrap().get(id).cloned().unwrap_or_default();
    let mut case = 0;
    for flushed in [true, false] {
        for drop_actor in [false, true] {
            case += 1;
            let what = format!("flushed {flushed}, actor dropped {drop_actor}");
            let (sid, rid, next) = (format!("sess-h12-{case}"), format!("req-h12-{case}"), format!("req-h12-{case}-next"));
            let cid = format!("00000000-0000-4000-8000-{:012}", 12_000 + case);
            db().execute(
                "INSERT INTO assistant_cards(id, kind, project_key, session_id, title, body, status, payload_json, created_at, updated_at) \
                 VALUES(?1, 'approval', '/proj', ?2, 'Run command', 'Body', 'open', ?3, 100, 100)",
                rusqlite::params![cid, sid, json!({
                    "projectName": "proj", "requestId": rid,
                    "deciding": { "kind": "command", "title": "Bash", "facts": [], "text": "printf ok", "complete": true }
                }).to_string()],
            )
            .unwrap();
            let chats = Chats::default();
            let (commands, commands_rx) = mpsc::channel(4);
            drop(commands_rx);
            let (wakes, _wakes_rx) = mpsc::channel(1);
            let events = broadcast::channel(32).0;
            let cards: Arc<Mutex<Cards>> = Default::default();
            let state = Arc::new(Mutex::new(json!({"sessionId":sid,"phase":"waiting_approval","pendingApproval":null})));
            for request in [&rid, &next] {
                cards.lock().unwrap().offer(
                    &mut state.lock().unwrap(),
                    &events,
                    json!({"type":"approval_request","requestId":request,"tool":"Bash","input":{"command":"printf ok"}}),
                );
            }
            let handle = Handle {
                server: std::sync::Weak::new(),
                project: "proj".into(),
                project_path: PathBuf::from("/tmp/proj"),
                provider: Provider::Claude,
                wakes,
                deleted_signal: tokio::sync::watch::channel(false).0,
                deleted: Arc::new(std::sync::atomic::AtomicBool::new(false)),
                delete_scope: chats.begin_scope(),
                acks: Default::default(),
                ack_timeout: std::time::Duration::from_secs(10),
                cards: cards.clone(),
                tab_results: broadcast::channel(1).0,
                preview: Default::default(),
                commands,
                events: events.clone(),
                state: state.clone(),
            };
            chats.0.lock().unwrap().insert(format!("proj/{sid}"), handle);
            let ClaimOutcome::Claimed { token, .. } = cards.lock().unwrap().claim(&state.lock().unwrap(), &rid) else {
                panic!("{what}: not claimed")
            };
            let (delivered, flushing, flush_gate) = (Arc::new(Mutex::new(Vec::new())), Arc::new(tokio::sync::Notify::new()), Arc::new(tokio::sync::Semaphore::new(0)));
            let writer = crate::provider_input::ProviderInput::new(GatedWriter {
                delivered: delivered.clone(),
                flushing: flushing.clone(),
                gate: flush_gate.clone(),
                wait: None,
                outcome: if flushed { GatedOutcome::Flushed } else { GatedOutcome::FlushFails },
            });
            let persist_gate = gate_writer(&rid);
            if flushed {
                flush_gate.add_permits(1);
            }
            let handoff = LiveCard {
                server: server.clone(),
                project: "proj".into(),
                chat: sid.clone(),
                provider: Provider::Claude,
                state: state.clone(),
                cards: cards.clone(),
                events: events.clone(),
                preview: Default::default(),
            };
            let (ack_tx, mut ack_rx) = tokio::sync::oneshot::channel();
            let dispatch = DispatchGuard::begin(&cards, &rid, token).unwrap();
            let (req, cmd) = (rid.clone(), json!({"approved": true}));
            let frame = json!({"type":"control_response","response":{"subtype":"success","request_id":rid,"response":{"behavior":"allow"}}});
            let actor = tokio::spawn(async move {
                let decided = send_decision(writer.send_owned(&frame), dispatch, Some(ack_tx), move |ack| {
                    handoff.hand_off(&req, true, Some("assistant_card".into()), None, None, ack, &cmd)
                });
                if let Ok(Ok((handed, _dispatch))) = decided.await {
                    handed.settle().await;
                }
            });

            // In flight: accepted with its writer held before the first persist, or delivered with the flush held.
            if flushed {
                for _ in 0..400 {
                    if cards.lock().unwrap().persist_waiting(&rid) {
                        break;
                    }
                    tokio::time::sleep(std::time::Duration::from_millis(5)).await;
                }
                assert!(cards.lock().unwrap().persist_waiting(&rid), "{what}: the decision was accepted");
            } else {
                flushing.notified().await;
                assert!(!delivered.lock().unwrap().is_empty(), "{what}: the frame is delivered");
            }
            chats.delete_session("proj", &sid).await;
            if drop_actor {
                actor.abort();
            }
            assert_eq!(log(&rid), vec![], "{what}: the in-flight card is not ended by the delete");
            assert_eq!(log(&next), vec![("cancelled", false)], "{what}: the rest is cancelled at once");
            assert!(state.lock().unwrap()["pendingApproval"]["requestId"] == json!(rid), "{what}: the in-flight card stays for its owner");

            persist_gate.add_permits(1000);
            flush_gate.add_permits(1);
            let heard = tokio::time::timeout(std::time::Duration::from_secs(5), &mut ack_rx).await;
            for _ in 0..400 {
                if !log(&rid).is_empty() && !cards.lock().unwrap().persist_waiting(&rid) {
                    break;
                }
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            }
            let card = crate::assistant::card_store::read(&db(), &cid).unwrap().unwrap();
            if flushed {
                assert!(matches!(heard, Ok(Ok(ApprovalAck::Answered))), "{what}: the caller hears {heard:?}");
                assert_eq!(log(&rid), vec![("answered", true)], "{what}: published once, as answered");
                assert_eq!((card["status"].clone(), card["answer"]["approved"].clone()), (json!("answered"), json!(true)), "{what}");
            } else {
                assert!(matches!(heard, Ok(Ok(ApprovalAck::Failed))), "{what}: the caller hears {heard:?}");
                assert_eq!(log(&rid), vec![("cancelled", false)], "{what}: published once, as the delete ends cards");
                assert_eq!(card["status"], "open", "{what}: no decision stored; the mirror follows the lifecycle");
            }
            let st = state.lock().unwrap().clone();
            assert!(st["pendingApproval"].is_null(), "{what}: nothing is shown in the deleted chat");
            assert!(matches!(cards.lock().unwrap().claim(&st, &rid), ClaimOutcome::Missing), "{what}: the request is gone");
            assert_eq!(log(&next), vec![("cancelled", false)], "{what}: the queued card was never shown");
        }
    }
}

/// Hold 12 (3, Codex): a superseded card's forced decline is written and flushed, and its card ended as
/// `superseded_by_message`, in one task: the actor dropped while the flush is held (the frame already delivered) still
/// leaves the card ended once the flush returns. A failed flush ends nothing, as a failed write always did (the turn
/// ends with the error).
#[cfg(test)]
#[tokio::test]
async fn a_forced_decline_ends_its_card_once_flushed_whoever_waits() {
    use super::approval_queue::RESOLVED_LOG;
    let tmp = tempfile::tempdir().unwrap();
    let server = crate::test_server(tmp.path().to_path_buf());
    let mut case = 0;
    for flushed in [true, false] {
        for drop_actor in [true, false] {
            case += 1;
            let what = format!("flushed {flushed}, actor dropped {drop_actor}");
            let (sid, rid) = (format!("sess-h12d-{case}"), format!("req-h12d-{case}"));
            let events = broadcast::channel(32).0;
            let cards: Arc<Mutex<Cards>> = Default::default();
            let state = Arc::new(Mutex::new(json!({"sessionId":sid,"phase":"running","pendingApproval":null})));
            cards.lock().unwrap().offer(
                &mut state.lock().unwrap(),
                &events,
                json!({"type":"approval_request","requestId":rid,"tool":"Bash","input":{"command":"printf ok"}}),
            );
            let (delivered, flushing, gate) = (Arc::new(Mutex::new(Vec::new())), Arc::new(tokio::sync::Notify::new()), Arc::new(tokio::sync::Semaphore::new(0)));
            let writer = crate::provider_input::ProviderInput::new(GatedWriter {
                delivered: delivered.clone(),
                flushing: flushing.clone(),
                gate: gate.clone(),
                wait: None,
                outcome: if flushed { GatedOutcome::Flushed } else { GatedOutcome::FlushFails },
            });
            let card = LiveCard {
                server: server.clone(),
                project: "proj".into(),
                chat: sid.clone(),
                provider: Provider::Codex,
                state: state.clone(),
                cards: cards.clone(),
                events: events.clone(),
                preview: Default::default(),
            };
            let id = rid.clone();
            // The Codex supersede arm, from the decline on.
            let mut actor = Box::pin(async move {
                let declined = write_then(writer.send_owned(&json!({"id":7,"result":{"decision":"decline"}})), move || {
                    card.finish(&id, Some(ResolvedCard::ended(false, "superseded_by_message", true)));
                });
                declined.await.unwrap_or_else(|_| Err(io::Error::other("the decline writer stopped")))
            });
            tokio::select! {
                r = actor.as_mut() => panic!("{what}: ended with the flush held: {r:?}"),
                _ = flushing.notified() => {}
            }
            assert!(!delivered.lock().unwrap().is_empty(), "{what}: the decline is delivered");
            let result = if drop_actor {
                drop(actor);
                gate.add_permits(1);
                None
            } else {
                gate.add_permits(1);
                Some(actor.await)
            };
            for _ in 0..200 {
                if !flushed || RESOLVED_LOG.lock().unwrap().contains_key(&rid) {
                    break;
                }
                tokio::time::sleep(std::time::Duration::from_millis(5)).await;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            let logged = RESOLVED_LOG.lock().unwrap().get(&rid).cloned().unwrap_or_default();
            let st = state.lock().unwrap().clone();
            if flushed {
                assert_eq!(logged, vec![("superseded_by_message", false)], "{what}");
                assert!(st["pendingApproval"].is_null(), "{what}: the declined card is gone");
                if let Some(r) = result {
                    assert!(r.is_ok(), "{what}: {r:?}");
                }
            } else {
                assert_eq!(logged, vec![], "{what}: a failed decline ends nothing");
                assert_eq!(st["pendingApproval"]["requestId"], json!(rid), "{what}");
                if let Some(r) = result {
                    assert!(r.is_err(), "{what}: {r:?}");
                }
            }
        }
    }
}

/// Every forced decline the actors write: Claude's and Codex's superseded cards, Antigravity's requests a cancel answers
/// `cancelled`. Each is handed to `decline_owned` as its arm builds it, through the same writer (`ProviderInput`, which
/// Claude's `Connection` and Codex's `Rpc` write through, or Antigravity's `AcpRpc`).
#[cfg(test)]
#[derive(Clone, Copy, Debug, PartialEq)]
enum DeclineKind {
    Claude,
    Codex,
    Antigravity,
}

#[cfg(test)]
impl DeclineKind {
    const ALL: [Self; 3] = [Self::Claude, Self::Codex, Self::Antigravity];

    fn provider(self) -> Provider {
        match self {
            Self::Claude => Provider::Claude,
            Self::Codex => Provider::Codex,
            Self::Antigravity => Provider::Antigravity,
        }
    }

    /// What the arm hands `decline_owned` for request `n` (a frame, or Antigravity's rpc id) and the reason its card ends.
    fn decline(self, n: i64) -> (Value, &'static str) {
        match self {
            Self::Claude => (
                json!({"type":"control_response","response":{"subtype":"success","request_id":format!("r{n}"),"response":{"behavior":"deny","message":SUPERSEDED_PROVIDER_REASON}}}),
                "superseded_by_message",
            ),
            Self::Codex => (json!({"id":n,"result":{"decision":"decline"}}), "superseded_by_message"),
            Self::Antigravity => (json!(n), "cancelled"),
        }
    }

    /// Which request a frame the provider received answers.
    fn answered(self, frame: &Value) -> Value {
        match self {
            Self::Claude => json!(frame["response"]["request_id"].as_str().unwrap().trim_start_matches('r').parse::<i64>().unwrap()),
            Self::Codex | Self::Antigravity => frame["id"].clone(),
        }
    }

    /// The arm's writer over `input`.
    fn sender(self, input: crate::provider_input::ProviderInput) -> impl Fn(Value) -> std::pin::Pin<Box<dyn std::future::Future<Output = io::Result<()>> + Send>> {
        let rpc = crate::antigravity::acp::AcpRpc::from_writer_for_test(input.clone(), false);
        move |frame| match self {
            Self::Antigravity => {
                let answered = rpc.respond_owned(frame, json!({"outcome": {"outcome": "cancelled"}}));
                Box::pin(async move { answered.await.map_err(io::Error::other) })
            }
            Self::Claude | Self::Codex => Box::pin(input.send_owned(&frame)),
        }
    }

    /// Antigravity's cancel answers every request it can; Claude's and Codex's supersede stops at the first failure.
    fn on_failure(self) -> OnFailure {
        if self == Self::Antigravity { OnFailure::Continue } else { OnFailure::Stop }
    }

    /// Claude's and Codex's arms record the refusal in the session trace; Antigravity's cancel does not.
    fn trace(self, server: &Server, sid: &str) -> Option<Arc<Mutex<crate::session_trace::Recorder>>> {
        (self != Self::Antigravity).then(|| {
            Arc::new(Mutex::new(crate::session_trace::Recorder::new(
                (*server.home).clone(),
                sid.to_owned(),
                self.provider().as_str(),
                server.vault.scrubber.clone(),
                Box::new(Vec::new),
            )))
        })
    }
}

/// Hold 13 (1), for every forced decline (follow-up to Hold 12 (3)): `decline_owned` owns the card while the decline is
/// written (`DeclineGuard`), so a chat deleted while the decline's flush is held leaves the card to it: the card ends
/// exactly once, as the decline ends it once flushed, or as the delete ends cards (`cancelled`) when the flush fails,
/// whether or not the actor waits on it. Claude, Codex and Antigravity alike.
#[cfg(test)]
#[tokio::test]
async fn deleting_a_chat_during_a_forced_decline_ends_its_card_once() {
    use super::approval_queue::RESOLVED_LOG;
    let tmp = tempfile::tempdir().unwrap();
    let server = crate::test_server(tmp.path().to_path_buf());
    let log = |id: &str| RESOLVED_LOG.lock().unwrap().get(id).cloned().unwrap_or_default();
    let mut case = 0;
    for kind in DeclineKind::ALL {
        for flushed in [true, false] {
            for drop_actor in [true, false] {
                case += 1;
                let what = format!("{kind:?}, flushed {flushed}, actor dropped {drop_actor}");
                let (sid, rid, other) = (format!("sess-h13d-{case}"), format!("req-h13d-{case}"), format!("req-h13d-{case}-other"));
                let events = broadcast::channel(32).0;
                let cards: Arc<Mutex<Cards>> = Default::default();
                let state = Arc::new(Mutex::new(json!({"sessionId":sid,"phase":"running","pendingApproval":null})));
                for request in [&rid, &other] {
                    cards.lock().unwrap().offer(
                        &mut state.lock().unwrap(),
                        &events,
                        json!({"type":"approval_request","requestId":request,"tool":"Bash","input":{"command":"printf ok"}}),
                    );
                }
                let (delivered, flushing, gate) = (Arc::new(Mutex::new(Vec::new())), Arc::new(tokio::sync::Notify::new()), Arc::new(tokio::sync::Semaphore::new(0)));
                let input = crate::provider_input::ProviderInput::new(GatedWriter {
                    delivered: delivered.clone(),
                    flushing: flushing.clone(),
                    gate: gate.clone(),
                    wait: None,
                    outcome: if flushed { GatedOutcome::Flushed } else { GatedOutcome::FlushFails },
                });
                let card = LiveCard {
                    server: server.clone(),
                    project: "proj".into(),
                    chat: sid.clone(),
                    provider: kind.provider(),
                    state: state.clone(),
                    cards: cards.clone(),
                    events: events.clone(),
                    preview: Default::default(),
                };
                let (frame, reason) = kind.decline(7);
                let (send, trace) = (kind.sender(input), kind.trace(&server, &sid));
                // The arm, from the decline on (the other card is the one the arm's clear_all would end).
                let declines = vec![(rid.clone(), frame)];
                let on_failure = kind.on_failure();
                let mut actor = Box::pin(async move { decline_owned(declines, send, trace.as_ref(), &card, reason, on_failure).await });
                tokio::select! {
                    r = actor.as_mut() => panic!("{what}: ended with the flush held: {r:?}"),
                    _ = flushing.notified() => {}
                }
                assert!(!delivered.lock().unwrap().is_empty(), "{what}: the decline is delivered");
                // The delete, as `delete_session` closes the cards.
                {
                    let closing = Closing { state: state.clone(), events: events.clone(), reason: "cancelled" };
                    let mut st = state.lock().unwrap();
                    cards.lock().unwrap().close(&mut st, &events, closing);
                }
                assert_eq!(log(&rid), vec![], "{what}: the declining card is left to its decline");
                assert_eq!(log(&other), vec![("cancelled", false)], "{what}");
                let result = if drop_actor {
                    drop(actor);
                    gate.add_permits(1);
                    None
                } else {
                    gate.add_permits(1);
                    Some(actor.await)
                };
                for _ in 0..200 {
                    if !log(&rid).is_empty() {
                        break;
                    }
                    tokio::time::sleep(std::time::Duration::from_millis(5)).await;
                }
                tokio::time::sleep(std::time::Duration::from_millis(20)).await;
                let expected = if flushed { (reason, false) } else { ("cancelled", false) };
                assert_eq!(log(&rid), vec![expected], "{what}: one terminal reason");
                assert!(state.lock().unwrap()["pendingApproval"].is_null(), "{what}: nothing is shown in the closed chat");
                if let Some(r) = result {
                    // Antigravity's cancel goes on past a failed answer and reports none.
                    assert_eq!(r.is_ok(), flushed || kind.on_failure() == OnFailure::Continue, "{what}: {r:?}");
                }
            }
        }
    }
}

/// Hold 12 (3) follow-up: every arm that forces a decline (Claude's and Codex's supersede, Antigravity's cancel) hands
/// it to `decline_owned`, built with no await and no provider write before that call. This reads the source; the
/// behaviour is pinned by `deleting_a_chat_during_a_forced_decline_ends_its_card_once` and
/// `a_decline_whose_chat_was_closed_first_is_never_written`, both over all three providers.
#[cfg(test)]
#[test]
fn every_forced_decline_is_written_by_decline_owned() {
    let src = include_str!("socket.rs");
    let marker = concat!("// FORCED", "-DECLINE:");
    let arms = ["Claude's superseded cards.", "Codex's superseded cards.", "Antigravity's requests a cancel answers."];
    let missing: Vec<&str> = arms.iter().copied().filter(|arm| !src.contains(&format!("{marker} {arm}"))).collect();
    assert!(missing.is_empty(), "arms whose forced declines are not marked as written by decline_owned: {missing:?}");
    let sites: Vec<usize> = src.match_indices(marker).map(|(at, _)| at).collect();
    assert_eq!(sites.len(), arms.len(), "one marker per arm");
    for at in sites {
        let rest = &src[at..];
        let end = rest.find("decline_owned(").expect("each marked arm writes through decline_owned");
        let span = &rest[..end];
        assert!(span.len() < 1500, "the marked arm is far from its decline_owned call:\n{span}");
        for write in [".await", ".send(", ".respond("] {
            assert!(!span.contains(write), "`{write}` between the marker and decline_owned:\n{span}");
        }
    }
    // Antigravity's cancel answers every request it can (as before); Claude's and Codex's supersede stop at a failure.
    for (arm, on_failure) in arms.iter().zip(["OnFailure::Stop", "OnFailure::Stop", "OnFailure::Continue"]) {
        let at = src.find(&format!("{marker} {arm}")).unwrap();
        let call = at + src[at..].find("decline_owned(").unwrap();
        // The call ends at its own `.await` (`?` or `;` after it); a closure inside it may await too.
        let end = ["\n.await;", ".await;", ".await?"].iter().filter_map(|e| src[call..].find(e)).min().unwrap();
        let args = &src[call..call + end];
        assert!(args.contains(on_failure), "{arm} passes {on_failure}:\n{args}");
    }
}

/// Hold 13 (2): a closed chat (deleted) is closed at every way in, under its state lock. A handle taken before the
/// delete gets a refusal from `offer_card`, `try_offer_card` and `show_db_card`, with nothing set, queued or published;
/// a claim finds nothing to answer (`Busy` for a card its owner still holds, `Missing` otherwise); and cleanup
/// (`clear_all`, as the actor's turn end or cancel runs it) ends no card an owner still holds, which its owner then ends
/// once. Both with and without such an owner.
#[cfg(test)]
#[tokio::test]
async fn a_closed_chat_admits_no_card_and_its_cleanup_leaves_owned_cards_to_their_owners() {
    use super::approval_queue::RESOLVED_LOG;
    let log = |id: &str| RESOLVED_LOG.lock().unwrap().get(id).cloned().unwrap_or_default();
    for owned in [true, false] {
        let what = format!("owner in flight {owned}");
        let (sid, rid, late) = (format!("sess-h13c-{owned}"), format!("req-h13c-{owned}"), format!("req-h13c-{owned}-late"));
        let chats = Chats::default();
        let (commands, _commands_rx) = mpsc::channel(4);
        let (wakes, _wakes_rx) = mpsc::channel(1);
        let events = broadcast::channel(32).0;
        let mut seen = events.subscribe();
        let cards: Arc<Mutex<Cards>> = Default::default();
        let state = Arc::new(Mutex::new(json!({"sessionId":sid,"phase":"waiting_approval","pendingApproval":null})));
        cards.lock().unwrap().offer(
            &mut state.lock().unwrap(),
            &events,
            json!({"type":"approval_request","requestId":rid,"tool":"Bash","input":{"command":"printf ok"}}),
        );
        let dispatch = owned.then(|| {
            let ClaimOutcome::Claimed { token, .. } = cards.lock().unwrap().claim(&state.lock().unwrap(), &rid) else { panic!("not claimed") };
            DispatchGuard::begin(&cards, &rid, token).unwrap()
        });
        // The handle stays in the map, as one taken before the delete removed it: only the closed cards say "deleted".
        chats.0.lock().unwrap().insert(format!("proj/{sid}"), Handle {
            server: std::sync::Weak::new(),
            project: "proj".into(),
            project_path: PathBuf::from("/tmp/proj"),
            provider: Provider::Claude,
            wakes,
            deleted_signal: tokio::sync::watch::channel(false).0,
            deleted: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            delete_scope: chats.begin_scope(),
            acks: Default::default(),
            ack_timeout: std::time::Duration::from_secs(10),
            cards: cards.clone(),
            tab_results: broadcast::channel(1).0,
            preview: Default::default(),
            commands,
            events: events.clone(),
            state: state.clone(),
        });
        {
            let closing = Closing { state: state.clone(), events: events.clone(), reason: "cancelled" };
            let mut st = state.lock().unwrap();
            cards.lock().unwrap().close(&mut st, &events, closing);
        }
        let held = if owned { vec![] } else { vec![("cancelled", false)] };
        assert_eq!(log(&rid), held, "{what}: the close");
        while seen.try_recv().is_ok() {}
        let before = (state.lock().unwrap().clone(), cards.lock().unwrap().queued_count());

        let card = json!({"type":"approval_request","requestId":late,"tool":"Bash","input":{"command":"ls"}});
        assert!(!chats.offer_card("proj", &sid, card.clone()), "{what}: offer_card refuses");
        assert!(matches!(chats.try_offer_card("proj", &sid, card.clone()), Offer::NoChat), "{what}: try_offer_card refuses");
        assert!(!chats.show_db_card("proj", &sid, json!({"requestId":late,"tool":"ppm:db_execute"}), true), "{what}: show_db_card refuses");
        assert_eq!((state.lock().unwrap().clone(), cards.lock().unwrap().queued_count()), before, "{what}: nothing set or queued");
        assert!(seen.try_recv().is_err(), "{what}: nothing published to the chat");
        assert_eq!(log(&late), vec![], "{what}: no lifecycle for a refused card");
        let st = state.lock().unwrap().clone();
        let claimed = cards.lock().unwrap().claim(&st, &rid);
        assert_eq!(claimed, if owned { ClaimOutcome::Busy } else { ClaimOutcome::Missing }, "{what}: no answer is taken");
        assert_eq!(cards.lock().unwrap().claim(&st, &late), ClaimOutcome::Missing, "{what}");

        // The actor's cleanup on the closed queue.
        {
            let mut st = state.lock().unwrap();
            cards.lock().unwrap().clear_all(&mut st, &events, "turn_ended", false);
        }
        assert_eq!(log(&rid), held, "{what}: cleanup ends no owned card");
        if owned {
            assert_eq!(state.lock().unwrap()["pendingApproval"]["requestId"], json!(rid), "{what}: still its owner's");
        }
        // The owner gives the dispatch back (its write failed): the card ends once, as the delete ends cards.
        drop(dispatch);
        assert_eq!(log(&rid), vec![("cancelled", false)], "{what}: one terminal reason");
        assert!(state.lock().unwrap()["pendingApproval"].is_null(), "{what}");
        assert_eq!(cards.lock().unwrap().queued_count(), 0, "{what}");
    }
}

/// Hold 13 (2): `Turn::emit` admits a provider's card under the state lock before anything it does: on a closed chat
/// the card is not shown and the collab side effect (`provider_card`: a waiting chat told this one waits on the user)
/// does not happen. An open chat, as the control, does both.
#[cfg(test)]
#[tokio::test]
async fn a_closed_chat_turn_emits_no_card_and_no_side_effect() {
    let tmp = tempfile::tempdir().unwrap();
    let server = crate::test_server(tmp.path());
    for closed in [true, false] {
        let sid = format!("sess-h13e-{closed}");
        let events = broadcast::channel(8).0;
        let state = Arc::new(Mutex::new(json!({"sessionId":sid,"phase":"running","pendingApproval":null})));
        let cards: Arc<Mutex<Cards>> = Default::default();
        let turn = Turn {
            provider: Provider::Claude,
            acp: None,
            claude_warm: None,
            cancel_origin: None,
            last_error: None,
            cards: cards.clone(),
            acks: Default::default(),
            preview: Default::default(),
            project: "proj".into(),
            server: server.clone(),
            id: sid.clone(),
            cwd: tmp.path().to_path_buf(),
            events: events.clone(),
            state: state.clone(),
            deleted: Arc::new(std::sync::atomic::AtomicBool::new(closed)),
            delete_scope: server.chats.begin_scope(),
            started: true,
            queue: Default::default(),
            held_cards: Vec::new(),
            trace: Arc::new(Mutex::new(crate::session_trace::Recorder::new(
                (*server.home).clone(),
                sid.clone(),
                "claude",
                server.vault.scrubber.clone(),
                Box::new(Vec::new),
            ))),
            bash_spy_tasks: Default::default(),
        };
        if closed {
            let closing = Closing { state: state.clone(), events: events.clone(), reason: "cancelled" };
            let mut st = state.lock().unwrap();
            cards.lock().unwrap().close(&mut st, &events, closing);
        }
        let wait = server.collab_waits.start("caller-h13", &sid, "hello").unwrap();
        turn.emit(json!({"type":"approval_request","requestId":format!("req-{sid}"),"tool":"Bash","input":{"command":"ls"}}));
        let outcome = wait.outcome(std::time::Duration::from_millis(100)).await;
        if closed {
            assert!(state.lock().unwrap()["pendingApproval"].is_null(), "a closed chat shows no card");
            assert_eq!(outcome["reason"], "timeout", "no side effect on a closed chat: {outcome}");
        } else {
            assert_eq!(state.lock().unwrap()["pendingApproval"]["requestId"], json!(format!("req-{sid}")), "control: shown");
            assert_eq!(outcome["reason"], "waiting_for_user", "control: the waiting chat is told");
        }
    }
}

/// Hold 11: a card's decision is settled on the provider write's real outcome, `write_all` *and* `flush`, whether or
/// not the actor that wrote it is still there. For each provider's write (Claude's and Codex's `ProviderInput`, ACP's
/// `respond` through `dispatch_acp_permission_response`), a gated writer delivers the frame at once and holds the flush;
/// the actor is dropped there or kept, then the flush completes, fails underneath, or the write is refused outright:
/// - flushed: the card is answered with the decision (live and stored), the request is gone, the caller hears `Answered`;
/// - failed: nothing is answered, the request is open to a new claim, the stored card is still open, the caller hears
///   `Failed`, and a live actor gets the error back with the request pending again.
#[cfg(test)]
#[tokio::test]
async fn a_decision_write_settles_on_its_real_outcome() {
    use std::future::Future;
    let tmp = tempfile::tempdir().unwrap();
    let server = crate::test_server(tmp.path().to_path_buf());
    let db = || crate::storage::open_known(&server.home, Some(server.db_id)).unwrap();
    let mut case = 0;
    for provider in ["claude", "codex", "acp"] {
        for outcome in [GatedOutcome::Flushed, GatedOutcome::FlushFails, GatedOutcome::WriteFails] {
            for drop_actor in [true, false] {
                case += 1;
                let what = format!("{provider}, {outcome:?}, actor dropped {drop_actor}");
                let (sid, rid) = (format!("sess-h11-{case}"), format!("req-h11-{case}"));
                let cid = format!("00000000-0000-4000-8000-{:012}", 11_000 + case);
                db().execute(
                    "INSERT INTO assistant_cards(id, kind, project_key, session_id, title, body, status, payload_json, created_at, updated_at) \
                     VALUES(?1, 'approval', '/proj', ?2, 'Run command', 'Body', 'open', ?3, 100, 100)",
                    rusqlite::params![cid, sid, json!({
                        "projectName": "proj", "requestId": rid,
                        "deciding": { "kind": "command", "title": "Bash", "facts": [], "text": "printf ok", "complete": true }
                    }).to_string()],
                )
                .unwrap();
                let events = broadcast::channel(32).0;
                let cards: Arc<Mutex<Cards>> = Default::default();
                let state = Arc::new(Mutex::new(json!({"sessionId":sid,"phase":"waiting_approval","pendingApproval":null})));
                let input = json!({"command":"printf ok"});
                cards.lock().unwrap().offer(
                    &mut state.lock().unwrap(),
                    &events,
                    json!({"type":"approval_request","requestId":rid,"tool":"Bash","input":input}),
                );
                let ClaimOutcome::Claimed { token, .. } = cards.lock().unwrap().claim(&state.lock().unwrap(), &rid) else {
                    panic!("{what}: not claimed")
                };
                let (delivered, flushing, gate) = (Arc::new(Mutex::new(Vec::new())), Arc::new(tokio::sync::Notify::new()), Arc::new(tokio::sync::Semaphore::new(0)));
                let writer = crate::provider_input::ProviderInput::new(GatedWriter {
                    delivered: delivered.clone(),
                    flushing: flushing.clone(),
                    gate: gate.clone(),
                    wait: None,
                    outcome,
                });
                let handoff = LiveCard {
                    server: server.clone(),
                    project: "proj".into(),
                    chat: sid.clone(),
                    provider: Provider::Claude,
                    state: state.clone(),
                    cards: cards.clone(),
                    events: events.clone(),
                    preview: Default::default(),
                };
                let (ack_tx, mut ack_rx) = tokio::sync::oneshot::channel();
                let cmd = json!({"approved": true});
                let req = rid.clone();
                // The arm, from the dispatch on: what each provider's arm runs, ending when the actor would move on.
                let mut actor: std::pin::Pin<Box<dyn Future<Output = Result<(), String>> + Send>> = if provider == "acp" {
                    let rpc = crate::antigravity::acp::AcpRpc::from_writer_for_test(writer, false);
                    let (cards, req) = (cards.clone(), req.clone());
                    Box::pin(async move {
                        let mut pending = HashMap::from([(req.clone(), PendingAgyApproval {
                            rpc_id: json!(7),
                            options: vec![json!({"kind":"allow_once","optionId":"allow-once"})],
                            tool: "Bash".into(),
                            input: json!({"command":"printf ok"}),
                        })]);
                        let r = req.clone();
                        match dispatch_acp_permission_response(&rpc, &cards, &mut pending, &req, token, true, Some(ack_tx), move |_, ack| {
                            handoff.hand_off(&r, true, Some("assistant_card".into()), None, None, ack, &cmd)
                        })
                        .await
                        {
                            Ok(AcpDispatch::Sent(_, handed, _dispatch)) => {
                                handed.settle().await;
                                Ok(())
                            }
                            Ok(_) => panic!("not dispatched"),
                            Err(e) => {
                                assert!(pending.contains_key(&req), "the request is pending again");
                                Err(e)
                            }
                        }
                    })
                } else {
                    let frame = if provider == "claude" {
                        json!({"type":"control_response","response":{"subtype":"success","request_id":rid,"response":{"behavior":"allow"}}})
                    } else {
                        json!({"id":7,"result":{"decision":"accept"}})
                    };
                    let dispatch = DispatchGuard::begin(&cards, &rid, token).unwrap();
                    Box::pin(async move {
                        let decided = send_decision(writer.send_owned(&frame), dispatch, Some(ack_tx), move |ack| {
                            handoff.hand_off(&req, true, Some("assistant_card".into()), None, None, ack, &cmd)
                        });
                        match decided.await.expect("the writer reports") {
                            Ok((handed, _dispatch)) => {
                                handed.settle().await;
                                Ok(())
                            }
                            Err(e) => Err(e.to_string()),
                        }
                    })
                };

                // Run the arm until its frame is delivered and the flush holds (a refused write ends at once).
                let ended = if outcome == GatedOutcome::WriteFails {
                    Some(actor.as_mut().await)
                } else {
                    tokio::select! {
                        r = actor.as_mut() => panic!("{what}: the arm ended with the flush held: {r:?}"),
                        _ = flushing.notified() => None,
                    }
                };
                if outcome != GatedOutcome::WriteFails {
                    assert!(!delivered.lock().unwrap().is_empty(), "{what}: the frame is delivered before the flush returns");
                }
                let result = if drop_actor || ended.is_some() {
                    drop(actor);
                    gate.add_permits(1);
                    ended
                } else {
                    gate.add_permits(1);
                    Some(tokio::time::timeout(std::time::Duration::from_secs(5), actor).await.expect("the arm ends"))
                };

                let heard = tokio::time::timeout(std::time::Duration::from_secs(5), &mut ack_rx).await;
                if outcome == GatedOutcome::Flushed {
                    assert!(matches!(heard, Ok(Ok(ApprovalAck::Answered))), "{what}: the caller hears {heard:?}");
                    if let Some(r) = result {
                        assert!(r.is_ok(), "{what}: the arm got {r:?}");
                    }
                    for _ in 0..400 {
                        if !cards.lock().unwrap().persist_waiting(&rid) {
                            break;
                        }
                        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
                    }
                    let card = crate::assistant::card_store::read(&db(), &cid).unwrap().unwrap();
                    assert_eq!((card["status"].clone(), card["answer"]["approved"].clone()), (json!("answered"), json!(true)), "{what}");
                    let st = state.lock().unwrap().clone();
                    assert!(matches!(cards.lock().unwrap().claim(&st, &rid), ClaimOutcome::Missing), "{what}: the request is gone");
                    assert!(st["pendingApproval"].is_null(), "{what}: the live card is gone");
                } else {
                    assert!(matches!(heard, Ok(Ok(ApprovalAck::Failed))), "{what}: the caller hears {heard:?}");
                    if let Some(r) = result {
                        assert!(r.is_err(), "{what}: the arm got {r:?}");
                    }
                    let card = crate::assistant::card_store::read(&db(), &cid).unwrap().unwrap();
                    assert_eq!(card["status"], "open", "{what}: the stored card is untouched");
                    assert!(card["answer"].is_null(), "{what}");
                    let st = state.lock().unwrap().clone();
                    assert_eq!(st["pendingApproval"]["requestId"], json!(rid), "{what}: the live card is still shown");
                    assert!(
                        matches!(cards.lock().unwrap().claim(&st, &rid), ClaimOutcome::Claimed { .. }),
                        "{what}: the request is open to a new answer"
                    );
                }
            }
        }
    }
}

#[cfg(test)]
#[tokio::test]
async fn chats_cancel_origin_turn_origin_and_answer_approval_work_across_migrated_ids() {
    use crate::assistant::full_mode::TurnOrigin;
    let (commands, mut commands_rx) = mpsc::channel(8);
    let (wakes, _wakes_rx) = mpsc::channel(1);
    let preview: Arc<Mutex<Preview>> = Default::default();
    {
        let mut p = preview.lock().unwrap();
        p.canonical = Some("thread-99".into());
        p.origin = Some(TurnOrigin::Telegram);
    }
    let cards: Arc<Mutex<Cards>> = Default::default();
    let acks: AckMap = Default::default();
    let events = broadcast::channel(8).0;
    let state = Arc::new(Mutex::new(json!({"sessionId":"orig-1","phase":"thinking","pendingApproval":null})));
    cards.lock().unwrap().offer(&mut state.lock().unwrap(), &events, json!({"requestId":"req-1","tool":"Bash","input":{"command":"git status"}}));
    cards.lock().unwrap().offer(&mut state.lock().unwrap(), &events, json!({"requestId":"req-1b","tool":"Bash","input":{"command":"git status"}}));
    cards.lock().unwrap().offer(&mut state.lock().unwrap(), &events, json!({"requestId":"req-2","tool":"Read","input":{"file_path":"/tmp/alpha/a.rs"}}));
    cards.lock().unwrap().offer(&mut state.lock().unwrap(), &events, json!({"requestId":"req-db","tool":"ppm:db_execute","input":{"sql":"DELETE FROM t"}}));
    let chats = Chats::default();
    let delete_scope = chats.begin_scope();
    let handle = Handle {
        server: std::sync::Weak::new(),
        project: "alpha".into(),
        project_path: PathBuf::from("/tmp/alpha"),
        provider: Provider::Codex,
        wakes,
        deleted_signal: tokio::sync::watch::channel(false).0,
        acks: acks.clone(),
        ack_timeout: std::time::Duration::from_secs(10),
        cards: cards.clone(),
        tab_results: broadcast::channel(1).0,
        preview,
        commands,
        events: events.clone(),
        state: state.clone(),
        deleted: Arc::new(std::sync::atomic::AtomicBool::new(false)),
        delete_scope,
    };
    chats.0.lock().unwrap().insert("alpha/orig-1".into(), handle.clone());

    // any_turn_origin resolves both original and migrated canonical id across non-assistant projects.
    assert_eq!(chats.any_turn_origin("orig-1"), Some(TurnOrigin::Telegram));
    assert_eq!(chats.any_turn_origin("thread-99"), Some(TurnOrigin::Telegram));
    assert_eq!(chats.any_turn_origin("missing"), None);

    // answer_provider_card accepts visible and queued cards, rejects stale and password-gated db_execute,
    // allows remember only for human origins (telegram/assistant_card), and never records for AI ("assistant").
    assert_eq!(chats.answer_provider_card(&handle, "stale-req", &json!({"approved":true}), "telegram").await, "stale");
    assert_eq!(chats.answer_provider_card(&handle, "req-db", &json!({"approved":true,"remember":true}), "assistant_card").await, "stale");

    let acks_actor = acks.clone();
    let cards_actor = cards.clone();
    let state_actor = state.clone();
    let events_actor = events.clone();
    let actor = tokio::spawn(async move {
        let mut received = Vec::new();
        for _ in 0..3 {
            let cmd = commands_rx.recv().await.unwrap();
            let req = cmd["requestId"].as_str().unwrap().to_owned();
            let tok = cmd["_claimToken"].as_u64().unwrap();
            assert!(cards_actor.lock().unwrap().begin_dispatch(&req, tok));
            {
                let mut st = state_actor.lock().unwrap();
                cards_actor.lock().unwrap().finish(&mut st, &events_actor, &req, None);
            }
            let _ = send_ack(take_ack_from(&acks_actor, &cmd), ApprovalAck::Answered);
            received.push(cmd);
        }
        (received, commands_rx)
    });

    assert_eq!(chats.answer_provider_card(&handle, "req-1", &json!({"approved":true,"remember":true}), "assistant").await, "answered");
    // Second settlement of an already-claimed card is refused as stale (no double answer/tally).
    assert_eq!(chats.answer_provider_card(&handle, "req-1", &json!({"approved":true,"remember":true}), "assistant_card").await, "stale");

    assert_eq!(chats.answer_provider_card(&handle, "req-1b", &json!({"approved":true,"remember":true}), "assistant_card").await, "answered");
    assert_eq!(chats.answer_provider_card(&handle, "req-1b", &json!({"approved":true,"remember":true}), "telegram").await, "stale");

    // answer_approval also resolves migrated canonical thread ids end-to-end.
    let tmp = tempfile::tempdir().unwrap();
    let server = crate::test_server(tmp.path());
    assert_eq!(chats.answer_approval(&server, "thread-99", "stale-req", &json!({"approved":true}), "telegram").await, Some("stale".into()));
    assert_eq!(chats.answer_approval(&server, "thread-99", "req-2", &json!({"approved":false}), "telegram").await, Some("answered".into()));

    let (cmds, mut commands_rx) = actor.await.unwrap();
    assert_eq!(cmds[0]["_answerBy"], "assistant");
    assert_eq!(cmds[0]["_allowRemember"], false);
    assert_eq!(cmds[1]["_answerBy"], "assistant_card");
    assert_eq!(cmds[1]["_allowRemember"], true);
    // The actor records the remembered approval itself once the provider took the answer; the caller never does.
    for cmd in &cmds {
        assert!(cmd.get("_rememberRecorded").is_none() && cmd.get("_recordRemember").is_none(), "{cmd}");
    }
    let cmd = &cmds[2];
    assert_eq!(cmd["type"], "approval_response");
    assert_eq!(cmd["requestId"], "req-2");
    assert_eq!(cmd["approved"], false);
    assert_eq!(cmd["_answerBy"], "telegram");

    // cancel_session_by propagates exact origin when running, and refuses when idle.
    assert!(chats.cancel_session_by("thread-99", "telegram"));
    let cancel_cmd = commands_rx.try_recv().unwrap();
    assert_eq!(cancel_cmd, json!({"type":"cancel","_cancelBy":"telegram"}));
    chats.cancel_by("alpha", "thread-99", "extension").unwrap();
    assert_eq!(commands_rx.try_recv().unwrap(), json!({"type":"cancel","_cancelBy":"extension"}));
    state.lock().unwrap()["phase"] = json!("idle");
    assert!(!chats.cancel_session_by("thread-99", "telegram"));
}

fn compute_next_origin(queue: &std::collections::VecDeque<(Value, Value)>) -> Option<crate::assistant::full_mode::TurnOrigin> {
    use crate::assistant::full_mode::TurnOrigin;
    let mut next: Option<TurnOrigin> = None;
    // PPM's KillShell instruction (`_noEcho`) is no one's next turn: TS pushes it past `noteQueuedTurnOrigin`.
    for (queued_msg, _) in queue.iter().filter(|(m, _)| m["_noEcho"] != true) {
        TurnOrigin::note_queued(&mut next, true, TurnOrigin::of_message(queued_msg));
    }
    next
}

fn enqueue_prioritized(queue: &mut std::collections::VecDeque<(Value, Value)>, msg: Value, entry: Value) {
    use crate::assistant::full_mode::MessagePriority;
    if MessagePriority::of_message(&msg) == Some(MessagePriority::Later) {
        queue.push_back((msg, entry));
    } else if let Some(pos) = queue.iter().position(|(m, _)| MessagePriority::of_message(m) == Some(MessagePriority::Later)) {
        queue.insert(pos, (msg, entry));
    } else {
        queue.push_back((msg, entry));
    }
}

#[cfg(test)]
#[test]
fn session_next_steer_updates_active_owner_and_preserves_subsequent_queued_owner() {
    use crate::assistant::full_mode::{MessagePriority, TurnOrigin};
    let mut preview = Preview { origin: Some(TurnOrigin::Ws), ..Default::default() };
    let mut queue = std::collections::VecDeque::new();

    // 1. User queues a `later` Ws follow-up behind running Ws turn.
    let ws_later = json!({"type":"message","content":"after","priority":"later","_fromUserSocket":true,"clientMessageId":"c-ws"});
    TurnOrigin::claim_on_arrive(&mut preview.origin, &mut preview.next_origin, true, TurnOrigin::of_message(&ws_later), MessagePriority::of_message(&ws_later));
    enqueue_prioritized(&mut queue, ws_later, json!({"id":"e-ws"}));
    preview.next_origin = compute_next_origin(&queue);
    assert_eq!(preview.origin, Some(TurnOrigin::Ws));
    assert_eq!(preview.next_origin, Some(TurnOrigin::Ws));

    // 2. Another session sends priority `next` -> takes active ownership immediately and cuts ahead of `later`.
    let sess_next = json!({"type":"message","content":"steer","priority":"next","_origin":"session","clientMessageId":"c-sess"});
    assert_eq!(MessagePriority::of_message(&sess_next), Some(MessagePriority::Next));
    TurnOrigin::claim_on_arrive(&mut preview.origin, &mut preview.next_origin, true, TurnOrigin::of_message(&sess_next), MessagePriority::of_message(&sess_next));
    enqueue_prioritized(&mut queue, sess_next, json!({"id":"e-sess"}));
    preview.next_origin = compute_next_origin(&queue);
    assert_eq!(preview.origin, Some(TurnOrigin::Session));

    // 3. Steered `session` message pops for mid-turn steering; `next_origin` now tracks the remaining `Ws` queued message.
    let (steered, _) = queue.pop_front().unwrap();
    preview.next_origin = compute_next_origin(&queue);
    assert_eq!(steered["clientMessageId"], "c-sess");
    assert_eq!(preview.origin, Some(TurnOrigin::Session));
    assert_eq!(preview.next_origin, Some(TurnOrigin::Ws));

    // 4. Steered turn finishes -> subsequent turn owner promotes back to `Ws`.
    TurnOrigin::after_turn(&mut preview.origin, &mut preview.next_origin);
    assert_eq!(preview.origin, Some(TurnOrigin::Ws));
    assert_eq!(preview.next_origin, None);
}

#[cfg(test)]
#[tokio::test]
async fn assistant_stream_tool_use_taints_notebook_before_slow_or_lagged_broadcast_subscriber() {
    use tokio::sync::Barrier;

    let tmp = tempfile::tempdir().unwrap();
    let server = crate::test_server(tmp.path());
    let sid = "asst-sync-1";
    {
        let db = crate::storage::open_known(&server.home, Some(server.db_id)).unwrap();
        db.execute(
            "INSERT INTO assistant_sessions(id,provider,title,created) VALUES(?1,'claude','Asst','2026-12-01T00:00:00Z')",
            [sid],
        )
        .unwrap();
    }

    let (events, mut slow_rx) = broadcast::channel(4);
    let preview: Arc<Mutex<Preview>> = Default::default();
    let state = Arc::new(Mutex::new(json!({"sessionId":sid,"phase":"idle","pendingApproval":null})));
    let cards: Arc<Mutex<Cards>> = Default::default();
    let (commands, _commands_rx) = mpsc::channel(4);
    let (wakes, _wakes_rx) = mpsc::channel(1);
    let delete_scope = server.chats.begin_scope();
    let deleted = Arc::new(std::sync::atomic::AtomicBool::new(false));
    server.chats.0.lock().unwrap().insert(
        format!("__assistant__/{sid}"),
        Handle {
            server: server.weak.clone(),
            project_path: tmp.path().to_path_buf(),
            project: "__assistant__".into(),
            provider: Provider::Claude,
            wakes,
            deleted_signal: tokio::sync::watch::channel(false).0,
            acks: Default::default(),
            ack_timeout: std::time::Duration::from_secs(10),
            cards: cards.clone(),
            tab_results: broadcast::channel(1).0,
            preview: preview.clone(),
            commands,
            events: events.clone(),
            state: state.clone(),
            deleted: deleted.clone(),
            delete_scope: delete_scope.clone(),
        },
    );

    let turn = Turn {
        provider: Provider::Claude,
        acp: None,
        claude_warm: None,
        cancel_origin: None,
        last_error: None,
        cards,
        acks: Default::default(),
        preview: preview.clone(),
        project: "__assistant__".into(),
        server: server.clone(),
        id: sid.into(),
        cwd: tmp.path().to_path_buf(),
        events,
        state: state.clone(),
        deleted,
        delete_scope,
        started: true,
        queue: Default::default(),
        held_cards: Vec::new(),
        trace: Arc::new(Mutex::new(crate::session_trace::Recorder::new(
            (*server.home).clone(),
            sid.into(),
            "claude",
            server.vault.scrubber.clone(),
            Box::new(Vec::new),
        ))),
        bash_spy_tasks: Default::default(),
    };

    // Park a slow broadcast subscriber behind a barrier so it processes ZERO events while MCP runs.
    let sub_parked = Arc::new(Barrier::new(2));
    let release_sub = Arc::new(Barrier::new(2));
    let b_park = sub_parked.clone();
    let b_rel = release_sub.clone();
    let slow_sub = tokio::spawn(async move {
        b_park.wait().await;
        b_rel.wait().await;
        slow_rx.recv().await
    });
    sub_parked.wait().await;

    // Case 1: clean user turn -> outside-text Read tool_use -> immediate MCP notebook_add
    // BEFORE the slow broadcast subscriber has woken up to process any event.
    turn.publish_user_message(&json!({
        "type": "message",
        "content": "Read README and save a note",
        "_fromUserSocket": true,
    }));
    state.lock().unwrap()["phase"] = json!("streaming");

    let clean_note = crate::assistant::notebook_tools::call(
        &server,
        sid,
        "notebook_add",
        &json!({"text": "before outside read"}),
    )
    .await
    .unwrap();
    assert_eq!(clean_note["unverified"], false);

    turn.emit(json!({"type": "tool_use", "tool": "Read", "input": {"file_path": "README.md"}}));
    let after_read = crate::assistant::notebook_tools::call(
        &server,
        sid,
        "notebook_add",
        &json!({"text": "after outside read"}),
    )
    .await
    .unwrap();
    assert_eq!(after_read["unverified"], true);
    assert_eq!(server.assistant_provenance.provenance(sid, None).reason.as_deref(), Some("read"));

    // Case 2: end turn, start a fresh clean turn, flood past broadcast capacity (4) while slow
    // subscriber stays parked so Read is evicted from the broadcast ring buffer, then write notebook.
    turn.emit(json!({"type": "done", "resultSubtype": "success"}));
    assert!(server.assistant_provenance.is_untrusted(sid));
    turn.publish_user_message(&json!({
        "type": "message",
        "content": "Second turn with heavy streaming",
        "_fromUserSocket": true,
    }));
    state.lock().unwrap()["phase"] = json!("streaming");
    let turn2_clean = crate::assistant::notebook_tools::call(
        &server,
        sid,
        "notebook_add",
        &json!({"text": "turn 2 before flood"}),
    )
    .await
    .unwrap();
    assert_eq!(turn2_clean["unverified"], false);

    for i in 0..6 {
        turn.emit(json!({"type": "text", "content": format!("pre-{i}")}));
    }
    turn.emit(json!({"type": "tool_use", "tool": "Read", "input": {"file_path": "secret.txt"}}));
    for i in 0..6 {
        turn.emit(json!({"type": "text", "content": format!("post-{i}")}));
    }
    let after_flood = crate::assistant::notebook_tools::call(
        &server,
        sid,
        "notebook_add",
        &json!({"text": "turn 2 after flooded read"}),
    )
    .await
    .unwrap();
    assert_eq!(after_flood["unverified"], true);
    assert_eq!(server.assistant_provenance.provenance(sid, None).reason.as_deref(), Some("read"));

    // Release slow subscriber and prove the broadcast channel genuinely overflowed / lagged.
    release_sub.wait().await;
    let lagged = slow_sub.await.unwrap();
    assert!(
        matches!(lagged, Err(broadcast::error::RecvError::Lagged(n)) if n >= 1),
        "expected slow broadcast subscriber to lag, got {lagged:?}"
    );

    // Case 3: migrated session stays clean before Read and taints synchronously after Read.
    turn.emit(json!({"type": "done", "resultSubtype": "success"}));
    turn.publish_user_message(&json!({
        "type": "message",
        "content": "Migrated clean turn",
        "_fromUserSocket": true,
    }));
    let migrated_id = "asst-thread-2";
    preview.lock().unwrap().canonical = Some(migrated_id.into());
    turn.emit(json!({"type": "session_migrated", "oldSessionId": sid, "newSessionId": migrated_id}));
    let clean_migrated = crate::assistant::notebook_tools::call(
        &server,
        sid,
        "notebook_add",
        &json!({"text": "clean after migration"}),
    )
    .await
    .unwrap();
    assert_eq!(clean_migrated["unverified"], false);
    turn.emit(json!({"type": "tool_use", "tool": "Read", "input": {"file_path": "notes.txt"}}));
    let tainted_migrated = crate::assistant::notebook_tools::call(
        &server,
        sid,
        "notebook_add",
        &json!({"text": "tainted after migration read"}),
    )
    .await
    .unwrap();
    assert_eq!(tainted_migrated["unverified"], true);
}

/// 12/12/2026: the user wrote to the PPM Assistant on Telegram while a turn PPM had started (a watch report) was still
/// running. The message waited in the queue and opened the next turn, but that turn kept the finished turn's record, so
/// `card_withdraw` answered "PPM started this turn" to the user's own request. The turn a queued message opens is its
/// sender's; one PPM's own message opens stays PPM's.
#[cfg(test)]
#[tokio::test]
async fn a_telegram_message_queued_behind_a_ppm_turn_opens_a_turn_the_user_started() {
    let tmp = tempfile::tempdir().unwrap();
    let server = crate::test_server(tmp.path());
    let sid = "asst-queued-tg";
    {
        let db = crate::storage::open_known(&server.home, Some(server.db_id)).unwrap();
        db.execute(
            "INSERT INTO assistant_sessions(id,provider,title,created) VALUES(?1,'claude','Asst','2026-12-01T00:00:00Z')",
            [sid],
        )
        .unwrap();
    }
    let (events, _rx) = broadcast::channel(64);
    let preview: Arc<Mutex<Preview>> = Default::default();
    let state = Arc::new(Mutex::new(json!({"sessionId":sid,"phase":"idle","pendingApproval":null})));
    let mut turn = Turn {
        provider: Provider::Claude,
        acp: None,
        claude_warm: None,
        cancel_origin: None,
        last_error: None,
        cards: Default::default(),
        acks: Default::default(),
        preview: preview.clone(),
        project: "__assistant__".into(),
        server: server.clone(),
        id: sid.into(),
        cwd: tmp.path().to_path_buf(),
        events,
        state: state.clone(),
        deleted: Arc::new(std::sync::atomic::AtomicBool::new(false)),
        delete_scope: server.chats.begin_scope(),
        started: true,
        queue: Default::default(),
        held_cards: Vec::new(),
        trace: Arc::new(Mutex::new(crate::session_trace::Recorder::new(
            (*server.home).clone(),
            sid.into(),
            "claude",
            server.vault.scrubber.clone(),
            Box::new(Vec::new),
        ))),
        bash_spy_tasks: Default::default(),
    };
    let prov = server.assistant_provenance.clone();

    // A watch report opens the turn: PPM's, and nobody but PPM speaks in it.
    turn.publish_user_message(&json!({"type":"message","content":"[PPM] News","_watchTurn":true}));
    state.lock().unwrap()["phase"] = json!("streaming");
    assert!(!prov.turn_started_by_user(sid));
    assert!(!prov.user_spoke_in_turn(sid));

    // The user's Telegram message arrives `later`: it waits for its own turn and does not join this one.
    let telegram = json!({"type":"message","clientMessageId":"tg-1","content":"Gỡ hết thẻ cũ đi","priority":"later","_fromTelegram":true});
    turn.publish_user_message(&telegram);
    assert!(!prov.user_spoke_in_turn(sid), "a message queued behind the turn is not part of it");
    turn.queue.push_back((telegram, json!({"id":"tg-1"})));

    // The watch turn ends; the queued Telegram message opens the next turn.
    turn.emit(json!({"type":"done","resultSubtype":"success"}));
    let p = prov.provenance(sid, None);
    assert_eq!(p.started_by, crate::assistant::provenance::StartedBy::UserTelegram);
    assert!(prov.turn_started_by_user(sid));
    assert!(prov.user_spoke_in_turn(sid));

    // That turn ends with a watch report queued behind it: the turn it opens is PPM's again.
    turn.queue.clear();
    let watch = json!({"type":"message","content":"[PPM] More news","_watchTurn":true});
    turn.queue.push_back((watch, json!({"id":"w-2"})));
    turn.emit(json!({"type":"done","resultSubtype":"success"}));
    assert_eq!(prov.provenance(sid, None).started_by, crate::assistant::provenance::StartedBy::Ppm);
    assert!(!prov.user_spoke_in_turn(sid));

    // The user writes into that running turn from Telegram (`next`): PPM still opened it, but the user now speaks in it.
    turn.publish_user_message(&json!({"type":"message","content":"withdraw them all","priority":"next","_fromTelegram":true}));
    assert_eq!(prov.provenance(sid, None).started_by, crate::assistant::provenance::StartedBy::Ppm);
    assert!(prov.user_spoke_in_turn(sid));
}

#[cfg(test)]
#[tokio::test]
async fn a_delete_between_opening_the_chat_and_attaching_revokes_the_new_socket() {
    use tokio::sync::Notify;
    // A hang is a failure: the chat that never opens (a bad id) would otherwise leave this waiting for a gap it never reaches.
    tokio::time::timeout(std::time::Duration::from_secs(30), async {
        let tmp = tempfile::tempdir().unwrap();
        let server = crate::test_server(tmp.path());
        let sid = "0b6f5f26-6a0c-4a4e-8d0f-5e6f1f3c2a11";
        {
            let db = crate::storage::open_known(&server.home, Some(server.db_id)).unwrap();
            db.execute("INSERT INTO assistant_sessions(id,provider,title,created) VALUES(?1,'claude','Asst','2026-12-01T00:00:00Z')", [sid]).unwrap();
        }
        let (reached, release) = (Arc::new(Notify::new()), Arc::new(Notify::new()));
        *HANDOVER_GAP.lock().unwrap() = Some((sid.into(), reached.clone(), release.clone()));
        let mut opening = tokio::spawn(open_with_grant_scope(server.clone(), "__assistant__".into(), sid.into(), Provider::Claude));
        // The chat is open and the socket not yet attached: the delete finishes here.
        tokio::select! {
            _ = reached.notified() => {}
            early = &mut opening => panic!("the chat did not open before the handover: {:?}", early.unwrap().err().map(|e| e.1)),
        }
        crate::tab_tools::delete_turn_grants(&server.home, &[sid.to_owned()]);
        release.notify_one();
        let (_handle, scope) = opening.await.unwrap().ok().expect("the chat opens");
        *HANDOVER_GAP.lock().unwrap() = None;
        let db = crate::storage::open_known(&server.home, Some(server.db_id)).unwrap();
        crate::tab_tools::record_sample_turn_grant(&db, &server.home, sid, &scope);
        assert!(!crate::tab_tools::turn_grant_ledger_exists(&server.home, sid), "a socket opened before the delete wrote the revoked ledger back");
    })
    .await
    .expect("the handover test hung");
}

#[cfg(test)]
#[tokio::test]
async fn submit_user_words_respects_supersede_when_approval_is_pending() {
    let tmp = tempfile::tempdir().unwrap();
    let server = crate::test_server(tmp.path());
    let (tx, mut rx) = mpsc::channel(8);
    let (events, _) = broadcast::channel(8);
    let scope = server.chats.begin_scope();
    let handle = Handle {
        server: server.weak.clone(),
        project: "demo".into(),
        project_path: tmp.path().to_path_buf(),
        provider: Provider::Claude,
        wakes: mpsc::channel(1).0,
        cards: Arc::default(),
        tab_results: broadcast::channel(4).0,
        preview: Arc::default(),
        commands: tx,
        events,
        state: Arc::new(Mutex::new(json!({
            "sessionId": "s-sup",
            "phase": "thinking",
            "pendingApproval": {"requestId": "req-1", "tool": "Bash"}
        }))),
        deleted: Arc::default(),
        delete_scope: scope,
        deleted_signal: tokio::sync::watch::channel(false).0,
        acks: Default::default(),
        ack_timeout: std::time::Duration::from_secs(10),
    };
    let chat = DeliveryChat(handle);
    // Without supersede, a message delivered while pendingApproval is active reports "queued".
    let d1 = chat
        .submit_user_words(json!({"type": "message", "content": "wait", "_supersedeApproval": false}), false)
        .unwrap();
    assert_eq!(d1, "queued");
    assert_eq!(rx.try_recv().unwrap()["_supersedeApproval"], false);

    // With supersede, it reports "inserted" so the active turn supersedes the pending approval.
    let d2 = chat
        .submit_user_words(json!({"type": "message", "content": "override", "_supersedeApproval": true}), true)
        .unwrap();
    assert_eq!(d2, "inserted");
    assert_eq!(rx.try_recv().unwrap()["_supersedeApproval"], true);
}

#[cfg(test)]
#[tokio::test]
async fn unknown_non_uuid_chat_opens_idle_for_claude_and_codex_while_rejecting_unsafe_ids_and_non_uuid_claude_turns() {
    let tmp = tempfile::tempdir().unwrap();
    let proj_dir = tmp.path().join("proj");
    std::fs::create_dir_all(&proj_dir).unwrap();
    let server = crate::test_server(tmp.path());
    {
        let db = crate::storage::open_known(&server.home, Some(server.db_id)).unwrap();
        db.execute(
            "INSERT INTO projects(name,path,sort_order) VALUES('demo',?1,0)",
            [proj_dir.to_string_lossy().as_ref()],
        )
        .unwrap();
    }

    // Unknown non-UUID IDs (like `9371` in p1-p7-route-coverage) upgrade with an idle session_state
    // greeting for claude, codex, and default (no providerId), without spawning a live Handle or
    // writing a chat_sessions row.
    for (sid, provider) in [
        ("9371", Provider::Claude),
        ("9372", Provider::Codex),
        ("9373", Provider::from_param(None)),
    ] {
        let target = open_upgrade_target(server.clone(), "demo".into(), sid.into(), provider)
            .await
            .ok()
            .expect("unknown non-UUID chat id should greet idle");
        let UpgradeTarget::IdleOnly(idle) = target else {
            panic!("provider-invalid non-UUID id must not spawn a live Handle");
        };
        let state = idle_session_state(&idle.id, idle.title.as_deref(), idle.stop.as_ref(), idle.stored.as_deref());
        assert_eq!(state["type"], "session_state");
        assert_eq!(state["sessionId"], sid);
        assert_eq!(state["phase"], "idle");
        assert_eq!(idle.reject_status, StatusCode::BAD_REQUEST);
        assert_eq!(idle.reject_message, "Invalid session id");
        assert!(server.chats.handle(&format!("demo/{sid}")).is_none());
    }

    // Unsafe path segments are still refused at upgrade/open time.
    for bad in ["", ".", "..", "a/b", "a\\b", "a\0b"] {
        let err = open_upgrade_target(server.clone(), "demo".into(), bad.into(), Provider::Claude)
            .await
            .err()
            .expect("unsafe id must be refused");
        assert_eq!(err.0, StatusCode::BAD_REQUEST);
    }

    // Internal open policies (Any and ExistingProject) still reject unknown non-UUID IDs with 400.
    for policy in [OpenPolicy::Any, OpenPolicy::ExistingProject { allow_design: false }] {
        for provider in [Provider::Claude, Provider::Codex] {
            let err = open_session(server.clone(), "demo".into(), "9371".into(), provider, policy.clone())
                .await
                .err()
                .expect("internal open_session must reject non-UUID id");
            assert_eq!(err.0, StatusCode::BAD_REQUEST);
        }
    }

    // Defense in depth: even if Turn::execute / execute_codex is invoked directly with a non-UUID
    // id, it fails cleanly with error + done(error) before acceptance and creates zero DB rows.
    for (provider, sid) in [(Provider::Claude, "9371"), (Provider::Codex, "9372")] {
        let (commands, commands_rx) = mpsc::channel(8);
        let (_wakes, wakes_rx) = mpsc::channel(1);
        let (_deleted_tx, deleted_rx) = tokio::sync::watch::channel(false);
        let inbox = CommandInbox::new(commands_rx, wakes_rx, deleted_rx, AckMap::default());
        let (events, mut rx) = broadcast::channel(32);
        let state = Arc::new(Mutex::new(idle_session_state(sid, None, None, None)));
        let preview = Arc::default();
        let cards = Arc::default();
        let deleted = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let scope = server.chats.begin_scope();
        let task = tokio::spawn(run(
            server.clone(),
            "demo".into(),
            false,
            provider,
            sid.into(),
            proj_dir.clone(),
            inbox,
            events,
            state,
            preview,
            cards,
            AckMap::default(),
            deleted,
            scope,
        ));
        commands
            .send(json!({"type": "message", "content": "hello", "clientMessageId": format!("c-{sid}")}))
            .await
            .unwrap();
        let mut saw_error = false;
        let mut saw_done = false;
        let mut saw_accepted = false;
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(5);
        while tokio::time::Instant::now() < deadline && !(saw_error && saw_done) {
            if let Ok(Ok(ev)) = tokio::time::timeout(std::time::Duration::from_millis(500), rx.recv()).await {
                if ev["type"] == "message_accepted" {
                    saw_accepted = true;
                }
                if ev["type"] == "error" && ev["message"] == "Invalid session id" {
                    saw_error = true;
                }
                if ev["type"] == "done" && ev["resultSubtype"] == "error" {
                    saw_done = true;
                }
            }
        }
        drop(commands);
        let _ = task.await;
        assert!(saw_error && saw_done, "non-UUID turn must fail cleanly with error + done(error)");
        assert!(!saw_accepted, "non-UUID turn must be refused before acceptance");
    }

    let db = crate::storage::open_known(&server.home, Some(server.db_id)).unwrap();
    let count: i64 = db
        .query_row("SELECT COUNT(*) FROM chat_sessions WHERE id IN ('9371','9372','9373')", [], |r| r.get(0))
        .unwrap();
    assert_eq!(count, 0, "opening or failing a non-UUID turn must not insert chat_sessions rows");
}

#[cfg(test)]
#[tokio::test]
async fn antigravity_rejects_invalid_session_id_without_persisting_rows_while_accepting_valid_id() {
    let tmp = tempfile::tempdir().unwrap();
    let proj_dir = tmp.path().join("demo");
    std::fs::create_dir_all(&proj_dir).unwrap();
    let server = crate::test_server(tmp.path());
    {
        let db = crate::storage::open_known(&server.home, Some(server.db_id)).unwrap();
        db.execute(
            "INSERT INTO projects(name,path,sort_order) VALUES('demo',?1,0)",
            [proj_dir.to_string_lossy().as_ref()],
        )
        .unwrap();
    }

    // 1. Internal open policies preserve Antigravity's strict is_safe_session_id (8..=64 [A-Za-z0-9_-]).
    for bad_id in ["9371", "short7", "bad!id!!123", "with space_1234"] {
        for policy in [OpenPolicy::Any, OpenPolicy::ExistingProject { allow_design: false }] {
            let err = open_session(server.clone(), "demo".into(), bad_id.into(), Provider::Antigravity, policy)
                .await
                .err()
                .expect("internal open_session must reject invalid Antigravity id");
            assert_eq!(err.0, StatusCode::BAD_REQUEST, "expected 400 for {bad_id}");
        }
    }

    // 2. WS upgrade on a registered project with an invalid Antigravity id greets idle without
    //    spawning a live Handle or persisting any rows; sending a message fails closed.
    for bad_id in ["9371", "bad!id!!123"] {
        let target = open_upgrade_target(server.clone(), "demo".into(), bad_id.into(), Provider::Antigravity)
            .await
            .ok()
            .expect("WS upgrade with invalid Antigravity id should greet idle");
        let UpgradeTarget::IdleOnly(idle) = target else {
            panic!("invalid Antigravity id {bad_id} must not open a live Handle");
        };
        assert_eq!(idle.id, bad_id);
        assert_eq!(idle.reject_status, StatusCode::BAD_REQUEST);
        assert_eq!(idle.reject_message, "Invalid session id");
        let greeting = idle_session_state(&idle.id, None, None, None).to_string();
        let replies = idle_only_frame_replies(r#"{"type":"message","content":"hi"}"#, bad_id, &greeting, idle.reject_message);
        assert_eq!(replies.len(), 2);
        assert_eq!(serde_json::from_str::<Value>(&replies[0]).unwrap()["message"], "Invalid session id");
        assert_eq!(serde_json::from_str::<Value>(&replies[1]).unwrap()["resultSubtype"], "error");
        assert!(server.chats.handle(&format!("demo/{bad_id}")).is_none());
    }

    // 3. Defense in depth: Turn::execute_antigravity directly refuses invalid IDs before acceptance,
    //    writes, or launch, leaving zero rows in chat_sessions, other_chat_providers, antigravity_sessions,
    //    and chat_receipts.
    {
        let (commands, commands_rx) = mpsc::channel(8);
        let (_wakes, wakes_rx) = mpsc::channel(1);
        let (_deleted_tx, deleted_rx) = tokio::sync::watch::channel(false);
        let inbox = CommandInbox::new(commands_rx, wakes_rx, deleted_rx, AckMap::default());
        let (events, mut rx) = broadcast::channel(32);
        let state = Arc::new(Mutex::new(idle_session_state("9371", None, None, None)));
        let task = tokio::spawn(run(
            server.clone(),
            "demo".into(),
            false,
            Provider::Antigravity,
            "9371".into(),
            proj_dir.clone(),
            inbox,
            events,
            state,
            Arc::default(),
            Arc::default(),
            AckMap::default(),
            Arc::new(std::sync::atomic::AtomicBool::new(false)),
            server.chats.begin_scope(),
        ));
        commands
            .send(json!({"type": "message", "content": "hello", "clientMessageId": "ag-bad-1"}))
            .await
            .unwrap();
        let mut saw_error = false;
        let mut saw_done = false;
        let mut saw_accepted = false;
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(5);
        while tokio::time::Instant::now() < deadline && !(saw_error && saw_done) {
            if let Ok(Ok(ev)) = tokio::time::timeout(std::time::Duration::from_millis(500), rx.recv()).await {
                if ev["type"] == "message_accepted" {
                    saw_accepted = true;
                }
                if ev["type"] == "error" && ev["message"] == "Invalid session id" {
                    saw_error = true;
                }
                if ev["type"] == "done" && ev["resultSubtype"] == "error" {
                    saw_done = true;
                }
            }
        }
        drop(commands);
        let _ = task.await;
        assert!(saw_error && saw_done, "invalid Antigravity turn must emit Invalid session id + done(error)");
        assert!(!saw_accepted, "invalid Antigravity turn must be refused before acceptance");
    }

    {
        let db = crate::storage::open_known(&server.home, Some(server.db_id)).unwrap();
        for table in ["chat_sessions", "other_chat_providers", "antigravity_sessions"] {
            let n: i64 = db
                .query_row(&format!("SELECT COUNT(*) FROM {table} WHERE id IN ('9371','bad!id!!123')"), [], |r| r.get(0))
                .unwrap();
            assert_eq!(n, 0, "{table} must have zero rows for refused invalid Antigravity ids");
        }
        let receipts: i64 = db
            .query_row("SELECT COUNT(*) FROM chat_receipts WHERE session IN ('9371','bad!id!!123')", [], |r| r.get(0))
            .unwrap();
        assert_eq!(receipts, 0, "chat_receipts must have zero rows for refused invalid Antigravity ids");
    }

    // 4. Valid Antigravity IDs (8..=64 [A-Za-z0-9_-]) still open live under both OpenPolicy::Any and
    //    WS upgrade, and pass execute_antigravity's ID check (reaching permissionMode validation).
    let valid_ag_id = "ag_valid_session_01";
    let _internal = open_session(server.clone(), "demo".into(), valid_ag_id.into(), Provider::Antigravity, OpenPolicy::Any)
        .await
        .ok()
        .expect("valid Antigravity id should open under OpenPolicy::Any");
    let target = open_upgrade_target(server.clone(), "demo".into(), valid_ag_id.into(), Provider::Antigravity)
        .await
        .ok()
        .expect("valid Antigravity id should open live on WS upgrade");
    let UpgradeTarget::Live(handle, _scope) = target else {
        panic!("valid Antigravity id must open a live Handle");
    };
    let mut rx = handle.events.subscribe();
    handle
        .commands
        .send(json!({"type": "message", "content": "hi", "permissionMode": "bogus-mode", "clientMessageId": "ag-valid-1"}))
        .await
        .unwrap();
    let mut saw_perm_err = false;
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(5);
    while tokio::time::Instant::now() < deadline && !saw_perm_err {
        if let Ok(Ok(ev)) = tokio::time::timeout(std::time::Duration::from_millis(500), rx.recv()).await {
            assert_ne!(ev["message"], "Invalid session id", "valid Antigravity id must pass ID check");
            if ev["type"] == "error" && ev["message"] == "Invalid permission mode" {
                saw_perm_err = true;
            }
        }
    }
    assert!(saw_perm_err, "valid Antigravity id should pass ID validation and reach execute_antigravity");
}

#[cfg(test)]
#[tokio::test]
async fn unregistered_project_chat_ws_upgrades_idle_without_leaking_cross_project_or_spawning_handles() {
    let tmp = tempfile::tempdir().unwrap();
    let proj_dir = tmp.path().join("demo");
    std::fs::create_dir_all(&proj_dir).unwrap();
    let server = crate::test_server(tmp.path());
    let demo_sid = "11111111-1111-4111-8111-111111111111";
    let asst_sid = "22222222-2222-4222-8222-222222222222";
    let deleted_owned_sid = "33333333-3333-4333-8333-333333333333";
    let deleted_dir = tmp.path().join("deleted");
    std::fs::create_dir_all(&deleted_dir).unwrap();
    {
        let db = crate::storage::open_known(&server.home, Some(server.db_id)).unwrap();
        db.execute(
            "INSERT INTO projects(name,path,sort_order) VALUES('demo',?1,0)",
            [proj_dir.to_string_lossy().as_ref()],
        )
        .unwrap();
        db.execute(
            "INSERT INTO projects(name,path,sort_order) VALUES('deleted-project',?1,1)",
            [deleted_dir.to_string_lossy().as_ref()],
        )
        .unwrap();
        db.execute(
            "INSERT INTO chat_sessions(id,project,title,created) VALUES(?1,'demo','Demo secret','2026-12-01T00:00:00Z')",
            [demo_sid],
        )
        .unwrap();
        db.execute(
            "INSERT INTO chat_sessions(id,project,title,created) VALUES(?1,'deleted-project','Former chat','2026-12-01T00:00:00Z')",
            [deleted_owned_sid],
        )
        .unwrap();
        db.execute(
            "INSERT INTO assistant_sessions(id,provider,title,created) VALUES(?1,'claude','Asst','2026-12-01T00:00:00Z')",
            [asst_sid],
        )
        .unwrap();
        // Simulate DELETE /api/projects/deleted-project before WS reconnect (as in p1-p7-route-coverage).
        db.execute("DELETE FROM projects WHERE name='deleted-project'", []).unwrap();
    }

    // 1. Deleted/unregistered project + unknown non-UUID id upgrades as IdleOnly for
    //    claude, codex, and default (no providerId), matching TS reportUnregisteredProject.
    for provider in [Provider::Claude, Provider::Codex, Provider::from_param(None)] {
        let target = open_upgrade_target(server.clone(), "deleted-project".into(), "9371".into(), provider)
            .await
            .ok()
            .expect("unregistered project WS upgrade should greet idle");
        let UpgradeTarget::IdleOnly(unreg) = target else {
            panic!("unregistered project must not spawn a live Handle");
        };
        assert_eq!(unreg.id, "9371");
        assert_eq!(unreg.provider, provider);
        assert_eq!(unreg.title, None);
        assert_eq!(unreg.reject_status, StatusCode::NOT_FOUND);
        assert_eq!(unreg.reject_message, "Project not found");
        let mut initial = idle_session_state(&unreg.id, unreg.title.as_deref(), unreg.stop.as_ref(), unreg.stored.as_deref());
        enrich_initial_state(&server, &mut initial, unreg.provider, false).await;
        let greeting = initial.to_string();
        assert!(greeting.starts_with("{\"type\":\"session_state\","), "unexpected greeting prefix: {greeting}");
        assert_eq!(initial["sessionId"], "9371");
        assert_eq!(initial["phase"], "idle");

        // Ready/resync replay greeting; message fails closed without spawning; invalid JSON returns error.
        assert_eq!(idle_only_frame_replies(r#"{"type":"ready"}"#, "9371", &greeting, unreg.reject_message), vec![greeting.clone()]);
        assert_eq!(idle_only_frame_replies(r#"{"type":"resync"}"#, "9371", &greeting, unreg.reject_message), vec![greeting.clone()]);
        let msg_replies = idle_only_frame_replies(r#"{"type":"message","content":"hi"}"#, "9371", &greeting, unreg.reject_message);
        assert_eq!(msg_replies.len(), 2);
        let r0: Value = serde_json::from_str(&msg_replies[0]).unwrap();
        let r1: Value = serde_json::from_str(&msg_replies[1]).unwrap();
        assert_eq!(r0["type"], "error");
        assert_eq!(r0["message"], "Project not found");
        assert_eq!(r1["type"], "done");
        assert_eq!(r1["sessionId"], "9371");
        assert_eq!(r1["resultSubtype"], "error");
        let bad_json = idle_only_frame_replies("{not-json", "9371", &greeting, unreg.reject_message);
        assert_eq!(bad_json.len(), 1);
        assert_eq!(serde_json::from_str::<Value>(&bad_json[0]).unwrap()["type"], "error");
    }
    assert!(
        server.chats.handle("deleted-project/9371").is_none(),
        "unregistered project upgrade must not insert into live Chats map"
    );

    // 2. A session that belonged to the deleted project (cascaded on project delete) still greets
    //    idle as IdleOnly without spawning a live handle.
    let owned = open_upgrade_target(server.clone(), "deleted-project".into(), deleted_owned_sid.into(), Provider::Claude)
        .await
        .ok()
        .expect("deleted project's former chat should greet idle");
    let UpgradeTarget::IdleOnly(owned) = owned else {
        panic!("deleted project's former chat must not spawn a live Handle");
    };
    assert_eq!(owned.id, deleted_owned_sid);
    assert_eq!(owned.title, None);

    // 3. Cross-project and assistant sessions must NEVER leak through an unregistered project URL.
    let cross_err = open_upgrade_target(server.clone(), "deleted-project".into(), demo_sid.into(), Provider::Claude)
        .await
        .err()
        .expect("cross-project session must be rejected");
    assert_eq!(cross_err.0, StatusCode::NOT_FOUND);
    let asst_cross_err = open_upgrade_target(server.clone(), "deleted-project".into(), asst_sid.into(), Provider::Claude)
        .await
        .err()
        .expect("assistant session via unregistered project must be rejected");
    assert_eq!(asst_cross_err.0, StatusCode::NOT_FOUND);
    let asst_unknown_err = open_upgrade_target(server.clone(), "__assistant__".into(), "9371".into(), Provider::Claude)
        .await
        .err()
        .expect("unknown assistant session must remain 404");
    assert_eq!(asst_unknown_err.0, StatusCode::NOT_FOUND);

    // 4. Unsafe IDs are still rejected on unregistered projects.
    for bad in ["", ".", "..", "a/b", "a\\b", "a\0b"] {
        let err = open_upgrade_target(server.clone(), "deleted-project".into(), bad.into(), Provider::Claude)
            .await
            .err()
            .expect("unsafe id must be refused on unregistered project");
        assert_eq!(err.0, StatusCode::BAD_REQUEST);
    }

    // 5. Internal callers (OpenPolicy::Any / ExistingProject) remain fail-closed on unregistered projects.
    for policy in [OpenPolicy::Any, OpenPolicy::ExistingProject { allow_design: false }] {
        let err = open_session(server.clone(), "deleted-project".into(), deleted_owned_sid.into(), Provider::Claude, policy)
            .await
            .err()
            .expect("internal open_session must reject unregistered project");
        assert_eq!(err.0, StatusCode::NOT_FOUND);
    }
}

/// Hold 14 (1): an owner giving its card back on a closed chat (a dispatch whose write failed, a decline whose write
/// failed or whose task went away) ends it in the same critical section, state then cards. A cleanup taken in between
/// (`clear_all`, as a turn end runs it) still sees the card owned and leaves it, so the card ends once, as the close
/// ends cards. The give-back is started on another thread while the chat's state is held, and the cleanup is run there.
#[cfg(test)]
#[test]
fn a_card_given_back_on_a_closed_chat_ends_before_any_cleanup_sees_it_unowned() {
    use super::approval_queue::RESOLVED_LOG;
    let log = |id: &str| RESOLVED_LOG.lock().unwrap().get(id).cloned().unwrap_or_default();
    for dispatch in [true, false] {
        let what = if dispatch { "dispatch" } else { "decline" };
        let (sid, rid) = (format!("sess-h14g-{what}"), format!("req-h14g-{what}"));
        let events = broadcast::channel(32).0;
        let cards: Arc<Mutex<Cards>> = Default::default();
        let state = Arc::new(Mutex::new(json!({"sessionId":sid,"phase":"waiting_approval","pendingApproval":null})));
        cards.lock().unwrap().offer(
            &mut state.lock().unwrap(),
            &events,
            json!({"type":"approval_request","requestId":rid,"tool":"Bash","input":{"command":"printf ok"}}),
        );
        let owner: Box<dyn Send> = if dispatch {
            let ClaimOutcome::Claimed { token, .. } = cards.lock().unwrap().claim(&state.lock().unwrap(), &rid) else { panic!("not claimed") };
            Box::new(DispatchGuard::begin(&cards, &rid, token).unwrap())
        } else {
            Box::new(DeclineGuard::begin(&cards, &rid).expect("the chat is open"))
        };
        {
            let closing = Closing { state: state.clone(), events: events.clone(), reason: "cancelled" };
            let mut st = state.lock().unwrap();
            cards.lock().unwrap().close(&mut st, &events, closing);
        }
        assert_eq!(log(&rid), vec![], "{what}: the close leaves the owned card");
        let mut st = state.lock().unwrap();
        let giving_back = std::thread::spawn(move || drop(owner));
        // The give-back now waits for the state this thread holds; whatever it did before that is done.
        std::thread::sleep(std::time::Duration::from_millis(200));
        cards.lock().unwrap().clear_all(&mut st, &events, "turn_ended", false);
        assert_eq!(log(&rid), vec![], "{what}: the cleanup in the gap still sees the card owned");
        drop(st);
        giving_back.join().unwrap();
        assert_eq!(log(&rid), vec![("cancelled", false)], "{what}: one terminal reason, the close's");
        assert!(state.lock().unwrap()["pendingApproval"].is_null(), "{what}");
    }
}

/// Hold 14 (2), for every forced decline: with two declines due, the loop writes the first; a delete while that flush
/// is held closes the chat and ends the second card (`cancelled`). The second decline is then never written: the close
/// won, so `DeclineGuard::begin` refuses it in the same critical section that would have taken it. The first card ends
/// once, as its decline did. Claude, Codex and Antigravity alike.
#[cfg(test)]
#[tokio::test]
async fn a_decline_whose_chat_was_closed_first_is_never_written() {
    use super::approval_queue::RESOLVED_LOG;
    let tmp = tempfile::tempdir().unwrap();
    let server = crate::test_server(tmp.path().to_path_buf());
    let log = |id: &str| RESOLVED_LOG.lock().unwrap().get(id).cloned().unwrap_or_default();
    for kind in DeclineKind::ALL {
        let what = format!("{kind:?}");
        let (sid, first, second) = (format!("sess-h14d-{what}"), format!("req-h14d-{what}-1"), format!("req-h14d-{what}-2"));
        let events = broadcast::channel(32).0;
        let cards: Arc<Mutex<Cards>> = Default::default();
        let state = Arc::new(Mutex::new(json!({"sessionId":sid,"phase":"running","pendingApproval":null})));
        for request in [&first, &second] {
            cards.lock().unwrap().offer(
                &mut state.lock().unwrap(),
                &events,
                json!({"type":"approval_request","requestId":request,"tool":"Bash","input":{"command":"printf ok"}}),
            );
        }
        let (delivered, flushing, gate) = (Arc::new(Mutex::new(Vec::new())), Arc::new(tokio::sync::Notify::new()), Arc::new(tokio::sync::Semaphore::new(0)));
        let input = crate::provider_input::ProviderInput::new(GatedWriter {
            delivered: delivered.clone(),
            flushing: flushing.clone(),
            gate: gate.clone(),
            wait: None,
            outcome: GatedOutcome::Flushed,
        });
        let card = LiveCard {
            server: server.clone(),
            project: "proj".into(),
            chat: sid.clone(),
            provider: kind.provider(),
            state: state.clone(),
            cards: cards.clone(),
            events: events.clone(),
            preview: Default::default(),
        };
        let ((one, reason), (two, _)) = (kind.decline(7), kind.decline(8));
        let (send, trace) = (kind.sender(input), kind.trace(&server, &sid));
        let declines = vec![(first.clone(), one), (second.clone(), two)];
        let on_failure = kind.on_failure();
        let looping = tokio::spawn(async move { decline_owned(declines, send, trace.as_ref(), &card, reason, on_failure).await });
        tokio::time::timeout(std::time::Duration::from_secs(5), flushing.notified()).await.expect("the first decline is flushing");
        {
            let closing = Closing { state: state.clone(), events: events.clone(), reason: "cancelled" };
            let mut st = state.lock().unwrap();
            cards.lock().unwrap().close(&mut st, &events, closing);
        }
        assert_eq!(log(&second), vec![("cancelled", false)], "{what}: the delete ends the card not yet declined");
        assert_eq!(log(&first), vec![], "{what}: the declining card is left to its decline");
        // Enough permits for a second flush too, so a second write would not hang the loop but show up.
        gate.add_permits(2);
        let result = tokio::time::timeout(std::time::Duration::from_secs(5), looping).await.expect("the loop ends").unwrap();
        assert!(result.is_ok(), "{what}: {result:?}");
        let sent = String::from_utf8(delivered.lock().unwrap().clone()).unwrap();
        let answered: Vec<Value> = sent.lines().map(|l| kind.answered(&serde_json::from_str(l).unwrap())).collect();
        assert_eq!(answered, vec![json!(7)], "{what}: only the first decline is written");
        assert_eq!(log(&first), vec![(reason, false)], "{what}: one terminal reason");
        assert_eq!(log(&second), vec![("cancelled", false)], "{what}: one terminal reason");
    }
}

/// A provider stdin whose first write is refused and every later one goes through, recording what was delivered.
#[cfg(test)]
struct FailsFirstWriter {
    delivered: Arc<Mutex<Vec<u8>>>,
    refused: bool,
}

#[cfg(test)]
impl tokio::io::AsyncWrite for FailsFirstWriter {
    fn poll_write(mut self: std::pin::Pin<&mut Self>, _: &mut std::task::Context<'_>, buf: &[u8]) -> std::task::Poll<io::Result<usize>> {
        if !self.refused {
            self.refused = true;
            return std::task::Poll::Ready(Err(io::Error::new(io::ErrorKind::BrokenPipe, "write refused")));
        }
        self.delivered.lock().unwrap().extend_from_slice(buf);
        std::task::Poll::Ready(Ok(buf.len()))
    }
    fn poll_flush(self: std::pin::Pin<&mut Self>, _: &mut std::task::Context<'_>) -> std::task::Poll<io::Result<()>> {
        std::task::Poll::Ready(Ok(()))
    }
    fn poll_shutdown(self: std::pin::Pin<&mut Self>, _: &mut std::task::Context<'_>) -> std::task::Poll<io::Result<()>> {
        std::task::Poll::Ready(Ok(()))
    }
}

/// A failed forced decline: Antigravity's cancel still answers the next request (each is answered on its own, as
/// before), ending that one's card, and leaves the failed one's card for the turn's `clear_all`; Claude's and Codex's
/// supersede stop at the failure and hand it back, writing nothing more. The first write is refused, the second would go.
#[cfg(test)]
#[tokio::test]
async fn a_failed_forced_decline_stops_claude_and_codex_but_antigravity_answers_the_rest() {
    use super::approval_queue::RESOLVED_LOG;
    let tmp = tempfile::tempdir().unwrap();
    let server = crate::test_server(tmp.path().to_path_buf());
    let log = |id: &str| RESOLVED_LOG.lock().unwrap().get(id).cloned().unwrap_or_default();
    for kind in DeclineKind::ALL {
        let what = format!("{kind:?}");
        let (sid, first, second) = (format!("sess-fu3-{what}"), format!("req-fu3-{what}-1"), format!("req-fu3-{what}-2"));
        let events = broadcast::channel(32).0;
        let cards: Arc<Mutex<Cards>> = Default::default();
        let state = Arc::new(Mutex::new(json!({"sessionId":sid,"phase":"running","pendingApproval":null})));
        for request in [&first, &second] {
            cards.lock().unwrap().offer(
                &mut state.lock().unwrap(),
                &events,
                json!({"type":"approval_request","requestId":request,"tool":"Bash","input":{"command":"printf ok"}}),
            );
        }
        let delivered = Arc::new(Mutex::new(Vec::new()));
        let input = crate::provider_input::ProviderInput::new(FailsFirstWriter { delivered: delivered.clone(), refused: false });
        let card = LiveCard {
            server: server.clone(),
            project: "proj".into(),
            chat: sid.clone(),
            provider: kind.provider(),
            state: state.clone(),
            cards: cards.clone(),
            events: events.clone(),
            preview: Default::default(),
        };
        let ((one, reason), (two, _)) = (kind.decline(7), kind.decline(8));
        let (send, trace) = (kind.sender(input), kind.trace(&server, &sid));
        let result = decline_owned(vec![(first.clone(), one), (second.clone(), two)], send, trace.as_ref(), &card, reason, kind.on_failure()).await;
        let sent = String::from_utf8(delivered.lock().unwrap().clone()).unwrap();
        let answered: Vec<Value> = sent.lines().map(|l| kind.answered(&serde_json::from_str(l).unwrap())).collect();
        assert_eq!(log(&first), vec![], "{what}: the card whose decline failed is left as it was");
        assert!(cards.lock().unwrap().has(&state.lock().unwrap(), &first), "{what}");
        if kind == DeclineKind::Antigravity {
            assert!(result.is_ok(), "{what}: {result:?}");
            assert_eq!(answered, vec![json!(8)], "{what}: the next request is still answered");
            assert_eq!(log(&second), vec![(reason, false)], "{what}: and its card ended once");
        } else {
            assert!(result.is_err(), "{what}: the failure comes back");
            assert_eq!(answered, Vec::<Value>::new(), "{what}: nothing more is written");
            assert_eq!(log(&second), vec![], "{what}");
        }
    }
}

#[cfg(all(test, unix))]
#[path = "approval_test_support.rs"]
mod approval_test_support;
#[cfg(all(test, unix))]
#[path = "bypass_approval_tests.rs"]
mod bypass_approval_tests;

#[cfg(all(test, unix))]
#[tokio::test]
async fn design_policy_honors_remembered_approvals_across_pre_tool_use_and_can_use_tool() {

    let tmp = tempfile::tempdir().unwrap();
    let proj_dir = tmp.path().join("demo");
    std::fs::create_dir_all(proj_dir.join("designs/sample")).unwrap();
    std::fs::write(proj_dir.join("designs/sample/index.html"), "<h1>Hi</h1>").unwrap();
    std::fs::write(
        proj_dir.join("designs/sample/design.json"),
        r#"{"title":"Sample","entry":"index.html"}"#,
    )
    .unwrap();
    let proj_str = proj_dir.to_string_lossy().into_owned();
    let home = tmp.path().join("ppm-home");
    std::fs::create_dir_all(&home).unwrap();
    let server = crate::test_server(home);

    let design_sid = uuid::Uuid::new_v4().to_string();
    let ord_sid = uuid::Uuid::new_v4().to_string();
    // Not a read: Smart runs reads before any remembered rule is looked at.
    let rule_id = "rule-make-1";
    {
        let db = crate::storage::open_known(&server.home, Some(server.db_id)).unwrap();
        db.execute(
            "INSERT INTO projects(name,path,sort_order) VALUES('demo',?1,0)",
            [&proj_str],
        )
        .unwrap();
        db.execute(
            "INSERT INTO settings(key,value) VALUES('remembered_approvals',?1) ON CONFLICT(key) DO UPDATE SET value=excluded.value",
            [json!({"enabled": true}).to_string()],
        )
        .unwrap();
        db.execute(
            "INSERT INTO approval_rules(id,project_key,project_name,kind,pattern,label,created_at,created_via,last_used_at,use_count)
             VALUES(?1,?2,'demo','command','make','Run `make`',100,'chat',NULL,0)",
            rusqlite::params![rule_id, super::remembered_approvals::project_key(&proj_str)],
        )
        .unwrap();
        db.execute(
            "INSERT INTO session_designs(session_id,design_slug) VALUES(?1,'sample')",
            [&design_sid],
        )
        .unwrap();
    }

    // Fake Claude CLI that speaks stream-json control requests for BOTH PreToolUse (approve-write)
    // and can_use_tool on `Bash` (`make build`) plus `Bash` (`pwd`) via can_use_tool.
    let cli_path = tmp.path().join("fake-claude.py");
    crate::test_fakes::write_fake(&cli_path, r#"#!/usr/bin/env python3
import json, sys

def send(obj):
    sys.stdout.write(json.dumps(obj) + "\n")
    sys.stdout.flush()

def recv():
    line = sys.stdin.readline()
    return json.loads(line) if line else None

# 1. initialize handshake
init = recv()
send({"type": "control_response", "response": {"subtype": "success", "request_id": init["request_id"], "response": {}}})
# 2. user prompt
user = recv()
sid = user["session_id"]
# 3. PreToolUse (approve-write) for matching stored rule `make build`
send({
    "type": "control_request",
    "request_id": "req-hook-ls",
    "request": {
        "subtype": "hook_callback",
        "callback_id": "approve-write",
        "input": {"hook_event_name": "PreToolUse", "tool_name": "Bash", "tool_input": {"command": "make build"}}
    }
})
r1 = recv()
assert r1["response"]["request_id"] == "req-hook-ls", r1
# 4. can_use_tool for matching stored rule `make build`
send({
    "type": "control_request",
    "request_id": "req-cut-ls",
    "request": {
        "subtype": "can_use_tool",
        "tool_name": "Bash",
        "input": {"command": "make build"}
    }
})
r2 = recv()
assert r2["response"]["request_id"] == "req-cut-ls", r2
# 5. can_use_tool for an unstored rememberable command, which is saved after approval.
send({
    "type": "control_request",
    "request_id": "req-cut-pwd",
    "request": {
        "subtype": "can_use_tool",
        "tool_name": "Bash",
        "input": {"command": "pwd"}
    }
})
r3 = recv()
assert r3["response"]["request_id"] == "req-cut-pwd", r3
send({"type": "result", "subtype": "success", "session_id": sid, "is_error": False, "result": "ok"})
"#);

    use approval_test_support::run_probe;

    // Design Smart keeps its file scope, but explicit remembered approvals apply to both callback paths.
    let (design_cards, design_auto) = run_probe(&server, &proj_dir, &cli_path, &design_sid, "acceptEdits", "probe").await;
    assert_eq!(design_auto.len(), 2, "both callbacks honor the stored make rule");
    let design_ids: Vec<&str> = design_cards.iter().filter_map(|c| c["requestId"].as_str()).collect();
    assert_eq!(design_ids, vec!["req-cut-pwd"]);
    for card in &design_cards {
        assert!(card.get("remember").is_some(), "design offers remember: {card}");
        assert!(card.get("rule").is_some(), "design offers chat/project scope: {card}");
    }
    // The actor waits for recording before taking the next tool call.
    {
        let db = crate::storage::open_known(&server.home, Some(server.db_id)).unwrap();
        let (rule_count, use_count): (i64, i64) = db
            .query_row(
                "SELECT COUNT(*), COALESCE(SUM(use_count), 0) FROM approval_rules WHERE project_name='demo'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        let tally_count: i64 = db
            .query_row("SELECT COUNT(*) FROM approval_pattern_tallies", [], |r| r.get(0))
            .unwrap();
        assert_eq!(rule_count, 2, "design records the newly remembered pwd rule");
        assert_eq!(use_count, 2, "design matches the make rule on both callbacks");
        assert_eq!(tally_count, 1, "design records the actual human approval");
    }

    // 2. Control check — ordinary chat in default mode (design_policy == false): the SAME stored
    // `make` rule DOES match PreToolUse and auto-approves without a card.
    let (ord_cards, ord_auto) = run_probe(&server, &proj_dir, &cli_path, &ord_sid, "default", "probe").await;
    assert!(ord_cards.is_empty(), "ordinary chat should auto-approve matching make rule: {ord_cards:?}");
    assert_eq!(ord_auto.len(), 1, "ordinary chat must emit auto_approved for PreToolUse make");
    assert_eq!(ord_auto[0]["requestId"], json!("req-hook-ls"));
    let db = crate::storage::open_known(&server.home, Some(server.db_id)).unwrap();
    let use_count: i64 = db
        .query_row("SELECT use_count FROM approval_rules WHERE id=?1", [rule_id], |r| r.get(0))
        .unwrap();
    assert_eq!(use_count, 3, "ordinary chat also touches the stored rule once");
}

#[cfg(test)]
#[tokio::test]
async fn live_card_state_preserves_open_card_when_another_request_is_queued_in_session() {
    let tmp = tempfile::tempdir().unwrap();
    let server = crate::test_server(tmp.path());
    let (tx, _rx) = mpsc::channel(8);
    let (events, _) = broadcast::channel(8);
    let cards = Arc::new(Mutex::new(crate::chat::approval_queue::Cards::default()));
    let state = Arc::new(Mutex::new(json!({
        "sessionId": "s-queued-live",
        "phase": "thinking",
        "pendingApproval": null
    })));
    {
        let mut st = state.lock().unwrap();
        let mut cq = cards.lock().unwrap();
        assert!(cq.offer(&mut st, &events, json!({"requestId": "req-front", "tool": "Bash"})).is_some());
        assert!(cq.offer(&mut st, &events, json!({"requestId": "req-queued-other", "tool": "Bash"})).is_none());
    }
    let scope = server.chats.begin_scope();
    server.chats.0.lock().unwrap().insert(
        "demo/s-queued-live".into(),
        Handle {
            server: server.weak.clone(),
            project: "demo".into(),
            project_path: tmp.path().to_path_buf(),
            provider: Provider::Claude,
            wakes: mpsc::channel(1).0,
            cards,
            tab_results: broadcast::channel(4).0,
            preview: Arc::default(),
            commands: tx,
            events,
            state,
            deleted: Arc::default(),
            delete_scope: scope,
            deleted_signal: tokio::sync::watch::channel(false).0,
            acks: Default::default(),
            ack_timeout: std::time::Duration::from_secs(10),
        },
    );

    assert_eq!(
        server.chats.live_card_state("s-queued-live"),
        Some((Some("req-front".into()), 1))
    );
    assert_eq!(server.chats.live_card_state("s-absent"), None);

    let mut db = crate::assistant::card_store::memory_db();
    let ins = "INSERT INTO assistant_cards(id, kind, project_key, session_id, title, body, status, payload_json, created_at, updated_at) \
               VALUES(?1, 'question', '/proj', ?2, 'Q', 'B', 'open', ?3, ?4, ?4)";
    // Card in s-queued-live with a DIFFERENT requestId than both req-front and req-queued-other:
    // TS preserves it because live.queuedCards > 0.
    db.execute(ins, rusqlite::params!["card-kept-by-queue", "s-queued-live", json!({"requestId":"req-unseen-id"}).to_string(), 100]).unwrap();
    // Card in an absent session -> swept to gone.
    db.execute(ins, rusqlite::params!["card-swept-absent", "s-absent", json!({"requestId":"req-dead"}).to_string(), 200]).unwrap();

    let swept = crate::assistant::card_store::sweep_gone_request_cards(&mut db, 5000, |sid| {
        server.chats.live_card_state(sid)
    })
    .unwrap();
    let swept_ids: Vec<&str> = swept.iter().filter_map(|c| c["id"].as_str()).collect();
    assert_eq!(swept_ids, vec!["card-swept-absent"]);
    assert_eq!(
        crate::assistant::card_store::read(&db, "card-kept-by-queue").unwrap().unwrap()["status"],
        "open"
    );
    assert_eq!(
        crate::assistant::card_store::read(&db, "card-swept-absent").unwrap().unwrap()["status"],
        "gone"
    );
}

#[cfg(test)]
#[tokio::test]
async fn the_schedule_route_answers_a_running_chats_mode_and_the_stored_one_once_it_is_released() {
    use axum::{body::Body, http::Request};
    use tower::ServiceExt;
    let tmp = tempfile::tempdir().unwrap();
    let server = crate::test_server(tmp.path());
    let path = tmp.path().to_string_lossy().into_owned();
    api::db(server.clone(), move |db| {
        db.execute("INSERT INTO projects(name,path,sort_order) VALUES('demo',?1,0)", [&path])?;
        db.execute("INSERT INTO chat_sessions(id,project,title,created) VALUES('route-chat','demo','Chat','2026-12-02T00:00:00.000Z')", [])?;
        db.execute("INSERT INTO chat_permission_modes(id,mode) VALUES('route-chat','bypassPermissions')", [])?;
        db.execute(
            "INSERT INTO schedules(name,cron_expr,provider_id,project_path,prompt,kind,target_session_id,enabled) VALUES('n','0 7 * * *','claude',?1,'p','session','route-chat',1)",
            [&path],
        )?;
        Ok(())
    })
    .await
    .unwrap();
    let (tx, _rx) = mpsc::channel(8);
    let handle = Handle {
        server: server.weak.clone(),
        project: "demo".into(),
        project_path: tmp.path().to_path_buf(),
        provider: Provider::Claude,
        wakes: mpsc::channel(1).0,
        cards: Arc::default(),
        tab_results: broadcast::channel(4).0,
        preview: Arc::default(),
        commands: tx,
        events: broadcast::channel(8).0,
        state: Arc::new(Mutex::new(json!({"sessionId": "route-chat", "phase": "thinking", "pendingApproval": null, "permissionMode": "bypassPermissions"}))),
        deleted: Arc::default(),
        delete_scope: server.chats.begin_scope(),
        deleted_signal: tokio::sync::watch::channel(false).0,
        acks: Default::default(),
        ack_timeout: std::time::Duration::from_secs(10),
    };
    handle.preview.lock().unwrap().live_mode = Some("plan".into());
    let state = handle.state.clone();
    server.chats.0.lock().unwrap().insert("demo/route-chat".into(), handle);

    let app = crate::schedules::routes().with_state(server.clone());
    let mode = |uri: &'static str| {
        let app = app.clone();
        async move {
            let res = app.oneshot(Request::get(uri).body(Body::empty()).unwrap()).await.unwrap();
            let body: Value = serde_json::from_slice(&axum::body::to_bytes(res.into_body(), 1 << 20).await.unwrap()).unwrap();
            let data = &body["data"];
            let schedule = if data.is_array() { &data[0] } else { data };
            schedule["effective_permission_mode"].clone()
        }
    };
    // The chat's turn runs in plan although its stored mode is Bypass: the list and the one schedule both say plan.
    assert_eq!(mode("/api/schedules").await, json!("plan"));
    assert_eq!(mode("/api/schedules/1").await, json!("plan"));
    // Released: the stored mode answers, whatever mode the finished turn started in.
    state.lock().unwrap()["phase"] = json!("idle");
    assert_eq!(mode("/api/schedules").await, json!("bypassPermissions"));
    assert_eq!(mode("/api/schedules/1").await, json!("bypassPermissions"));
}

#[cfg(test)]
#[tokio::test]
async fn the_mode_route_takes_the_listed_id_of_an_antigravity_or_cursor_chat() {
    use axum::{body::Body, http::Request};
    use rusqlite::OptionalExtension;
    use tower::ServiceExt;
    let tmp = tempfile::tempdir().unwrap();
    let server = crate::test_server(tmp.path());
    let path = tmp.path().to_string_lossy().into_owned();
    std::fs::create_dir_all(tmp.path().join("other")).unwrap();
    api::db(server.clone(), move |db| {
        db.execute("INSERT INTO projects(name,path,sort_order) VALUES('demo',?1,0),('other',?1||'/other',1)", [&path])?;
        for (row, provider, table, column, public) in [
            ("ag-row", "antigravity", "antigravity_sessions", "acp_id", "ag-listed"),
            ("cur-row", "cursor", "cursor_sessions", "cli_id", "cur-listed"),
        ] {
            db.execute("INSERT INTO chat_sessions(id,project,title,created) VALUES(?1,'demo','Chat','2026-12-04T00:00:00.000Z')", [row])?;
            db.execute("INSERT INTO other_chat_providers(id,provider) VALUES(?1,?2)", [row, provider])?;
            db.execute(&format!("INSERT INTO {table}(id,{column}) VALUES(?1,?2)"), [row, public])?;
        }
        Ok(())
    })
    .await
    .unwrap();
    // The Antigravity chat is open (under its stored id) with a warm CLI started in Smart.
    let (tx, _rx) = mpsc::channel(8);
    let events = broadcast::channel(8).0;
    let mut seen = events.subscribe();
    let handle = Handle {
        server: server.weak.clone(),
        project: "demo".into(),
        project_path: tmp.path().to_path_buf(),
        provider: Provider::Antigravity,
        wakes: mpsc::channel(1).0,
        cards: Arc::default(),
        tab_results: broadcast::channel(4).0,
        preview: Arc::default(),
        commands: tx,
        events,
        state: Arc::new(Mutex::new(json!({"sessionId": "ag-row", "phase": "idle", "pendingApproval": null, "permissionMode": "acceptEdits"}))),
        deleted: Arc::default(),
        delete_scope: server.chats.begin_scope(),
        deleted_signal: tokio::sync::watch::channel(false).0,
        acks: Default::default(),
        ack_timeout: std::time::Duration::from_secs(10),
    };
    {
        let mut preview = handle.preview.lock().unwrap();
        preview.warm = true;
        preview.live_mode = Some("acceptEdits".into());
    }
    let state = handle.state.clone();
    server.chats.0.lock().unwrap().insert("demo/ag-row".into(), handle);

    let app = crate::chat::mode_change::routes().with_state(server.clone());
    let post = |uri: String, mode: &'static str| {
        let app = app.clone();
        async move {
            let req = Request::post(uri).header("content-type", "application/json").body(Body::from(json!({"mode": mode}).to_string())).unwrap();
            let res = app.oneshot(req).await.unwrap();
            let status = res.status().as_u16();
            let body: Value = serde_json::from_slice(&axum::body::to_bytes(res.into_body(), 1 << 20).await.unwrap()).unwrap();
            (status, body)
        }
    };
    for (row, public) in [("ag-row", "ag-listed"), ("cur-row", "cur-listed")] {
        // Another project never reaches the chat, by either id.
        for id in [row, public] {
            let (status, _) = post(format!("/api/project/other/chat/sessions/{id}/permission-mode"), "plan").await;
            assert_eq!(status, 404, "{id} from another project");
        }
        // The id the session list names the chat by lowers it, stored under the chat's own id.
        let (status, body) = post(format!("/api/project/demo/chat/sessions/{public}/permission-mode"), "plan").await;
        assert_eq!(status, 200, "{public}: {body}");
        assert_eq!((body["data"]["changed"].clone(), body["data"]["to"].clone()), (json!(true), json!("plan")), "{public}");
        let (row_id, public_id) = (row.to_owned(), public.to_owned());
        let (stored, read) = api::db(server.clone(), move |db| {
            let stored: Option<String> =
                db.query_row("SELECT mode FROM chat_permission_modes WHERE id=?1", [&row_id], |r| r.get(0)).optional()?;
            Ok((stored, crate::chat::permission_mode::stored_any_alias(db, &public_id)))
        })
        .await
        .unwrap();
        // What the chat's next turn reads (`chat_permission_modes` by the stored id the socket resolves the listed id to).
        assert_eq!(stored.as_deref(), Some("plan"), "{row}");
        assert_eq!(read.as_deref(), Some("plan"), "{public}");
        // Asked again under either id, the chat already runs in Plan.
        for id in [public, row] {
            let (status, body) = post(format!("/api/project/demo/chat/sessions/{id}/permission-mode"), "plan").await;
            assert_eq!((status, body["data"]["changed"].clone()), (200, json!(false)), "{id}: {body}");
        }
    }
    // The open Antigravity chat adopted the mode, told its tabs, and its idle CLI in Smart restarted.
    assert_eq!(state.lock().unwrap()["permissionMode"], json!("plan"));
    let event = seen.try_recv().expect("permission_mode_changed");
    assert_eq!((event["type"].clone(), event["mode"].clone()), (json!("permission_mode_changed"), json!("plan")));
}

#[cfg(all(test, unix))]
#[path = "socket_smart_tests.rs"]
mod smart_tests;

#[cfg(all(test, unix))]
#[path = "socket_stop_queue_tests.rs"]
mod stop_queue_tests;

#[cfg(all(test, unix))]
#[path = "socket_init_tests.rs"]
mod init_tests;

#[cfg(all(test, unix))]
#[path = "socket_internal_tests.rs"]
mod internal_tests;

#[cfg(all(test, unix))]
#[path = "socket_suggestion_tests.rs"]
mod suggestion_tests;
#[cfg(all(test, unix))]
#[path = "socket_background_wake_tests.rs"]
mod background_wake_tests;
#[cfg(test)]
#[path = "socket_credit_tests.rs"]
mod credit_tests;

#[cfg(all(test, unix))]
#[path = "socket_notify_done_tests.rs"]
mod notify_done_tests;

#[cfg(all(test, unix))]
#[path = "socket_own_turn_tests.rs"]
mod own_turn_tests;

#[cfg(all(test, unix))]
#[path = "socket_restart_cut_tests.rs"]
mod restart_cut_tests;

#[cfg(all(test, unix))]
#[path = "socket_peer_turn_tests.rs"]
mod peer_turn_tests;

#[cfg(all(test, unix))]
#[path = "socket_image_removed_tests.rs"]
mod image_removed_tests;

#[cfg(all(test, unix))]
#[path = "socket_send_now_tests.rs"]
mod send_now_tests;

#[cfg(all(test, unix))]
#[path = "socket_queue_sender_tests.rs"]
mod queue_sender_tests;

#[cfg(all(test, unix))]
#[path = "socket_queue_edit_tests.rs"]
mod queue_edit_tests;

#[cfg(all(test, unix))]
#[path = "socket_database_busy_tests.rs"]
mod database_busy_tests;

#[cfg(all(test, unix))]
#[path = "socket_mode_tests.rs"]
mod mode_tests;

#[cfg(all(test, unix))]
#[path = "socket_narration_tests.rs"]
mod narration_tests;

#[cfg(all(test, unix))]
#[path = "socket_agy_vault_tests.rs"]
mod agy_vault_tests;

#[cfg(all(test, unix))]
#[path = "socket_agy_door_tests.rs"]
mod agy_door_tests;

#[cfg(all(test, unix))]
#[path = "socket_codex_vault_tests.rs"]
mod codex_vault_tests;

#[cfg(all(test, unix))]
#[path = "socket_codex_resume_tests.rs"]
mod codex_resume_tests;

#[cfg(all(test, unix))]
#[path = "socket_phase_tests.rs"]
mod phase_tests;

#[cfg(test)]
#[path = "socket_picks_tests.rs"]
mod picks_tests;

// Unix only: its fake Claude CLI is `test_fakes::write_fake`, a Python script made executable, which `test_fakes`
// (and so this module) builds only on unix. Without the gate no Windows test build compiles (ppm/412).
#[cfg(all(test, unix))]
#[path = "socket_refused_attempt_tests.rs"]
mod refused_attempt_tests;

#[cfg(all(test, unix))]
#[path = "socket_prompt_cache_tests.rs"]
mod prompt_cache_tests;

#[cfg(test)]
mod cli_permission_mode_tests {
    use super::cli_permission_mode;

    /// A typed message joins the running CLI when it would run in the mode that CLI is in: the Assistant's CLI is always
    /// in `default`, a tool-policy chat's in `acceptEdits` unless `default` is asked for, any other chat's in its own.
    #[test]
    fn a_message_is_matched_to_the_cli_by_the_mode_it_would_run_in() {
        for asked in ["default", "acceptEdits", "plan", "bypassPermissions"] {
            assert_eq!(cli_permission_mode(true, false, asked), "default", "Assistant, {asked}");
            assert_eq!(cli_permission_mode(false, false, asked), asked, "ordinary chat, {asked}");
        }
        assert_eq!(cli_permission_mode(false, true, "bypassPermissions"), "acceptEdits");
        assert_eq!(cli_permission_mode(false, true, "plan"), "acceptEdits");
        assert_eq!(cli_permission_mode(false, true, "default"), "default");
    }
}

#[cfg(test)]
mod worktree_fingerprint_tests {
    use super::fingerprint_args;

    #[test]
    fn a_first_spawns_worktree_flag_does_not_make_the_kept_cli_a_stranger_to_the_next_turn() {
        let first = ["--resume", "id", "--worktree", "chat-1", "--max-turns", "5"];
        let next = ["--resume", "id", "--max-turns", "5"];
        assert_eq!(fingerprint_args(&first, "5", "5"), fingerprint_args(&next, "5", "5"));
        // The same when a message's own turn limit is left out of the match.
        assert_eq!(fingerprint_args(&first, "7", "5"), fingerprint_args(&next, "7", "5"));
        // A worktree flag at the very end has no value to take along.
        assert_eq!(fingerprint_args(&["--resume", "id", "--worktree"], "5", "5"), vec!["--resume".to_owned(), "id".to_owned()]);
    }
}

fn account_wait_status(reason: &str) -> Value {
    json!({"type":"status_update","phase":"waiting","message":format!("Waiting for an account: {reason}")})
}

#[cfg(test)]
#[test]
fn account_status_wait_preserves_reason_and_reset() {
    let event = account_wait_status("all held until 14:00");
    assert_eq!(event["phase"], "waiting");
    assert_eq!(event["message"], "Waiting for an account: all held until 14:00");
}

/// A database change's card follows the origin of the turn that asks it, not a quiet flag an earlier turn left on the
/// chat: an internal turn's cards are shown in the chat only, any other turn's are heard by the Assistant and Telegram.
#[cfg(test)]
#[tokio::test]
async fn a_database_card_follows_the_asking_turns_origin_not_a_flag_an_earlier_turn_left() {
    use crate::assistant::full_mode::TurnOrigin;
    let tmp = tempfile::tempdir().unwrap();
    let s = crate::test_server(tmp.path());
    for (origin, quiet) in [(TurnOrigin::Internal, true), (TurnOrigin::Ws, false), (TurnOrigin::Telegram, false)] {
        let sid = format!("quiet-flag-{origin:?}");
        s.chats.set_test_origin("demo", &sid, Some(origin));
        let handle = s.chats.handle(&format!("demo/{sid}")).expect("a registered chat");
        handle.cards.lock().unwrap().quiet = !quiet;
        assert!(s.chats.show_db_card("demo", &sid, json!({"requestId": "r1", "tool": "ppm:db_execute"}), true), "{origin:?}");
        assert_eq!(handle.cards.lock().unwrap().quiet, quiet, "{origin:?}");
    }
}

/// 29/12/2026 (twice): the PPM Assistant sent a message with `wait: true` to a chat that was mid-turn. The message was
/// pushed into the running CLI, which read it and answered it in a turn of the same run, so the run's first message was
/// the only id its end told the waits about, and the sender waited for a turn end that never came until the user wrote.
#[cfg(test)]
#[tokio::test]
async fn a_sender_waiting_on_a_message_read_into_a_running_run_hears_the_run_end() {
    let tmp = tempfile::tempdir().unwrap();
    let server = crate::test_server(tmp.path().to_path_buf());
    let sid = "sess-wait-steered";
    let (events, _rx) = broadcast::channel(64);
    let mut turn = Turn {
        provider: Provider::Claude,
        acp: None,
        claude_warm: None,
        cancel_origin: None,
        last_error: None,
        cards: Default::default(),
        acks: Default::default(),
        preview: Default::default(),
        project: "proj".into(),
        server: server.clone(),
        id: sid.into(),
        cwd: tmp.path().to_path_buf(),
        events,
        state: Arc::new(Mutex::new(json!({"sessionId":sid,"phase":"streaming","pendingApproval":null}))),
        deleted: Arc::new(std::sync::atomic::AtomicBool::new(false)),
        delete_scope: server.chats.begin_scope(),
        started: true,
        queue: Default::default(),
        held_cards: Vec::new(),
        trace: Arc::new(Mutex::new(crate::session_trace::Recorder::new(
            (*server.home).clone(),
            sid.into(),
            "claude",
            server.vault.scrubber.clone(),
            Box::new(Vec::new),
        ))),
        bash_spy_tasks: Default::default(),
    };
    let waits = &server.collab_waits;
    turn.turn_begins(&json!({"type":"message","clientMessageId":"session-first","content":"first"}), "session-first", None);
    let first = waits.start("sender-first", sid, "session-first").unwrap();
    let read_in_turn = waits.start("sender-steered", sid, "session-steered").unwrap();
    let rolled_on = waits.start("sender-rolled", sid, "session-rolled").unwrap();
    let merged = waits.start("sender-merged", sid, "session-merged").unwrap();
    let still_queued = waits.start("sender-queued", sid, "session-queued").unwrap();
    // The CLI takes the two pushed messages while the run goes on, one after the other, as `begin` does at each turn.
    for (entry, client) in [("q1", "session-steered"), ("q2", "session-rolled")] {
        turn.queue.push_back((json!({"type":"message","clientMessageId":client,"content":"hi","priority":"next"}), json!({"id":entry})));
        assert!(turn.take_queued_id(entry).is_some());
    }
    // A message still in the queue when the run ends was not taken: its turn is still to come.
    turn.queue.push_back((json!({"type":"message","clientMessageId":"session-queued","content":"later"}), json!({"id":"q3"})));

    assert!(turn.preview.lock().unwrap().turn_client_ids.contains(&"session-steered".to_owned()), "a Design sender's answer is found under it");
    // A turn of the run ends while a background task keeps the run going: the senders of what it took hear it then.
    turn.settle_collab_waits(None, &["session-merged".to_owned()]);

    let short = std::time::Duration::from_secs(1);
    for (name, wait) in [("opened the run", first), ("read into the running turn", read_in_turn), ("read in a turn it rolled on to", rolled_on), ("queued together with the first", merged)] {
        assert_eq!(wait.outcome(short).await["reason"], "turn_ended_without_reply", "{name}");
    }
    assert_eq!(still_queued.outcome(std::time::Duration::from_millis(100)).await["reason"], "timeout", "a message the run never took");

    // What the run took is told once: the next run does not settle a sender that waits for the same id again.
    let again = waits.start("sender-again", sid, "session-steered").unwrap();
    turn.settle_collab_waits(None, &[]);
    assert_eq!(again.outcome(std::time::Duration::from_millis(100)).await["reason"], "timeout");
}
