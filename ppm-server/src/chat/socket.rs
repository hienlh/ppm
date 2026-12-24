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
    let decision = assistant_claude_decision(tool_name, input, &ctx, switches, origin.is_user());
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
    /// What next-message suggestions read of a live chat (TS `liveState`, `hasBackgroundWork` and the chat's `liveMode`):
    /// the live facts, whether background work runs (a task, or a background shell not stopped), and the permission mode
    /// its turns run in now.
    pub(crate) fn suggestion_live(&self,id:&str)->Option<(crate::suggestions::service::LiveFacts,bool,Option<String>)>{
        for handle in &self.handles(){
            let state=handle.state.lock().unwrap();
            let preview=handle.preview.lock().unwrap();
            if state["sessionId"]!=id && preview.canonical.as_deref()!=Some(id){continue}
            let facts=crate::suggestions::service::LiveFacts{
                running:state["phase"]!="idle",card:!state["pendingApproval"].is_null(),
                queued_cards:handle.cards.lock().unwrap().queued_count(),
                turn_id:preview.turn_id.clone(),provider_id:Some(handle.provider.as_str().into()),
            };
            let background=!preview.running_tasks.is_empty()||preview.shells.list().iter().any(|s|s["status"]!="stopped");
            let mode=preview.live_mode.clone().or_else(||state["permissionMode"].as_str().map(str::to_owned));
            return Some((facts,background,mode));
        }
        None
    }
    /// Sends `event` to the browsers of the live chat `id` (original or canonical) without keeping it for a reconnect
    /// (TS `broadcast`: a suggestion reaches a reconnecting tab through `session_state.suggestion` instead).
    pub(crate) fn publish_unbuffered(&self,id:&str,event:Value){
        for handle in &self.handles(){
            let matches={
                let state=handle.state.lock().unwrap();
                state["sessionId"]==id || handle.preview.lock().unwrap().canonical.as_deref()==Some(id)
            };
            if matches{let _=handle.events.send(event);return}
        }
    }
    /// [`Self::live_card`] as card listeners see it, and since when it is on the screen (TS `liveState().cardShownAt`).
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
    pub(crate) fn show_db_card(&self,p:&str,id:&str,e:Value)->bool{
        let Some(h)=self.0.lock().unwrap().get(&format!("{p}/{id}")).cloned() else {return false};
        let ticket = h.reserve_unread();
        let shown = {
            let mut state=h.state.lock().unwrap();
            if h.events.receiver_count()==0{return false;}
            let mut cards=h.cards.lock().unwrap();
            if cards.is_closed(){return false;}
            cards.offer(&mut state,&h.events,e)
        };
        if let Some(card) = shown {
            h.notify_approval(card, ticket);
        }
        true
    }
    pub(crate) fn finish_db_card(&self,p:&str,id:&str,request:&str,approved:bool){
        let Some(h)=self.0.lock().unwrap().get(&format!("{p}/{id}")).cloned() else {return};
        let ticket = h.reserve_unread();
        let promoted = {
            let mut state=h.state.lock().unwrap();
            h.cards.lock().unwrap().finish(&mut state,&h.events,request,Some(ResolvedCard::answered(approved,Some("ws".into()),None)))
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
        let handle = self.handle(&format!("{project}/{id}")).or_else(|| {
            let prefix = format!("{project}/");
            self.entries()
                .into_iter()
                .filter(|(k, _)| k.starts_with(&prefix))
                .find(|(_, h)| h.preview.lock().unwrap().canonical.as_deref() == Some(id))
                .map(|(_, h)| h)
        });
        if let Some(h) = handle {
            let mut event = json!({
                "type": "auto_approved",
                "requestId": request_id,
                "tool": tool,
                "ruleId": rule.id,
                "label": rule.label,
            });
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
                    .settle_from_server(server, &ids, request_id, approved, remember, by)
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
        let Some(h)=self.0.lock().unwrap().get(&format!("{project}/{id}")).cloned() else{return};
        let ticket = h.reserve_unread();
        let promoted = {
            let mut state=h.state.lock().unwrap();
            let resolved = match answer {
                Some(a) => ResolvedCard::answered(a != "deny", Some("ws".into()), Some(json!({"answer": a}))),
                None => ResolvedCard::ended(false, "request_ended", true),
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
        let mut status=json!({"phase":state["phase"],"model":preview.model,"updatedAt":if state["phase"]=="idle"{preview.ended.clone()}else{Some(jiff::Timestamp::now().to_string())},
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
    /// `applyChatPermissionMode`: puts a chat's new mode in force and stores it under every id it has had, tells the open chat
    /// (its tabs adopt it, `permission_mode_changed`), and hands it to a live subprocess, its running turn included, where its
    /// provider can take it (`follow_mode_live`); one that cannot restarts at its first idle moment. The open chat has the
    /// mode before its row is written, or a turn starting between the two would write its own mode over the pick (ppm/297).
    /// A mode that could not be stored is an error; a lowering holds all the same for as long as the chat stays open.
    /// Answers the chat's id and whether the subprocess restarted now, will after its turn, or needs nothing.
    pub(crate) async fn apply_permission_mode(
        &self,
        server: &Server,
        session: &str,
        mode: &str,
        announce: ModeAnnounce,
    ) -> Result<(String, ModeInForce), api::Failure> {
        let id = self.canonical_of(session);
        let known = id.clone();
        let aliases = api::db(server.clone(), move |db| Ok(super::permission_mode::mode_ids(db, &known)?)).await.unwrap_or_else(|_| vec![id.clone()]);
        // An open chat is kept under its stored id, which an Antigravity or Cursor chat's listed id is not.
        let find = || {
            self.entries().into_iter().find(|(key, handle)| {
                let raw = key.rsplit_once('/').map_or("", |(_, raw)| raw);
                raw == session || aliases.iter().any(|a| a == raw) || handle.preview.lock().unwrap().canonical.as_deref() == Some(&*id)
            })
        };
        let set = |(key, handle): (String, Handle)| {
            let change = handle.set_mode(mode, announce)?;
            Some((key, handle, change))
        };
        let open = match find() {
            // A mode picked since the message came in stays.
            Some(found) => match set(found) {
                Some(open) => Some(open),
                None => return Ok((id.clone(), ModeInForce::none())),
            },
            None => None,
        };
        #[cfg(test)]
        if let Some((_, handle, _)) = &open {
            test_hold(&handle.project_path, "pick before its row").await;
        }
        let written = {
            let (aliases, mode) = (aliases.clone(), mode.to_owned());
            let newest = open.as_ref().map(|(_, handle, change)| (handle.preview.clone(), change.rev));
            api::db(server.clone(), move |db| {
                let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
                // Whatever changed the chat's mode since writes the row itself.
                if newest.is_some_and(|(preview, rev)| preview.lock().unwrap().mode_rev != rev) {
                    return Ok(());
                }
                for alias in &aliases {
                    tx.execute(
                        "INSERT INTO chat_permission_modes(id,mode) SELECT id,?2 FROM chat_sessions WHERE id=?1
                         ON CONFLICT(id) DO UPDATE SET mode=excluded.mode",
                        rusqlite::params![alias, mode],
                    )?;
                }
                tx.commit()?;
                Ok(())
            })
            .await
        };
        if let (Err(e), Some((_, handle, change))) = (&written, &open) {
            if super::permission_mode::is_mode_raise(change.before.as_deref(), mode) {
                handle.undo_mode(change);
                return Err(api::Failure(e.0, e.1.clone()));
            }
        }
        // A chat opened while the row was written may have read the old one.
        let Some((key, handle, _)) = open.or_else(|| written.is_ok().then(|| find().and_then(set)).flatten()) else {
            return written.map(|_| (id.clone(), ModeInForce::none()));
        };
        match announce {
            ModeAnnounce::All => {
                let _ = handle.events.send(json!({"type": "permission_mode_changed", "sessionId": id, "mode": mode}));
            }
            // The picker's own tab already shows the pick; the chat's other devices take it over (`EXCEPT_SOCKET`).
            ModeAnnounce::Except(socket) => {
                let _ = handle.events.send(json!({"type": "permission_mode_changed", "sessionId": id, "mode": mode, EXCEPT_SOCKET: socket}));
            }
            ModeAnnounce::Message(_) => {}
        }
        let applied = self.follow_mode_or_restart(server, &key, &handle, mode).await;
        written.map(|_| (id, applied))
    }
    /// `followModeOrRestart`: hands a mode already stored to the chat's live subprocess, or restarts it at its first idle
    /// moment when it cannot take it live.
    async fn follow_mode_or_restart(&self, server: &Server, key: &str, handle: &Handle, mode: &str) -> ModeInForce {
        {
            // A subprocess lives once a turn has run (`warm`) and while the first one runs (TS `hasStreamingSession`).
            let state = handle.state.lock().unwrap();
            let preview = handle.preview.lock().unwrap();
            let running = state["phase"].as_str().is_some_and(|p| p != "idle");
            // A running Claude CLI is in the mode only once it confirmed it and no other pick is waiting.
            let settled = match &preview.claude_live {
                Some(live) if live.switchable => live.cli() == mode && live.wanted() == mode,
                _ => preview.target_mode() == Some(mode),
            };
            if (!preview.warm && !running) || settled {
                return ModeInForce::none();
            }
        }
        let live = follow_mode_live(key, handle, mode).await;
        if let Some(super::live_mode::LiveSwitch::Refused(why)) = &live {
            log_warn!("chat", "session={key} mode {mode} could not go live ({why}); restarting at the first idle moment");
        }
        if live.as_ref().is_some_and(|l| matches!(l, super::live_mode::LiveSwitch::Took { .. })) {
            return ModeInForce { restart: "none", live };
        }
        ModeInForce { restart: self.restart_for_mode_at_idle(server, key, handle, mode), live }
    }
    /// `restartForModeAtIdle`: a live subprocess that could not take a new mode keeps the one it started in, so it is
    /// restarted the way a binding change restarts it: at once when idle, else at its first idle moment.
    fn restart_for_mode_at_idle(&self, server: &Server, key: &str, handle: &Handle, mode: &str) -> &'static str {
        let raw = key.rsplit_once('/').map_or(key, |(_, raw)| raw).to_owned();
        let (aborted, restart) = {
            let state = handle.state.lock().unwrap();
            let mut preview = handle.preview.lock().unwrap();
            if !preview.warm || preview.target_mode() == Some(mode) {
                return "none";
            }
            preview.binding_restart_pending = true;
            preview.restart_why = Some("permission_mode".into());
            let aborted = consume_idle_restart(&state, &mut preview, handle.provider.as_str(), &raw);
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
            // An internal turn (group, schedule, proxy) is not in TS's `activeSessions`.
            if handle.is_deleted() || handle.preview.lock().unwrap().origin == Some(crate::assistant::full_mode::TurnOrigin::Internal) {
                continue;
            }
            // Signed in again: a later refusal is news once more, in every chat.
            handle.preview.lock().unwrap().mcp_calls.signed_in(server_name);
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

/// The Assistant's notice that a chat's call to these MCP servers was refused for want of a sign-in (`mcp_sign_in_needed`).
fn tell_mcp_sign_in_needed(session_id: String, servers: Vec<String>) {
    if let Some(ports) = crate::assistant::telegram::ports::get() {
        let _ = ports.lifecycle.send(crate::assistant::telegram::ports::Lifecycle::McpSignInNeeded { session_id, servers });
    }
}

/// TS `confirmMcpSignInLost`: the chat's CLI, asked to reconnect `server` after a call came back with an unauthorized-looking
/// error, reports it `needs-auth`. The chat's bar then lists the server and the Assistant gets its notice. Anything else (a
/// wrong database password, a fetched page's 401, no live CLI) is left alone by the caller.
fn confirm_mcp_sign_in_lost(server: &str, state: &Mutex<Value>, preview: &Mutex<Preview>, events: &broadcast::Sender<Value>, id: &str) {
    let listed = {
        let mut state = state.lock().unwrap();
        let mut listed: Vec<String> = state["mcpNeedsAuth"].as_array().into_iter().flatten().filter_map(|n| n.as_str().map(str::to_owned)).collect();
        if !listed.iter().any(|n| n == server) {
            listed.push(server.to_owned());
        }
        state["mcpNeedsAuth"] = json!(listed);
        listed
    };
    let _ = events.send(json!({"type": "mcp_status", "needsAuth": listed}));
    let (told, session_id) = {
        let mut p = preview.lock().unwrap();
        (p.mcp_calls.confirm_refusal(server), p.canonical.clone().unwrap_or_else(|| id.to_owned()))
    };
    if !told.is_empty() {
        tell_mcp_sign_in_needed(session_id, told);
    }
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

/// TS `claude-agent-sdk.ts` ("prompt_suggestion") and `ws/chat.ts`: Claude's own guess at the next message (opt-in
/// `promptSuggestions`), written after a turn's `result`. It is not turn content and never reaches a browser as it
/// comes: the next-message suggestions decide whether anyone sees it. A blank or missing one is none.
fn hand_prompt_suggestion(session_id: &str, frame: &Value) {
    let Some(text) = frame["suggestion"].as_str() else { return };
    if !crate::basic::appearance::js_trim(text).is_empty() {
        crate::suggestions::live::native(session_id, text);
    }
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
/// Where a chat's new mode took effect (`AppliedChatMode`). `restart` is `none` when no subprocess needs restarting (none
/// runs, it already runs in the mode, or it took the mode live), else `now` or `after-turn`; `live` is what the running
/// Who hears of a chat's new mode (`permission_mode_changed`). TS broadcasts it only for a change made outside the chat's
/// tabs (`applyChatPermissionMode`); the picker tells every tab but its own, and a message that carries a mode tells none
/// (the tab that sent it chose it, and the other tabs pick it up with the next greeting). A message's mode is no pick: it holds
/// for its own turn, and only while no mode was picked since the message came in (`Handle::last_pick` then).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ModeAnnounce {
    All,
    Except(u64),
    Message(u64),
}

/// One change of a chat's mode, as `Handle::set_mode` made it.
struct ModeChange {
    rev: u64,
    before: Option<String>,
    before_pick: Option<(u64, String)>,
}

/// The newest mode pick a message comes after (`Handle::last_pick`).
pub(super) const MODE_PICK: &str = "_modePick";

/// A frame on a chat's events that every socket but the one named gets; the field never leaves the server.
const EXCEPT_SOCKET: &str = "_exceptSocket";

/// What a chat socket sends of one of the chat's events: nothing of a frame meant for the chat's other sockets only.
fn frame_for_socket(mut v: Value, socket_id: u64) -> Option<Value> {
    if v[EXCEPT_SOCKET].as_u64() == Some(socket_id) {
        return None;
    }
    if let Some(obj) = v.as_object_mut() {
        obj.remove(EXCEPT_SOCKET);
    }
    Some(v)
}

/// subprocess said when it was asked to take the mode, if it was.
#[derive(Debug)]
pub(crate) struct ModeInForce {
    pub(crate) restart: &'static str,
    pub(crate) live: Option<super::live_mode::LiveSwitch>,
}

impl ModeInForce {
    fn none() -> Self {
        Self { restart: "none", live: None }
    }
    /// The live switch when the subprocess took the mode.
    pub(crate) fn took(&self) -> Option<&super::live_mode::LiveSwitch> {
        self.live.as_ref().filter(|l| matches!(l, super::live_mode::LiveSwitch::Took { .. }))
    }
}

/// `followModeLive`: hands a chat's new mode to its live subprocess, the turn in progress included. `None` when there is
/// nothing to switch or the mode is not the stored one's to decide: a PPM Assistant chat runs under its own policy and an
/// extension-bound chat under its tool policy, both fixed when the subprocess starts. On success the chat's live mode is
/// the new one, which is what Smart approvals read.
async fn follow_mode_live(key: &str, handle: &Handle, mode: &str) -> Option<super::live_mode::LiveSwitch> {
    use super::live_mode::{LiveSwitch, TakesEffect};
    if handle.project == "__assistant__" {
        return None;
    }
    match handle.provider {
        Provider::Claude => {
            let (control, live) = {
                let p = handle.preview.lock().unwrap();
                (p.claude_control.clone(), p.claude_live.clone())
            };
            let (Some(control), Some(live)) = (control, live) else { return None };
            if !live.switchable {
                return None;
            }
            let switched = super::live_mode::switch_claude(&live, &control).await;
            if matches!(switched, LiveSwitch::Took { .. }) {
                let now = live.cli();
                log_info!("chat", "session={key} permission mode is now {now} in the running CLI");
                let mut p = handle.preview.lock().unwrap();
                // Only while the same CLI still runs: one that ended meanwhile took no mode.
                if p.claude_live.as_ref().is_some_and(|l| Arc::ptr_eq(l, &live)) {
                    p.live_mode = Some(now);
                    p.pending_live_mode = None;
                }
                // An earlier change that could not go live was waiting for an idle moment; this one did.
                if p.restart_why.as_deref() == Some("permission_mode") {
                    p.binding_restart_pending = false;
                    p.restart_why = None;
                }
            }
            Some(switched)
        }
        // The chat's actor holds the running turn's app-server: it stops the turn at a safe point, or says the next turn
        // starts in the mode when none runs. `agy` asks PPM before each step, so only a mode of its own it must leave stops it.
        Provider::Codex | Provider::Antigravity => {
            if handle.provider == Provider::Antigravity && handle.state.lock().unwrap()["phase"].as_str().is_none_or(|p| p == "idle") {
                return None;
            }
            let (tx, reply_rx) = tokio::sync::oneshot::channel();
            let reply_id = {
                let mut p = handle.preview.lock().unwrap();
                p.next_take_back += 1;
                let n = p.next_take_back;
                p.take_back_replies.insert(n, tx);
                n
            };
            let forget = || {
                handle.preview.lock().unwrap().take_back_replies.remove(&reply_id);
            };
            if handle.is_deleted() || handle.commands.send(json!({"type": "live_mode", "mode": mode, "_replyId": reply_id})).await.is_err() {
                forget();
                return None;
            }
            let reply = match tokio::time::timeout(std::time::Duration::from_secs(30), reply_rx).await {
                Ok(Ok(reply)) => reply,
                _ => {
                    forget();
                    return Some(LiveSwitch::Refused("the chat did not answer".into()));
                }
            };
            if let Some(why) = reply["refused"].as_str() {
                return Some(LiveSwitch::Refused(why.to_owned()));
            }
            // A raise inside `agy`'s turn waits for the next one.
            if reply["took"] == "after_turn" {
                return None;
            }
            let takes_effect = match reply["took"].as_str() {
                Some("next_tool_call") => TakesEffect::NextToolCall,
                Some("safe_point") => TakesEffect::SafePoint,
                _ => TakesEffect::NextTurn,
            };
            let mut p = handle.preview.lock().unwrap();
            // A provider that stops the turn first keeps the old policy until then (the actor set the pending mode).
            if takes_effect != TakesEffect::SafePoint {
                p.live_mode = Some(mode.to_owned());
                p.pending_live_mode = None;
            }
            if p.restart_why.as_deref() == Some("permission_mode") {
                p.binding_restart_pending = false;
                p.restart_why = None;
            }
            Some(LiveSwitch::Took { takes_effect, waiting_for_agent: reply["waitingFor"] == "agent" })
        }
        _ => None,
    }
}

fn live_mode_of(project: &str, mode: &str) -> String {
    if project == "__assistant__" { "default".into() } else { mode.to_owned() }
}

/// How many `turn_started` bindings a chat keeps for late joiners (TS `MAX_TURN_BINDINGS`).
const MAX_TURN_BINDINGS: usize = 50;

#[derive(Default)]
struct Preview {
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
    /// Counts the changes of the chat's mode, a message's own included. What a change writes to the chat's row it writes only
    /// while its count is still the last, so the row ends as the open chat does.
    mode_rev: u64,
    /// The newest mode picked for the chat (the picker, `session_set_mode`, …; never the one a message brings) and its count.
    mode_pick: Option<(u64, String)>,
    /// The mode the provider's running turn started in (`entry.liveMode`); read only while the chat is not idle.
    live_mode: Option<String>,
    /// A mode the live subprocess took for a safe point and has not put in force yet (`entry.pendingLiveMode`): the turn
    /// that keeps `live_mode` still runs. A later change is compared with this, or changing back before the stop is skipped.
    pending_live_mode: Option<String>,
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
    /// Whether this chat owes the user a "Chat completed" (ppm/108).
    done_gate: crate::notifications::chat_notify::DoneGate,
    /// MCP servers the CLI last reported connected: whose call coming back unauthorized names the server (`mcpConnected`).
    mcp_connected: Vec<String>,
    /// MCP calls waiting for their result, and the servers already told about or checked (`chat-mcp-blocked-calls.ts`).
    mcp_calls: super::mcp_blocked_calls::McpCalls,
    /// The live Claude CLI's control channel, while one runs for this chat (`/btw`, `/context-usage`).
    claude_control: Option<crate::claude::Controller>,
    /// The mode that CLI is in, which its hooks read per call and a live mode change moves (`live_mode.rs`); kept with
    /// `claude_control`.
    claude_live: Option<Arc<super::live_mode::LiveMode>>,
    /// What the chat's context is measured by, for `done`'s `contextWindowPct`; kept across turns.
    context: super::context_meter::ContextMeter,
    /// The chat's last completed turn as this process saw it, for `promptCache` in a greeting (TS `lastTurn*`).
    last_turn: super::prompt_cache::LastTurn,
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

/// TS's answer to a `queue_take_back` it cannot honour: no such entry, or the AI started reading it.
fn take_back_refused(id: &str) -> Value {
    json!({"type":"queue_taken_back","id":id,"error":"The AI has already started reading it"})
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
    /// The mode the chat's live subprocess runs in, or will once a pending stop is over (`targetMode`).
    fn target_mode(&self) -> Option<&str> {
        self.pending_live_mode.as_deref().or(self.live_mode.as_deref())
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
                    quoted.push('​')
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
    /// The chat's mode from now on; one picked for the chat also holds for the messages that wait already. `None`: a mode was
    /// picked after the message this one comes with.
    fn set_mode(&self, mode: &str, from: ModeAnnounce) -> Option<ModeChange> {
        let mut state = self.state.lock().unwrap();
        let mut p = self.preview.lock().unwrap();
        let picked = match from {
            ModeAnnounce::Message(seen) if p.mode_pick.as_ref().is_some_and(|(rev, _)| *rev > seen) => return None,
            ModeAnnounce::Message(_) => false,
            _ => true,
        };
        let before = state["permissionMode"].as_str().map(str::to_owned);
        state["permissionMode"] = json!(mode);
        p.mode_rev += 1;
        let (rev, before_pick) = (p.mode_rev, p.mode_pick.clone());
        if picked {
            p.mode_pick = Some((rev, mode.to_owned()));
        }
        // Picked from this moment: a call the running CLI asks about before it answers is already judged by it.
        if let Some(live) = &p.claude_live {
            live.want(mode);
        }
        Some(ModeChange { rev, before, before_pick })
    }
    /// Takes a change back that could not be stored, unless another came after it.
    fn undo_mode(&self, change: &ModeChange) {
        let mut state = self.state.lock().unwrap();
        let mut p = self.preview.lock().unwrap();
        if p.mode_rev != change.rev {
            return;
        }
        state["permissionMode"] = json!(change.before);
        p.mode_pick = change.before_pick.clone();
        if let (Some(live), Some(before)) = (&p.claude_live, &change.before) {
            live.want(before);
        }
    }
    /// The newest pick a message comes after, which it carries as [`MODE_PICK`]: a later one wins over the message's own mode.
    fn last_pick(&self) -> u64 {
        self.preview.lock().unwrap().mode_pick.as_ref().map_or(0, |(rev, _)| *rev)
    }
    /// A message from a person's tab was stamped as it came in; any other (another chat's, a schedule's, an extension's, a
    /// turn of PPM's own) is here.
    pub(super) fn submit(&self,mut msg:Value)->crate::storage::Result<bool>{
        if self.is_deleted() {
            return Err("Session was deleted".into());
        }
        if msg["type"]=="message" && msg[MODE_PICK].is_null() {msg[MODE_PICK]=json!(self.last_pick());}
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

/// What a browser socket's frame may not carry: every field only the server sets (`_internalOrigin` and the per-message options
/// of PPM's own turns among them), and the mark that it came from a person's socket.
pub(super) fn strip_server_fields(v: &mut Value) {
    if let Some(obj)=v.as_object_mut(){obj.remove("_extension");obj.remove("_notifyOnDone");obj.remove("_collabExpectedMode");obj.remove("_systemTurn");obj.remove("_unattendedTurn");obj.remove("_noEcho");obj.remove("_watchTurn");obj.remove("_fromTelegram");obj.remove("_cancelBy");obj.remove("_answerBy");obj.remove("_origin");obj.remove("_traceOrigin");obj.remove("_internalOrigin");obj.remove("_maxTurns");obj.remove("_oneMContext");obj.remove("_noPpmTools");obj.remove("_allowRemember");obj.remove("_rememberRecorded");obj.remove("_recordRemember");obj.remove("_ackId");obj.remove("_claimToken");obj.remove("_supersedeApproval");obj.remove("_blocksEncoded");obj.remove("_mergedClientIds");obj.remove("_admitId");obj.remove("_picksDiffer");obj.remove("_modeChange");obj.remove(MODE_PICK);obj.insert("_fromUserSocket".into(),Value::Bool(true));}
}

/// A fake Claude CLI for the chats of one folder, so a test drives the real actor without touching the process environment.
#[cfg(test)]
static TEST_CLIS: Mutex<Vec<(PathBuf, std::ffi::OsString)>> = Mutex::new(Vec::new());
#[cfg(test)]
pub(crate) fn set_test_cli(folder: &std::path::Path, cli: &std::ffi::OsStr) {
    TEST_CLIS.lock().unwrap().push((folder.to_path_buf(), cli.to_os_string()));
}
#[cfg(test)]
fn test_cli_for(folder: &std::path::Path) -> Option<std::ffi::OsString> {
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
/// Chats of one folder whose CLI's exit reads as PPM ending its SDK host on purpose.
#[cfg(test)]
static TEST_HOST_ENDS: Mutex<Vec<PathBuf>> = Mutex::new(Vec::new());
#[cfg(test)]
fn set_test_host_ends(folder: &std::path::Path) {
    TEST_HOST_ENDS.lock().unwrap().push(folder.to_path_buf());
}
#[cfg(test)]
fn test_host_ends(folder: &std::path::Path) -> bool {
    TEST_HOST_ENDS.lock().unwrap().iter().any(|f| f == folder)
}
#[cfg(not(test))]
fn test_host_ends(_: &std::path::Path) -> bool {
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

/// Holds a Claude or Codex turn's end right after its `done` and `idle` went out, so a test can act in the gap between a
/// chat showing idle and the actor finishing the turn's bookkeeping (`warm`). `reached` says the actor stands there; `release` lets it go.
/// It waits on the runtime's timer, never a blocked thread: a blocked worker may be the one driving the timers.
#[cfg(test)]
#[derive(Default)]
pub(crate) struct TestHoldAfterIdle {
    pub(crate) reached: std::sync::atomic::AtomicBool,
    pub(crate) release: std::sync::atomic::AtomicBool,
}
#[cfg(test)]
static TEST_HOLDS: Mutex<Vec<(PathBuf, &'static str, Arc<TestHoldAfterIdle>)>> = Mutex::new(Vec::new());
#[cfg(test)]
pub(crate) fn hold_test_after_idle(folder: &std::path::Path) -> Arc<TestHoldAfterIdle> {
    hold_test_at(folder, "after idle")
}
/// The same hold at another place (`test_hold`).
#[cfg(test)]
pub(crate) fn hold_test_at(folder: &std::path::Path, place: &'static str) -> Arc<TestHoldAfterIdle> {
    let hold = Arc::new(TestHoldAfterIdle::default());
    TEST_HOLDS.lock().unwrap().push((folder.to_path_buf(), place, hold.clone()));
    hold
}
/// Stands still where `hold_test_at` asked, up to 10 s.
#[cfg(test)]
async fn test_hold(folder: &std::path::Path, place: &'static str) {
    use std::sync::atomic::Ordering::SeqCst;
    let hold = {
        let mut held = TEST_HOLDS.lock().unwrap();
        held.iter().position(|(f, p, _)| f == folder && *p == place).map(|i| held.remove(i).2)
    };
    let Some(hold) = hold else { return };
    hold.reached.store(true, SeqCst);
    for _ in 0..5000 {
        if hold.release.load(SeqCst) {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(2)).await;
    }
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
    client_message_id: Option<String>,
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
        "clientMessageId": client_message_id.unwrap_or_else(|| uuid::Uuid::new_v4().to_string()),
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
    let result=handle.submit(json!({"type":"message","clientMessageId":delivery,"content":body,"model":model,"priority":"next","_collabExpectedMode":expected_mode})).map_err(|e|api::bad(e.to_string()));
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
    // The next-message suggestion on screen, only while the chat is idle (TS `suggestionForGreeting`).
    initial["suggestion"] = crate::suggestions::live::for_greeting(initial["sessionId"].as_str().unwrap_or_default(), initial["phase"] == "idle");
    // How the last turn went when it was not clean (ppm/154's scorecard), only while the chat is idle.
    initial["runOutcome"] = crate::learn::greeting_outcome(server, initial["sessionId"].as_str().unwrap_or_default().to_owned(), initial["phase"] == "idle").await;
    // The next-step box under the last answer, only while the chat is idle (ppm/155).
    initial["nextStep"] = crate::next_step::live::for_greeting(initial["sessionId"].as_str().unwrap_or_default(), initial["phase"] == "idle");
    // The session's "AI-approved" marks (`aiApprovedMarks`); none when the trace cannot be read.
    let session = initial["sessionId"].as_str().unwrap_or_default().to_owned();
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

/// What a chat the server already holds adds to its greeting, and to `ready`/`resync` (TS `ws/chat.ts`): whether its prompt
/// cache is still warm (a Claude chat only, as only that provider states a window) and the turns it started, which name a
/// tab's own messages.
async fn add_entry_facts(server: &Server, h: &Handle, state: &mut Value) {
    state["turnBindings"] = json!(h.preview.lock().unwrap().turn_bindings);
    state["promptCache"] = if h.provider == Provider::Claude {
        let session = state["sessionId"].as_str().unwrap_or_default().to_owned();
        let (last, home) = (h.preview.lock().unwrap().last_turn.clone(), server.home.clone());
        api::db(server.clone(), move |db| {
            let persisted = if last.has_turn() { None } else { super::prompt_cache::read_persisted(db, &session)? };
            let declared = super::prompt_cache::declared_ttl_ms(db, &home, &session);
            Ok(super::prompt_cache::snapshot(declared, &last, persisted.as_ref()))
        })
        .await
        .unwrap_or(Value::Null)
    } else {
        Value::Null
    };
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

async fn attach(mut ws: WebSocket, h: Handle, grant_scope: crate::tab_tools::GrantScope, server: Server, assistant:bool,client_id:Option<String>,non_viewer:bool,has_query_origin:bool) {
    use crate::assistant::{device_broker,requesting_device::Client};
    static NEXT:std::sync::atomic::AtomicU64=std::sync::atomic::AtomicU64::new(1);
    let socket_id=NEXT.fetch_add(1,std::sync::atomic::Ordering::Relaxed);
    let (device_tx,mut device_rx)=mpsc::channel(16);
    // Frames for this tab alone that are answered off the loop (`background_tool`) come back through the same channel.
    let tab_tx=device_tx.clone();
    let session=h.state.lock().unwrap()["sessionId"].as_str().unwrap_or_default().to_owned();
    // Every chat's socket is a device: the Assistant's screen tools and the tab tools of any chat both reach the user through it.
    // Where a manager's `open_for_user` opens: the tab the user writes or answers from (`fromChatSocket`). A program's
    // loopback socket (an `origin`, or a non-viewer) is not the user and moves nothing.
    let tab_id=client_id.clone();
    let note_user_device=|server:&Server,session:&str|server.open_for_user.devices.from_chat_socket(&server.chats.canonical_of(session),tab_id.as_deref(),non_viewer||has_query_origin,chrono::Utc::now().timestamp_millis());
    let _registration={
        server.devices.connect(&server.chats.canonical_of(&session),Client{id:socket_id,client_id,non_viewer,socket:Arc::new(DeviceSocket(device_tx))});
        DeviceRegistration(server.clone(),session.clone(),socket_id)
    };
    let mut offered=std::collections::HashSet::<String>::new();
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
                                    // A person answering the chat's own card from this tab: a manager's `open_for_user` opens here.
                                    note_user_device(&server,&session);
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
                            // Before anything is waited for: a mode picked from here on is newer than the message's own.
                            if let Some(obj)=v.as_object_mut(){obj.insert(MODE_PICK.into(),json!(h.last_pick()));}
                            // The reply, turn and task references the person attached and the images: checked, the references written into the message,
                            // the turn references granted to this chat's AI (browser frames only).
                            if let crate::tab_tools::Admitted::Reject(frame)=crate::tab_tools::admit_turn_refs(&server,&h.project,&h.project_path.to_string_lossy(),&session,h.provider.as_str(),&mut v,&grant_scope,has_query_origin).await{
                                if ws.send(Message::Text(frame.to_string().into())).await.is_err(){return}
                                continue;
                            }
                            server.assistant_approvals.withdraw_session(&session,crate::assistant::approval_broker::TYPED_INSTEAD);
                            // The user wrote from this tab (and nowhere reachable, for a tab that sends no id).
                            note_user_device(&server,&session);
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
                            // The mode a message carries. A socket that is not a person's (a script schedule's loopback, a
                            // non-viewer) gives a chat its mode only when it opens the chat: stored into a chat that has one,
                            // the user's tab would adopt it and carry it into the running turn with nobody having chosen it
                            // (TS ec0080af9). A person's mode is followed by a running subprocess before the message reaches
                            // it, so the turn it joins or opens is decided in that mode (`followModeOrRestart`).
                            if let Some(mode)=v["permissionMode"].as_str().filter(|m|super::permission_mode::is_chat_permission_mode(m)).map(str::to_owned){
                                if non_viewer || has_query_origin {
                                    let started={let p=h.preview.lock().unwrap();p.warm||p.live_mode.is_some()};
                                    let id=session.clone();
                                    let stored=api::db(server.clone(),move|db|Ok(super::permission_mode::stored_any_alias(db,&id))).await.unwrap_or(Some(String::new()));
                                    if started || stored.is_some() {
                                        log_info!("chat", "session={session} kept its own mode: a message from a non-person socket carried {mode}");
                                        if let Some(obj)=v.as_object_mut(){obj.remove("permissionMode");}
                                    }
                                } else if !assistant {
                                    let differs={
                                        let state_mode=h.state.lock().unwrap()["permissionMode"].as_str().map(str::to_owned);
                                        let p=h.preview.lock().unwrap();
                                        state_mode.as_deref()!=Some(mode.as_str()) || (p.warm && p.target_mode()!=Some(mode.as_str()))
                                    };
                                    #[cfg(test)]
                                    test_hold(&h.project_path,"message before its mode").await;
                                    if differs {
                                        let seen=v[MODE_PICK].as_u64().unwrap_or(0);
                                        match server.chats.apply_permission_mode(&server,&session,&mode,ModeAnnounce::Message(seen)).await {
                                            Ok((_,applied))=>log_info!("chat", "session={session} a message carried mode {mode}: restart={} live={:?}",applied.restart,applied.live),
                                            Err(e)=>log_warn!("chat", "session={session} could not save permission mode: {}",e.1),
                                        }
                                    }
                                }
                            }
                        }
                        // What became of a next-message suggestion (`used` / `dismissed`), for the back-off.
                        Some("suggestion_feedback")=>{
                            crate::suggestions::live::feedback(&v);
                            continue;
                        }
                        // The mode picker: the chat takes the mode now, a running turn included, rather than with the next
                        // message. The user's own pick, so it needs no card, as a message carrying it never did. Only a
                        // person's tab picks a chat's mode, and a PPM Assistant chat runs under its own setting.
                        Some("set_permission_mode")=>{
                            let Some(mode)=v["mode"].as_str().filter(|m|super::permission_mode::is_chat_permission_mode(m)).map(str::to_owned) else {continue};
                            if non_viewer || has_query_origin || assistant {continue;}
                            match server.chats.apply_permission_mode(&server,&session,&mode,ModeAnnounce::Except(socket_id)).await {
                                Ok((_,applied))=>log_info!("chat", "session={session} mode picked in the UI: {mode} restart={} live={:?}",applied.restart,applied.live),
                                Err(e)=>log_warn!("chat", "session={session} could not save permission mode: {}",e.1),
                            }
                            continue;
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
                        Some("queue_take_back")=>{
                            // TS answers the asking socket alone (its composer gets the text back); the new list goes to every
                            // device as `queue_state`. The chat's actor owns the queue, so it answers through `_replyId`.
                            let id=v["id"].as_str().unwrap_or("").to_owned();
                            let (tx,reply_rx)=tokio::sync::oneshot::channel();
                            let reply_id={let mut p=h.preview.lock().unwrap();p.next_take_back+=1;let n=p.next_take_back;p.take_back_replies.insert(n,tx);n};
                            if h.is_deleted() || h.commands.send(json!({"type":"queue_take_back","id":id,"_replyId":reply_id})).await.is_err(){return}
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
                            h.preview.lock().unwrap().effort_status=None;
                            if h.provider==Provider::Claude{release_warm_for_pick(&server,&h,"set_model");}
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
                            if h.provider==Provider::Claude{release_warm_for_pick(&server,&h,"set_effort");}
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
                Ok(v)=>if let Some(v)=frame_for_socket(v,socket_id){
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
    /// PPM's continue for a Codex turn it stopped at a safe point for a new mode (`mode_continue`), run as the next turn
    /// unless a message queued meanwhile already continues the chat.
    mode_continue: Option<Value>,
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
    if msg["_modeChange"] == true {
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
/// The origin the reply language reads a message by (TS passes `prepareSend` the message's `TraceOrigin`): a session
/// schedule's prompt is `schedule`, as the lifecycle names it, everything else as the trace does.
fn reply_language_origin(msg: &Value) -> &'static str {
    if msg["_traceOrigin"].is_null() && msg["origin"].as_str() == Some("schedule") && msg["_fromUserSocket"] != true {
        "schedule"
    } else {
        trace_origin(msg)
    }
}
impl Turn {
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

    /// Builds `<ppm-shared-context>` for `msg`, records `context_added` in the trace, and commits
    /// snapshot + manager task-news cursors (`prepareSendOptions` + `rememberSharedContext`).
    async fn prepare_shared_context(
        &self,
        msg: &Value,
        is_design: bool,
        is_extension_bound: bool,
    ) -> Option<String> {
        let active_sid = self
            .preview
            .lock()
            .unwrap()
            .canonical
            .clone()
            .unwrap_or_else(|| self.id.clone());
        let prepared = super::shared_context::prepare_for_turn(
            &self.server,
            super::shared_context::TurnInput {
                provider_id: self.provider.as_str(),
                session_id: &active_sid,
                project: &self.project,
                project_path: &self.cwd,
                message: msg["content"].as_str().unwrap_or(""),
                is_design,
                is_extension_bound,
                from_telegram: msg["_fromTelegram"] == true,
                wake_context: (msg["_watchTurn"] == true)
                    .then(|| msg["_wakeContext"].as_str())
                    .flatten(),
                ui_summary: msg.get("uiSummary"),
                origin: reply_language_origin(msg),
            },
        )
        .await;
        if let Some(ref ctx) = prepared.shared_context {
            self.trace
                .lock()
                .unwrap()
                .context_added(ctx, "provider", trace_origin(msg));
        }
        super::shared_context::commit_turn(&self.server, &prepared).await;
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
    /// The lifecycle's `woken` for a background task of this chat that ended (`chat.ts`, `noteTaskEvent`).
    fn announce_background_end(&self, task_id: &str, command: &str, status: &str) {
        use crate::assistant::telegram::ports::{self, Lifecycle, WokenKind};
        let Some(ports) = ports::get() else { return };
        let session_id = self.preview.lock().unwrap().canonical.clone().unwrap_or_else(|| self.id.clone());
        let _ = ports.lifecycle.send(Lifecycle::Woken {
            session_id,
            kind: WokenKind::Background,
            detail: background_end_detail(task_id, command, status),
            queued: false,
            sent_at: None,
            project_name: self.project.clone(),
            provider_id: self.provider.as_str().to_owned(),
        });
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
        }
        let session_id=self.preview.lock().unwrap().canonical.clone().unwrap_or_else(||self.id.clone());
        let trace_origin=msg["_traceOrigin"].as_str().map(str::to_owned);
        let lifecycle_origin: String = if trace_origin.is_some(){"ws".into()}else if msg["origin"].as_str()==Some("schedule") && msg["_fromUserSocket"]!=true{"schedule".into()}else{origin.channel().into()};
        let text=lifecycle_text(msg,&session_id,self.provider.as_str());
        if self.project=="__assistant__"{
            self.server.assistant_provenance.note_message_known_assistant(&session_id,&text,&lifecycle_origin,trace_origin.as_deref());
        }
        if let Some(ports)=ports::get().filter(|_|origin!=TurnOrigin::Internal){
            let _=ports.lifecycle.send(Lifecycle::UserMessage{
                session_id,project_name:self.project.clone(),text,origin:lifecycle_origin,trace_origin,
                image_count:msg["images"].as_array().map_or(0,Vec::len),
            });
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
    /// Settles every pending PPM/broker approval for this session before a superseding user message runs.
    fn cancel_ppm_approvals(&self, reason: &str) {
        let canonical = self.preview.lock().unwrap().canonical.clone();
        let mut ids = vec![self.id.as_str()];
        if let Some(ref c) = canonical {
            if c != &self.id {
                ids.push(c.as_str());
            }
        }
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
    fn refuse_unattended_card(&self, tool: &str) {
        let tool: String = tool.chars().take(60).collect();
        log_info!("chat", "session={} approval for {tool} refused without asking: {}", self.id, crate::assistant::full_mode::UNATTENDED_REFUSAL);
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
        self.queue.iter().filter(|(_, e)| e["paused"] != true).nth(n)
    }
    /// The first entry no Stop paused that is not in the Claude CLI already (`steered`).
    fn unsteered(&self, steered: &std::collections::VecDeque<super::steered::Steered>) -> Option<usize> {
        self.queue.iter().position(|(_, e)| e["paused"] != true && !steered.iter().any(|s| e["id"] == s.id.as_str()))
    }
    /// Whether anything is queued that a turn's end may send by itself.
    fn queue_ready(&self) -> bool {
        self.unpaused_at(0).is_some()
    }
    fn announce_queue(&self) {
        let entries: Vec<_> = self.queue.iter().filter(|(msg, _)| msg["_noEcho"] != true).map(|(_, entry)| entry).collect();
        self.emit(json!({"type":"queue_state","queue":entries}));
    }
    fn sync_next_origin(&self) {
        let mut p = self.preview.lock().unwrap();
        p.next_origin = compute_next_origin(&self.queue);
        p.queued_extension = self.queue.iter().find_map(|(m, _)| m["_extension"].as_str().map(str::to_owned));
    }
    fn enqueue(&mut self, msg: Value) {
        use crate::assistant::full_mode::MessagePriority;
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
        let entry=json!({"id":uuid::Uuid::new_v4().to_string(),"queuedAt":jiff::Timestamp::now().to_string(),
            "imageCount":msg["images"].as_array().map_or(0,Vec::len),"content":msg["content"],"clientMessageId":msg["clientMessageId"]});
        enqueue_prioritized(&mut self.queue, msg, entry);
        self.sync_next_origin();
        self.announce_queue();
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
    fn remove_queued(&mut self, at: usize) -> Value {
        let (_, entry) = self.queue.remove(at).expect("a queued entry");
        self.sync_next_origin();
        self.announce_queue();
        json!({"type":"queue_taken_back","id":entry["id"],"content":entry["content"],"imageCount":entry["imageCount"]})
    }
    /// `queue_take_back` for an entry PPM holds (TS `native: false`), which comes back at once. An id the queue does not
    /// hold is already being read.
    fn take_back_held(&mut self, cmd: &Value) {
        let id = cmd["id"].as_str().unwrap_or("");
        let reply = match self.queue.iter().position(|(_, e)| e["id"] == id) {
            Some(at) => self.remove_queued(at),
            None => take_back_refused(id),
        };
        self.reply_take_back(cmd, reply);
    }
    /// TS `queuedMessageStarted`: a message the CLI starts reading once the turn before it is over opens the next turn,
    /// so the tabs show the AI working again at once (an idle phase becomes `thinking`), not when the model's first token
    /// arrives, which can be seconds later (ppm/84).
    fn queued_turn_started(&self) {
        if self.state.lock().unwrap()["phase"] == "idle" {
            self.emit(json!({"type":"phase_changed","phase":"thinking"}));
        }
    }
    fn take_queued(&mut self) -> Option<Value> {
        let at = self.queue.iter().position(|(_, e)| e["paused"] != true)?;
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
        self.preview.lock().unwrap().taken=msg["clientMessageId"].as_str().map(str::to_owned);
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
    fn take_queued_batch(&mut self) -> Option<Value> {
        // Only what no Stop paused: those wait for Send now, which has unpaused them.
        let ready: Vec<usize> = (0..self.queue.len()).filter(|&i| self.queue[i].1["paused"] != true).collect();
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
    /// A call (the chat's or a subagent's) refused for want of an MCP sign-in: the only time PPM says so (TS, the
    /// `mcpBlockedServers` step of the consumer, ppm/259). Words that only look like a lost sign-in are checked with the
    /// chat's own CLI first (`confirm_mcp_sign_in_lost`). An internal turn is no chat's (not in TS's `activeSessions`).
    fn note_mcp_call(&self, event: &Value) {
        let needs_auth: Vec<String> = self.state.lock().unwrap()["mcpNeedsAuth"].as_array().into_iter().flatten().filter_map(|n| n.as_str().map(str::to_owned)).collect();
        let (blocked, session_id, controller) = {
            let mut guard = self.preview.lock().unwrap();
            let p = &mut *guard;
            if p.origin == Some(crate::assistant::full_mode::TurnOrigin::Internal) {
                return;
            }
            let blocked = p.mcp_calls.blocked(&needs_auth, &p.mcp_connected, event);
            (blocked, p.canonical.clone().unwrap_or_else(|| self.id.clone()), p.claude_control.clone())
        };
        if !blocked.refused.is_empty() {
            tell_mcp_sign_in_needed(session_id, blocked.refused);
        }
        for server in blocked.suspect {
            let (controller, state, preview, events, deleted, id) =
                (controller.clone(), self.state.clone(), self.preview.clone(), self.events.clone(), self.deleted.clone(), self.id.clone());
            tokio::spawn(async move {
                if reconnect_mcp_server(controller, &server).await.as_deref() != Some("needs-auth") || deleted.load(std::sync::atomic::Ordering::SeqCst) {
                    return;
                }
                confirm_mcp_sign_in_lost(&server, &state, &preview, &events, &id);
            });
        }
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
    /// A turn the CLI opened by itself is stopped before it spends: the account that CLI is signed in to is at its usage
    /// cap, and the turn cannot move to another.
    async fn stop_capped_own_turn(&mut self, conn: Connection, label: &str, block: &crate::accounts::usage_caps::CapBlock, nested_spy: Option<&mut crate::basic::subagent_merge::NestedSubagentSpy>) -> io::Result<()> {
        let message = crate::accounts::usage_caps::followup_stopped_message(label, block, chrono::Utc::now().timestamp_millis());
        let subtype = crate::accounts::usage_caps::STOP_SUBTYPE;
        log_warn!("chat", "session={} stopped the CLI's follow-up turn: account at its usage cap", self.id);
        if conn.through_host() {
            super::prompt_turn_binder::forget(&self.id);
        }
        self.last_error = Some(message.clone());
        self.emit(json!({"type":"error","message":message}));
        self.record_provider_stop(&message, Some(subtype)).await?;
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
        let session = self.preview.lock().unwrap().canonical.clone().unwrap_or_else(|| self.id.clone());
        self.claude_done(json!({"type":"done","sessionId":session,"resultSubtype":subtype}));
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
    fn emit_with(&self, mut event: Value, trace: bool) {
        use crate::assistant::telegram::ports::{self,Lifecycle};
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
        if matches!(event["type"].as_str(), Some("tool_use" | "tool_result")) {
            self.note_mcp_call(&event);
        }
        let mut s = self.state.lock().unwrap();
        match event["type"].as_str() {
            Some("turn_started") => {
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
                    let preview = self.preview.lock().unwrap();
                    (
                        preview.canonical.clone().unwrap_or_else(|| self.id.clone()),
                        (!preview.final_text.is_empty()).then(|| preview.final_text.clone()),
                        preview.is_extension,
                        preview.notify_on_done,
                        preview.origin == Some(crate::assistant::full_mode::TurnOrigin::Internal),
                    )
                };
                if !internal {
                    // The cache was just written: that is what its retention window is measured from.
                    self.preview.lock().unwrap().last_turn.done(&event, jiff::Timestamp::now().as_millisecond());
                }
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
    /// Test only: stands still where `hold_test_after_idle` asked.
    #[cfg(test)]
    async fn test_hold_after_idle(&self) {
        test_hold(&self.cwd, "after idle").await;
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
        let (fresh,accepted)=api::db(self.server.clone(),move|db|{
            let tx=db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
            let fresh=tx.execute("INSERT OR IGNORE INTO chat_receipts VALUES(?,?,?,?)",rusqlite::params![project,session,key,content])?==1;
            let accepted:String=tx.query_row("SELECT content FROM chat_receipts WHERE project=? AND session=? AND client_id=?",rusqlite::params![project,session,key],|r|r.get(0))?;
            tx.commit()?;
            Ok((fresh,accepted))
        }).await.map_err(|e|io::Error::other(e.1))?;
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
    /// The mode `msg` runs in: its own, or the one picked for the chat after it came in. `None`: it names none.
    fn mode_of(p:&Preview,msg:&Value)->Option<String> {
        let own=msg["permissionMode"].as_str().filter(|m|!m.is_empty())?;
        let newer=p.mode_pick.as_ref().filter(|(rev,_)|msg[MODE_PICK].as_u64().is_some_and(|seen|seen<*rev));
        Some(newer.map_or(own,|(_,mode)|mode).to_owned())
    }
    /// The mode this turn runs in, taken once, before its subprocess is opened, and stored: the message's ([`Self::mode_of`]),
    /// else the chat's own, else `fallback`. From here on a pick is a change to this turn, and it finds the turn's mode as the
    /// live one. A message for a chat in another mode than it was sent for is refused, and changes nothing.
    async fn take_mode(&self,msg:&Value,fallback:Option<&str>)->io::Result<String> {
        #[cfg(test)]
        test_hold(&self.cwd,"turn before its mode").await;
        let (mode,named)={
            let mut state=self.state.lock().unwrap();
            let mut p=self.preview.lock().unwrap();
            let named=Self::mode_of(&p,msg);
            let mode=named.as_deref().or(state["permissionMode"].as_str()).or(fallback).unwrap_or("bypassPermissions").to_owned();
            if msg["_collabExpectedMode"].as_str().is_some_and(|m|m!=mode) {
                return Err(io::Error::other("The target permission mode changed before delivery"));
            }
            p.live_mode=Some(live_mode_of(&self.project,&mode));
            p.pending_live_mode=None;
            if named.is_some() {
                state["permissionMode"]=json!(mode);
                p.mode_rev+=1;
            }
            (mode,named.is_some().then_some(p.mode_rev))
        };
        if let Some(rev)=named {
            #[cfg(test)]
            test_hold(&self.cwd,"turn before its row").await;
            self.write_mode(&mode,rev).await?;
        }
        Ok(mode)
    }
    /// The chat's row, unless its mode changed since `rev`: that change writes it.
    async fn write_mode(&self,mode:&str,rev:u64)->io::Result<()> {
        let (id,mode,preview)=(self.id.clone(),mode.to_owned(),self.preview.clone());
        api::db(self.server.clone(),move|db|{
            let tx=db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
            if preview.lock().unwrap().mode_rev!=rev {return Ok(());}
            tx.execute("INSERT OR REPLACE INTO chat_permission_modes VALUES(?,?)",[id,mode])?;
            tx.commit()?;
            Ok(())
        }).await.map_err(|e|io::Error::other(e.1))
    }
    /// A message pushed into a running CLI went in because its mode was the one in force then. A switchable chat's mode
    /// is what was picked since, so the message's must not be written over it.
    async fn store_steered_mode(&self,msg:&Value,live:&super::live_mode::LiveMode)->io::Result<()> {
        if live.switchable {return Ok(())}
        let (mode,rev)={
            let mut state=self.state.lock().unwrap();
            let mut p=self.preview.lock().unwrap();
            let Some(mode)=Self::mode_of(&p,msg) else {return Ok(())};
            state["permissionMode"]=json!(mode);
            p.mode_rev+=1;
            (mode,p.mode_rev)
        };
        self.write_mode(&mode,rev).await
    }
    /// A mode picked while this turn's CLI was starting reached no CLI. Called once it can be switched: the pick holds
    /// for its calls at once, and the CLI is asked without holding the loop that reads the answer.
    fn catch_up_mode(&self,live:&Arc<super::live_mode::LiveMode>) {
        if !live.switchable {return}
        let mode={
            let state=self.state.lock().unwrap();
            let Some(mode)=state["permissionMode"].as_str().map(str::to_owned) else {return};
            live.want(&mode);
            mode
        };
        if live.cli()==mode {return}
        let Some((key,handle))=self.server.chats.entries().into_iter().find(|(_,handle)|Arc::ptr_eq(&handle.preview,&self.preview)) else {return};
        let server=self.server.clone();
        tokio::spawn(async move {server.chats.follow_mode_or_restart(&server,&key,&handle,&mode).await;});
    }
    /// The turn was stopped for `mode`: the chat goes on in it. The continue names no mode, so one picked before it runs holds.
    fn continue_in_mode(&mut self,mode:&str) {
        self.mode_continue=Some(json!({
            "type":"message","content":super::live_mode::continue_message(mode),
            "priority":"next","_providerContinue":true,"_modeChange":true,
        }));
    }
    async fn execute(&mut self, msg: Value, accepted: bool, rx: &mut CommandInbox) -> io::Result<()> {
        #[allow(unused_mut)]
        let mut cli = std::env::var_os("PPM_RS_CLAUDE_CLI").unwrap_or_else(|| "claude".into());
        #[cfg(test)]
        if let Some(fake) = test_cli_for(&self.cwd) {
            cli = fake;
        }
        let done = self.execute_with_cli(msg, accepted, rx, cli).await;
        // A CLI parked between turns still answers /btw and /context-usage.
        if let Some(parked) = &self.claude_warm {
            let mut p = self.preview.lock().unwrap();
            p.claude_control = Some(parked.conn.controller());
            p.claude_live = parked.live.clone();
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
        let (ai,recovery_on,design,binding,ext_bound,sessions_on,tabs_on,assistant_cfg)=api::db(self.server.clone(),move|db|{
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
        }).await.map_err(|e|io::Error::other(e.1))?;
        let provider = &ai["providers"]["claude"];
        let own_live=own.as_ref().and_then(|p|p.live.clone());
        let known=|mode:&str|matches!(mode, "default" | "acceptEdits" | "plan" | "bypassPermissions");
        let invalid=||io::Error::new(io::ErrorKind::InvalidInput,"Invalid permission mode");
        if msg.get("permissionMode").is_some_and(|v|!v.as_str().is_some_and(known)) {return Err(invalid());}
        let mode=if own_turn {
            // The CLI's own turn goes on in the mode that CLI is in.
            let now=own_live.as_ref().map(|l|l.cli()).or_else(||self.state.lock().unwrap()["permissionMode"].as_str().map(str::to_owned));
            now.unwrap_or_else(||provider["permission_mode"].as_str().unwrap_or("bypassPermissions").to_owned())
        } else {
            self.take_mode(&msg,provider["permission_mode"].as_str()).await?
        };
        let mode=mode.as_str();
        if !known(mode) {return Err(invalid());}
        let selected_mode=mode;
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
            .unwrap_or("claude-opus-5-5")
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
        let mode = if restricted { "default" } else if policy.is_some() && mode!="default" {"acceptEdits"} else { mode };
        // The mode the CLI's hooks read on every call: it can change while the CLI runs (`live_mode.rs`). A PPM Assistant
        // chat's and an extension-bound chat's mode is their policy's, never switched.
        let switchable = !restricted && policy.is_none();
        let live = own_live.unwrap_or_else(|| super::live_mode::LiveMode::new(selected_mode, mode, switchable));
        // The design policy as of each call: it follows the mode.
        let design_capable = switchable && design;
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
        let shared_ctx = if ppm_tools && !own_turn { self.prepare_shared_context(&msg, design, ext_bound).await } else { None };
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
            restricted,design,sessions_on,tabs_on,ai:&ai,assistant_cfg:&assistant_cfg,limit:&limit,ppm_tools,worktree:worktree_request.as_deref()}).await?;
        let warm_paths:Vec<String>=spawn_plan.config_paths().into_iter().map(str::to_owned).collect();
        // The CLI's own turn runs on the account that CLI is signed in to; it cannot move to another.
        let picked=if let Some(parked)=own.as_ref(){Ok(parked.account.clone())}
            else{crate::accounts::session_login_for(self.server.clone(),self.id.clone(),"claude",Some(effective_model.as_str())).await};
        let mut account=match picked{
            Ok(account)=>account,
            Err(e) if crate::accounts::usage_caps::is_refusal(&e)=>{let session=self.id.clone();return self.refuse_capped(e.1,session).await;}
            Err(e)=>return Err(io::Error::other(e.1)),
        };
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
        // `ai.claude_sdk_host`: the CLI is a query on the SDK host, started with TS's options (`buildQueryOptions`).
        let host_options=if super::sdk_host::enabled(){
            // The model the CLI's command line names, the default included, as TS's options always carry one.
            let model=Some(effective_model.as_str());
            Some(super::claude_spawn::turn_host_options(&spawn_plan,super::claude_spawn::TurnHost{server:&self.server,project:&self.project,cwd:&self.cwd,id:&self.id,
                cli:&cli,started:self.started,mode,model,effort:effective_effort.as_deref(),ai:&ai,restricted,extension_policy:policy.is_some(),
                token:login.token.as_deref(),limit:&limit,one_m}).await?)
        }else{None};
        let super::claude_spawn::Plan{args:spawn_args,extension_access,spec_access,db_access,design_access,tab_access,assistant_access,attached_ppm_mcp,design_check_tool,..}=spawn_plan;
        let design_in=|mode:&str|design_capable && mode=="acceptEdits";
        let design_now=||design_in(&live.judged());
        let args:Vec<&str>=spawn_args.iter().map(String::as_str).collect();
        let mut retry_args:Vec<String>=args.iter().map(|arg|arg.to_string()).collect();
        let mut claude_env = super::claude_spawn::child_env(&self.server, &self.project);
        claude_env.extend(crate::overnight::hook::chat_env(&self.server, &self.id));
        // What else the CLI is started with: its environment, what its MCP config files hold and its handshake.
        // A switchable CLI gets every mode's hooks, each standing aside in the modes it is not for, read per call.
        let hooks_init = crate::suggestions::live::with_native_suggestions(crate::basic::file_changes::capture::hooks(switchable), &ai);
        let print_of=|args:&[String]|{
            let refs:Vec<&str>=args.iter().map(String::as_str).collect();
            let print_args=fingerprint_args(&refs,&limit,&provider_limit);
            let print_refs:Vec<&str>=print_args.iter().map(String::as_str).collect();
            super::claude_spawn::print(&print_refs,&warm_paths,super::claude_spawn::Facts{cwd:&self.cwd,env:&claude_env,restricted,
                assistant_cfg:&assistant_cfg,binding:&binding,design,specs:spec_access.as_ref().map(|a|[a.has_specs(),a.has_sessions()]),
                config_dir:&login.config_dir,init:&hooks_init})
        };
        let mut warm_print=print_of(&retry_args);
        let warm_digest=warm_print.digest(login.token.as_deref());
        // TS pushes a message into the live stream whatever model, effort or thinking it carries: a kept CLI that differs
        // from this turn's only there takes the turn, which then runs on the picks it was started with (the message's are
        // kept for the chat all the same).
        let kept_picks=self.claude_warm.as_ref().filter(|p|p.fingerprint!=warm_digest)
            .and_then(|p|super::claude_warm::with_kept_picks(&retry_args,&p.args))
            .map(|kept|{let print=print_of(&kept);let digest=print.digest(login.token.as_deref());(kept,print,digest)});
        // What the CLI of its own turn was started with, which a change of settings since does not alter: it is put back as
        // that, and the next message finds it out of date.
        let mut own_print=own.as_ref().map(|p|(p.fingerprint.clone(),p.args.clone()));
        let kept=if own_turn {own.take()} else {
            Self::take_warm_claude(&mut self.claude_warm,&self.preview,&self.events,&self.id,&warm_digest,kept_picks.as_ref().map(|(_,_,d)|d.as_str()),&retry_args)
        };
        // Whether this CLI has finished a turn (TS `yieldedDone`, per query): a kept CLI has, a new or prewarmed one not yet.
        let mut cli_turn_done=kept.is_some();
        let adopted=match kept {
            // A new chat's first turn takes over the CLI prewarmed for it, if that is exactly the process it would spawn.
            None if !self.started && !restricted => super::claude_spare::spares().adopt(&self.id,&warm_digest).await,
            kept => kept,
        };
        // A switchable CLI's mode is not part of what it had to match: one in another mode is switched before the turn goes
        // in, and one that will not switch is given up for a CLI of the turn's own.
        let adopted=match adopted {
            Some(mut parked) if switchable && !own_turn => {
                let now=parked.live.as_ref().map(|l|l.cli()).or_else(||super::live_mode::mode_arg(&parked.args).map(str::to_owned));
                if now.as_deref()==Some(mode) {Some(parked)}
                else {match super::live_mode::switch_idle_cli(&mut parked.conn,mode).await {
                    Ok(())=>{log_info!("chat", "session={} the kept CLI was switched to {mode} for this turn",self.id);Some(parked)}
                    Err(e)=>{
                        log_warn!("chat", "session={} the kept CLI could not be switched to {mode} ({e}); starting one in it",self.id);
                        {let mut p=self.preview.lock().unwrap();p.claude_control=None;p.claude_live=None;}
                        parked.close(&self.id,"permission_mode");
                        None
                    }
                }}
            }
            other=>other,
        };
        let reused=adopted.is_some();
        if let Some((kept,print,_))=kept_picks.filter(|(_,_,d)|adopted.as_ref().is_some_and(|p|p.fingerprint==*d)){
            retry_args=kept;
            warm_print=print;
        }
        // A kept CLI calls the extension's tools with the token it was started with: that token must name this turn's origin.
        if reused && !own_turn && extension_access.is_some() {
            self.server.ext_tokens.set_turn_origin(&self.id,if msg["_extension"].is_string(){"extension"}else{"ws"});
        }
        // When the chat was compacted, while that still invalidates its cache: set at the boundary, cleared by the next
        // top-level API call, which caches the new prefix (TS `compactedAt`).
        let mut compacted_at=None::<i64>;
        let mut warm_window=adopted.as_ref().map_or_else(super::claude_warm::WarmWindow::new,|p|super::claude_warm::WarmWindow::of(p.started(),Some(p.cache_ttl_ms)));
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
                p.claude_live = None;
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
        conn.track_shell(crate::basic::file_changes::shell::ShellCapture::following(self.server.clone(), self.id.clone(), live.clone()));
        {
            let mut p = self.preview.lock().unwrap();
            p.claude_control = Some(conn.controller());
            p.claude_live = Some(live.clone());
        }
        self.catch_up_mode(&live);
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
        if !host_turns && !own_turn{self.emit(json!({"type":"turn_started","turnId":turn,"clientMessageId":client}));}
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
        }
        let mut pending: HashMap<String, PendingClaudeApproval> = HashMap::new();
        let cwd_str = self.cwd.to_string_lossy().into_owned();
        // Who owns the running turn. A message the CLI starts as a turn of its own takes over (TS takes a pushed
        // message's origin when the provider starts it), so an extension's approvals still deny themselves.
        let mut is_extension_turn = turn_origin == crate::assistant::full_mode::TurnOrigin::Extension;
        // An extension turn's wall-clock budget (TS `armBudget`): it runs with the turn and ends with it.
        let mut turn_budget = Self::extension_budget(&msg);
        let smart_project = self.project.clone();
        let smart_chat = super::smart::SmartChat {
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
        // A background task has ended since the CLI was last silent for `OWED_TURN_WAIT`: it may still open a turn to answer
        // it, which it does within 0.1 s of the turn before. Until then it is not put away (ppm/200: the parked CLI was
        // closed as `idle_output` and the answer lost). No turn settles it: the CLI may owe one for each task.
        let mut owed = false;
        // One of the tasks behind `owed` was not the user's, or PPM did not see it start.
        let mut owed_to_others = false;
        // When that silence is over: counted from the turn's end, whatever frames come meanwhile. The CLI's own turn that
        // woke the chat is waited for the same way.
        let mut owed_until = own_turn.then(||tokio::time::Instant::now()+OWED_TURN_WAIT);
        // The `done` of a delivery that ran no turn, held back for as long: the CLI closes the first of two tasks that end
        // together this way and then opens a turn for the second.
        let mut held_done = None::<Value>;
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
        let mut gate_gen: u64 = 0;
        let mut nested_spy = super::history::transcript_path(&self.cwd.to_string_lossy(), &self.id)
            .ok()
            .map(|p| crate::basic::subagent_merge::NestedSubagentSpy::new(p.with_extension("")));
        let mut nested_tick = tokio::time::interval(std::time::Duration::from_secs(1));
        nested_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        if own_turn {
            if let Some((label,block))=self.account_capped(account.as_ref().map(|(id,_)|id.as_str()),fable_turn).await {
                return self.stop_capped_own_turn(conn,&label,&block,nested_spy.as_mut()).await;
            }
        }

        // Whether a top-level thinking block has streamed text and nothing has said yet that it ended.
        let mut thinking_open = false;
        'frames: loop {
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
                        GateComplete::Smart { mut request, outcome, deny_reason } => {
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
                    // A CLI restarted for a retry starts in the mode picked last, the running one's answer or not.
                    let restart_mode=if live.switchable {live.wanted()} else {live.cli()};
                    live.started(&restart_mode);
                    super::live_mode::set_mode_arg(&mut retry_args,&restart_mode);
                    // The SDK host is started with options, not with the command line.
                    let retry_options=host_options.clone().map(|mut options|{
                        if live.switchable {options["permissionMode"]=json!(restart_mode);}
                        options
                    });
                    let mut args:Vec<&str>=retry_args.iter().map(String::as_str).collect();
                    if self.started && super::history::transcript_path(&self.cwd.to_string_lossy(),&self.id).is_ok_and(|p|p.is_file()){
                        if let Some(flag)=args.iter_mut().find(|arg|**arg=="--session-id"){*flag="--resume";}
                    }
                    let _ = gate_cancel.0.send(true);
                    let (next_cancel_tx, next_cancel_rx) = tokio::sync::watch::channel(false);
                    gate_cancel = GateCancelOnDrop(next_cancel_tx);
                    gate_cancel_rx = next_cancel_rx;
                    gate_gen = gate_gen.wrapping_add(1);
                    conn=match &retry_options{
                        Some(options)=>super::claude_spawn::open_turn_host(&self.server,&self.project,&self.id,&ai,restricted,login.token.as_deref(),
                            options,&hooks_init,Some(args.contains(&"--resume"))).await?,
                        None=>Connection::spawn_with_env(cli.as_ref(),&self.cwd,&login,&args,restricted,&claude_env)?,
                    };
                    warm_keep=None;
                    own_print=None;
                    warm_window.respawned();
                    _spawn_guard = Some(self.server.spawn_tracker.track(conn.pid(), "claude", Some(self.id.clone())));
                    let init = conn.initialize_with(hooks_init.clone()).await?;
                    self.preview.lock().unwrap().cli_models = init["models"].clone();
                    super::claude_models::remember(&self.server.home, &init["models"]);
                    conn.track_shell(crate::basic::file_changes::shell::ShellCapture::following(self.server.clone(), self.id.clone(), live.clone()));
                    {
                        let mut p = self.preview.lock().unwrap();
                        p.claude_control = Some(conn.controller());
                        p.claude_live = Some(live.clone());
                        if live.switchable {
                            p.live_mode = Some(restart_mode);
                            p.pending_live_mode = None;
                            // A restart waiting to put a mode in force is this one.
                            if p.restart_why.as_deref() == Some("permission_mode") {
                                p.binding_restart_pending = false;
                                p.restart_why = None;
                            }
                        }
                    }
                    self.catch_up_mode(&live);
                    // Whatever the old CLI was waiting on or about to do went with it.
                    self.held_cards.extend(pending.drain().map(|(id,_)|id));
                    grace=None;background_request=None;interrupted_for_queue=false;image_removed=None;
                    // What the old CLI was running when it went (TS 04e64dcd1, 1f1b0d8a2): PPM's own turn, a turn it opened
                    // by itself for a task notification (no message of PPM's waits for that one: sending PPM's last again
                    // would answer it a second time, hours late, and leave the notification unanswered), or none at all
                    // (a background agent's request refused after the turn had ended), when nothing is pushed.
                    let mut resend=rebuild_push(progressed,ended,notification_turn||self.preview.lock().unwrap().background_followup_active);
                    if !taken.is_empty()||(went_on&&resend==RebuildPush::Prompt){
                        // The old CLI got past the refused turn: its message stands in the chat with the ones taken.
                        resend=RebuildPush::Nudge;
                    }else if resend==RebuildPush::Nothing{
                        // No turn ran, so the first message waiting is the one to run. Left to open its turn when the new CLI
                        // begins it, that CLI's report of an orphaned task, which comes first, was taken for a turn of its own.
                        if let Some(next)=steered.pop_front(){resend=RebuildPush::Prompt;taken.push(next);}
                    }
                    for next in taken{
                        last_client=next.client();
                        let super::steered::Steered{id:next_id,msg:next,frame,..}=next;
                        last_frame=frame;
                        self.take_queued_id(&next_id);
                        self.last_error=None;
                        self.queued_turn_started();
                        self.store_steered_mode(&next,&live).await?;
                        (is_extension_turn, turn_budget) = self.steered_turn_owner(&next);
                        turn_origin = crate::assistant::full_mode::TurnOrigin::of_message(&next);
                        self.preview.lock().unwrap().origin = Some(turn_origin);
                        turn=next_id;active_content=next["content"].as_str().unwrap_or("").to_owned();ended=false;
                        owed_until=None;held_done=None;
                        // Through the host the CLI announces what it is sent, which a nudge does not name.
                        if !host_turns||resend==RebuildPush::Nudge{
                        self.emit(json!({"type":"turn_started","turnId":turn,"clientMessageId":next["clientMessageId"]}));
                        trace_turn_started=Some(json!({"type":"turn_started","turnId":uuid::Uuid::new_v4().to_string(),"clientMessageId":next["clientMessageId"]}));
                        }
                    }
                    // A nudged turn is carried on again, never answered with the message before it, if it is refused too.
                    if resend==RebuildPush::Nudge{progressed=true;}
                    // The new CLI runs a real turn now (the prompt again, or the nudge to carry on), so an empty
                    // task-notification result it writes first is an orphan's, whatever turn the old CLI was in.
                    notification_turn=false;
                    answer_mark=answer.len();
                    // Once an assistant message is in the transcript, sending the prompt again would
                    // start the turn over, so the CLI is asked to carry on instead.
                    if host_turns{super::prompt_turn_binder::forget(&self.id);if resend==RebuildPush::Prompt{super::prompt_turn_binder::register(&self.id,&super::prompt_turn_binder::frame_text(&last_frame),Some(&last_client));}}
                    match resend {
                        RebuildPush::Nudge=>conn.send(&json!({"type":"user","session_id":self.id,"parent_tool_use_id":null,"message":{"role":"user","content":crate::basic::turns::CONTINUE_NUDGE}})).await?,
                        RebuildPush::Prompt=>conn.send(&retry_frame(&last_frame)).await?,
                        RebuildPush::Nothing=>{}
                    }
                    // The messages still waiting in the old CLI died with it: a resumed CLI does not read its queue back. They
                    // wait in the new one, in order, and open their turns when it begins them. Under an id of their own: a
                    // CLI skips a message whose id its transcript already holds, and the old one may have begun it (ppm/56).
                    if !steered.is_empty(){owed_until=None;held_done=None;}
                    for next in &mut steered{
                        next.sent_as=uuid::Uuid::new_v4().to_string();
                        next.frame["uuid"]=json!(next.sent_as);
                        if host_turns{super::prompt_turn_binder::register(&self.id,&super::prompt_turn_binder::frame_text(&next.frame),Some(&next.client()));}
                        conn.send(&next.frame).await?;
                    }
                }
                _=async {match owed_until {Some(at)=>tokio::time::sleep_until(at).await,None=>std::future::pending().await}},if ended && steered.is_empty() && retry_at.is_none()=>{
                    // Nothing more came. A task still running keeps the CLI up, as at any turn's end.
                    owed=false;owed_to_others=false;owed_until=None;
                    if let Some(done)=held_done.take(){self.claude_done(done);}
                    if live_tasks.is_empty(){break 'frames;}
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
                        if let Some(done)=held_done.take(){self.claude_done(done);}
                        // A turn the CLI opened by itself is cut here: it ends as failed, said in the chat and kept in the
                        // trace before the abort (TS 1161b27fc `announceReleasedMidTurn`), rather than simply vanishing.
                        if self.preview.lock().unwrap().background_followup_active {
                            let reason=v["reason"].as_str().unwrap_or("release_idle");
                            let message=released_mid_turn_message(reason);
                            log_warn!("chat","session={} released subprocess ({reason}) mid-turn: the CLI's own turn was running",self.id);
                            self.last_error=Some(message.clone());
                            self.emit(json!({"type":"error","message":message}));
                            self.record_provider_stop(&message,None).await?;
                            let stop=self.state.lock().unwrap()["turnStop"].clone();
                            self.publish_end("error_during_execution",Some(stop));
                        }
                        if conn.through_host(){super::prompt_turn_binder::forget(&self.id);}
                        conn.cancel().await?;
                        {
                            let mut p=self.preview.lock().unwrap();
                            p.running_tasks.clear();
                            p.background_followup_active=false;
                        }
                        if let Some(spy) = nested_spy.as_mut() {
                            for child in spy.stop_all() { self.emit(child); }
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
                            let save_rule = (entry.hook && approved && v["_fromUserSocket"] == true && v["_recordRemember"] == true)
                                .then(|| entry.rule.clone())
                                .flatten();
                            let remember = (v["_recordRemember"] != false
                                && !restricted
                                && !design_now()
                                && turn_origin != crate::assistant::full_mode::TurnOrigin::Internal
                                && entry.tool != "AskUserQuestion")
                                .then(|| {
                                    // Remembered only as a waiver of exactly the limits the card showed,
                                    // else the fixed rules' own (`rememberRequest`).
                                    let hard_limits = if entry.hard_limits.is_empty() {
                                        let mode_now = live.judged();
                                        let smart = super::smart::smart_decision_for(&self.server, &smart_chat.in_mode(&mode_now), &entry.tool, &entry.input);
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
                                if let Some(cmd_str) = crate::memory_guard::heavy_gate::shell_command_from_input(&entry.input)
                                    .filter(|c| crate::memory_guard::heavy_gate::is_heavy_command(c))
                                    .map(str::to_owned)
                                {
                                    let srv = self.server.clone();
                                    let tx = gate_tx.clone();
                                    let cancel = gate_cancel_rx.clone();
                                    let req_gen = gate_gen;
                                    tokio::spawn(async move {
                                        let deny_reason = srv.memory_heavy_gate.check(&srv, &cmd_str, cancel).await;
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
                            if !self.accept(&v, true).await? {continue;}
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
                                .unwrap_or(selected_mode);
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
                            // turn for a mode change instead of running it with the old grant.
                            // Compared with the mode the CLI is in now: a change put in force live lets a message in it join.
                            let chat_mode_now=live.chat();
                            let requested=candidate["permissionMode"].as_str().unwrap_or(&chat_mode_now);
                            // While a turn runs, nothing joins it across owners (TS: behind a running turn that is not the
                            // extension's own, its message waits). Once the turn is over the CLI is idle and the message opens a
                            // turn of its own, unless it asks for other picks than the CLI was started with.
                            let owners_differ = is_extension_turn || candidate["_extension"].is_string();
                            // Other picks than the chat's were let in only with nothing left in this CLI: it goes first.
                            let own_picks = candidate["_picksDiffer"] == true;
                            if requested!=chat_mode_now || capped_cli || (!ended && owners_differ) || (ended && own_picks) {break;}
                            let next=candidate.clone();
                            self.trace_message(&next);
                            let steer_ctx = self.prepare_shared_context(&next, design, ext_bound).await;
                            let mut content = json!(super::shared_context::with_shared_context(
                                next["content"].as_str().unwrap_or(""),
                                steer_ctx.as_deref(),
                            ));
                            content = claude_user_content(content, &next["images"]);
                            let frame=json!({"type":"user","uuid":steer_id,"session_id":self.id,"parent_tool_use_id":null,"message":{"role":"user","content":content},"priority":"next"});
                            let pushed=super::steered::Steered{sent_as:steer_id.clone(),id:steer_id,msg:next,frame};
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
                        if let Some(sent_as)=sent_as.filter(|_|retry_at.is_none()) {
                            let request_id=uuid::Uuid::new_v4().to_string();
                            conn.send(&json!({"type":"control_request","request_id":request_id,"request":{"subtype":"cancel_async_message","message_uuid":sent_as}})).await?;
                            take_backs.insert(request_id,(id,v));
                        } else {
                            steered.retain(|s|s.id!=id);
                            self.take_back_held(&v);
                        }
                    },_=>{}
                }},
                frame=conn.receive(),if retry_at.is_none()=>{let f=match frame{
                    Ok(f)=>f,
                    // PPM ended the SDK host itself while the answered turn only waited on its background work: nothing
                    // failed and nothing was being said, so the turn ends here without a red line. Nor did anything fail when
                    // the CLI goes by itself while PPM only waits to see whether it owes one more turn.
                    Err(_) if (ended && owed_until.is_some() && steered.is_empty() && live_tasks.is_empty())
                        || ends_without_error(conn.ended_on_purpose() || test_host_ends(&self.cwd),ended,self.preview.lock().unwrap().background_followup_active)=>{
                        if let Some(done)=held_done.take(){self.claude_done(done);}
                        {
                            let mut p=self.preview.lock().unwrap();
                            p.warm=false;
                            p.teardown_reason=Some(if conn.ended_on_purpose(){"host_ended"}else{"stream_ended"}.into());
                            p.trace_run_ended=true;
                            p.running_tasks.clear();
                            p.background_followup_active=false;
                        }
                        if let Some(spy) = nested_spy.as_mut() {
                            for child in spy.stop_all() { self.emit(child); }
                        }
                        return Ok(());
                    }
                    Err(e)=>return Err(e),
                };
                    if !matches!(f["type"].as_str(),Some("control_request"|"control_response")){self.trace.lock().unwrap().heard();}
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
                    let unaccounted_wait=account.is_none() && f["type"]=="assistant"
                        && matches!(crate::accounts::retry::classify(&f),Some(crate::accounts::retry::Failure::Transient|crate::accounts::retry::Failure::Overloaded));
                    if let Some(id)=account.clone().map(|(id,_)|id).or_else(||unaccounted_wait.then(String::new)){
                        {
                            use crate::accounts::retry::{self,Failure};
                            // Another account takes the turn at once: the same message is sent again on it.
                            macro_rules! switch_to {($exclude:expr,$reason:expr)=>{
                                if let Some((next,token,event))=retry::switch(self.server.clone(),self.id.clone(),$exclude,id.clone(),$reason,fable_turn).await.map_err(|e|io::Error::other(e.1))?{
                                    login.token=Some(token.clone());account=Some((next,token));
                                    self.emit(event);retry_at=Some(tokio::time::Instant::now());true
                                }else{false}
                            }}
                            if let Some(failure)=retry::classify(&f){ 'rejection: {
                                let message=match failure{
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
                                        retry::park(self.server.clone(),id.clone(),at).await.map_err(|e|io::Error::other(e.1))?;
                                        if !usage_limited.contains(&id){usage_limited.push(id.clone());}
                                        if switch_to!(usage_limited.clone(),"Usage limit reached — switching account"){continue 'frames;}
                                        format!("All accounts have hit their usage limit. Resets {text}. Add another account in Settings → Accounts or wait for the reset.")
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
                                let reply=self.remove_queued(queued);
                                self.reply_take_back(&cmd,reply);
                            }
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
                                self.store_steered_mode(&msg,&live).await?;
                                (is_extension_turn, turn_budget) = self.steered_turn_owner(&msg);
                                turn_origin = crate::assistant::full_mode::TurnOrigin::of_message(&msg);
                                self.preview.lock().unwrap().origin = Some(turn_origin);
                                turn=id; active_content=msg["content"].as_str().unwrap_or("").to_owned();ended=false;notification_turn=false;image_removed=None;
                                owed_until=None;held_done=None;
                                if !host_turns{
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
                            // The command, as the bar shows it, for the line its manager may read.
                            task_id.filter(|t| changed && !p.running_tasks.contains(*t)).map(|t| {
                                let command = p.shells.get(t).map(|s| s.command.split_whitespace().collect::<Vec<_>>().join(" ")).unwrap_or_default();
                                (t.to_owned(), command)
                            })
                        };
                        // Its notification goes to the CLI, which should open a turn to answer it: a turn that never comes is
                        // told to the chat's manager (`tasks::child_check::chat_alerts`).
                        if let Some((t, command)) = task_ended {
                            self.announce_background_end(&t, &command, status.unwrap_or("undefined"));
                        }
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
                            }
                            send_shells(&self.preview,&self.events,&self.id);
                        }
                        if subtype == "task_notification" && terminal {
                            if let Some(access)=&design_access{access.schedule_snapshot(&self.server,&self.cwd);}
                            if let Some(uid)=f["tool_use_id"].as_str().filter(|s|!s.is_empty()){
                                if let Some(spy)=nested_spy.as_mut(){
                                    for child in spy.stop_card(uid){self.emit(child);}
                                }
                                self.emit(json!({"type":"subagent_status","toolUseId":uid,"status":status}));
                            }
                            if ended {
                                // The CLI is about to answer this notification in a turn of its own, on the account it was
                                // started with. That turn cannot move to another account, so on an account now at its
                                // usage cap it is stopped before it spends, as the chat's release does (`release_idle`).
                                if let Some((label,block))=self.account_capped(account.as_ref().map(|(id,_)|id.as_str()),fable_turn).await {
                                    self.stop_capped_own_turn(conn,&label,&block,nested_spy.as_mut()).await?;
                                    return Ok(());
                                }
                                if owed_to_others {self.turn_without_user(&mut turn_origin);}
                                (turn,before_own_turn)=self.open_cli_turn(); ended=false; notification_turn=true; owed_until=None; held_done=None;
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
                        compacted_at=Some(jiff::Timestamp::now().as_millisecond());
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
                            (turn,before_own_turn)=self.open_cli_turn(); ended=false; notification_turn=true; owed_until=None; held_done=None;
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
                            // No notice here: a server needing a sign-in is the bar's to show until a call to it is refused
                            // (`note_mcp_call`). Signing in never waits on the user.
                            let mut connected:Vec<String>=Vec::new();
                            for name in servers.iter().filter(|e|e["status"]=="connected").filter_map(|e|e["name"].as_str()).filter(|n|!n.is_empty()){
                                if !connected.iter().any(|c|c==name){connected.push(name.to_owned());}
                            }
                            self.preview.lock().unwrap().mcp_connected=connected;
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
                        if f["request"]["subtype"]=="hook_callback" && f["request"]["callback_id"]==crate::claude_host::PROMPT_TURN_HOOK {
                            // TS `userPromptSubmitHook`: the CLI is starting a turn for a prompt; its `prompt_id` is the turn's id.
                            if let Some((turn_id,client_id))=super::prompt_turn_binder::bind(&self.id,&f["request"]["input"]["prompt_id"],&f["request"]["input"]["prompt"]){
                                let mut started=json!({"type":"turn_started","turnId":turn_id});
                                if let Some(client)=&client_id{started["clientMessageId"]=json!(client);}
                                // TS `waitForTurnBinding` resolves here.
                                if let Some(client)=client_id.as_deref(){super::turn_bindings::bound(client);}
                                self.trace.lock().unwrap().observe(&started);
                                if client_id.is_some() {self.emit(started);} else {self.open_turn_without_message(started);}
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
                        if f["request"]["subtype"]=="hook_callback" && f["request"]["callback_id"]=="heavy-gate" {
                            // Bypass's gate; in any other mode the permission hook gates the call once it has allowed it.
                            if live.for_call(f["request"]["input"]["tool_use_id"].as_str()) != super::live_mode::BYPASS {
                                conn.send(&json!({"type":"control_response","response":{"subtype":"success","request_id":id,"response":{}}})).await?;
                                continue;
                            }
                            let tool = &f["request"]["input"];
                            let tool_name = tool["tool_name"].as_str().unwrap_or("");
                            if crate::memory_guard::heavy_gate::is_shell_tool(tool_name) {
                                if let Some(cmd_str) = crate::memory_guard::heavy_gate::shell_command_from_input(&tool["tool_input"])
                                    .filter(|c| crate::memory_guard::heavy_gate::is_heavy_command(c))
                                    .map(str::to_owned)
                                {
                                    let srv = self.server.clone();
                                    let tx = gate_tx.clone();
                                    let cancel = gate_cancel_rx.clone();
                                    let req_gen = gate_gen;
                                    let req_id = id.to_owned();
                                    tokio::spawn(async move {
                                        let deny_reason = srv.memory_heavy_gate.check(&srv, &cmd_str, cancel).await;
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
                            let design_allowed = !design_now()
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
                                self.refuse_unattended_card(tool_name);
                                let message = if tool_name == "AskUserQuestion" { "User skipped the question" } else { "Denied by user" };
                                conn.send(&json!({"type":"control_response","response":{"subtype":"success","request_id":id,"response":{"behavior":"deny","message":message}}})).await?;
                                continue;
                            }
                            let internal = turn_origin == crate::assistant::full_mode::TurnOrigin::Internal;
                            if !restricted && !design_now() && !internal && tool_name != "AskUserQuestion" {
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
                            let remember = if !restricted && !design_now() && !internal && tool_name != "AskUserQuestion" {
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
                                rule: None,
                                hard_limits: Vec::new(),
                                limit_hook: false,
                            });
                            // A provider's own card carries no `origin` (TS strips it); only PPM's own cards say "ppm".
                            let mut ev = json!({"type":"approval_request","requestId":id,"tool":f["request"]["tool_name"],"input":f["request"]["input"]});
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
                            let call_mode = live.for_call(tool["tool_use_id"].as_str());
                            let call_bypass = call_mode == super::live_mode::BYPASS;
                            let design_call = design_in(&call_mode);
                            // A chat working for an Overnight night (ppm/162): its fence comes before everything,
                            // Bypass included, because nobody is awake to answer a card.
                            if !limit_hook {
                                if let Some(reason) = crate::overnight::hook::check_claude(&self.server, &self.id, tool_name, &tool["tool_input"], tool["cwd"].as_str()).await {
                                    conn.send(&json!({"type":"control_response","response":{"subtype":"success","request_id":id,"response":{"hookSpecificOutput":{"hookEventName":"PreToolUse","permissionDecision":"deny","permissionDecisionReason":reason}}}})).await?;
                                    continue;
                                }
                            }
                            let mut limit_hits = None;
                            if limit_hook {
                                if tool_name.is_empty() || tool_name == "AskUserQuestion" || !call_bypass || !super::smart::limits_in_bypass(&self.server, design) {
                                    conn.send(&json!({"type":"control_response","response":{"subtype":"success","request_id":id,"response":{}}})).await?;
                                    continue;
                                }
                                let hits = super::smart::fixed_hard_limits(&self.server, tool_name, &tool["tool_input"], &cwd_str, tool["cwd"].as_str());
                                if hits.is_empty() {
                                    conn.send(&json!({"type":"control_response","response":{"subtype":"success","request_id":id,"response":{}}})).await?;
                                    continue;
                                }
                                limit_hits = Some(hits);
                            } else if call_bypass || tool_name == "AskUserQuestion" {
                                conn.send(&json!({"type":"control_response","response":{"subtype":"success","request_id":id,"response":{}}})).await?;
                                continue;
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
                                            if let Some(cmd_str) = crate::memory_guard::heavy_gate::shell_command_from_input(&tool["tool_input"])
                                                .filter(|c| crate::memory_guard::heavy_gate::is_heavy_command(c))
                                                .map(str::to_owned)
                                            {
                                                let srv = self.server.clone();
                                                let tx = gate_tx.clone();
                                                let cancel = gate_cancel_rx.clone();
                                                let req_gen = gate_gen;
                                                let req_id = id.to_owned();
                                                tokio::spawn(async move {
                                                    let deny_reason = srv.memory_heavy_gate.check(&srv, &cmd_str, cancel).await;
                                                    let _ = tx.send((req_gen, GateComplete::AutoAllow { id: req_id, deny_reason, auto_approved: None }));
                                                });
                                                continue;
                                            }
                                        }
                                        conn.send(&json!({"type":"control_response","response":{"subtype":"success","request_id":id,"response":{"hookSpecificOutput":{"hookEventName":"PreToolUse","permissionDecision":"allow"}}}})).await?;
                                        continue;
                                    }
                                }
                            } else if design_call && !limit_hook {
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
                            } else if restricted || design_call {
                                Vec::new()
                            } else {
                                super::smart::fixed_hard_limits(&self.server, tool_name, &tool["tool_input"], &cwd_str, tool["cwd"].as_str())
                            };
                            if !restricted && !design_call && fixed_limits.is_empty() && super::allowed_tools::is_read_only_tool(tool_name) {
                                // Read-only tools: always allow, unless what they read is a hard limit (a credential file).
                                conn.send(&json!({"type":"control_response","response":{"subtype":"success","request_id":id,"response":{}}})).await?;
                                continue;
                            }
                            // A turn TS runs outside the chat socket gets none of what the socket adds: no saved or
                            // remembered rule, no Smart answer, no waiver. Its card waits, as TS's does.
                            let internal = turn_origin == crate::assistant::full_mode::TurnOrigin::Internal;
                            let ruled = !restricted && !design_call && !internal && fixed_limits.is_empty();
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
                                    if let Some(cmd_str) = crate::memory_guard::heavy_gate::shell_command_from_input(&tool["tool_input"])
                                        .filter(|c| crate::memory_guard::heavy_gate::is_heavy_command(c))
                                        .map(str::to_owned)
                                    {
                                        let srv = self.server.clone();
                                        let tx = gate_tx.clone();
                                        let cancel = gate_cancel_rx.clone();
                                        let req_gen = gate_gen;
                                        let req_id = id.to_owned();
                                        tokio::spawn(async move {
                                            let deny_reason = srv.memory_heavy_gate.check(&srv, &cmd_str, cancel).await;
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
                                crate::memory_guard::heavy_gate::shell_command_from_input(&tool["tool_input"])
                                    .filter(|c| crate::memory_guard::heavy_gate::is_heavy_command(c))
                                    .map(str::to_owned)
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
                                self.refuse_unattended_card(tool_name);
                                conn.send(&json!({"type":"control_response","response":{"subtype":"success","request_id":id,"response":{"hookSpecificOutput":{"hookEventName":"PreToolUse","permissionDecision":"deny","permissionDecisionReason":"User denied tool execution"}}}})).await?;
                                continue;
                            }
                            // PPM's approval pipeline (`ws/chat.ts`). Smart approvals first: what the fixed
                            // rules and the chat's mode say before any card. An extension's turn nobody
                            // watches gets no Smart answer either: its card is declined at once.
                            let smart = super::smart::smart_decision_for(&self.server, &smart_chat.in_mode(&call_mode), tool_name, &tool["tool_input"]);
                            let acting = !internal && !(is_extension_turn && self.events.receiver_count() == 0);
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
                                            let deny_reason = srv.memory_heavy_gate.check(&srv, &cmd_str, cancel).await;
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
                            let remembering = !restricted && !design_call && !internal && tool_name != "AskUserQuestion";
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
                                            let deny_reason = srv.memory_heavy_gate.check(&srv, &cmd_str, cancel).await;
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
                                tokio::spawn(async move {
                                    let srv = job.server.clone();
                                    let outcome = super::smart::shell_check_then_answer(job).await;
                                    let deny_reason = match (&outcome.answer, heavy) {
                                        (super::smart::SmartAnswer::Card { .. }, _) | (_, None) => None,
                                        (_, Some(cmd_str)) => srv.memory_heavy_gate.check(&srv, &cmd_str, cancel).await,
                                    };
                                    let _ = tx.send((req_gen, GateComplete::Smart { request, outcome, deny_reason }));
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
                        if kind=="assistant" && parent_id.is_none(){
                            warm_window.saw(&f);self.preview.lock().unwrap().context.saw_call(&f);
                            // A call that carried an input side ran against the post-compaction prefix and cached it.
                            if super::context_meter::context_tokens(&f["message"]["usage"]).is_some(){compacted_at=None;}
                        }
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
                    // from the parked CLI otherwise (`next_idle_command`). Handed to the suggestions, never a turn.
                    Some("prompt_suggestion")=>{
                        let sid=self.preview.lock().unwrap().canonical.clone().unwrap_or_else(||self.id.clone());
                        hand_prompt_suggestion(&sid,&f);
                    }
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
                        answer_mark=0;
                        if let Some(hint)=image_removed.take().filter(|_|f["subtype"]=="success" && !turn_ended_in_error){
                            self.last_error=Some(hint.clone());self.emit(json!({"type":"error","message":hint}));
                            turn_ended_in_error=true;
                        }
                        // One that failed says so now, and one with a message behind it is that message's turn from here.
                        let hold_done=empty_delivery && steered.is_empty() && f["subtype"]=="success" && f["is_error"]!=true && !turn_ended_in_error;
                        owed_until=None;held_done=None;
                        notification_turn=false;
                        grace=None;background_request=None;progressed=false;
                        if let Some((error,stop))=before_own_turn.take() {
                            if empty_delivery {self.last_error=self.last_error.take().or(error);}
                            else {self.forget_stop(stop);}
                        }
                        let ended_in_error=std::mem::take(&mut turn_ended_in_error);
                        let queue_interrupt=std::mem::take(&mut interrupted_for_queue) && f["subtype"]=="error_during_execution";
                        // A turn the account served resets its refusal count, as the reference's onSuccess does.
                        if f["subtype"]=="success" {if let Some((id,_))=&account{self.server.account_retries.reset(id);}}

                        let id=self.id.clone();let user=std::mem::take(&mut active_content);
                        let recorded_turn=turn.clone();let answer=std::mem::take(&mut answer);let tools=std::mem::take(&mut tools);
                        api::db(self.server.clone(),move|db|{super::recovery::record(db,&id,&recorded_turn,&user,&answer,&tools)?;Ok(())}).await.map_err(|e|io::Error::other(e.1))?;
                        self.server.usage.add_cost(f["total_cost_usd"].as_f64());
                        let turn_usage = {
                            // The turn's token split, kept for the session's usage list and attached to `done`.
                            let (id, result, turn_cold) = (self.id.clone(), f.clone(), cold_reason.take());
                            // `lastContextTokens`, `lastCacheTtlMs` and `compactedAt` of TS's query, which `done` carries.
                            let extra = crate::basic::turn_usage::Extra {
                                context_tokens: self.preview.lock().unwrap().context.tokens(),
                                cache_ttl_ms: warm_window.reported(),
                                compacted_at,
                            };
                            api::db(self.server.clone(), move |db| {
                                Ok(crate::basic::turn_usage::record(db, &id, &result, turn_cold.as_deref(), extra)?)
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
                        if hold_done {held_done=Some(done);owed=true;} else {
                            // Before the chat shows idle: a mode picked right then goes to the CLI that is kept (ppm/190).
                            self.preview.lock().unwrap().warm=true;
                            self.claude_done(done);
                            #[cfg(test)]
                            self.test_hold_after_idle().await;
                        }
                        cli_turn_done=true;
                        turn_budget=None;
                        drop(first_slot.take());
                        if let Some(begun)=steered.pop_front(){
                            last_client=begun.client();
                            let super::steered::Steered{id:next_id,msg:next,frame,..}=begun;
                            last_frame=frame;
                            self.take_queued_id(&next_id);
                            self.last_error=None;
                            self.queued_turn_started();
                            self.store_steered_mode(&next,&live).await?;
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
                            self.emit(json!({"type":"turn_started","turnId":turn,"clientMessageId":next["clientMessageId"]}));
                            self.trace.lock().unwrap().observe(&json!({"type":"turn_started","turnId":uuid::Uuid::new_v4().to_string(),"clientMessageId":next["clientMessageId"]}));
                            }
                            continue;
                        }
                        ended=true;
                        {
                            let mut p = self.preview.lock().unwrap();
                            // One shown idle above keeps what was decided since: a restart may have marked it cold.
                            if held_done.is_some() {p.warm = true;}
                            p.background_followup_active = false;
                        }
                        if !live_tasks.is_empty() && held_done.is_none() {send_queued=self.queue_ready();continue;}
                        if owed {
                            owed_until=Some(tokio::time::Instant::now()+OWED_TURN_WAIT);
                            send_queued=self.queue_ready();
                            continue;
                        }
                        break 'frames;},
                    _=>{}
                }}
            }
        }
        // The CLI is done: its last turn ended and it owes none.
        if let Some(spy) = nested_spy.as_mut() {
            for child in spy.stop_all() { self.emit(child); }
        }
        self.server.chats.restart_if_idle(&self.server, &self.project, &self.id);
        if self.preview.lock().unwrap().warm {
            // Kept for the next turn, with everything it was started with.
            let keep=warm_keep.take().unwrap_or_else(||{
                let mut keep=super::claude_warm::Keep::new();
                keep.hold(extension_access);keep.hold(spec_access);keep.hold(db_access);keep.hold(design_access);
                keep.hold(tab_access);keep.hold(assistant_access);keep.hold(_spawn_guard.take());
                keep
            });
            let ttl=warm_window.ttl(provider,login.token.as_deref());
            // Kept in the mode it is in now, which a live change may have moved.
            let mut retry_args=retry_args;
            super::live_mode::set_mode_arg(&mut retry_args,&live.cli());
            let (print,args)=own_print.unwrap_or_else(||(warm_print.digest(login.token.as_deref()),retry_args));
            let mut parked=super::claude_warm::Parked::new(conn,keep,print,args,warm_window.started,ttl);
            parked.live=Some(live.clone());
            parked.account=account;
            parked.origin=Some(turn_origin);
            self.park_warm_claude(parked);
            return Ok(());
        }
        let _=conn.finish().await;
        Ok(())
    }
}
/// What the chat is told when PPM ends a Claude CLI while a turn it opened by itself still ran (TS 1161b27fc).
fn released_mid_turn_message(reason:&str)->String{
    format!("PPM stopped this chat's Claude process ({reason}) while a turn was still running, so that turn did not finish.\nSend a message to continue.")
}

/// What a CLI rebuilt mid-session (a refused token, a switched account) is sent for the turn it was running.
#[derive(Clone,Copy,Debug,PartialEq,Eq)]
enum RebuildPush{
    /// PPM's message again: its turn had written nothing yet.
    Prompt,
    /// The continuation nudge: the turn had output, or the CLI had opened it by itself.
    Nudge,
    /// No turn was running, so none is opened.
    Nothing,
}

fn rebuild_push(progressed:bool,ended:bool,cli_opened_turn:bool)->RebuildPush{
    if cli_opened_turn||progressed{RebuildPush::Nudge}
    else if ended{RebuildPush::Nothing}
    else{RebuildPush::Prompt}
}

/// How long a Claude CLI whose background work ended is read on after a turn's end before it is put away. Every turn seen
/// on the live PPM came within 0.1 s (29 of them, 2026-12-09 to 12-17).
const OWED_TURN_WAIT: std::time::Duration = std::time::Duration::from_secs(2);

/// The end of a CLI's output is no error when PPM ended its SDK host on purpose and the turn had been answered: only
/// background work, or the CLI's own follow-up turn that has not written yet, was left to read.
fn ends_without_error(host_ended_on_purpose:bool,answered:bool,background_followup_active:bool)->bool{
    host_ended_on_purpose&&(answered||background_followup_active)
}

#[cfg(test)]
#[test]
fn a_rebuilt_cli_resumes_the_turn_it_was_running_and_opens_none_otherwise() {
    // PPM's own turn with nothing written yet: its message again.
    assert_eq!(rebuild_push(false,false,false),RebuildPush::Prompt);
    // PPM's own turn with output: carry on.
    assert_eq!(rebuild_push(true,false,false),RebuildPush::Nudge);
    // A turn the CLI opened for a task notification (TS 04e64dcd1): never PPM's earlier, answered message.
    assert_eq!(rebuild_push(false,false,true),RebuildPush::Nudge);
    // No turn running, a background agent's request refused after the end (TS 1f1b0d8a2): nothing is opened.
    assert_eq!(rebuild_push(false,true,false),RebuildPush::Nothing);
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
        mode_continue: None,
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
        // A turn stopped for a new mode goes on in it, unless a message queued meanwhile already does (`continueAfterModeChange`).
        let mode_continue=turn.mode_continue.take().filter(|_|queued.is_none());
        if let Some(c)=&mode_continue {
            // PPM's message, drawn on every device as it goes in (`echoOnHandOff`), as a provider's own continue is.
            turn.open_turn_without_message(json!({"type":"user_message","content":c["content"]}));
        }
        let mut accepted=queued.is_some();
        let msg=match queued.or(mode_continue) {Some(msg)=>msg,None=>match turn.next_idle_command(&mut rx).await {Some(msg)=>msg,None=>break}};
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
        // A new mode with no turn running: the next turn starts in it (the stored mode), a Codex chat's on an app-server
        // of its own.
        if msg["type"]=="live_mode" {turn.reply_take_back(&msg,json!({"took":"next_turn"}));continue;}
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
            let own_turn=turn.claude_warm.as_ref().filter(|p|p.own_turn).map(own_turn_origin);
            turn.turn_begins(&msg,&delivery,own_turn);
            // Every turn runs on the chat's picks (TS `entry.model`, `getSessionEffort`), whoever sent the message.
            let mut msg=msg;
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
            if own_turn.is_none() {turn.server.collab_waits.turn_ended(&turn.id,&delivery);}
            turn.server.assistant_approvals.withdraw_session(&turn.id,crate::assistant::approval_broker::TURN_ENDED);
            turn.server.full_mode.turn_ended(&turn.id);
            if let Some(canonical) = turn.preview.lock().unwrap().canonical.clone() {
                turn.server.full_mode.turn_ended(&canonical);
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
                turn.last_error=Some(e.to_string());
                turn.emit(json!({"type":"error","message":e.to_string()}));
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
            // A Send now that carried several queued messages: each is part of this turn.
            for id in msg["_mergedClientIds"].as_array().into_iter().flatten().filter_map(Value::as_str) {
                if !preview.turn_client_ids.iter().any(|c| c == id) { preview.turn_client_ids.push(id.to_owned()); }
            }
            preview.reset_answer();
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
            {
                let mut p = self.preview.lock().unwrap();
                p.claude_control = None;
                p.claude_live = None;
            }
            parked.close(&self.id, why);
            end_live_tasks(&self.preview, &self.events, &self.id);
        }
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
                    Idle::Gone(why) => self.release_warm_claude(why, false),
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
                        let sid = self.preview.lock().unwrap().canonical.clone().unwrap_or_else(|| self.id.clone());
                        hand_prompt_suggestion(&sid, &frame);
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
        if let Err(e)=crate::codex::permission(msg.get("permissionMode"),mode.as_deref(),is_assistant,false) {self.emit(json!({"type":"error","message":e.1}));return Ok(());}
        let mode=self.take_mode(&msg,mode.as_deref()).await?;
        let active_mode=mode.as_str();
        // A Design chat's cards stay per call, as on Claude: no remembered rule answers, offers or records.
        let design_policy = design && active_mode == "acceptEdits";
        // Bypass brings its commands to PPM for the hard limits only while the switch is on when the thread starts.
        let codex_limits_in_bypass = super::smart::limits_in_bypass(&self.server, design);
        let mut params=match crate::codex::permission(None,Some(active_mode),is_assistant,codex_limits_in_bypass){
            Ok(v)=>v, Err(e)=>{self.emit(json!({"type":"error","message":e.1}));return Ok(());}
        };
        // Codex offers its blocking `request_user_input` only in Plan mode unless the thread turns this on; PPM never
        // starts Plan mode, so without it a chat could not ask the user with a card (`buildThreadParams`).
        params["config"][super::codex_user_input::DEFAULT_MODE_FLAG]=json!(true);
        let client=msg["clientMessageId"].as_str().unwrap_or("");
        if !accepted && !self.accept(&msg, false).await? {return Ok(());}
        self.state.lock().unwrap()["turnStop"]=Value::Null;
        self.trace_message(&msg);
        let initial_ctx = self.prepare_shared_context(&msg, design, extension).await;
        let initial_input = codex_turn_input(&msg, initial_ctx.as_deref());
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
        let codex_env = self.server.chat_child_env(&self.project);
        #[cfg(test)]
        let fake_cli=test_cli_for(&self.cwd);
        #[cfg(not(test))]
        let fake_cli:Option<std::ffi::OsString>=None;
        let mut rpc=match &fake_cli {
            Some(cli)=>crate::codex::Client::open_with_cli_env(cli,&self.cwd,home.as_deref().map(std::path::Path::new),spec_access.as_ref(),db_access.as_ref(),design_access.as_ref(),assistant_access.as_ref(),tab_access.as_ref(),&codex_env).await?,
            None=>crate::codex::Client::open_scoped_with_env(&self.cwd,home.as_deref().map(std::path::Path::new),spec_access.as_ref(),db_access.as_ref(),design_access.as_ref(),assistant_access.as_ref(),tab_access.as_ref(),&codex_env).await?,
        };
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
            /// The tool call codex is waiting to have approved: it has not started (`live_mode::at_safe_point`).
            item: Option<String>,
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
        let mut smart_waiting: HashMap<String, (Value, super::codex_mcp_approval::CodexApprovalAnswer, Option<String>)> = HashMap::new();
        let mut turn_tool_uses = super::smart::TurnToolUses::default();
        let mut auto_approved_items = std::collections::HashSet::<String>::new();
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
        // A new permission mode waiting for the running turn to reach a safe point, and whether the turn was interrupted
        // for it (`modeStop`); the root turn's tool calls that started and have not finished (`runningTools`).
        let mut mode_stop=None::<(String,bool)>;
        let mut running_tools=std::collections::HashSet::<String>::new();
        /// The tool call an approval request is about, when codex names it (`approvalItem`).
        fn approval_item(params:&Value)->Option<String>{params["itemId"].as_str().filter(|s|!s.is_empty()).map(str::to_owned)}
        // `stopAtSafePoint`: once no tool call runs, the turn is interrupted for the new mode. A call still waiting for its
        // card has not started: it is declined with the turn, its card taken away, and the chat asks again in the new mode.
        macro_rules! stop_at_safe_point {() => {
            if let Some((stop_mode,false))=mode_stop.clone() {
                let waiting:std::collections::HashSet<String>=pending.values().filter_map(|a|a.item.clone())
                    .chain(smart_waiting.values().filter_map(|w|w.2.clone())).collect();
                if !stopped && !turn.is_empty() && super::live_mode::at_safe_point(running_tools.iter(),&waiting) {
                    mode_stop=Some((stop_mode.clone(),true));
                    log_info!("chat", "session={} safe point reached: stopping the turn for mode {stop_mode}",self.id);
                    for (_, (rpc_id, answer, _)) in smart_waiting.drain() {
                        rpc.send(&json!({"id":rpc_id,"result":answer.result(false)})).await?;
                    }
                    let declines = pending.drain().map(|(id, entry)| {
                        (id, json!({"id":entry.rpc_id,"result":entry.answer.result(false)}))
                    }).collect::<Vec<_>>();
                    decline_owned(declines, |frame| rpc.send_owned(&frame), Some(&self.trace), &self.live_card(), "mode_changed", OnFailure::Stop).await?;
                    rpc.call("turn/interrupt",json!({"threadId":canonical,"turnId":turn})).await?;
                }
            }
        }}
        loop {
            if let Some((p,from_start))=refusal.take(){
                if let Some((id,_))=account.clone() {
                    let refused=crate::accounts::retry::codex_rejection(&self.server,&id,&p).await.map_err(|e|io::Error::other(e.1))?;
                    // The refused account is replaced: a new app-server on another account resumes
                    // the thread and is sent the same turn. The old one's remaining events are dropped.
                    if let Some(reason)=crate::accounts::retry::codex_refusal(&p) {
                        if let Some((next,dir,event))=crate::accounts::retry::codex_switch(self.server.clone(),canonical.clone(),id.clone(),reason).await.map_err(|e|io::Error::other(e.1))? {
                            self.emit(event);
                            let (server,path,cwd,thread)=(self.server.clone(),std::path::PathBuf::from(&dir),self.cwd.clone(),canonical.clone());
                            tokio::task::spawn_blocking(move||super::rollout::localize(&server,&path,&cwd,&thread)).await.map_err(io::Error::other)??;
                            rpc.close().await;
                            rpc=match &fake_cli {
                                Some(cli)=>crate::codex::Client::open_with_cli_env(cli,&self.cwd,Some(std::path::Path::new(&dir)),spec_access.as_ref(),db_access.as_ref(),design_access.as_ref(),assistant_access.as_ref(),tab_access.as_ref(),&codex_env).await?,
                                None=>crate::codex::Client::open_scoped_with_env(&self.cwd,Some(std::path::Path::new(&dir)),spec_access.as_ref(),db_access.as_ref(),design_access.as_ref(),assistant_access.as_ref(),tab_access.as_ref(),&codex_env).await?,
                            };
                            // The new app-server loads the new account's config: its MCP servers are read again.
                            if !is_assistant {
                                if let Err(refused)=super::codex_mcp_approval::plan_prompts(&mut rpc,&self.cwd,&mut params).await {
                                    rpc.close().await;
                                    return Err(io::Error::other(refused.refusal()));
                                }
                            }
                            account=Some((next,dir));
                            pending.clear();steer_calls.clear();name_calls.clear();smart_waiting.clear();turn_error=None;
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
            tokio::select!{
                command=rx.recv(false)=>{let Some(cmd)=command else{break;};match cmd["type"].as_str(){
                    Some("cancel")=>{
                        self.trace.lock().unwrap().server(json!({"type":"turn_aborted","reason":"ws_cancel"}));
                        self.pause_queue();
                        self.server.vault.broker.cancel_session(&self.id, "The call was cancelled before the user answered.");
                        let by = cmd["_cancelBy"].as_str().unwrap_or_else(|| if cmd["_fromUserSocket"] == true { "ws" } else { "user" });
                        self.cancel_origin=Some(by.to_owned());
                        {let mut state=self.state.lock().unwrap();self.cards.lock().unwrap().clear_all(&mut state,&self.events,"cancelled",true);}
                        pending.clear();
                        smart_waiting.clear();
                        stopped=true;
                        // A stop already sent for a mode change ends the turn: a second one could only come back as an error.
                        if !mode_stop.as_ref().is_some_and(|(_,sent)|*sent) {
                            rpc.call("turn/interrupt",json!({"threadId":canonical,"turnId":turn})).await?;
                        }
                    }
                    Some("message"|"queue_send_now")=>{
                        use crate::assistant::full_mode::MessagePriority;
                        if cmd["type"]=="queue_send_now"{self.resume_queue();}
                        let explicit_now = cmd["type"] == "message" && cmd["priority"] == "now";
                        let prio = if cmd["type"] == "message" { MessagePriority::of_message(&cmd) } else { Some(MessagePriority::Now) };
                        if cmd["type"]=="message" {
                            if let Err(error) = crate::codex::permission(cmd.get("permissionMode"), Some(active_mode), is_assistant, false) {
                                self.emit(json!({"type":"error","message":error.1}));
                                continue;
                            }
                            if !self.accept(&cmd, true).await? { continue; }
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
                            // A message in the mode a stop already waits for opens the turn after it (`continueInNewMode`).
                            if next["permissionMode"].as_str().is_some_and(|m|m!=active_mode && mode_stop.as_ref().is_some_and(|(stop,_)|stop==m)) { break; }
                            if next["_extension"].is_string() || msg["_extension"].is_string() || next["permissionMode"].as_str().is_some_and(|m|m!=active_mode){
                                rpc.call("turn/interrupt",json!({"threadId":canonical,"turnId":turn})).await?;
                                break;
                            }
                            let next=self.take_queued().expect("queue front exists");
                            self.preview.lock().unwrap().origin=Some(crate::assistant::full_mode::TurnOrigin::of_message(&next));
                            self.trace_message(&next);
                            let steer_ctx = self.prepare_shared_context(&next, design, extension).await;
                            let steer_input = codex_turn_input(&next, steer_ctx.as_deref());
                            let call=rpc.call("turn/steer",json!({"threadId":canonical,"expectedTurnId":turn,"input":steer_input.clone()})).await?;
                            steer_calls.insert(call,(next,steer_input,false));
                        }}
                    // Codex is never given a queued entry before it is steered or the turn ends (TS: not native).
                    Some("queue_take_back")=>self.take_back_held(&cmd),
                    // `setLivePermissionMode` mid-turn: a turn's policy is fixed when it starts, so the turn stops at its
                    // first safe point and the chat goes on in the new mode. The latest change wins; one back to the
                    // running turn's own mode before the stop cancels it.
                    Some("live_mode")=>{
                        let new_mode=cmd["mode"].as_str().unwrap_or("").to_owned();
                        let reply=if is_assistant {
                            json!({"refused":"a PPM Assistant chat runs under its own policy"})
                        } else if !mode_stop.as_ref().is_some_and(|(_,sent)|*sent) && new_mode==active_mode {
                            mode_stop=None;
                            self.preview.lock().unwrap().pending_live_mode=None;
                            log_info!("chat", "session={} permission mode is back to {new_mode}, the running turn's own; no stop",self.id);
                            json!({"took":"next_tool_call"})
                        } else {
                            let sent=mode_stop.as_ref().is_some_and(|(_,sent)|*sent);
                            mode_stop=Some((new_mode.clone(),sent));
                            self.preview.lock().unwrap().pending_live_mode=Some(new_mode.clone());
                            log_info!("chat", "session={} permission mode is now {new_mode}; stopping the running turn at a safe point",self.id);
                            stop_at_safe_point!();
                            if stopped {
                                // The user's Stop ends this turn with no continue: the mode is the next message's.
                                json!({"took":"next_turn"})
                            } else if mode_stop.as_ref().is_some_and(|(_,sent)|*sent) {
                                json!({"took":"safe_point"})
                            } else if super::live_mode::agent_running(running_tools.iter()) {
                                // A spawned agent holds the safe point back for as long as it runs: said as it is.
                                self.emit(json!({"type":"status_update","phase":"switching","message":"The new mode applies once the running agent finishes; until then this turn keeps its old mode."}));
                                json!({"took":"safe_point","waitingFor":"agent"})
                            } else {
                                json!({"took":"safe_point"})
                            }
                        };
                        self.reply_take_back(&cmd,reply);
                    }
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
                                let remember = (cmd["_recordRemember"] != false && !is_assistant && !design_policy && entry.tool != "AskUserQuestion")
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
                Some(())=name_rx.recv()=>{
                    let held_name=self.preview.lock().unwrap().codex_name_held.take();
                    if let Some(name)=held_name{
                        match rpc.call("thread/name/set",json!({"threadId":canonical,"name":name})).await{
                            Ok(call)=>{name_calls.insert(call);}
                            Err(e)=>plog!(Warn, "codex", "[WARN] ", "thread={canonical} could not be named: {e}"),
                        }
                    }
                }
                Some((mut request, outcome))=smart_rx.recv()=>{
                    let key = request["requestId"].as_str().unwrap_or("").to_owned();
                    // The turn that asked is gone (cancelled, or its app-server replaced): nothing to answer.
                    // A request declined while it was checked (the turn stopped for a new mode) is gone too (TS 246b1d2af).
                    let Some((rpc_id, answer, item)) = smart_waiting.remove(&key) else { continue; };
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
                                item,
                            });
                            self.approval_with(request, is_extension_turn, false);
                        }
                    }
                },
                frame=rpc.read()=>{let f=frame?;let p=&f["params"];let method=f["method"].as_str().unwrap_or("");
                    // Ahead of the guards below (`recordFileChangeBaselines`): a patch codex finished is on disk whatever becomes
                    // of the turn, and a spawned agent's patches belong to this session's review too.
                    if method=="item/completed"{crate::basic::file_changes::codex_patch::record_file_change_baselines(&self.server,&canonical,&p["item"],&self.cwd);}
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
                                        // A turn PPM opened with nobody in it asks nothing (306b018d): the question is skipped.
                                        if codex_turn_origin.is_unattended() {
                                            self.refuse_unattended_card("AskUserQuestion");
                                            rpc.send(&json!({"id":f["id"],"result":CodexApprovalAnswer::Questions(questions).result(false)})).await?;
                                            continue;
                                        }
                                        let key=uuid::Uuid::new_v4().to_string();
                                        let input=json!({"questions":questions});
                                        let ev=json!({"type":"approval_request","requestId":key,"tool":"AskUserQuestion","input":input,"questions":questions});
                                        pending.insert(key, PendingCodexApproval {
                                            rpc_id: f["id"].clone(),
                                            answer: CodexApprovalAnswer::Questions(questions),
                                            tool: "AskUserQuestion".to_owned(),
                                            input,
                                            hard_limits: Vec::new(),
                                            item: approval_item(p),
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
                                if is_assistant && !matches!(answer, CodexApprovalAnswer::Mcp(_)) {
                                    let (switches, project_roots) = load_assistant_policy_inputs(&self.server).await?;
                                    let places = crate::assistant::private_paths::Places::live_for_cli(&self.server.home, false);
                                    match crate::assistant::shell_decision::codex_assistant_approval_answer(
                                        method,
                                        p,
                                        switches,
                                        codex_turn_origin.is_user(),
                                        project_roots,
                                        places,
                                        // Files the user sent this session from Telegram: a command reading one of them is a read.
                                        self.server.sent_file_grants.for_sessions(&[canonical.as_str()]),
                                    ) {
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
                                let mut ev = json!({"type":"approval_request","requestId":key,"tool":tool_label,"input":card_input});
                                if codex_turn_origin.is_unattended() {
                                    self.refuse_unattended_card(tool_label);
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
                                if !is_assistant && !design_policy {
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
                                    smart_waiting.insert(key.clone(), (f["id"].clone(), answer, approval_item(p)));
                                    let tx = smart_tx.clone();
                                    tokio::spawn(async move {
                                        let outcome = super::smart::shell_check_then_answer(job).await;
                                        let _ = tx.send((ev, outcome));
                                    });
                                    stop_at_safe_point!();
                                    continue;
                                }
                                let remember = if !is_assistant && !design_policy {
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
                                    item: approval_item(p),
                                });
                                if let Some(rem) = remember {
                                    ev["remember"] = rem;
                                }
                                if !asked.is_empty() {
                                    ev["hardLimits"] = json!(asked);
                                }
                                self.approval(ev, is_extension_turn);
                                stop_at_safe_point!();
                            },_=>rpc.send(&json!({"id":f["id"],"error":{"code":-32601,"message":"Unsupported approval request"}})).await?
                        }
                        continue;
                    }

                    match method{
                        "thread/tokenUsage/updated"=>{usage=super::codex_usage::turn(p,msg["model"].as_str().or(response["model"].as_str()).unwrap_or(""));}
                        "thread/compacted"=>{self.emit(json!({"type":"system","subtype":"compact_done"}));}
                        "item/started"|"item/completed"=>if let Some(mut ev)=super::codex_events::item_event(method,&p["item"]){
                            if ev["type"]=="tool_result" && ev["toolUseId"].as_str().is_some_and(|uid| auto_approved_items.remove(uid)) {
                                ev["autoApproved"] = json!("readonly");
                            }
                            if ev["type"]=="tool_use" {
                                turn_tool_uses.called(ev["tool"].as_str().unwrap_or(""), ev["toolUseId"].as_str().unwrap_or(""));
                                turn_error=None;
                            }
                            if let Some(uid)=ev["toolUseId"].as_str().filter(|u|!u.is_empty()) {
                                // An inline async question is no call in flight: it never gets a result to finish it.
                                if ev["type"]=="tool_use" && ev["tool"]=="RequestUserInput" {}
                                else if ev["type"]=="tool_use" {running_tools.insert(uid.to_owned());}
                                else if ev["type"]=="tool_result" {running_tools.remove(uid);}
                            }
                            self.emit(ev);
                            // A tool call that just finished may be the safe point a new mode waits for.
                            if method=="item/completed" {stop_at_safe_point!();}
                        },
                        "item/agentMessage/delta"=>{turn_error=None;self.emit(json!({"type":"phase_changed","phase":"streaming"}));self.emit(json!({"type":"text","content":p["delta"]}));}
                        "item/reasoning/textDelta"|"item/reasoning/summaryTextDelta"|"item/reasoning/summaryPartAdded"=>{
                            if let Some(ev)=super::codex_events::reasoning_event(method,p){self.emit_thinking(ev,true);}
                        }
                        "turn/completed"=>{
                            // A failed turn's own error is shown, picked and redacted as a notification's is, unless it repeats the
                            // error still standing as the turn's last word (deviation: the reference never reads `turn.error`).
                            if p["turn"]["error"]["message"].is_string() {
                                let err=super::codex_events::error_text(&p["turn"],1024);
                                if turn_error.as_deref()!=Some(err.as_str()) {self.last_error=Some(err.clone());self.emit(json!({"type":"error","message":err}));turn_error=Some(err);}
                            }
                            // `done` stays `success`, as the reference's mapper sends it: the error before it is what fails the turn.
                            if let Some(err)=turn_error.take(){self.record_provider_stop(&err,Some("success")).await?;}
                            let mut done=json!({"type":"done","sessionId":canonical,"resultSubtype":"success"});
                            if let Some(value)=usage.take(){done["usage"]=value;}
                            if let Some(access)=&design_access{access.schedule_snapshot(&self.server,&self.cwd);}
                            // Warm before the idle phase goes out: a mode picked the moment the chat shows idle must find a
                            // chat that keeps its subprocess for the next turn, or it is dropped (ppm/189).
                            self.preview.lock().unwrap().warm = true;
                            if stopped {self.stopped_idle();} else {self.claude_done(done);}
                            #[cfg(test)]
                            self.test_hold_after_idle().await;
                            // `continueInNewMode`: the old policy is gone with the turn that kept it, whichever way it
                            // ended, and the next turn's app-server resumes the thread in the stored mode. A turn stopped
                            // for the mode goes on in it, unless a message queued meanwhile already does.
                            if let Some((stop_mode,sent))=mode_stop.take() {
                                {
                                    let mut p=self.preview.lock().unwrap();
                                    p.live_mode=Some(live_mode_of(&self.project,&stop_mode));
                                    if p.pending_live_mode.as_deref()==Some(stop_mode.as_str()) {p.pending_live_mode=None;}
                                }
                                if sent && !stopped && self.queue.is_empty() {
                                    self.continue_in_mode(&stop_mode);
                                } else if sent {
                                    log_info!("chat", "session={} mode {stop_mode}: a message already continues the chat, no continue sent",self.id);
                                }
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

        let initial_ctx = self.prepare_shared_context(&msg, design, extension).await;

        self.state.lock().unwrap()["turnStop"] = Value::Null;
        // Never the one `agy` last ran in: a change made since is only stored, for the chat or its project (ppm/190).
        let turn_mode = self.take_mode(&msg, cfg["permission_mode"].as_str()).await?;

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

            let agy_env = self.server.chat_child_env(&self.project);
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
            });
        }

        // Apply permission mode & model/mode settings before sending the prompt.
        let cfg_model = cfg["model"].as_str().map(str::to_owned);
        let cfg_effort = cfg["effort"].as_str().map(str::to_owned);

        let (acp_session_id, active_model, rpc) = {
            let live = self.acp.as_mut().unwrap();
            live.permission_mode = Some(turn_mode.clone());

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
        // The tool call each card is about: it has not started (`live_mode::at_safe_point`).
        let mut perm_calls: HashMap<String, String> = HashMap::new();
        // The calls PPM allowed: each may run before `agy` reports it, so it counts as running until it has ended.
        let mut allowed_calls: std::collections::HashSet<String> = std::collections::HashSet::new();
        // A new mode `agy` itself has to run in, waiting for a safe point, and whether the turn was cancelled for it; how long
        // `agy` has to end the turn then; and whether it did, so the chat goes on in the new mode.
        let mut mode_stop = None::<(String, bool)>;
        let mut stop_deadline = None::<tokio::time::Instant>;
        let mut goes_on = false;
        // As a Codex turn is stopped (`stop_at_safe_point` there): a call still waiting for its card is refused with the turn.
        macro_rules! stop_at_safe_point {() => {
            if let Some((stop_mode, false)) = mode_stop.clone() {
                let waiting: std::collections::HashSet<String> = pending_perms.keys().filter_map(|k| perm_calls.get(k).cloned()).collect();
                let running = tools.started.union(&allowed_calls).filter(|id| !tools.finished.contains(*id));
                if super::live_mode::at_safe_point(running, &waiting) {
                    log_info!("chat", "session={} safe point reached: stopping the turn for mode {stop_mode}", self.id);
                    mode_stop = Some((stop_mode, true));
                    stop_deadline = Some(tokio::time::Instant::now() + std::time::Duration::from_millis(CANCEL_GRACE_MS));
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
                        "mode_changed",
                        OnFailure::Continue,
                    )
                    .await;
                    live.client.rpc.notify("session/cancel", json!({"sessionId": acp_session_id})).await;
                }
            }
        }}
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
                                    stop_at_safe_point!();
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
                            if mode_stop.as_ref().is_some_and(|(_, sent)| *sent) {
                                if live.client.rpc.respond(req_id, json!({"outcome": {"outcome": "cancelled"}})).await.is_err() {
                                    keep_alive = false;
                                }
                                continue;
                            }
                            // The turn's mode or the chat's, whichever is stricter: a lowering holds from the moment it is picked.
                            let chat_mode = self.state.lock().unwrap()["permissionMode"].as_str().filter(|_| !is_assistant).map(str::to_owned);
                            let judged = super::permission_mode::stricter(live.permission_mode.as_deref(), chat_mode.as_deref());
                            let call = params["toolCall"]["toolCallId"].as_str().map(str::to_owned);
                            if judged == Some("bypassPermissions") {
                                allowed_calls.extend(call);
                                if live.client.rpc.respond(req_id, permission_outcome(&options, true)).await.is_err() {
                                    keep_alive = false;
                                }
                                continue;
                            }
                            let (tool, input) = acp_tool_card(&params["toolCall"]);
                            if unattended_turn {
                                self.refuse_unattended_card(&tool);
                                if live.client.rpc.respond(req_id, permission_outcome(&options, false)).await.is_err() {
                                    keep_alive = false;
                                }
                                continue;
                            }
                            let key = uuid::Uuid::new_v4().to_string();
                            if let Some(call) = &call {
                                perm_calls.insert(key.clone(), call.clone());
                            }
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
                                    allowed_calls.extend(call);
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
                            stop_at_safe_point!();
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
                                goes_on = true;
                                let cut = mode_stop.as_ref().is_some_and(|(_, sent)| *sent);
                                for ev in stop_reason_events(
                                    // A turn PPM stopped for a new mode ended as it should (as a Codex one's does).
                                    val["stopReason"].as_str().filter(|why| !cut || *why != "cancelled"),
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
                // `agy` did not end the cancelled turn: a new one takes the chat on, as after a Stop.
                () = async { tokio::time::sleep_until(stop_deadline.unwrap()).await }, if stop_deadline.is_some() => {
                    log_warn!("chat", "session={} Antigravity did not end its turn for the new mode; starting it again", self.id);
                    keep_alive = false;
                    goes_on = true;
                    self.claude_done(json!({"type": "done", "sessionId": acp_session_id, "resultSubtype": "success"}));
                    break 'turn;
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
                                    Ok(AcpDispatch::Sent(_entry, handed, _dispatch)) => {
                                        if approved {
                                            allowed_calls.extend(perm_calls.get(req_id).cloned());
                                        }
                                        self.finish_handed_off(handed).await
                                    }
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
                        // A lowering is judged by PPM from the pick on (`stricter` above). The turn stops only where `agy` would not
                        // ask at all: it has to be told to plan, or to leave Accept edits, and takes that between turns.
                        Some("live_mode") => {
                            let new_mode = v["mode"].as_str().unwrap_or("").to_owned();
                            let sent = mode_stop.as_ref().is_some_and(|(_, sent)| *sent);
                            let held = live.mode_id.as_deref().is_some_and(|now| {
                                let wanted = acp_mode_for(Some(&new_mode));
                                now != wanted && (wanted == "plan" || now == "accept-edits")
                            });
                            let reply = if is_assistant {
                                json!({"refused": "a PPM Assistant chat runs under its own policy"})
                            } else if sent {
                                self.preview.lock().unwrap().pending_live_mode = Some(new_mode.clone());
                                mode_stop = Some((new_mode, true));
                                json!({"took": "safe_point"})
                            } else if super::permission_mode::is_mode_raise(live.permission_mode.as_deref(), &new_mode) {
                                mode_stop = None;
                                self.preview.lock().unwrap().pending_live_mode = None;
                                json!({"took": "after_turn"})
                            } else if held {
                                self.preview.lock().unwrap().pending_live_mode = Some(new_mode.clone());
                                mode_stop = Some((new_mode, false));
                                stop_at_safe_point!();
                                json!({"took": "safe_point"})
                            } else {
                                mode_stop = None;
                                json!({"took": "next_tool_call"})
                            };
                            self.reply_take_back(&v, reply);
                        }
                        // Like Codex, an agy entry stays PPM's until it is sent (TS: not native).
                        Some("queue_take_back") => self.take_back_held(&v),
                        Some("message" | "queue_send_now") => {
                            use crate::assistant::full_mode::MessagePriority;
                            if v["type"] == "queue_send_now" {
                                self.resume_queue();
                            }
                            let prio = if v["type"] == "message" { MessagePriority::of_message(&v) } else { Some(MessagePriority::Now) };
                            let send_now = v["type"] == "queue_send_now";
                            if v["type"] == "message" {
                                if !self.accept(&v, true).await? {
                                    continue;
                                }
                                self.enqueue(v);
                                if !matches!(prio, Some(MessagePriority::Now | MessagePriority::Next)) {
                                    continue;
                                }
                            }
                            // The turn stops for a new mode: what comes now opens the turn after it, in that mode.
                            if mode_stop.is_some() {
                                continue;
                            }
                            if self.unpaused_at(0).is_some_and(|(m, _)| MessagePriority::of_message(m) != Some(MessagePriority::Later)) {
                                // Send now hands over everything that can go together (TS `sendQueuedNow`), not one message.
                                let next = if send_now { self.take_queued_batch() } else { self.take_queued() };
                                if let Some(next) = next {
                                    self.trace_message(&next);
                                    let next_ctx = self.prepare_shared_context(&next, design, extension).await;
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

        if let Some((stop_mode, true)) = mode_stop {
            if goes_on && self.queue.is_empty() {
                self.continue_in_mode(&stop_mode);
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
        let perm = self.take_mode(&msg, cfg["permission_mode"].as_str()).await?;
        let perm = Some(perm.as_str());

        let cwd_str = self.cwd.to_string_lossy().into_owned();
        let is_resume = known_cli_id.is_some() || find_store_db(&self.id, Some(&cwd_str)).is_some();
        let target_id = known_cli_id.unwrap_or_else(|| self.id.clone());

        let model = cfg["model"].as_str().filter(|s| !s.is_empty());
        let initial_ctx = self.prepare_shared_context(&msg, design, extension).await;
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
            .kill_on_drop(true)
            .env("PPM_AI_CHAT", "1")
            .env_remove("PPM_SPEC_URL")
            .env_remove("PPM_SPEC_TOKEN");
        for (k, v) in self.server.chat_child_env(&self.project) {
            cmd.env(k, v);
        }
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
                            if self.accept(&v, true).await? {
                                self.enqueue(v);
                            }
                        }
                        Some("queue_take_back") => self.take_back_held(&v),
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
    let mut exited_child = tokio::process::Command::new("sh")
        .args(["-c", "exit 0"])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let broken_stdin = exited_child.stdin.take().unwrap();
    let _ = exited_child.wait().await;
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

        let mut exited_child = tokio::process::Command::new("sh")
            .args(["-c", "exit 0"])
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let broken_stdin = exited_child.stdin.take().unwrap();
        let _ = exited_child.wait().await;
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

        let mut exited_child = tokio::process::Command::new("sh")
            .args(["-c", "exit 0"])
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let broken_stdin = exited_child.stdin.take().unwrap();
        let _ = exited_child.wait().await;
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
        assert!(!chats.show_db_card("proj", &sid, json!({"requestId":late,"tool":"ppm:db_execute"})), "{what}: show_db_card refuses");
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
            mode_continue: None,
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
        mode_continue: None,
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
#[tokio::test]
async fn design_policy_ignores_remembered_approvals_across_pre_tool_use_and_can_use_tool() {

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
    crate::test_fake_script::write_fake_script(&cli_path, &r#"#!/usr/bin/env python3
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
# 5. can_use_tool for unstored rememberable command `pwd` (must NOT record under design_policy)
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

    async fn run_probe(
        server: &Server,
        proj_dir: &std::path::Path,
        cli_path: &std::path::Path,
        sid: &str,
        mode: &str,
    ) -> (Vec<Value>, Vec<Value>) {
        let (events_tx, mut events_rx) = broadcast::channel(64);
        let state = Arc::new(Mutex::new(json!({"sessionId":sid,"phase":"idle","pendingApproval":null})));
        let cards: Arc<Mutex<Cards>> = Default::default();
        let preview: Arc<Mutex<Preview>> = Default::default();
        let (cmd_tx, cmd_rx) = mpsc::channel(16);
        let (wakes_tx, wakes_rx) = mpsc::channel(4);
        let (deleted_tx, deleted_rx) = tokio::sync::watch::channel(false);
        let delete_scope = server.chats.begin_scope();
        let deleted = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let cards_watch = cards.clone();
        let state_watch = state.clone();
        let mut turn = Turn {
            provider: Provider::Claude,
            acp: None,
            claude_warm: None,
            cancel_origin: None,
            last_error: None,
            cards: cards.clone(),
            acks: Default::default(),
            preview: preview.clone(),
            project: "demo".into(),
            server: server.clone(),
            id: sid.to_owned(),
            cwd: proj_dir.to_path_buf(),
            events: events_tx.clone(),
            state: state.clone(),
            deleted: deleted.clone(),
            delete_scope: delete_scope.clone(),
            started: false,
            queue: Default::default(),
            held_cards: Vec::new(),
            trace: Arc::new(Mutex::new(crate::session_trace::Recorder::new(
                (*server.home).clone(),
                sid.to_owned(),
                "claude",
                server.vault.scrubber.clone(),
                Box::new(Vec::new),
            ))),
            bash_spy_tasks: Default::default(),
            mode_continue: None,
        };
        server.chats.0.lock().unwrap().insert(
            format!("demo/{sid}"),
            Handle {
                server: server.weak.clone(),
                project_path: proj_dir.to_path_buf(),
                project: "demo".into(),
                provider: Provider::Claude,
                wakes: wakes_tx,
                deleted_signal: deleted_tx,
                acks: turn.acks.clone(),
                ack_timeout: std::time::Duration::from_secs(10),
                cards,
                tab_results: broadcast::channel(1).0,
                preview,
                commands: cmd_tx.clone(),
                events: events_tx,
                state,
                deleted,
                delete_scope,
            },
        );
        let mut inbox = CommandInbox::new(cmd_rx, wakes_rx, deleted_rx, turn.acks.clone());
        let cli = cli_path.as_os_str().to_os_string();
        let mode_s = mode.to_owned();
        let exec = tokio::spawn(async move {
            turn.execute_with_cli(
                json!({
                    "type": "message",
                    "content": "probe",
                    "permissionMode": mode_s,
                    "clientMessageId": uuid::Uuid::new_v4().to_string(),
                    "_fromUserSocket": true,
                }),
                false,
                &mut inbox,
                cli,
            )
            .await
        });

        let mut approval_cards = Vec::new();
        let mut auto_approved = Vec::new();
        loop {
            let ev = tokio::time::timeout(std::time::Duration::from_secs(15), events_rx.recv())
                .await
                .expect("event timeout")
                .expect("event recv");
            match ev["type"].as_str() {
                Some("approval_request") => {
                    let req_id = ev["requestId"].as_str().unwrap().to_owned();
                    approval_cards.push(ev);
                    let ClaimOutcome::Claimed { token, .. } =
                        cards_watch.lock().unwrap().claim(&state_watch.lock().unwrap(), &req_id)
                    else {
                        panic!("expected claimable card for {req_id}");
                    };
                    cmd_tx
                        .send(json!({
                            "type": "approval_response",
                            "requestId": req_id,
                            "_claimToken": token,
                            "approved": true,
                            "_fromUserSocket": true,
                            "_answerBy": "ws",
                            "_allowRemember": true,
                            "_recordRemember": true,
                        }))
                        .await
                        .unwrap();
                }
                Some("auto_approved") => auto_approved.push(ev),
                Some("done") => break,
                _ => {}
            }
        }
        exec.await.unwrap().expect("execute_with_cli");
        (approval_cards, auto_approved)
    }

    // 1. Design chat in acceptEdits (design_policy == true): BOTH PreToolUse and can_use_tool
    // MUST require fresh cards, omit remember/rule offers, and record nothing.
    let (design_cards, design_auto) = run_probe(&server, &proj_dir, &cli_path, &design_sid, "acceptEdits").await;
    assert!(design_auto.is_empty(), "design_policy must never auto_approve: {design_auto:?}");
    let design_ids: Vec<&str> = design_cards.iter().filter_map(|c| c["requestId"].as_str()).collect();
    assert_eq!(design_ids, vec!["req-hook-ls", "req-cut-ls", "req-cut-pwd"]);
    for card in &design_cards {
        assert!(card.get("remember").is_none(), "design_policy must not offer remember: {card}");
        assert!(card.get("rule").is_none(), "design_policy must not offer legacy rule: {card}");
    }
    // Wait briefly for any async RememberAnswer writer tasks to drain (should be zero writes).
    tokio::time::sleep(std::time::Duration::from_millis(100)).await;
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
        assert_eq!(rule_count, 1, "design_policy must not record new remembered rules");
        assert_eq!(use_count, 0, "design_policy must not match/touch stored remembered rules");
        assert_eq!(tally_count, 0, "design_policy must not tally approvals");
    }

    // 2. Control check — ordinary chat in default mode (design_policy == false): the SAME stored
    // `make` rule DOES match PreToolUse and auto-approves without a card.
    let (ord_cards, ord_auto) = run_probe(&server, &proj_dir, &cli_path, &ord_sid, "default").await;
    assert!(ord_cards.is_empty(), "ordinary chat should auto-approve matching make rule: {ord_cards:?}");
    assert_eq!(ord_auto.len(), 1, "ordinary chat must emit auto_approved for PreToolUse make");
    assert_eq!(ord_auto[0]["requestId"], json!("req-hook-ls"));
    let db = crate::storage::open_known(&server.home, Some(server.db_id)).unwrap();
    let use_count: i64 = db
        .query_row("SELECT use_count FROM approval_rules WHERE id=?1", [rule_id], |r| r.get(0))
        .unwrap();
    assert_eq!(use_count, 1, "ordinary chat must touch matching stored rule once");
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
#[path = "socket_notify_done_tests.rs"]
mod notify_done_tests;

#[cfg(all(test, unix))]
#[path = "socket_own_turn_tests.rs"]
mod own_turn_tests;

#[cfg(all(test, unix))]
#[path = "socket_peer_turn_tests.rs"]
mod peer_turn_tests;

#[cfg(all(test, unix))]
#[path = "socket_restart_cut_tests.rs"]
mod restart_cut_tests;

#[cfg(all(test, unix))]
#[path = "socket_image_removed_tests.rs"]
mod image_removed_tests;

#[cfg(all(test, unix))]
#[path = "socket_send_now_tests.rs"]
mod send_now_tests;

#[cfg(all(test, unix))]
#[path = "socket_agy_vault_tests.rs"]
mod agy_vault_tests;

#[cfg(all(test, unix))]
#[path = "live_mode_tests.rs"]
mod live_mode_tests;

#[cfg(all(test, unix))]
#[path = "socket_codex_vault_tests.rs"]
mod codex_vault_tests;

#[cfg(all(test, unix))]
#[path = "socket_codex_resume_tests.rs"]
mod codex_resume_tests;

#[cfg(all(test, unix))]
#[path = "socket_phase_tests.rs"]
mod phase_tests;

#[cfg(all(test, unix))]
#[path = "socket_narration_tests.rs"]
mod narration_tests;

/// What a background task's end says about it (`chat.ts`): its command as the bar shows it, at most 80 UTF-16 units,
/// else its task id. A character the 80th unit would cut in half is left out: TS keeps its lone first half, which a
/// Rust string cannot hold.
fn background_end_detail(task_id: &str, command: &str, status: &str) -> String {
    let mut units = 0;
    let command: String = command
        .chars()
        .take_while(|c| {
            units += c.len_utf16();
            units <= 80
        })
        .collect();
    let what = if command.is_empty() { task_id.to_owned() } else { format!("`{command}`") };
    format!("its background task {what} ended ({status})")
}

/// `chat-background-task-wake.test.ts`, the line it carries (which task events reach it is `note_task_event`'s).
#[cfg(test)]
mod background_wake_tests {
    use super::background_end_detail;

    #[test]
    fn a_background_task_end_names_its_command_or_else_its_task_id() {
        assert_eq!(background_end_detail("bg-task-1", "", "killed"), "its background task bg-task-1 ended (killed)");
        assert_eq!(background_end_detail("bg-task-1", "sleep 7200", "killed"), "its background task `sleep 7200` ended (killed)");
        let long = "x".repeat(100);
        assert_eq!(background_end_detail("t", &long, "completed"), format!("its background task `{}` ended (completed)", "x".repeat(80)));
        // An emoji across the 80th unit is left out whole, never shown as U+FFFD.
        let split = format!("{}\u{1F600}tail", "x".repeat(79));
        assert_eq!(background_end_detail("t", &split, "completed"), format!("its background task `{}` ended (completed)", "x".repeat(79)));
        let fits = format!("{}\u{1F600}tail", "x".repeat(78));
        assert_eq!(background_end_detail("t", &fits, "completed"), format!("its background task `{}\u{1F600}` ended (completed)", "x".repeat(78)));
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
