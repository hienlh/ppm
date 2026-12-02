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
use super::approval_queue::{Cards, ResolvedCard};

const PPM_APPROVAL_SUPERSEDED: &str = "The user sent a message instead of approving, so nothing ran.";
const SUPERSEDED_PROVIDER_REASON: &str = "The user sent another message instead of answering; not run.";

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
    let ctx = PolicyContext {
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
                    handle.deleted.store(true, std::sync::atomic::Ordering::Release);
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
    /// Where a live chat's cards belong (`cardPlace`): its project's name and folder, its provider, and the card in
    /// front of it now.
    pub(crate) fn card_place(&self,id:&str)->Option<CardPlace>{
        for handle in &self.handles(){
            let state=handle.state.lock().unwrap();
            let preview=handle.preview.lock().unwrap();
            if state["sessionId"]!=id && preview.canonical.as_deref()!=Some(id){continue}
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
            if phase=="idle"{continue}
            out.push(json!({"sessionId":id,"phase":phase,"projectName":chat_project}));
        }
        out.sort_by(|a,b|a["sessionId"].as_str().cmp(&b["sessionId"].as_str()));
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
    pub(crate) fn show_db_card(&self,p:&str,id:&str,e:Value)->bool{
        let Some(h)=self.0.lock().unwrap().get(&format!("{p}/{id}")).cloned() else {return false};
        let ticket = h.reserve_unread();
        let shown = {
            let mut state=h.state.lock().unwrap();
            if h.events.receiver_count()==0{return false;}
            h.cards.lock().unwrap().offer(&mut state,&h.events,e)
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
    pub(crate) fn cancel_by(&self, project: &str, id: &str, by: &str) -> crate::storage::Result<()> {
        let handle = self.handle(&format!("{project}/{id}")).or_else(|| {
            let prefix = format!("{project}/");
            self.entries()
                .into_iter()
                .filter(|(k, _)| k.starts_with(&prefix))
                .find(|(_, h)| h.preview.lock().unwrap().canonical.as_deref() == Some(id))
                .map(|(_, h)| h)
        });
        if let Some(handle) = handle {
            handle.commands.try_send(json!({"type": "cancel", "_cancelBy": by}))?;
        }
        Ok(())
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
            let mut state=h.state.lock().unwrap();
            h.cards.lock().unwrap().offer(&mut state,&h.events,event)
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
            if !state["pendingApproval"].is_null() {return Offer::Busy}
            h.cards.lock().unwrap().offer(&mut state,&h.events,event)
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
        };
        self.0.lock().unwrap().insert(format!("{project}/{session_id}"), handle);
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
            let _ = h.events.send(json!({
                "type": "auto_approved",
                "requestId": request_id,
                "tool": tool,
                "ruleId": rule.id,
                "label": rule.label,
            }));
        }
    }
    fn answer_provider_card(
        &self,
        handle: &Handle,
        request_id: &str,
        answer: &Value,
        by: &'static str,
    ) -> (String, Option<(String, PathBuf, String, Value, bool)>) {
        let card = {
            let state = handle.state.lock().unwrap();
            handle.cards.lock().unwrap().claim(&state, request_id)
        };
        let Some(card) = card else {
            return ("stale".into(), None);
        };
        let card_tool = card["tool"].as_str().unwrap_or("");
        let approved = answer["approved"] == true;
        let remember = answer["remember"] == true;
        let person = super::remembered_approvals::is_person_origin(by);
        let allow_remember = remember && person;
        let mut cmd = json!({
            "type": "approval_response",
            "requestId": request_id,
            "approved": approved,
            "_answerBy": by,
            "_allowRemember": allow_remember,
            "_rememberRecorded": true,
        });
        if let Some(a) = answer.get("answers").filter(|v| !v.is_null()) {
            cmd["answers"] = a.clone();
        }
        if let Some(a) = answer.get("answersById").filter(|v| !v.is_null()) {
            cmd["answersById"] = a.clone();
        }
        if handle.commands.try_send(cmd).is_ok() {
            let record = (person && card_tool != "AskUserQuestion" && handle.project != "__assistant__")
                .then(|| {
                    (
                        handle.project.clone(),
                        handle.project_path.clone(),
                        card_tool.to_owned(),
                        card["input"].clone(),
                        allow_remember,
                    )
                });
            ("answered".into(), record)
        } else {
            handle.cards.lock().unwrap().unclaim(request_id);
            ("stale".into(), None)
        }
    }
    /// Answers a pending provider or session-collab approval or question in any live chat
    /// (called by Telegram, Assistant cards, or AI `chat_answer_approval`).
    pub(crate) fn answer_approval(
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
        let (outcome, record) = self.answer_provider_card(&handle, request_id, answer, by);
        if let Some((project, project_path, tool, input, allow_remember)) = record {
            super::remembered_approvals::record_answer_sync(
                server,
                &tool,
                &input,
                &project_path.to_string_lossy(),
                &project,
                approved,
                allow_remember,
                by,
            );
        }
        Some(outcome)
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
    pub(crate) fn collab_status(&self, project:&str,id:&str)->Value {
        let handle=self.0.lock().unwrap().get(&format!("{project}/{id}")).cloned();
        let Some(handle)=handle else{return json!({"phase":"idle"})};
        let state=handle.state.lock().unwrap();
        let preview=handle.preview.lock().unwrap();
        let pending=&state["pendingApproval"];
        json!({"phase":state["phase"],"model":preview.model,"updatedAt":if state["phase"]=="idle"{preview.ended.clone()}else{Some(jiff::Timestamp::now().to_string())},
               "lastAssistantText":preview.last,"waitingFor":if pending.is_null(){None}else if pending["tool"]=="AskUserQuestion"{Some("question")}else{Some("approval")}})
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

#[derive(Default)]
struct Preview {
    canonical: Option<String>,
    turn_id: Option<String>,
    /// When the phase last left idle (ms since epoch); cleared when it returns to idle.
    running_since: Option<i64>,
    stream_start: Option<i64>,
    model: Option<String>,
    ended: Option<String>,
    last: Option<String>,
    current: String,
    final_text: String,
    final_units: usize,
    /// Client message ids that belonged to the running turn (initial + steered).
    turn_client_ids: Vec<String>,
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
    /// Whether this session has completed a turn and holds warm state (mirrors TS `hasStreamingSession`).
    warm: bool,
    /// Deferred subprocess restart waiting for the session's next idle moment.
    binding_restart_pending: bool,
    /// Why a pending restart was requested (e.g. `"assistant_permissions"`).
    restart_why: Option<String>,
    /// A restart tore the provider session down while idle; the trace run ends before the next message.
    trace_run_ended: bool,
    /// Why the session was last torn down; reported once as `coldReason` on the next turn's usage.
    teardown_reason: Option<String>,
    /// SDK background task ids currently running in the live CLI subprocess (mirrors TS `runningTaskIds`).
    running_tasks: std::collections::HashSet<String>,
    /// Set once a background task notification arrives after `done` until the follow-up turn ends.
    background_followup_active: bool,
    /// MCP servers the CLI last reported connected: one of them asking for a sign-in later lost it (`mcpConnected`).
    mcp_connected: Vec<String>,
}

/// The turn loop decides whether a wake can start. It must never enqueue one behind a user turn.
struct WakeRequest {
    message: Value,
    accepted: tokio::sync::oneshot::Sender<bool>,
}
struct CommandInbox {
    commands: mpsc::Receiver<Value>,
    wakes: mpsc::Receiver<WakeRequest>,
}
impl CommandInbox {
    async fn recv(&mut self, idle: bool) -> Option<Value> {
        loop {
            tokio::select! {
                biased;
                command = self.commands.recv() => {
                    let mut command = command?;
                    if let Some(object) = command.as_object_mut() {
                        object.remove("_wakeContext");
                        object.remove("_watchTurn");
                    }
                    return Some(command);
                }
                Some(wake) = self.wakes.recv() => {
                    if wake.accepted.send(idle).is_ok() && idle {
                        return Some(wake.message);
                    }
                }
            }
        }
    }
}
#[cfg(test)]
#[tokio::test]
async fn a_wake_yields_to_user_commands_and_is_refused_during_their_turn() {
    let (commands, commands_rx) = mpsc::channel(2);
    let (wakes, wakes_rx) = mpsc::channel(1);
    let mut inbox = CommandInbox { commands: commands_rx, wakes: wakes_rx };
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
        for c in chunk.chars() {
            if self.current.len()>=1204 {break}
            if c.is_whitespace() {self.space=!self.current.is_empty();continue}
            if self.space {self.current.push(' ');self.space=false}
            self.current.push(c);
        }
    }
    fn finish_with_answer(&mut self, record_answer: bool) {
        self.ended=Some(jiff::Timestamp::now().to_string());
        self.running_since=None;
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
    pub(super) fn submit(&self,msg:Value)->crate::storage::Result<bool>{
        if self.is_deleted() {
            return Err("Session was deleted".into());
        }
        let queued=self.state.lock().unwrap()["phase"]!="idle" || self.commands.capacity()<self.commands.max_capacity();
        self.commands.try_send(msg)?;
        Ok(queued)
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
pub(super) async fn open(s:Server,project:String,session:String,requested_codex:bool)->Result<Handle,api::Failure>{
    open_session(s,project,session,if requested_codex { Provider::Codex } else { Provider::Claude },OpenPolicy::Any).await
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
    LiveChat { running: state["phase"].as_str().unwrap_or("idle") != "idle", card: !state["pendingApproval"].is_null() }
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

    #[cfg(test)]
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
    /// What an open chat shows now (phase, pending approval), or None for a chat nobody has opened.
    pub(crate) fn state_of(&self, project: &str, id: &str) -> Option<Value> {
        let handle = self.0.lock().unwrap().get(&format!("{project}/{id}")).cloned()?;
        let state = handle.state.lock().unwrap().clone();
        Some(state)
    }
}
/// Whether a Claude chat's conversation is on disk (a chat never started has none).
pub(crate) fn transcript_exists(path: &str, id: &str) -> bool {
    super::history::transcript_path(path, id).ok().is_some_and(|p| p.symlink_metadata().is_ok_and(|m| m.is_file()))
}
#[derive(Clone, Copy, PartialEq, Eq)]
enum OpenPolicy {
    Any,
    Upgrade,
    ExistingProject { allow_design: bool },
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
pub(crate) async fn open_for_delivery_provider(s: Server, project: String, session: String, provider_id: &str) -> Result<DeliveryChat, api::Failure> {
    open_session(s, project, session, Provider::from_param(Some(provider_id)), OpenPolicy::ExistingProject { allow_design: false }).await.map(DeliveryChat)
}

pub(crate) async fn open_assistant(s:Server, session:String, codex:bool)->Result<DeliveryChat,api::Failure>{
    open_session(s,"__assistant__".into(),session,if codex { Provider::Codex } else { Provider::Claude },OpenPolicy::Any).await.map(DeliveryChat)
}

pub(crate) async fn send_project_turn(s:Server,project:String,session:String,text:String)->Result<bool,api::Failure>{
    let handle=open_session(s,project,session,Provider::Claude,OpenPolicy::ExistingProject { allow_design: false }).await?;
    handle.submit(json!({"type":"message","clientMessageId":uuid::Uuid::new_v4().to_string(),"content":text,"priority":"later","_systemTurn":true})).map_err(|e|api::bad(e.to_string()))
}

pub(crate) async fn deliver_collab(s:Server,project:String,id:String,delivery:&str,sender:&str,body:String,expected_mode:&str,model:Option<&str>)->Result<bool,api::Failure>{
    let handle=open_session(s.clone(),project,id.clone(),Provider::Claude,OpenPolicy::ExistingProject { allow_design: true }).await?;
    s.collab_unread.add(sender,&id,delivery);
    let result=handle.submit(json!({"type":"message","clientMessageId":delivery,"content":body,"model":model,"priority":"next","_collabExpectedMode":expected_mode})).map_err(|e|api::bad(e.to_string()));
    if result.is_err(){s.collab_unread.taken(delivery)} else {
        let state=handle.state.lock().unwrap();
        provider_card(&s,&id,&state["pendingApproval"]);
    }
    result
}
async fn open_session(s:Server,project:String,session:String,requested:Provider,policy:OpenPolicy)->Result<Handle,api::Failure>{
    match open_session_inner(s,project,session,requested,policy).await? {
        OpenResult::Live(handle) => Ok(handle),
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
        let other_provider:Option<String>=db.query_row("SELECT provider FROM other_chat_providers WHERE id=?",[&session],|r|r.get::<_,String>(0)).optional()?;
        if let Some(ref provider) = other_provider {
            if provider != "antigravity" && provider != "cursor" {
                return Err(api::bad(format!("Chat transport for provider \"{provider}\" is unavailable")));
            }
        }
        let assistant=db.query_row("SELECT provider,title FROM assistant_sessions WHERE id=?",[&session],|r|Ok((r.get::<_,String>(0)?,r.get::<_,String>(1)?))).optional()?;
        let path=if project=="__assistant__"{
            if assistant.is_none(){return Err(api::Failure(StatusCode::NOT_FOUND,"Session not found".into()));}
            Some(assistant_path.to_string_lossy().into_owned())
        }else{
            if assistant.is_some(){return Err(api::Failure(StatusCode::NOT_FOUND,"Session not found".into()));}
            match api::project_path(db,&project) {
                Ok(p) => Some(p),
                // Match TS `src/server/index.ts` + `src/server/ws/chat.ts` (`reportUnregisteredProject`):
                // an authenticated browser chat socket for a deleted/unregistered project still upgrades
                // and greets with an idle `session_state` rather than failing the HTTP handshake, while
                // internal callers remain fail-closed and never run without a registered project path.
                Err(api::Failure(StatusCode::NOT_FOUND, _)) if policy == OpenPolicy::Upgrade => None,
                Err(e) => return Err(e),
            }
        };
        let registered_codex=db.query_row("SELECT EXISTS(SELECT 1 FROM codex_sessions WHERE id=?)",[&session],|r|r.get::<_,bool>(0))?;
        let registered_ag=other_provider.as_deref() == Some("antigravity")
            || db.query_row("SELECT EXISTS(SELECT 1 FROM antigravity_sessions WHERE id=?)",[&session],|r|r.get::<_,bool>(0))?;
        let registered_cur=other_provider.as_deref() == Some("cursor")
            || db.query_row("SELECT EXISTS(SELECT 1 FROM cursor_sessions WHERE id=?)",[&session],|r|r.get::<_,bool>(0))?;
        let row:Option<(String,String)>=db.query_row(
            "SELECT coalesce(project,'__assistant__'),title FROM chat_sessions WHERE id=?",[&session],
            |r| Ok((r.get(0)?,r.get(1)?))
        ).optional()?;
        if let OpenPolicy::ExistingProject { allow_design } = policy {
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
        } else if registered_codex {
            Provider::Codex
        } else if registered_ag {
            Provider::Antigravity
        } else if registered_cur {
            Provider::Cursor
        } else if row.is_none() {
            requested
        } else {
            Provider::Claude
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
            let (commands,commands_rx)=mpsc::channel(64);let(wakes,wakes_rx)=mpsc::channel(1);let rx=CommandInbox{commands:commands_rx,wakes:wakes_rx};let(events,_)=broadcast::channel(512);
            let cwd=PathBuf::from(path);
            let deleted = Arc::new(std::sync::atomic::AtomicBool::new(false));
            let initial = idle_session_state(&id, title.as_deref(), stop.as_ref(), stored.as_deref());
            let h=Handle{server:s.weak.clone(),project:project_name.clone(),project_path:cwd.clone(),provider,wakes,cards:Default::default(),tab_results:broadcast::channel(32).0,preview:Default::default(),commands,events,state:Arc::new(Mutex::new(initial)),deleted:deleted.clone(),delete_scope:delete_scope.clone()};
            tokio::spawn(run(s.clone(),project_name,started,provider,id,cwd,rx,h.events.clone(),h.state.clone(),h.preview.clone(),h.cards.clone(),deleted,delete_scope)); h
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
    let prov_id = provider.as_str();
    if let Ok((def_model, def_effort)) = api::db(server.clone(), move |db| {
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
        let p_model = ai["providers"][prov_id]["model"]
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        let p_effort = ai["providers"][prov_id]["effort"]
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        Ok((a_model.or(p_model), a_effort.or(p_effort)))
    })
    .await
    {
        if initial.get("model").is_none_or(Value::is_null) {
            if let Some(m) = def_model {
                initial["model"] = json!(m);
            }
        }
        if initial.get("effort").is_none_or(Value::is_null) {
            if let Some(e) = def_effort {
                initial["effort"] = json!(e);
            }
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

async fn attach(mut ws: WebSocket, h: Handle, grant_scope: crate::tab_tools::GrantScope, server: Server, assistant:bool,client_id:Option<String>,non_viewer:bool,has_query_origin:bool) {
    use crate::assistant::{device_broker,requesting_device::Client};
    static NEXT:std::sync::atomic::AtomicU64=std::sync::atomic::AtomicU64::new(1);
    let socket_id=NEXT.fetch_add(1,std::sync::atomic::Ordering::Relaxed);
    let (device_tx,mut device_rx)=mpsc::channel(16);
    let session=h.state.lock().unwrap()["sessionId"].as_str().unwrap_or_default().to_owned();
    // Every chat's socket is a device: the Assistant's screen tools and the tab tools of any chat both reach the user through it.
    let _registration={
        server.devices.connect(&server.chats.canonical_of(&session),Client{id:socket_id,client_id,non_viewer,socket:Arc::new(DeviceSocket(device_tx))});
        DeviceRegistration(server.clone(),session.clone(),socket_id)
    };
    let mut offered=std::collections::HashSet::<String>::new();
    let mut rx = h.events.subscribe();
    let mut initial = h.state.lock().unwrap().clone();
    enrich_initial_state(&server, &mut initial, h.provider, assistant).await;
    if ws
        .send(Message::Text(initial.to_string().into()))
        .await
        .is_err()
    {
        return;
    }
    loop {
        tokio::select! {
            Some(frame)=device_rx.recv()=>{
                if let Ok(value)=serde_json::from_str::<Value>(&frame){
                    if let Some(id)=value["requestId"].as_str(){
                        offered.retain(|id|device_broker::assistant_ui_broker().owns(id)||device_broker::tab_open_broker().owns(id));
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
                    if let Some(obj)=v.as_object_mut(){obj.remove("_extension");obj.remove("_notifyOnDone");obj.remove("_collabExpectedMode");obj.remove("_systemTurn");obj.remove("_watchTurn");obj.remove("_fromTelegram");obj.remove("_cancelBy");obj.remove("_answerBy");obj.remove("_origin");obj.remove("_traceOrigin");obj.remove("_allowRemember");obj.remove("_rememberRecorded");obj.remove("_recordRemember");obj.remove("_supersedeApproval");obj.insert("_fromUserSocket".into(),Value::Bool(true));}
                    // A card the Assistant's own tool endpoint is waiting on is answered here, not by the provider's loop; and
                    // a message typed instead of answering withdraws it.
                    let session=h.state.lock().unwrap()["sessionId"].as_str().unwrap_or("").to_owned();
                    match v["type"].as_str() {
                        Some("approval_response") => {
                            if let Some(id) = v["requestId"].as_str() {
                                if server.collab_approvals.has(id)
                                    || server.db_approvals.has(id)
                                    || server.vault.broker.has(id)
                                {
                                    continue;
                                }
                                if v["approved"].as_bool().is_some_and(|approved| server.assistant_approvals.settle(&session, id, approved)) {
                                    continue;
                                }
                            }
                            let human_tab = !non_viewer && !has_query_origin;
                            let allow_remember = v["remember"] == true && human_tab;
                            if let Some(obj) = v.as_object_mut() {
                                obj.insert("_allowRemember".into(), Value::Bool(allow_remember));
                                obj.insert("_recordRemember".into(), Value::Bool(human_tab));
                            }
                        }
                        Some("message")=>{
                            // Turn references the person attached: checked, written into the message and granted to this chat's AI (browser frames only).
                            if let crate::tab_tools::Admitted::Reject(frame)=crate::tab_tools::admit_turn_refs(&server,&h.project,&session,&mut v,&grant_scope).await{
                                if ws.send(Message::Text(frame.to_string().into())).await.is_err(){return}
                                continue;
                            }
                            server.assistant_approvals.withdraw_session(&session,crate::assistant::approval_broker::TYPED_INSTEAD);
                        }
                        _=>{}
                    }
                    if h.is_deleted() || h.commands.send(v).await.is_err(){return}
                },
                Some(Ok(Message::Close(_)))|None|Some(Err(_))=>return,_=>{}
            },
            output=rx.recv()=>match output{Ok(v)=>if ws.send(Message::Text(v.to_string().into())).await.is_err(){return},Err(_)=>return}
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
    cancel_origin:Option<String>,
    last_error:Option<String>,
    cards:Arc<Mutex<Cards>>,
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
    queue_paused: bool,
    /// Cards a replaced CLI was waiting on when its turn moved to another account. Nothing will
    /// read their answer, but the reference leaves them shown, past the turn's end, until the user
    /// answers one or sends a message (which refuses them).
    held_cards: Vec<String>,
    /// What this chat's runs write into `session-trace.db`.
    trace: Mutex<crate::session_trace::Recorder>,
}
/// Which door a message came through, as the trace names it (`TraceOrigin`).
fn trace_origin(msg: &Value) -> &'static str {
    if msg["_traceOrigin"].as_str() == Some("scheduler") {
        return "scheduler";
    }
    if msg["_extension"].is_string() {
        return "extension";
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
impl Turn {
    /// The trace's view of a message reaching the provider; true when it opened a run.
    fn trace_message(&self, msg: &Value) -> bool {
        let restarted = std::mem::take(&mut self.preview.lock().unwrap().trace_run_ended);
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
        let preview=self.preview.lock().unwrap();
        let session_id=preview.canonical.clone().unwrap_or_else(||self.id.clone());
        let turn_still_running=!self.queue_paused && !self.queue.is_empty();
        if self.project=="__assistant__" && !turn_still_running{
            self.server.assistant_provenance.turn_ended(&session_id);
        }
        if let Some(ports)=ports::get(){
            let outcome=if self.cancel_origin.is_some(){Outcome::Stopped}
                else if subtype.starts_with("error") || self.last_error.is_some(){Outcome::Failed}else{Outcome::Done};
            let _=ports.lifecycle.send(Lifecycle::TurnEnded{
                session_id,outcome,
                final_text:(!preview.final_text.is_empty()).then(||preview.final_text.clone()),error:self.last_error.clone(),cancelled_by:self.cancel_origin.clone(),
                turn_still_running,
                origin:preview.origin.map(|o|o.channel().into()),
                stop,
            });
        }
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
            TurnOrigin::claim_on_arrive(&mut p.origin,&mut p.next_origin,running,origin,priority);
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
        let text=crate::assistant::provenance::encode_lifecycle_message_text(msg["content"].as_str().unwrap_or_default(),msg.get("replyTo"),&session_id,self.provider.as_str(),msg["_fromUserSocket"]==true);
        if self.project=="__assistant__"{
            self.server.assistant_provenance.note_message_known_assistant(&session_id,&text,&lifecycle_origin,trace_origin.as_deref());
        }
        if let Some(ports)=ports::get(){
            let _=ports.lifecycle.send(Lifecycle::UserMessage{
                session_id,text,origin:lifecycle_origin,trace_origin,
                image_count:msg["images"].as_array().map_or(0,Vec::len),
            });
        }
    }
    fn finish_provider_card(&self,id:&str,resolved:Option<ResolvedCard>){
        let ticket = self.server.unread_order.reserve();
        let promoted = {
            let mut state=self.state.lock().unwrap();
            self.cards.lock().unwrap().finish(&mut state,&self.events,id,resolved)
        };
        if let Some(card) = promoted {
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
        self.server.chats.restart_if_idle(&self.server,&self.project,&self.id);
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
    fn answer_held_card(&mut self,id:&str,approved:bool,by:Option<String>)->bool{
        let Some(at)=self.held_cards.iter().position(|h|h==id) else{return false};
        self.held_cards.remove(at);
        self.finish_provider_card(id,Some(ResolvedCard::answered(approved,by,None)));
        true
    }
    fn approval(&self, mut event:Value, extension:bool) {
        let unattended=extension && self.events.receiver_count()==0;
        if unattended {event["approved"]=json!(false);}
        let id=event["requestId"].clone();
        self.emit(event);
        if extension {
            let Some(handle)=self.server.chats.handle(&format!("{}/{}",self.project,self.id)) else{return;};
            tokio::spawn(async move{
                if !unattended {tokio::time::sleep(std::time::Duration::from_secs(120)).await;}
                if handle.state.lock().unwrap()["pendingApproval"]["requestId"]==id{
                    let _=handle.commands.send(json!({"type":"approval_response","requestId":id,"approved":false,"_answerBy":"extension"})).await;
                }
            });
        }
    }
    fn announce_queue(&self) {
        let entries: Vec<_> = self.queue.iter().map(|(_, entry)| entry).collect();
        self.emit(json!({"type":"queue_state","queue":entries}));
    }
    fn sync_next_origin(&self) {
        self.preview.lock().unwrap().next_origin = compute_next_origin(&self.queue);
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
    fn take_queued(&mut self) -> Option<Value> {
        let (msg,entry) = self.queue.pop_front()?;
        self.sync_next_origin();
        self.announce_queue();
        self.emit(json!({"type":"user_message","content":msg["content"],"imageCount":entry["imageCount"],"clientMessageId":msg["clientMessageId"],"timestamp":jiff::Timestamp::now().to_string()}));
        Some(msg)
    }
    fn emit(&self, mut event: Value) {
        use crate::assistant::telegram::ports::{self,Lifecycle};
        // The provider's events go into the trace as the reference's provider yields them: not the browser-only
        // signals, not the answer to a card (a server row of its own), and Claude's `turn_started` only where the
        // reference learns it, from the CLI (`execute`).
        let browser_only=matches!(event["type"].as_str(),Some("phase_changed"|"queue_state"|"session_state"|"message_accepted"|"user_message"|"turn_stop"|"mcp_status"|"approval_resolved"|"auto_approved"))
            || (self.provider==Provider::Claude && event["type"]=="turn_started");
        if !browser_only {
            let mut traced=event.clone();
            if traced["type"]=="approval_request" {
                if let Some(o)=traced.as_object_mut(){
                    o.shift_remove("origin");
                    o.shift_remove("remember");
                }
            }
            self.trace.lock().unwrap().observe(&traced);
        }
        // Whether this chat's "Chat completed" is held back reads the wake queue and the chats map, so it is sampled before
        // the chat's state is taken (lock order at the top of the file).
        let done_suppressed = (event["type"] == "done").then(|| {
            let id = self.preview.lock().unwrap().canonical.clone().unwrap_or_else(|| self.id.clone());
            crate::notifications::chat_notify::done_suppressed(&id)
        });
        let mut s = self.state.lock().unwrap();
        match event["type"].as_str() {
            Some("turn_started") => self.preview.lock().unwrap().turn_id=event["turnId"].as_str().map(str::to_owned),
            Some("phase_changed") => {
                if s["phase"] == event["phase"] { return; }
                let was_idle = s["phase"] == "idle";
                s["phase"] = event["phase"].clone();
                if s["phase"] == "idle" {
                    self.preview.lock().unwrap().running_since = None;
                } else if was_idle {
                    self.preview.lock().unwrap().running_since = Some(jiff::Timestamp::now().as_millisecond());
                }
            }
            Some("queue_state") => s["queue"] = event["queue"].clone(),
            Some("approval_request") => {
                provider_card(&self.server,&self.id,&event);
                let ticket = self.server.unread_order.reserve();
                let shown = self.cards.lock().unwrap().offer(&mut s,&self.events,event);
                drop(s);
                if let Some(card) = shown {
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
                let (canonical_id, final_text, is_extension, notify_on_done) = {
                    let preview = self.preview.lock().unwrap();
                    (
                        preview.canonical.clone().unwrap_or_else(|| self.id.clone()),
                        (!preview.final_text.is_empty()).then(|| preview.final_text.clone()),
                        preview.is_extension,
                        preview.notify_on_done,
                    )
                };
                let turn_stop = s.get("turnStop").filter(|v| !v.is_null()).cloned();
                // Reserve unread order before `publish_end` emits `Lifecycle::TurnEnded` (matching TS `ws/chat.ts:2212`); the
                // suppressors were sampled before this chat's state was taken (`done_suppressed` above).
                crate::notifications::chat_notify::on_chat_done_sampled(
                    self.server.clone(),
                    self.project.clone(),
                    canonical_id,
                    self.provider.as_str().to_owned(),
                    final_text,
                    turn_stop,
                    is_extension,
                    notify_on_done,
                    done_suppressed.unwrap_or(false),
                );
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
        if matches!(
            event["type"].as_str(),
            Some("text" | "done" | "tool_use" | "tool_result")
        ) {
            let seq = s["streamSeq"].as_u64().unwrap_or(0) + 1;
            s["streamSeq"] = json!(seq);
            event["streamSeq"] = json!(seq);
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
                    }
                }
                _=>{}
            }
        }
        if let Some(ports)=ports::get(){
            match event["type"].as_str(){
                Some("turn_started"|"text"|"tool_use")=>{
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
    fn claude_done(&self,event:Value) {
        self.emit(event);
        // emit(done) already updates the reconnect snapshot. Live clients also need the transition.
        let _=self.events.send(json!({"type":"phase_changed","phase":"idle"}));
        if let Ok(main_file) = super::history::transcript_path(&self.cwd.to_string_lossy(), &self.id) {
            self.server.vault.redactor.schedule_turn_ended(self.id.clone(), move || {
                crate::vault::redactor::TranscriptRedactor::claude_files(&main_file)
            });
        }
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
    async fn accept(&self, msg:&Value) -> io::Result<bool> {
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
        self.emit(json!({"type":"message_accepted","clientMessageId":client,"content":accepted}));
        if fresh{self.publish_user_message(msg);}
        Ok(fresh)
    }
    async fn store_mode(&self,msg:&Value)->io::Result<()> {
        let Some(mode)=msg["permissionMode"].as_str() else{return Ok(())};
        let id=self.id.clone();let selected=mode.to_owned();
        api::db(self.server.clone(),move|db|{
            db.execute("INSERT OR REPLACE INTO chat_permission_modes VALUES(?,?)",[id,selected])?;
            Ok(())
        }).await.map_err(|e|io::Error::other(e.1))?;
        self.state.lock().unwrap()["permissionMode"]=json!(mode);
        Ok(())
    }
    async fn execute(&mut self, msg: Value, accepted: bool, rx: &mut CommandInbox) -> io::Result<()> {
        if !is_valid_provider_session_id(Provider::Claude, &self.id) {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "Invalid session id"));
        }
        let client = msg["clientMessageId"].as_str().unwrap_or("");
        if !accepted && !self.accept(&msg).await? {return Ok(());}
        self.emit(json!({"type":"phase_changed","phase":"initializing"}));
        let cli = std::env::var_os("PPM_RS_CLAUDE_CLI").unwrap_or_else(|| "claude".into());
        let id=self.id.clone();
        let project=self.project.clone();
        let (provider,recovery_on,design,binding,ext_bound,sessions_on,tabs_on,assistant_cfg)=api::db(self.server.clone(),move|db|{
            use rusqlite::OptionalExtension;
            db.execute("INSERT INTO chat_sessions(id,project,title,created) VALUES (?1,nullif(?2,'__assistant__'),coalesce((SELECT title FROM assistant_sessions WHERE id=?1),'New Chat'),strftime('%Y-%m-%dT%H:%M:%fZ','now')) ON CONFLICT(id) DO NOTHING",rusqlite::params![id,project])?;
            let owner:String=db.query_row("SELECT coalesce(project,'__assistant__') FROM chat_sessions WHERE id=?",[&id],|r|r.get(0))?;
            if owner!=project{return Err(api::Failure(StatusCode::NOT_FOUND,"Session not found".into()))}
            let blocked=db.query_row("SELECT EXISTS(SELECT 1 FROM extension_sessions WHERE id=? AND closed)",[&id],|r|r.get::<_,bool>(0))?;
            if blocked{return Err(api::bad("Extension binding is unavailable for this turn"));}
            db.execute("DELETE FROM chat_turn_stops WHERE id=?",[&id])?;
            let raw:Option<String>=db.query_row("SELECT value FROM settings WHERE key='ai'",[],|r|r.get(0)).optional()?;
            let ai:Value=serde_json::from_str(raw.as_deref().unwrap_or("{}"))?;
            let design=db.query_row("SELECT EXISTS(SELECT 1 FROM session_designs WHERE session_id=?)",[&id],|r|r.get::<_,bool>(0))?;
            let raw:Option<String>=db.query_row("SELECT binding FROM extension_sessions WHERE id=? AND bindable AND NOT closed",[&id],|r|r.get(0)).optional()?;
            let binding=raw.map(|v|serde_json::from_str::<Value>(&v)).transpose()?.unwrap_or(Value::Null);
            let ext_bound=db.query_row("SELECT EXISTS(SELECT 1 FROM extension_sessions WHERE id=?)",[&id],|r|r.get::<_,bool>(0))?;
            let is_manager = crate::assistant::report_tools::is_reporting_manager(db, &id).unwrap_or(false);
            let sessions_on = is_manager
                || crate::collab::any_enabled(&ai)
                || (project != "__assistant__" && crate::collab::schedules::any_enabled(&ai))
                || crate::vault::tools::any_enabled(&ai, project == "__assistant__", ext_bound)
                || crate::tasks::mcp_create::attach_for(db, &ai, &project, design, ext_bound);
            let assistant_cfg = if project == "__assistant__" {
                crate::assistant::settings::current(db)?
            } else {
                Value::Null
            };
            Ok((ai["providers"]["claude"].clone(), ai["resume_recovery"] != false, design, binding, ext_bound, sessions_on, crate::tab_tools::any_on(&ai), assistant_cfg))
        }).await.map_err(|e|io::Error::other(e.1))?;
        let stored=self.state.lock().unwrap()["permissionMode"].as_str().map(str::to_owned);
        let mode = match msg.get("permissionMode") {
            None => stored.as_deref().or(provider["permission_mode"].as_str()).unwrap_or("bypassPermissions"),
            Some(value) => value.as_str().unwrap_or(""),
        };
        if !matches!(mode, "default" | "acceptEdits" | "plan" | "bypassPermissions") {
            return Err(io::Error::new(io::ErrorKind::InvalidInput,"Invalid permission mode"));
        }
        self.store_mode(&msg).await?;
        if msg["_collabExpectedMode"].as_str().is_some_and(|m|m!=mode){return Err(io::Error::other("The target permission mode changed before delivery"))}
        let selected_mode=mode;
        let restricted = self.project == "__assistant__";
        let (assistant_model, assistant_effort) = if restricted {
            crate::assistant::persona::provider_defaults(&assistant_cfg, "claude")
        } else {
            (None, None)
        };
        let effective_model = msg["model"]
            .as_str()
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
            .filter(|e| crate::assistant::persona::EFFORT_LEVELS.contains(e))
            .map(str::to_owned);
        let policy=binding.get("toolPolicy").filter(|v|!v.is_null());
        let mode = if restricted { "default" } else if policy.is_some() && mode!="default" {"acceptEdits"} else if design && mode=="bypassPermissions" {"acceptEdits"} else { mode };
        self.state.lock().unwrap()["turnStop"]=Value::Null;
        let opened_run=self.trace_message(&msg);
        self.preview.lock().unwrap().model=Some(effective_model.clone());
        let limit=provider["max_turns"].as_u64().unwrap_or(1000).to_string();
        let transcript_missing = self.started
            && super::history::transcript_path(&self.cwd.to_string_lossy(), &self.id)
                .is_ok_and(|p| p.symlink_metadata().is_err_and(|e| e.kind() == io::ErrorKind::NotFound));
        if transcript_missing {
            self.server.shared_context.invalidate("claude", &self.id);
        }
        let shared_ctx = self.prepare_shared_context(&msg, design, ext_bound).await;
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
        let mut args = vec![
            "--include-partial-messages",
            if self.started {
                "--resume"
            } else {
                "--session-id"
            },
            &self.id,
            "--permission-mode",
            mode,
            "--model",
            effective_model.as_str(),
        ];
        if let Some(effort) = effective_effort.as_deref() {
            args.extend(["--effort", effort]);
        }
        let extension_access=if binding["toolsets"].as_array().is_some_and(|v|!v.is_empty()){
            Some(crate::extensions::mcp::Access::new(&self.server,&self.id,binding["extensionId"].as_str().ok_or_else(||io::Error::other("Invalid extension binding"))?,if msg["_extension"].is_string(){"extension"}else{"ws"})?)
        }else{None};
        let spec_access = if restricted {
            Some(crate::specs::mcp::Access::new_scoped(&self.server,&self.project,&self.id,false,true)?)
        } else if !design && binding.is_null() {
            Some(crate::specs::mcp::Access::new(&self.server,&self.project,&self.id,sessions_on)?)
        } else { None };
        let db_access = if spec_access.as_ref().is_some_and(|a| a.has_specs()) { crate::database::mcp::Access::offered(&self.server,&self.project,&self.id).await? } else {None};
        let design_access=if design && !restricted && binding.is_null(){Some(crate::design_mcp::Access::new(&self.server,&self.project,&self.id).await?)}else{None};
        if let Some(access)=&design_access{args.extend(["--mcp-config",access.path(),"--allowedTools","mcp__ppm-design__design_check","--append-system-prompt",&access.instructions]);}
        if let Some(access)=&db_access{args.extend(["--mcp-config",access.path()]);}
        let tab_access=if tabs_on && !restricted && !design && binding.is_null(){Some(crate::tab_tools::Access::new(&self.server,&self.id)?)}else{None};
        if let Some(access)=&tab_access{args.extend(["--mcp-config",access.path()]);}
        if let Some(access)=&spec_access{args.extend(["--mcp-config",access.path()]);}
        let assistant_access=if self.project=="__assistant__"{Some(crate::assistant::mcp::Access::new(&self.server,&self.id)?)}else{None};
        let assistant_disallowed = if restricted {
            crate::assistant::persona::disallowed_tools(&assistant_cfg).join(",")
        } else {
            String::new()
        };
        let assistant_instructions = if restricted {
            Some(crate::assistant::persona::build_instructions(
                &assistant_cfg,
                assistant_access.is_some(),
            ))
        } else {
            None
        };
        if let Some(access)=&assistant_access{args.extend(["--strict-mcp-config","--setting-sources","","--mcp-config",access.path()]);}
        if !assistant_disallowed.is_empty() {
            args.extend(["--disallowedTools", assistant_disallowed.as_str()]);
        }
        if let Some(instructions) = assistant_instructions.as_deref() {
            args.extend(["--append-system-prompt", instructions]);
        }
        if let Some(access)=&extension_access{args.extend(["--mcp-config",access.path()]);}
        if let Some(instructions)=binding["instructions"].as_str(){args.extend(["--append-system-prompt",instructions]);}
        if limit!="0"{args.extend(["--max-turns",&limit]);}
        let mut account=crate::accounts::session_login(self.server.clone(),self.id.clone(),"claude").await.map_err(|e|io::Error::other(e.1))?;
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
        let retry_args:Vec<String>=args.iter().map(|arg|arg.to_string()).collect();
        let mut conn = Connection::spawn_with_options(cli.as_ref(), &self.cwd, &login, &args, restricted)?;
        struct LiveStream(Arc<Mutex<Preview>>);
        impl Drop for LiveStream {
            fn drop(&mut self) {
                let mut p = self.0.lock().unwrap();
                p.stream_start = None;
                p.running_tasks.clear();
                p.background_followup_active = false;
            }
        }
        let _stream = LiveStream(self.preview.clone());
        let mut cold_reason = {
            let mut p = self.preview.lock().unwrap();
            p.stream_start = Some(jiff::Timestamp::now().as_millisecond());
            p.teardown_reason.take()
        };
        conn.initialize_with(crate::basic::file_changes::capture::hooks(mode=="bypassPermissions")).await?;
        let mut turn = uuid::Uuid::new_v4().to_string();
        let mut turn_origin = crate::assistant::full_mode::TurnOrigin::of_message(&msg);
        let mut active_content=msg["content"].as_str().unwrap_or("").to_owned();
        let mut steered=std::collections::VecDeque::new();
        if let Some(images)=msg["images"].as_array().filter(|v|!v.is_empty()){
            let mut blocks=vec![json!({"type":"text","text":user_content})];
            blocks.extend(images.iter().map(|img|json!({"type":"image","source":{"type":"base64","media_type":img["mediaType"],"data":img["data"]}})));
            user_content=json!(blocks);
        }
        let initial_frame=json!({"type":"user","uuid":turn,"session_id":self.id,"parent_tool_use_id":null,"message":{"role":"user","content":user_content}});
        conn.send(&initial_frame).await?;
        // What a retry before any committed output sends again: the latest message pushed into the
        // CLI, its images included, as the reference re-sends its last user content.
        let mut last_frame=initial_frame.clone();
        // A top-level assistant message has reached the transcript: a retry then asks the CLI to
        // carry on instead. Streamed text alone never commits anything.
        let mut progressed=false;
        let mut retries=0usize;
        let mut auth_retries=0usize;
        // Accounts refused this turn, so a switch moves to one that has not said no yet.
        let mut usage_limited=Vec::<String>::new();
        let mut rate_limited=Vec::<String>::new();
        let mut retry_at=None::<tokio::time::Instant>;
        self.emit(json!({"type":"turn_started","turnId":turn,"clientMessageId":client}));
        // The reference learns a turn's id from the CLI's prompt hook, which runs once the CLI has started the turn
        // (when its `init` arrives); the trace writes it there.
        let mut trace_turn_started=Some(json!({"type":"turn_started","turnId":uuid::Uuid::new_v4().to_string(),"clientMessageId":client}));
        let mut last_assistant_uuid=None::<String>;
        self.emit(json!({"type":"phase_changed","phase":"thinking"}));
        let mut answer=String::new();let mut tools=Vec::new();
        let mut ppm_mcp_calls=std::collections::HashSet::new();
        let mut auto_approved_readonly=std::collections::HashSet::<String>::new();
        struct PendingClaudeApproval {
            hook: bool,
            tool: String,
            input: Value,
            rule: Option<super::approval_rules::ApprovalRule>,
        }
        let mut pending: HashMap<String, PendingClaudeApproval> = HashMap::new();
        let cwd_str = self.cwd.to_string_lossy().into_owned();
        let is_extension_turn = msg["_extension"].is_string();
        let mut background_request = None::<String>;
        let mut grace = None::<tokio::time::Instant>;
        let mut interrupted_for_queue = false;
        let mut live_tasks = std::collections::HashSet::<String>::new();
        let mut ended = false;

        'frames: loop {
            tokio::select! {
                _=async {match retry_at{Some(at)=>tokio::time::sleep_until(at).await,None=>std::future::pending().await}}=>{
                    retry_at=None;
                    let mut args:Vec<&str>=retry_args.iter().map(String::as_str).collect();
                    if self.started && super::history::transcript_path(&self.cwd.to_string_lossy(),&self.id).is_ok_and(|p|p.is_file()){
                        if let Some(flag)=args.iter_mut().find(|arg|**arg=="--session-id"){*flag="--resume";}
                    }
                    drop(conn);
                    conn=Connection::spawn_with_options(cli.as_ref(),&self.cwd,&login,&args,restricted)?;
                    conn.initialize_with(crate::basic::file_changes::capture::hooks(mode=="bypassPermissions")).await?;
                    // Whatever the old CLI was waiting on or about to do went with it.
                    self.held_cards.extend(pending.drain().map(|(id,_)|id));
                    grace=None;background_request=None;interrupted_for_queue=false;
                    // Once an assistant message is in the transcript, sending the prompt again would
                    // start the turn over, so the CLI is asked to carry on instead.
                    if progressed {conn.send(&json!({"type":"user","session_id":self.id,"parent_tool_use_id":null,"message":{"role":"user","content":crate::basic::turns::CONTINUE_NUDGE}})).await?;}
                    else {conn.send(&last_frame).await?;}
                    // Follow-ups pushed into the old CLI open no turn in the new one: the latest was sent
                    // again above (or, after output, nothing was), and its turn is the one now running.
                    if let Some((next_id,next))=steered.pop_back(){
                        for _ in 0..=steered.len(){self.take_queued();}
                        steered.clear();
                        if !progressed{
                            self.store_mode(&next).await?;
                            turn_origin = crate::assistant::full_mode::TurnOrigin::of_message(&next);
                            self.preview.lock().unwrap().origin = Some(turn_origin);
                            turn=next_id;active_content=next["content"].as_str().unwrap_or("").to_owned();ended=false;
                            self.emit(json!({"type":"turn_started","turnId":turn,"clientMessageId":next["clientMessageId"]}));
                            trace_turn_started=Some(json!({"type":"turn_started","turnId":uuid::Uuid::new_v4().to_string(),"clientMessageId":next["clientMessageId"]}));
                        }
                    }
                }
                _=async {match grace {Some(deadline)=>tokio::time::sleep_until(deadline).await,None=>std::future::pending().await}}=>{
                    grace=None; background_request=None;
                    interrupted_for_queue=true;
                    conn.send(&json!({"type":"control_request","request_id":uuid::Uuid::new_v4().to_string(),"request":{"subtype":"interrupt"}})).await?;
                }
                input=rx.recv(false)=>{let Some(v)=input else{return Ok(())};match v["type"].as_str(){
                    Some("cancel")=>{self.queue_paused=!self.queue.is_empty();conn.cancel().await?;
                        {let mut trace=self.trace.lock().unwrap();trace.server(json!({"type":"turn_aborted","reason":"ws_cancel"}));trace.claude_stopped(&self.id);}
                        self.server.vault.broker.cancel_session(&self.id, "The call was cancelled before the user answered.");
                        let by = v["_cancelBy"].as_str().unwrap_or_else(|| if v["_fromUserSocket"] == true { "ws" } else { "user" });
                        self.cancel_origin=Some(by.to_owned());
                        {
                            let (canonical_id, final_text, is_extension, notify_on_done) = {
                                let p = self.preview.lock().unwrap();
                                (
                                    p.canonical.clone().unwrap_or_else(|| self.id.clone()),
                                    (!p.final_text.is_empty()).then(|| p.final_text.clone()),
                                    p.is_extension,
                                    p.notify_on_done,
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
                            );
                        }
                        self.publish_end("stopped",None);
                        // The status route reads a stopped turn from here: the transcript does not say who stopped it.
                        {let id=self.id.clone();let _=api::db(self.server.clone(),move|db|{db.execute("INSERT OR REPLACE INTO chat_cancels VALUES (?,?)",rusqlite::params![id,jiff::Timestamp::now().as_millisecond()])?;Ok(())}).await;}
                        {let mut state=self.state.lock().unwrap();self.cards.lock().unwrap().clear_all(&mut state,&self.events,"cancelled",true);}
                        {let mut p=self.preview.lock().unwrap();p.warm=false;p.teardown_reason=Some("ws_cancel".into());}
                        self.held_cards.clear();
                        self.emit(json!({"type":"phase_changed","phase":"idle"}));
                        return Ok(());}
                    Some("approval_response")=>{if let Some(id)=v["requestId"].as_str(){
                        let by = v["_answerBy"].as_str().map(str::to_owned)
                            .or_else(|| (v["_fromUserSocket"] == true).then(|| "ws".into()))
                            .or_else(|| msg["_extension"].is_string().then(|| "extension".into()));
                        if self.answer_held_card(id,v["approved"]==true,by.clone()){continue;}
                        if let Some(mut entry)=pending.remove(id){
                            let approved = v["approved"] == true;
                            let answers = v
                                .get("answers")
                                .or_else(|| v.get("data"))
                                .filter(|a| !a.is_null())
                                .cloned()
                                .or_else(|| {
                                    if entry.tool != "AskUserQuestion" {
                                        return None;
                                    }
                                    let by_id = v.get("answersById")?.as_object()?;
                                    let qs = crate::assistant::telegram::questions::normalize_claude(&entry.input);
                                    let mut out = serde_json::Map::new();
                                    for q in &qs {
                                        let id = q["id"].as_str()?;
                                        let text = q["question"].as_str()?;
                                        let list: Vec<&str> = by_id
                                            .get(id)
                                            .and_then(Value::as_array)
                                            .into_iter()
                                            .flatten()
                                            .filter_map(Value::as_str)
                                            .filter(|s| !s.trim().is_empty())
                                            .collect();
                                        if !list.is_empty() {
                                            out.insert(text.to_owned(), json!(list.join(", ")));
                                        }
                                    }
                                    (!out.is_empty()).then_some(Value::Object(out))
                                });
                            let choice = super::approval_rules::approval_choice_from(answers.as_ref().unwrap_or(&Value::Null));
                            let answer = if entry.hook {
                                if approved {
                                    if let Some(ref rule) = entry.rule {
                                        if v["_fromUserSocket"] == true && v["_recordRemember"] == true {
                                            match choice.scope {
                                                Some(super::approval_rules::ApprovalScope::Chat) => {
                                                    self.server.chat_approval_rules.allow_for_chat(&self.id, &rule.key);
                                                }
                                                Some(super::approval_rules::ApprovalScope::Project) if !cwd_str.is_empty() => {
                                                    if let Err(err) = self.server.chat_approval_rules.allow_for_project(&self.server.home, &cwd_str, rule) {
                                                        self.emit(json!({
                                                            "type": "error",
                                                            "message": format!("Approved this call, but could not save the project approval rule: {err}"),
                                                        }));
                                                    }
                                                }
                                                _ => {}
                                            }
                                        }
                                    }
                                    json!({"hookSpecificOutput":{"hookEventName":"PreToolUse","permissionDecision":"allow","permissionDecisionReason":"User decision"}})
                                } else {
                                    let reason = match choice.message {
                                        Some(m) => format!("User denied tool execution and said what to do instead: {m}"),
                                        None => "User denied tool execution".into(),
                                    };
                                    json!({"hookSpecificOutput":{"hookEventName":"PreToolUse","permissionDecision":"deny","permissionDecisionReason":reason}})
                                }
                            } else if entry.tool == "AskUserQuestion" {
                                if approved && answers.is_some() {
                                    if let (Some(obj), Some(ans)) = (entry.input.as_object_mut(), answers.as_ref()) {
                                        obj.insert("answers".into(), ans.clone());
                                    }
                                    json!({"behavior":"allow","updatedInput":entry.input})
                                } else {
                                    json!({"behavior":"deny","message":"User skipped the question"})
                                }
                            } else if approved {
                                json!({"behavior":"allow","updatedInput":entry.input})
                            } else {
                                json!({"behavior":"deny","message":"Denied by user"})
                            };
                            conn.send(&json!({"type":"control_response","response":{"subtype":"success","request_id":id,"response":answer}})).await?;
                            if v["_rememberRecorded"] != true
                                && v["_recordRemember"] != false
                                && !restricted
                                && entry.tool != "AskUserQuestion"
                            {
                                let origin = by.as_deref().unwrap_or("extension");
                                let allow_rem = v["_allowRemember"] == true;
                                super::remembered_approvals::record_answer(
                                    &self.server,
                                    &entry.tool,
                                    &entry.input,
                                    &cwd_str,
                                    &self.project,
                                    approved,
                                    allow_rem,
                                    origin,
                                )
                                .await;
                            }
                            self.trace.lock().unwrap().approval(id,approved,answers.as_ref());
                            self.finish_provider_card(id,Some(ResolvedCard::answered(approved,by,answers)));
                        }
                    }}
                    Some("message"|"queue_send_now")=>{
                        use crate::assistant::full_mode::{MessagePriority, TurnOrigin};
                        let prio = if v["type"] == "message" { MessagePriority::of_message(&v) } else { Some(MessagePriority::Now) };
                        if v["type"]=="message" {
                            if !self.accept(&v).await? {continue;}
                            let supersede = v["_supersedeApproval"] == true;
                            if TurnOrigin::of_message(&v).is_user() || supersede {
                                self.release_held_cards();
                            }
                            if supersede {
                                self.cancel_ppm_approvals(PPM_APPROVAL_SUPERSEDED);
                                for (id, entry) in pending.drain() {
                                    let answer = if entry.hook {
                                        json!({"hookSpecificOutput":{"hookEventName":"PreToolUse","permissionDecision":"deny","permissionDecisionReason":SUPERSEDED_PROVIDER_REASON}})
                                    } else {
                                        json!({"behavior":"deny","message":SUPERSEDED_PROVIDER_REASON})
                                    };
                                    conn.send(&json!({"type":"control_response","response":{"subtype":"success","request_id":id,"response":answer}})).await?;
                                    self.trace.lock().unwrap().approval(&id, false, None);
                                    self.finish_provider_card(&id, Some(ResolvedCard::ended(false, "superseded_by_message", true)));
                                }
                                let mut state = self.state.lock().unwrap();
                                self.cards.lock().unwrap().clear_all(&mut state, &self.events, "superseded_by_message", true);
                            }
                            let requested=v.get("permissionMode").map(|v|v.as_str().unwrap_or(""))
                                .unwrap_or(selected_mode);
                            if !matches!(requested,"default"|"acceptEdits"|"plan"|"bypassPermissions"){
                                self.emit(json!({"type":"error","message":"Invalid permission mode"}));
                                continue;
                            }
                            self.enqueue(v);
                            if retry_at.is_some() || !pending.is_empty() || (!ended && !matches!(prio, Some(MessagePriority::Now | MessagePriority::Next))) {continue;}
                        }
                        let expedite = !self.queue.is_empty() && !ended && prio == Some(MessagePriority::Now);
                        while let Some(steer_id)=self.queue.get(steered.len()).and_then(|(_,entry)|entry["id"].as_str()).map(str::to_owned){
                            let candidate = &self.queue[steered.len()].0;
                            if MessagePriority::of_message(candidate) == Some(MessagePriority::Later) { break; }
                            // A native push inherits this CLI's permission mode. Start a fresh
                            // turn for a mode change instead of running it with the old grant.
                            let requested=candidate["permissionMode"].as_str().unwrap_or(selected_mode);
                            if requested!=selected_mode || msg["_extension"].is_string() || candidate["_extension"].is_string() {break;}
                            let next=candidate.clone();
                            steered.push_back((steer_id.clone(),next.clone()));
                            self.trace_message(&next);
                            let steer_ctx = self.prepare_shared_context(&next, design, ext_bound).await;
                            let mut content = json!(super::shared_context::with_shared_context(
                                next["content"].as_str().unwrap_or(""),
                                steer_ctx.as_deref(),
                            ));
                            if let Some(images) = next["images"].as_array().filter(|v| !v.is_empty()) {
                                let mut blocks = vec![json!({"type":"text","text":content})];
                                blocks.extend(images.iter().map(|img|json!({"type":"image","source":{"type":"base64","media_type":img["mediaType"],"data":img["data"]}})));
                                content = json!(blocks);
                            }
                            last_frame=json!({"type":"user","uuid":steer_id,"session_id":self.id,"parent_tool_use_id":null,"message":{"role":"user","content":content}});
                            let mut frame=last_frame.clone();frame["priority"]=json!("next");
                            conn.send(&frame).await?;
                        }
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
                    },_=>{}
                }},
                frame=conn.receive(),if retry_at.is_none()=>{let f=frame?;
                    if !matches!(f["type"].as_str(),Some("control_request"|"control_response")){self.trace.lock().unwrap().heard();}
                    if let Some((id,_))=account.clone(){
                        {
                            use crate::accounts::retry::{self,Failure};
                            // Another account takes the turn at once: the same message is sent again on it.
                            macro_rules! switch_to {($exclude:expr,$reason:expr)=>{
                                if let Some((next,token,event))=retry::switch(self.server.clone(),self.id.clone(),$exclude,id.clone(),$reason).await.map_err(|e|io::Error::other(e.1))?{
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
                                        if matches!(failure,Failure::Transient) {
                                            retry::rate_limited(self.server.clone(),id.clone()).await.map_err(|e|io::Error::other(e.1))?;
                                            if !rate_limited.contains(&id){rate_limited.push(id.clone());}
                                            if switch_to!(rate_limited.clone(),"Rate limited — switching account"){continue 'frames;}
                                        }
                                        // Waiting only helps a lone account: with several, every one has now said no.
                                        if matches!(failure,Failure::Overloaded) || rate_limited.len()<=1 {
                                            if let Some(delay)=[15,30,60].get(retries){
                                                retries+=1;self.emit(json!({"type":"status_update","phase":"retrying","message":format!("Đang thử lại ({retries}/3)...")}));
                                                retry_at=Some(tokio::time::Instant::now()+std::time::Duration::from_secs(*delay));continue 'frames;
                                            }
                                        }
                                        if matches!(failure,Failure::Overloaded){"Anthropic API server error. Retried 3 times without success."}
                                        else{"All accounts are rate limited right now. Add another account in Settings → Accounts, or wait for the limit to reset."}.to_owned()
                                    }
                                };
                                self.last_error=Some(message.clone());self.emit(json!({"type":"error","message":message}));
                                if matches!(failure, Failure::Overloaded) && f["type"]=="assistant" { continue 'frames; }
                                let mut done=json!({"type":"done","sessionId":self.id});
                                if !(matches!(failure,Failure::Transient) && f["type"]=="result") {done["resultSubtype"]=json!("error_during_execution");}
                                self.record_provider_stop(&message,done["resultSubtype"].as_str()).await?;
                                // A turn refused after it showed output still keeps that output, as an ended turn does.
                                if !answer.is_empty() || !tools.is_empty() {
                                    let (id,user,recorded_turn,answer,tools)=(self.id.clone(),std::mem::take(&mut active_content),turn.clone(),std::mem::take(&mut answer),std::mem::take(&mut tools));
                                    api::db(self.server.clone(),move|db|{super::recovery::record(db,&id,&recorded_turn,&user,&answer,&tools)?;Ok(())}).await.map_err(|e|io::Error::other(e.1))?;
                                }
                                self.claude_done(done);return Ok(()) }
                            }
                        }
                    }
                    match f["type"].as_str(){
                    Some("control_response") if background_request.is_some() && f["response"]["request_id"].as_str()==background_request.as_deref()=>{
                        if f["response"]["subtype"]!="success" || f["response"]["response"]["backgrounded"]==false {grace=Some(tokio::time::Instant::now());}
                    }
                    Some("command_lifecycle") if f["state"]=="started"=>{
                        if steered.front().is_some_and(|(id,_)|f["command_uuid"]==*id){
                            grace=None;background_request=None;
                            if !interrupted_for_queue || ended {
                                let (id,msg)=steered.pop_front().unwrap();
                                self.take_queued();
                                self.store_mode(&msg).await?;
                                turn_origin = crate::assistant::full_mode::TurnOrigin::of_message(&msg);
                                self.preview.lock().unwrap().origin = Some(turn_origin);
                                turn=id; active_content=msg["content"].as_str().unwrap_or("").to_owned();ended=false;
                                self.emit(json!({"type":"turn_started","turnId":turn,"clientMessageId":msg["clientMessageId"]}));
                                self.trace.lock().unwrap().observe(&json!({"type":"turn_started","turnId":uuid::Uuid::new_v4().to_string(),"clientMessageId":msg["clientMessageId"]}));
                            }
                        }
                    }
                    Some("system") if matches!(f["subtype"].as_str(),Some("task_started"|"task_updated"|"task_notification"))=>{
                        let subtype = f["subtype"].as_str().unwrap_or("");
                        let task_id = f["task_id"].as_str();
                        let status = task_status(&f);
                        let terminal = is_terminal_task_status(status);
                        note_task_event(&mut live_tasks, subtype, task_id, status);
                        {
                            let mut p = self.preview.lock().unwrap();
                            note_task_event(&mut p.running_tasks, subtype, task_id, status);
                            if subtype == "task_notification" && terminal && ended {
                                p.background_followup_active = true;
                            }
                        }
                        if subtype == "task_notification" && terminal {
                            if let Some(access)=&design_access{access.schedule_snapshot(&self.server,&self.cwd);}
                            if !f["tool_use_id"].is_null(){self.emit(json!({"type":"subagent_status","toolUseId":f["tool_use_id"],"status":status}));}
                            if ended {turn=uuid::Uuid::new_v4().to_string(); ended=false;}
                        }
                    }
                    Some("system") if f["subtype"]=="status" && f["status"]=="compacting"=>{
                        self.emit(json!({"type":"system","subtype":"compacting"}));
                    }
                    Some("system") if f["subtype"]=="compact_boundary"=>{
                        self.emit(json!({"type":"system","subtype":"compact_done"}));
                    }
                    Some("system") if f["subtype"]=="init"=>{
                        let needs_auth:Vec<_>=f["mcp_servers"].as_array().into_iter().flatten()
                            .filter(|entry|entry["status"]=="needs-auth")
                            .filter_map(|entry|entry["name"].as_str()).collect();
                        self.emit(json!({"type":"mcp_status","needsAuth":needs_auth}));
                        if let Some(servers)=f["mcp_servers"].as_array(){
                            // A server that was connected and now needs a sign-in stopped working mid-session (`serversThatLostSignIn`).
                            let mut connected:Vec<String>=Vec::new();
                            for name in servers.iter().filter(|e|e["status"]=="connected").filter_map(|e|e["name"].as_str()).filter(|n|!n.is_empty()){
                                if !connected.iter().any(|c|c==name){connected.push(name.to_owned());}
                            }
                            let (lost,session_id)={
                                let mut preview=self.preview.lock().unwrap();
                                let lost:Vec<String>=needs_auth.iter().filter(|n|preview.mcp_connected.iter().any(|c|c==*n)).map(|n|n.to_string()).collect();
                                preview.mcp_connected=connected;
                                (lost,preview.canonical.clone().unwrap_or_else(||self.id.clone()))
                            };
                            if !lost.is_empty(){
                                if let Some(ports)=crate::assistant::telegram::ports::get(){
                                    let _=ports.lifecycle.send(crate::assistant::telegram::ports::Lifecycle::McpSignInNeeded{session_id,servers:lost});
                                }
                            }
                        }
                        {
                            // The reference's SDK answers the CLI's prompt hook as soon as it reads it, ahead of the
                            // `init` message still queued for the stream's reader: the turn's id is written first.
                            let mut trace=self.trace.lock().unwrap();
                            if let Some(started)=trace_turn_started.take(){trace.observe(&started);}
                            let mut init=json!({"type":"system","subtype":"init"});
                            if f["mcp_servers"].is_array(){init["mcpServers"]=f["mcp_servers"].clone();}
                            trace.observe(&init);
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
                    Some("stream_event") if f["event"]["delta"]["type"]=="text_delta"=>{if let Some(delta)=f["event"]["delta"]["text"].as_str(){answer.push_str(delta);}
                        self.emit(json!({"type":"phase_changed","phase":"streaming"}));self.emit(json!({"type":"text","content":f["event"]["delta"]["text"]}));}
                    Some("control_request")=>{
                        let id=f["request_id"].as_str().unwrap_or("");
                        if f["request"]["subtype"]=="hook_callback" && f["request"]["callback_id"]=="capture-write" {
                            let server=self.server.clone();let session=self.id.clone();let cwd=self.cwd.clone();let input=f["request"]["input"].clone();
                            let _=tokio::task::spawn_blocking(move||crate::basic::file_changes::capture::observe(&server,&session,std::path::Path::new(&cwd),&input)).await;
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
                            if !restricted && (!design || tool_name=="mcp__ppm-design__design_check" || (mode=="acceptEdits" && crate::design_mcp::allow_file_tool(&self.cwd,tool_name,&f["request"]["input"]))) && tool_name!="AskUserQuestion" {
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
                            if !restricted && tool_name != "AskUserQuestion" {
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
                            let remember = if !restricted && tool_name != "AskUserQuestion" {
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
                            });
                            let mut ev = json!({"type":"approval_request","requestId":id,"tool":f["request"]["tool_name"],"input":f["request"]["input"],"origin":"ppm"});
                            if let Some(rem) = remember {
                                ev["remember"] = rem;
                            }
                            self.approval(ev, is_extension_turn);
                        }else if f["request"]["subtype"]=="hook_callback" && f["request"]["callback_id"]=="approve-write" && f["request"]["input"]["hook_event_name"]=="PreToolUse"{
                            let tool=&f["request"]["input"];
                            let tool_name = tool["tool_name"].as_str().unwrap_or("");
                            if !restricted && design && (tool_name=="mcp__ppm-design__design_check" || (mode=="acceptEdits" && crate::design_mcp::allow_file_tool(&self.cwd,tool_name,&tool["tool_input"]))){conn.send(&json!({"type":"control_response","response":{"subtype":"success","request_id":id,"response":{"hookSpecificOutput":{"hookEventName":"PreToolUse","permissionDecision":"allow"}}}})).await?;continue;}
                            if !restricted && !design && matches!(tool_name,"Read"|"Glob"|"Grep"|"WebSearch"|"WebFetch"|"ToolSearch"|"AskUserQuestion") {
                                conn.send(&json!({"type":"control_response","response":{"subtype":"success","request_id":id,"response":{}}})).await?;
                                continue;
                            }
                            if restricted {
                                if tool_name == "AskUserQuestion" {
                                    conn.send(&json!({"type":"control_response","response":{"subtype":"success","request_id":id,"response":{}}})).await?;
                                    continue;
                                }
                                let call_id = tool["tool_use_id"].as_str();
                                match decide_assistant_claude(&self.server, &self.id, &turn, turn_origin, &self.cwd, tool_name, &tool["tool_input"], tool["cwd"].as_str(), call_id).await? {
                                    crate::assistant::shell_decision::AssistantDecision::Ask(_) => {}
                                    decision => {
                                        if matches!(decision, crate::assistant::shell_decision::AssistantDecision::AllowReadonly(_)) {
                                            if let Some(uid) = call_id { auto_approved_readonly.insert(uid.to_owned()); }
                                        }
                                        conn.send(&json!({"type":"control_response","response":{"subtype":"success","request_id":id,"response":{"hookSpecificOutput":{"hookEventName":"PreToolUse","permissionDecision":"allow"}}}})).await?;
                                        continue;
                                    }
                                }
                            }
                            let ruled = !restricted && !design;
                            if ruled
                                && self.server.chat_approval_rules.saved_approval(
                                    &self.server.home,
                                    &self.id,
                                    Some(&cwd_str),
                                    tool_name,
                                    &tool["tool_input"],
                                ).is_some()
                            {
                                conn.send(&json!({"type":"control_response","response":{"subtype":"success","request_id":id,"response":{"hookSpecificOutput":{"hookEventName":"PreToolUse","permissionDecision":"allow"}}}})).await?;
                                continue;
                            }
                            if !restricted && tool_name != "AskUserQuestion" {
                                if let Some(matched) = super::remembered_approvals::rule_for(
                                    &self.server,
                                    tool_name,
                                    &tool["tool_input"],
                                    &cwd_str,
                                    &self.project,
                                    is_extension_turn,
                                )
                                .await
                                {
                                    conn.send(&json!({"type":"control_response","response":{"subtype":"success","request_id":id,"response":{"hookSpecificOutput":{"hookEventName":"PreToolUse","permissionDecision":"allow"}}}})).await?;
                                    self.emit(json!({"type":"auto_approved","requestId":id,"tool":tool_name,"ruleId":matched.id,"label":matched.label}));
                                    continue;
                                }
                            }
                            let legacy_rule = if ruled {
                                super::approval_rules::approval_rule_for(tool_name, &tool["tool_input"])
                            } else {
                                None
                            };
                            let remember = if !restricted && tool_name != "AskUserQuestion" {
                                super::remembered_approvals::offer_for(
                                    &self.server,
                                    tool_name,
                                    &tool["tool_input"],
                                    &cwd_str,
                                    &self.project,
                                )
                                .await
                            } else {
                                None
                            };
                            let mut ev = json!({"type":"approval_request","requestId":id,"tool":tool["tool_name"],"input":tool["tool_input"],"origin":"ppm"});
                            if let Some(ref r) = legacy_rule {
                                ev["rule"] = json!({"label": r.label, "project": !cwd_str.is_empty()});
                            }
                            if let Some(rem) = remember {
                                ev["remember"] = rem;
                            }
                            pending.insert(id.to_owned(), PendingClaudeApproval {
                                hook: true,
                                tool: tool_name.to_owned(),
                                input: tool["tool_input"].clone(),
                                rule: legacy_rule,
                            });
                            self.approval(ev, is_extension_turn);
                        }else{conn.send(&json!({"type":"control_response","response":{"request_id":id,"subtype":"error","error":"Unsupported control request"}})).await?;}
                    }
                    Some(kind@("assistant"|"user"))=>{
                        if kind=="assistant" && f["parent_tool_use_id"].is_null() && f["error"].is_null(){progressed=true;}
                        if kind=="assistant" && f["parent_tool_use_id"].is_null(){if let Some(uuid)=f["uuid"].as_str(){last_assistant_uuid=Some(uuid.to_owned());}}
                        for block in f["message"]["content"].as_array().into_iter().flatten(){match block["type"].as_str(){
                        Some("tool_use")=>{if let Some(n)=block["name"].as_str(){tools.push(n.to_owned());if n.starts_with("mcp__ppm-db__") || n.starts_with("mcp__ppm-sessions__") || n=="mcp__ppm-design__design_check"{if let Some(id)=block["id"].as_str(){ppm_mcp_calls.insert(id.to_owned());}}}self.emit(json!({"type":"tool_use","tool":block["name"],"input":block["input"],"toolUseId":block["id"]}));},
                        Some("tool_result")=>{
                            let uid = block["tool_use_id"].as_str().unwrap_or("");
                            let mut ev = json!({"type":"tool_result","output":if ppm_mcp_calls.remove(uid) && block["content"].is_array(){crate::design_mcp::transcript_content(&block["content"])}else{block["content"].clone()},"isError":block["is_error"]==true,"toolUseId":block["tool_use_id"]});
                            if auto_approved_readonly.remove(uid) {
                                ev["autoApproved"] = json!("readonly");
                            }
                            self.emit(ev);
                        },_=>{}
                    }}},
                    Some("result")=>{
                        grace=None;background_request=None;progressed=false;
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
                            api::db(self.server.clone(), move |db| {
                                Ok(crate::basic::turn_usage::record(db, &id, &result, turn_cold.as_deref())?)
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
                        let mut done=json!({"type":"done","sessionId":self.id,"resultSubtype":f["subtype"],"numTurns":f["num_turns"],"costUsd":f["total_cost_usd"]});
                        if let Some(usage) = turn_usage {
                            done["usage"] = usage;
                        }
                        // The last top-level assistant message of the turn, as the reference's done names it.
                        if let Some(uuid)=last_assistant_uuid.take(){done["lastMessageUuid"]=json!(uuid);}
                        self.claude_done(done);
                        if let Some((next_id,next))=steered.pop_front(){
                            self.take_queued();
                            self.store_mode(&next).await?;
                            turn_origin = crate::assistant::full_mode::TurnOrigin::of_message(&next);
                            self.preview.lock().unwrap().origin = Some(turn_origin);
                            turn=next_id;active_content=next["content"].as_str().unwrap_or("").to_owned();
                            self.emit(json!({"type":"turn_started","turnId":turn,"clientMessageId":next["clientMessageId"]}));
                            self.trace.lock().unwrap().observe(&json!({"type":"turn_started","turnId":uuid::Uuid::new_v4().to_string(),"clientMessageId":next["clientMessageId"]}));
                            continue;
                        }
                        ended=true;
                        {
                            let mut p = self.preview.lock().unwrap();
                            p.warm = true;
                            p.background_followup_active = false;
                        }
                        if !live_tasks.is_empty(){continue;}
                        self.server.chats.restart_if_idle(&self.server, &self.project, &self.id);
                        let _=conn.finish().await;return Ok(())},
                    _=>{}
                }}
            }
        }
    }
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
    deleted: Arc<std::sync::atomic::AtomicBool>,
    delete_scope: DeleteScope,
) {
    let (trace_home,trace_session,names_home,names_db,trace_scrubber)=((*server.home).clone(),id.clone(),server.home.clone(),server.db_id,server.vault.scrubber.clone());
    let mut turn = Turn {
        provider,
        acp: None,
        cancel_origin:None,
        last_error:None,
        cards,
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
        queue_paused:false,
        held_cards:Vec::new(),
        trace:Mutex::new(crate::session_trace::Recorder::new(trace_home,trace_session,provider.as_str(),trace_scrubber,Box::new(move||{
            crate::storage::open_known(&names_home,Some(names_db)).ok().and_then(|db|{
                let mut q=db.prepare("SELECT name FROM vault_items").ok()?;
                let names=q.query_map([],|r|r.get::<_,String>(0)).ok()?.filter_map(Result::ok).collect();
                Some(names)
            }).unwrap_or_default()
        }))),
    };
    loop {
        let queued=if turn.queue_paused {None} else {turn.take_queued()};
        let mut accepted=queued.is_some();
        let msg=match queued {Some(msg)=>msg,None=>match turn.next_idle_command(&mut rx).await {Some(msg)=>msg,None=>break}};
        if msg["_providerContinue"] == true { accepted = true; }
        if msg["type"]=="queue_send_now" {turn.queue_paused=false;continue;}
        if msg["type"]=="approval_response" {
            if let Some(id)=msg["requestId"].as_str(){
                let by = msg["_answerBy"].as_str().map(str::to_owned).or_else(|| (msg["_fromUserSocket"] == true).then(|| "ws".into()));
                turn.answer_held_card(id,msg["approved"]==true,by);
            }
            continue;
        }
        if msg["type"]=="cancel" {
            if let Some(live) = turn.acp.take() {
                live.client.close().await;
            }
            continue;
        }

        if msg["type"] == "message" {
            let canonical_at_start = turn.preview.lock().unwrap().canonical.clone();
            let Some(_turn_guard) = turn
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
                let delivery = msg["clientMessageId"].as_str().unwrap_or("").to_owned();
                turn.server.collab_unread.taken(&delivery);
                if let Some(owner) = msg["_extension"].as_str() {
                    turn.server.headless.release(owner, &turn.id);
                }
                turn.emit(json!({"type":"error","message":"Session was deleted"}));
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
            turn.cancel_origin=None;
            turn.last_error=None;
            let delivery=msg["clientMessageId"].as_str().unwrap_or("").to_owned();
            {
                let mut preview=turn.preview.lock().unwrap();
                preview.origin=Some(crate::assistant::full_mode::TurnOrigin::of_message(&msg));
                preview.is_extension=msg["_extension"].is_string();
                preview.notify_on_done=msg["_notifyOnDone"]==true;
                preview.next_origin=None;
                preview.turn_client_ids = if delivery.is_empty() { Vec::new() } else { vec![delivery.clone()] };
                preview.reset_answer();
            }
            turn.server.collab_unread.taken(&delivery);
            let owner=msg["_extension"].as_str().map(str::to_owned);
            let budget=msg["timeoutMs"].as_u64().unwrap_or(1_800_000);
            let execute=async{match provider {
                Provider::Codex => turn.execute_codex(msg,accepted,&mut rx).await,
                Provider::Antigravity => turn.execute_antigravity(msg,accepted,&mut rx).await,
                Provider::Cursor => turn.execute_cursor(msg,accepted,&mut rx).await,
                Provider::Claude => turn.execute(msg,accepted,&mut rx).await,
            }};
            let result=if let Some(owner)=owner{
                let result=tokio::time::timeout(std::time::Duration::from_millis(budget),execute).await;
                turn.server.headless.release(&owner,&turn.id);
                result.unwrap_or_else(|_|Err(io::Error::other(format!("Headless turn cancelled: exceeded the {}s wall-clock budget",budget/1000))))
            }else{execute.await};
            turn.server.spawn_slots.finish(&turn.project,&turn.id);
            turn.server.collab_waits.turn_ended(&turn.id,&delivery);
            turn.server.assistant_approvals.withdraw_session(&turn.id,crate::assistant::approval_broker::TURN_ENDED);
            turn.server.full_mode.turn_ended(&turn.id);
            let failed = result.is_err();
            if failed || turn.cancel_origin.is_some() {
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
                if provider==Provider::Codex {turn.emit(done);} else {turn.claude_done(done);}
            }
            {
                let mut preview = turn.preview.lock().unwrap();
                let p = &mut *preview;
                p.is_extension = false;
                p.notify_on_done = false;
                if turn.queue_paused || turn.queue.is_empty() {
                    p.origin = None;
                    p.next_origin = None;
                } else {
                    crate::assistant::full_mode::TurnOrigin::after_turn(&mut p.origin, &mut p.next_origin);
                }
            }
        }
    }
    if let Some(live) = turn.acp.take() {
        live.client.close().await;
    }
}

impl Turn {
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
                        self.emit(json!({"type": "user_message", "content": AUTO_CONTINUE_PROMPT}));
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
                        self.emit(json!({"type": "user_message", "content": OUT_OF_TURN_CONTINUE_PROMPT}));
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
                                live.client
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
        let (mode,codex_model,codex_effort,thread,design,extension,sessions_on,tabs_on,assistant_cfg)=api::db(self.server.clone(),move|db|{
            let ai:Option<String>=db.query_row("SELECT value FROM settings WHERE key='ai'",[],|r|r.get(0)).optional()?;
            let ai:Value=serde_json::from_str(ai.as_deref().unwrap_or("{}"))?;
            let thread:Option<String>=db.query_row("SELECT thread_id FROM codex_sessions WHERE id=? AND EXISTS(SELECT 1 FROM chat_sessions WHERE id=?1 AND project IS nullif(?2,'__assistant__'))",rusqlite::params![id,project],|r|r.get(0)).optional()?.flatten();
            let design=db.query_row("SELECT EXISTS(SELECT 1 FROM session_designs WHERE session_id=?)",[&id],|r|r.get::<_,bool>(0))?;
            let extension=db.query_row("SELECT EXISTS(SELECT 1 FROM extension_sessions WHERE id=?)",[&id],|r|r.get::<_,bool>(0))?;
            let assistant_cfg = if project == "__assistant__" {
                crate::assistant::settings::current(db)?
            } else {
                Value::Null
            };
            Ok((
                ai["providers"]["codex"]["permission_mode"].as_str().map(str::to_owned),
                ai["providers"]["codex"]["model"].as_str().filter(|s| !s.is_empty()).map(str::to_owned),
                ai["providers"]["codex"]["effort"].as_str().filter(|s| !s.is_empty()).map(str::to_owned),
                thread,
                design,
                extension,
                // The session tools also carry the vault's and task-create's, as a Claude chat's do.
                crate::collab::any_enabled(&ai)
                    || (project != "__assistant__" && crate::collab::schedules::any_enabled(&ai))
                    || crate::vault::tools::any_enabled(&ai, project=="__assistant__", extension)
                    || crate::tasks::mcp_create::attach_for(db, &ai, &project, design, extension),
                crate::tab_tools::any_on(&ai),
                assistant_cfg,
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
        let mut params=match crate::codex::permission(msg.get("permissionMode"),mode.as_deref(),design,self.project=="__assistant__"){
            Ok(v)=>v, Err(e)=>{self.emit(json!({"type":"error","message":e.1}));return Ok(());}
        };
        let client=msg["clientMessageId"].as_str().unwrap_or("");
        if !accepted && !self.accept(&msg).await? {return Ok(());}
        self.trace_message(&msg);
        let initial_ctx = self.prepare_shared_context(&msg, design, extension).await;
        let initial_input = codex_turn_input(&msg, initial_ctx.as_deref());
        self.preview.lock().unwrap().teardown_reason = None;
        self.emit(json!({"type":"phase_changed","phase":"initializing"}));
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
        let mut account=crate::accounts::session_login(self.server.clone(),self.id.clone(),"codex").await.map_err(|e|io::Error::other(e.1))?;
        let home=account.as_ref().map(|(_,home)|home.clone());
        if let (Some(dir),Some(id))=(&home,&thread){
            let (server,dir,cwd,id)=(self.server.clone(),std::path::PathBuf::from(dir),self.cwd.clone(),id.clone());
            tokio::task::spawn_blocking(move||super::rollout::localize(&server,&dir,&cwd,&id)).await.map_err(io::Error::other)??;
        }
        let mut rpc=crate::codex::Client::open_scoped(&self.cwd,home.as_deref().map(std::path::Path::new),spec_access.as_ref(),db_access.as_ref(),design_access.as_ref(),assistant_access.as_ref(),tab_access.as_ref()).await?;
        params["cwd"]=json!(self.cwd);
        if let Some(ref m) = effective_codex_model {params["model"]=json!(m);}
        let method=if let Some(t)=&thread {params["threadId"]=json!(t);"thread/resume"}else{"thread/start"};
        let response=rpc.request(method,params.clone()).await?;
        self.preview.lock().unwrap().model=effective_codex_model.clone().or_else(||response["model"].as_str().map(str::to_owned));
        let canonical=response["thread"]["id"].as_str().ok_or_else(||io::Error::other("Codex returned no thread id"))?.to_owned();
        self.preview.lock().unwrap().canonical=Some(canonical.clone());
        if self.id!=canonical{
            self.server.devices.rekey(&self.id,&canonical);
            if self.project=="__assistant__"{self.server.assistant_provenance.migrated(&self.id,&canonical);}
        }
        if thread.is_none(){
            let project=self.project.clone();let id=self.id.clone();let target=canonical.clone();
            api::db(self.server.clone(),move|db|{
                let tx=db.transaction()?;
                tx.execute("INSERT OR IGNORE INTO chat_sessions(id,project,title,created) VALUES (?1,nullif(?2,'__assistant__'),coalesce((SELECT title FROM assistant_sessions WHERE id=?1),'New Chat'),strftime('%Y-%m-%dT%H:%M:%fZ','now'))",rusqlite::params![id,project])?;
                let owner:String=tx.query_row("SELECT coalesce(project,'__assistant__') FROM chat_sessions WHERE id=?",[&id],|r|r.get(0))?;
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
            turn_params["effort"] = json!(effort);
        }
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
            }
            Err(e)=>refusal=Some((json!({"error":{"message":e.to_string()}}),true)),
        }
        self.emit(json!({"type":"phase_changed","phase":"thinking"}));
        struct PendingCodexApproval {
            rpc_id: Value,
            legacy: bool,
            tool: String,
            input: Value,
        }
        let mut pending: HashMap<String, PendingCodexApproval> = HashMap::new();
        let cwd_str = self.cwd.to_string_lossy().into_owned();
        let is_extension_turn = msg["_extension"].is_string();
        let mut auto_approved_items = std::collections::HashSet::<String>::new();
        let mut usage=None;
        // Follow-ups steered into this turn, which a replay on another account is steered again, and
        // the turn/steer calls still waiting for an answer (the message, prepared input, and whether it is a replay).
        let mut steered_inputs=Vec::<(Value,Value)>::new();
        let mut steer_calls=HashMap::<u64,(Value,Value,bool)>::new();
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
                            rpc=crate::codex::Client::open_scoped(&self.cwd,Some(std::path::Path::new(&dir)),spec_access.as_ref(),db_access.as_ref(),design_access.as_ref(),assistant_access.as_ref(),tab_access.as_ref()).await?;
                            account=Some((next,dir));
                            pending.clear();steer_calls.clear();
                            params["threadId"]=json!(canonical);
                            rpc.request("thread/resume",params.clone()).await?;
                            let mut turn_params = json!({"threadId":canonical,"input":initial_input.clone()});
                            if let Some(ref model) = effective_codex_model {
                                turn_params["model"] = json!(model);
                            }
                            if let Some(ref effort) = effective_codex_effort {
                                turn_params["effort"] = json!(effort);
                            }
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
                        self.emit(json!({"type":"done","sessionId":canonical,"resultSubtype":"error_during_execution"}));
                        break;
                    }
                }
                if from_start {return Err(io::Error::other(p["error"]["message"].as_str().unwrap_or("Codex request failed").to_owned()));}
                if p["willRetry"]==true {self.emit(json!({"type":"status_update","phase":"retrying","message":p["error"]["message"]}));}
                continue;
            }
            tokio::select!{
                command=rx.recv(false)=>{let Some(cmd)=command else{break;};match cmd["type"].as_str(){
                    Some("cancel")=>{
                        self.trace.lock().unwrap().server(json!({"type":"turn_aborted","reason":"ws_cancel"}));
                        self.queue_paused=!self.queue.is_empty();
                        self.server.vault.broker.cancel_session(&self.id, "The call was cancelled before the user answered.");
                        let by = cmd["_cancelBy"].as_str().unwrap_or_else(|| if cmd["_fromUserSocket"] == true { "ws" } else { "user" });
                        self.cancel_origin=Some(by.to_owned());
                        {let mut state=self.state.lock().unwrap();self.cards.lock().unwrap().clear_all(&mut state,&self.events,"cancelled",true);}
                        rpc.call("turn/interrupt",json!({"threadId":canonical,"turnId":turn})).await?;
                    }
                    Some("message"|"queue_send_now")=>{
                        use crate::assistant::full_mode::MessagePriority;
                        let explicit_now = cmd["type"] == "message" && cmd["priority"] == "now";
                        let prio = if cmd["type"] == "message" { MessagePriority::of_message(&cmd) } else { Some(MessagePriority::Now) };
                        if cmd["type"]=="message" {
                            if let Err(error) = crate::codex::permission(cmd.get("permissionMode"), mode.as_deref(), design, self.project=="__assistant__") {
                                self.emit(json!({"type":"error","message":error.1}));
                                continue;
                            }
                            if !self.accept(&cmd).await? { continue; }
                            let supersede = cmd["_supersedeApproval"] == true;
                            if supersede {
                                self.cancel_ppm_approvals(PPM_APPROVAL_SUPERSEDED);
                                self.release_held_cards();
                                for (id, entry) in pending.drain() {
                                    let decision = if entry.legacy { "denied" } else { "decline" };
                                    rpc.send(&json!({"id":entry.rpc_id,"result":{"decision":decision}})).await?;
                                    self.trace.lock().unwrap().approval(&id, false, None);
                                    self.finish_provider_card(&id, Some(ResolvedCard::ended(false, "superseded_by_message", true)));
                                }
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
                        while let Some((next,_))=self.queue.front(){
                            if MessagePriority::of_message(next) == Some(MessagePriority::Later) { break; }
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
                    Some("approval_response")=>if let Some(entry)=cmd["requestId"].as_str().and_then(|id|pending.remove(id)){
                        let approved=cmd["approved"]==true;
                        let decision=match (entry.legacy,approved){(true,true)=>"approved",(true,false)=>"denied",(false,true)=>"accept",(false,false)=>"decline"};
                        rpc.send(&json!({"id":entry.rpc_id,"result":{"decision":decision}})).await?;
                        self.trace.lock().unwrap().approval(cmd["requestId"].as_str().unwrap_or(""),approved,cmd.get("data"));
                        let by = cmd["_answerBy"].as_str().map(str::to_owned)
                            .or_else(|| (cmd["_fromUserSocket"] == true).then(|| "ws".into()))
                            .or_else(|| is_extension_turn.then(|| "extension".into()));
                        if cmd["_rememberRecorded"] != true
                            && cmd["_recordRemember"] != false
                            && !is_assistant
                        {
                            let origin = by.as_deref().unwrap_or("extension");
                            let allow_rem = cmd["_allowRemember"] == true;
                            super::remembered_approvals::record_answer(
                                &self.server,
                                &entry.tool,
                                &entry.input,
                                &cwd_str,
                                &self.project,
                                approved,
                                allow_rem,
                                origin,
                            )
                            .await;
                        }
                        self.finish_provider_card(cmd["requestId"].as_str().unwrap(),Some(ResolvedCard::answered(approved,by,None)));
                    },_=>{}
                }},
                frame=rpc.read()=>{let f=frame?;let p=&f["params"];let method=f["method"].as_str().unwrap_or("");
                    if let Some(foreign)=p["threadId"].as_str(){if foreign!=canonical{if method=="item/agentMessage/delta"{self.emit(json!({"type":"text","content":p["delta"],"parentToolUseId":format!("subagent-{foreign}")}));}if f.get("id").is_some(){rpc.send(&json!({"id":f["id"],"error":{"code":-32602,"message":"Unknown thread"}})).await?;}continue;}}
                    if f.get("id").is_some() && !method.is_empty(){
                        match method{
                            "execCommandApproval"|"applyPatchApproval"|"item/commandExecution/requestApproval"|"item/fileChange/requestApproval"=>{
                                let legacy = method=="execCommandApproval"||method=="applyPatchApproval";
                                let tool_label = if method.contains("ommand") {
                                    crate::assistant::shell_decision::codex_shell_tool_name(&p["command"])
                                } else {
                                    "Edit"
                                };
                                if is_assistant {
                                    let (switches, project_roots) = load_assistant_policy_inputs(&self.server).await?;
                                    let places = crate::assistant::private_paths::Places::live_for_cli(&self.server.home, false);
                                    match crate::assistant::shell_decision::codex_assistant_approval_answer(
                                        method,
                                        p,
                                        switches,
                                        codex_turn_origin.is_user(),
                                        project_roots,
                                        places,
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
                                let card_input = super::remembered_approvals::codex_approval_input(method, p);
                                let key=uuid::Uuid::new_v4().to_string();
                                if !is_assistant {
                                    if let Some(matched) = super::remembered_approvals::rule_for(
                                        &self.server,
                                        tool_label,
                                        &card_input,
                                        &cwd_str,
                                        &self.project,
                                        is_extension_turn,
                                    )
                                    .await
                                    {
                                        let decision = if legacy { "approved" } else { "accept" };
                                        rpc.send(&json!({"id":f["id"],"result":{"decision":decision}})).await?;
                                        self.emit(json!({"type":"auto_approved","requestId":key,"tool":tool_label,"ruleId":matched.id,"label":matched.label}));
                                        continue;
                                    }
                                }
                                let remember = if !is_assistant {
                                    super::remembered_approvals::offer_for(
                                        &self.server,
                                        tool_label,
                                        &card_input,
                                        &cwd_str,
                                        &self.project,
                                    )
                                    .await
                                } else {
                                    None
                                };
                                pending.insert(key.clone(), PendingCodexApproval {
                                    rpc_id: f["id"].clone(),
                                    legacy,
                                    tool: tool_label.to_owned(),
                                    input: card_input.clone(),
                                });
                                let mut ev = json!({"type":"approval_request","requestId":key,"tool":tool_label,"input":card_input,"origin":"ppm"});
                                if let Some(rem) = remember {
                                    ev["remember"] = rem;
                                }
                                self.approval(ev, is_extension_turn);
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
                            self.emit(ev);
                        },
                        "item/agentMessage/delta"=>{self.emit(json!({"type":"phase_changed","phase":"streaming"}));self.emit(json!({"type":"text","content":p["delta"]}));}
                        "turn/completed"=>{if let Some(err)=p["turn"]["error"]["message"].as_str(){self.last_error=Some(err.into());self.emit(json!({"type":"error","message":err}));self.record_provider_stop(err,Some("success")).await?;}
                            let mut done=json!({"type":"done","sessionId":canonical,"resultSubtype":"success"});
                            if let Some(value)=usage.take(){done["usage"]=value;}
                            if let Some(access)=&design_access{access.schedule_snapshot(&self.server,&self.cwd);}
                            self.emit(done);
                            self.preview.lock().unwrap().warm = true;
                            self.server.chats.restart_if_idle(&self.server, &self.project, &self.id);
                            let codex_canonical = canonical.clone();
                            let codex_self_id = self.id.clone();
                            self.server.vault.redactor.schedule_turn_ended(canonical.clone(), move || {
                                super::rollout::find(&codex_canonical)
                                    .or_else(|| super::rollout::find(&codex_self_id))
                                    .into_iter()
                                    .collect()
                            });
                            break;}
                        "error"=>refusal=Some((p.clone(),false)),
                        // A steered message joins the running turn once Codex takes it: the turn is named
                        // for it, as for a message of its own. A replay's steer names nothing.
                        "" if f["id"].as_u64().is_some_and(|id|steer_calls.contains_key(&id))=>{
                            let (next,next_input,replay)=steer_calls.remove(&f["id"].as_u64().unwrap()).unwrap();
                            if let Some(error)=f.get("error"){self.emit(json!({"type":"error","message":error["message"]}));}
                            else{
                                if !replay{self.emit(json!({"type":"turn_started","turnId":turn,"clientMessageId":next["clientMessageId"]}));}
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
        if !accepted && !self.accept(&msg).await? {
            return Ok(());
        }
        self.trace_message(&msg);
        self.emit(json!({"type": "phase_changed", "phase": "initializing"}));

        let id = self.id.clone();
        let project = self.project.clone();
        let ppm_home = self.server.home.clone();
        let (ai, cfg, known_acp_id, brain_dirs, stored_models, design, extension) = api::db(self.server.clone(), move |db| {
            db.execute(
                "INSERT INTO chat_sessions(id,project,title,created) VALUES (?,nullif(?,'__assistant__'),'New Chat',strftime('%Y-%m-%dT%H:%M:%fZ','now')) ON CONFLICT(id) DO NOTHING",
                rusqlite::params![id, project],
            )?;
            let owner: String = db.query_row(
                "SELECT coalesce(project,'__assistant__') FROM chat_sessions WHERE id=?",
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
            let dirs = all_brain_dirs(db, &ppm_home);
            let stored = stored_agy_models(db);
            let cfg = ai["providers"]["antigravity"].clone();
            Ok((ai, cfg, acp_id, dirs, stored, design, extension))
        })
        .await
        .map_err(|e| io::Error::other(e.1))?;

        let initial_ctx = self.prepare_shared_context(&msg, design, extension).await;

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

        // Open a fresh `agy acp` process if none is warm.
        if self.acp.is_none() {
            let target_id = known_acp_id.clone().unwrap_or_else(|| self.id.clone());
            let existing = find_transcript_path(&target_id, &brain_dirs);
            let account = crate::antigravity::resolve_account_for_session(
                &self.server,
                &self.id,
                existing.as_ref().map(|e| e.brain_dir.as_path()),
            )
            .await;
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

            let mut client = match AcpClient::spawn(
                &self.cwd,
                acct_home.as_deref(),
                acct_home.is_some(),
                &store_args,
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
            let sessions_on = ppm_tools && (crate::collab::any_enabled(&ai) || crate::collab::schedules::any_enabled(&ai));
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
                        let _ = db.execute(
                            "INSERT OR REPLACE INTO managed_session_accounts(session,provider,account) VALUES(?1,'antigravity',?2)",
                            rusqlite::params![new_id, aid],
                        );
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
            let chosen_perm = msg["permissionMode"]
                .as_str()
                .map(str::to_owned)
                .or_else(|| live.permission_mode.clone())
                .or(stored_perm)
                .or(cfg_perm);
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
        live.continue_asked = false;
        live.out_of_turn_deadline = None;
        live.task_watch = None;
        let held_events: Vec<Value> = live.out_of_turn.drain(..).collect();
        let mut tools = std::mem::take(&mut live.out_of_turn_tools);
        let mut turn_usage: Option<Value> = None;
        struct PendingAgyApproval {
            rpc_id: Value,
            options: Vec<Value>,
            tool: String,
            input: Value,
        }
        let mut pending_perms: HashMap<String, PendingAgyApproval> = HashMap::new();
        let cwd_str = self.cwd.to_string_lossy().into_owned();
        let is_extension_turn = msg["_extension"].is_string();
        let is_assistant = self.project == "__assistant__";

        self.emit(json!({"type": "turn_started", "turnId": turn_id, "clientMessageId": client_id}));
        self.emit(json!({"type": "phase_changed", "phase": "thinking"}));
        for ev in held_events {
            if ev["type"] == "text" {
                self.emit(json!({"type": "phase_changed", "phase": "streaming"}));
            }
            self.emit(ev);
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
                                        self.emit(ev);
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
                            if live.permission_mode.as_deref() == Some("bypassPermissions") {
                                live.client
                                    .rpc
                                    .respond(req_id, permission_outcome(&options, true))
                                    .await;
                                continue;
                            }
                            let (tool, input) = acp_tool_card(&params["toolCall"]);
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
                                    live.client
                                        .rpc
                                        .respond(req_id, permission_outcome(&options, true))
                                        .await;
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
                                "origin": "ppm",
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
                                            self.emit(ev);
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
                            if let Some(req_id) = v["requestId"].as_str() {
                                if let Some(entry) = pending_perms.remove(req_id) {
                                    let approved = v["approved"] == true;
                                    live.client
                                        .rpc
                                        .respond(entry.rpc_id, permission_outcome(&entry.options, approved))
                                        .await;
                                    let by = v["_answerBy"].as_str().map(str::to_owned)
                                        .or_else(|| (v["_fromUserSocket"] == true).then(|| "ws".into()))
                                        .or_else(|| is_extension_turn.then(|| "extension".into()));
                                    if v["_rememberRecorded"] != true
                                        && v["_recordRemember"] != false
                                        && !is_assistant
                                        && entry.tool != "AskUserQuestion"
                                    {
                                        let origin = by.as_deref().unwrap_or("extension");
                                        let allow_rem = v["_allowRemember"] == true;
                                        super::remembered_approvals::record_answer(
                                            &self.server,
                                            &entry.tool,
                                            &entry.input,
                                            &cwd_str,
                                            &self.project,
                                            approved,
                                            allow_rem,
                                            origin,
                                        )
                                        .await;
                                    }
                                    self.finish_provider_card(req_id, Some(ResolvedCard::answered(approved, by, None)));
                                }
                            }
                        }
                        Some("cancel") => {
                            keep_alive = false;
                            self.queue_paused = !self.queue.is_empty();
                            let by = v["_cancelBy"].as_str().unwrap_or_else(|| if v["_fromUserSocket"] == true { "ws" } else { "user" });
                            self.cancel_origin = Some(by.to_owned());
                            for (_, entry) in pending_perms.drain() {
                                live.client
                                    .rpc
                                    .respond(entry.rpc_id, json!({"outcome": {"outcome": "cancelled"}}))
                                    .await;
                            }
                            live.client
                                .rpc
                                .notify("session/cancel", json!({"sessionId": acp_session_id}))
                                .await;
                            let _ = tokio::time::timeout(
                                std::time::Duration::from_millis(CANCEL_GRACE_MS),
                                prompt_rx.recv(),
                            )
                            .await;
                            {
                            let (canonical_id, final_text, is_extension, notify_on_done) = {
                                let p = self.preview.lock().unwrap();
                                (
                                    p.canonical.clone().unwrap_or_else(|| self.id.clone()),
                                    (!p.final_text.is_empty()).then(|| p.final_text.clone()),
                                    p.is_extension,
                                    p.notify_on_done,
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
                            break 'turn;
                        }
                        Some("message" | "queue_send_now") => {
                            use crate::assistant::full_mode::MessagePriority;
                            let prio = if v["type"] == "message" { MessagePriority::of_message(&v) } else { Some(MessagePriority::Now) };
                            if v["type"] == "message" {
                                if !self.accept(&v).await? {
                                    continue;
                                }
                                self.enqueue(v);
                                if !matches!(prio, Some(MessagePriority::Now | MessagePriority::Next)) {
                                    continue;
                                }
                            }
                            if self.queue.front().is_some_and(|(m, _)| MessagePriority::of_message(m) != Some(MessagePriority::Later)) {
                                if let Some(next) = self.take_queued() {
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
        if !accepted && !self.accept(&msg).await? {
            return Ok(());
        }
        self.trace_message(&msg);
        self.emit(json!({"type": "phase_changed", "phase": "initializing"}));

        let id = self.id.clone();
        let project = self.project.clone();
        let (ai, cfg, known_cli_id, design, extension) = api::db(self.server.clone(), move |db| {
            db.execute(
                "INSERT INTO chat_sessions(id,project,title,created) VALUES (?,nullif(?,'__assistant__'),'New Chat',strftime('%Y-%m-%dT%H:%M:%fZ','now')) ON CONFLICT(id) DO NOTHING",
                rusqlite::params![id, project],
            )?;
            let owner: String = db.query_row(
                "SELECT coalesce(project,'__assistant__') FROM chat_sessions WHERE id=?",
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
            let cfg = ai["providers"]["cursor"].clone();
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

        let Some(exe) = resolve_cursor_exe() else {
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
                                self.emit(ev);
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
                            cancelled = true;
                            self.queue_paused = !self.queue.is_empty();
                            let by = v["_cancelBy"].as_str().unwrap_or_else(|| if v["_fromUserSocket"] == true { "ws" } else { "user" });
                            self.cancel_origin = Some(by.to_owned());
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
                            {
                            let (canonical_id, final_text, is_extension, notify_on_done) = {
                                let p = self.preview.lock().unwrap();
                                (
                                    p.canonical.clone().unwrap_or_else(|| self.id.clone()),
                                    (!p.final_text.is_empty()).then(|| p.final_text.clone()),
                                    p.is_extension,
                                    p.notify_on_done,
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
                            if self.accept(&v).await? {
                                self.enqueue(v);
                            }
                        }
                        _ => {}
                    }
                }
            }
        }

        if cancelled {
            let _ = child.kill().await;
            let _ = child.wait().await;
            return Ok(());
        }

        let status = child.wait().await;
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
    let handle=Handle{server:std::sync::Weak::new(),project:"app".into(),project_path:PathBuf::from("/tmp/app"),provider:Provider::Codex,wakes,cards:Default::default(),tab_results:broadcast::channel(1).0,preview,commands,events:broadcast::channel(1).0,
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
        deleted:Arc::new(std::sync::atomic::AtomicBool::new(false)),delete_scope};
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
}

#[cfg(test)]
#[test]
fn chats_cancel_origin_turn_origin_and_answer_approval_work_across_migrated_ids() {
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
        cards,
        tab_results: broadcast::channel(1).0,
        preview,
        commands,
        events,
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
    assert_eq!(chats.answer_provider_card(&handle, "stale-req", &json!({"approved":true}), "telegram").0, "stale");
    assert_eq!(chats.answer_provider_card(&handle, "req-db", &json!({"approved":true,"remember":true}), "assistant_card").0, "stale");

    let (outcome_ai, record_ai) = chats.answer_provider_card(&handle, "req-1", &json!({"approved":true,"remember":true}), "assistant");
    assert_eq!(outcome_ai, "answered");
    assert!(record_ai.is_none(), "AI origin must never record remembered approvals");
    let cmd_ai = commands_rx.try_recv().unwrap();
    assert_eq!(cmd_ai["_answerBy"], "assistant");
    assert_eq!(cmd_ai["_allowRemember"], false);
    // Second settlement of an already-claimed card is refused as stale (no double answer/tally).
    assert_eq!(chats.answer_provider_card(&handle, "req-1", &json!({"approved":true,"remember":true}), "assistant_card").0, "stale");

    let (outcome_ac, record_ac) = chats.answer_provider_card(&handle, "req-1b", &json!({"approved":true,"remember":true}), "assistant_card");
    assert_eq!(outcome_ac, "answered");
    let (proj, path, tool, inp, allow_rem) = record_ac.expect("assistant_card records server-stored request");
    assert_eq!((proj.as_str(), path, tool.as_str(), inp, allow_rem), ("alpha", PathBuf::from("/tmp/alpha"), "Bash", json!({"command":"git status"}), true));
    let cmd_ac = commands_rx.try_recv().unwrap();
    assert_eq!(cmd_ac["_answerBy"], "assistant_card");
    assert_eq!(cmd_ac["_allowRemember"], true);
    assert_eq!(cmd_ac["_rememberRecorded"], true);
    assert_eq!(chats.answer_provider_card(&handle, "req-1b", &json!({"approved":true,"remember":true}), "telegram").0, "stale");

    assert_eq!(chats.answer_provider_card(&handle, "req-2", &json!({"approved":false}), "telegram").0, "answered");
    let cmd = commands_rx.try_recv().unwrap();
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
    for (queued_msg, _) in queue {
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
        cancel_origin: None,
        last_error: None,
        cards,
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
        queue_paused: false,
        held_cards: Vec::new(),
        trace: Mutex::new(crate::session_trace::Recorder::new(
            (*server.home).clone(),
            sid.into(),
            "claude",
            server.vault.scrubber.clone(),
            Box::new(Vec::new),
        )),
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
            let err = open_session(server.clone(), "demo".into(), "9371".into(), provider, policy)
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
        let inbox = CommandInbox { commands: commands_rx, wakes: wakes_rx };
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
        let inbox = CommandInbox { commands: commands_rx, wakes: wakes_rx };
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
