//! The MCP sign-in notice (`mcp-sign-in-card.ts`, `chat-mcp-blocked-calls.ts`, `mcp-sign-in-card-sweep*.ts`).
//!
//! Signing in to an MCP server never waits on the user: they sign in when they need the server, from Settings or the
//! chat's sign-in bar. So the notice is no approval. It is a `failed` card (a tool call failed), outside the waiting
//! counts, never sent to the phone, dismissed with one press, one per server however many chats ran into it
//! (`waiting_cards::raise_mcp_sign_in` makes it). Cards an older PPM made (an `approval` with `answerInPpm:
//! "mcp_sign_in"`) are still recognised, and closed when PPM starts.
//!
//! - [`CallState`]: tells when a chat's call to a server was refused for want of a sign-in, the moment a notice is made.
//! - [`sweep`]: closes the notices that no longer ask for anything (the server left the chat's project's configuration,
//!   or works again), checked a minute after a notice changes and every half hour while one is open ([`start`]).
//! - [`list_route`]: `GET /api/assistant/cards/mcp-sign-in`, the open notices a chat's sign-in bar reads.
use crate::{api, Server};
use rusqlite::{Connection, OptionalExtension};
use serde_json::{json, Value};
use std::{
    collections::{HashMap, HashSet, VecDeque},
    future::Future,
    pin::Pin,
    sync::LazyLock,
    time::Duration,
};

/// The kind a notice is filed under: a call failed, and nothing waits on the user.
pub(crate) const NOTICE_KIND: &str = "failed";
/// What a notice says under its title.
pub(crate) const NOTICE_BODY: &str = "A chat called one of its tools and was refused: the server is not signed in. Sign in from Settings or the chat's sign-in bar when you need it; until then the chat goes on without it.";
pub(crate) const LEGACY_NOTE: &str = "Closed: signing in to an MCP server no longer waits on you. Sign in from Settings or the chat when you need it.";
pub(crate) const NOT_CONFIGURED_NOTE: &str = "No longer configured for the chat's project";
pub(crate) fn works_again_note(server: &str) -> String {
    format!("{server} works again")
}
const SWEEP_EVERY: Duration = Duration::from_secs(30 * 60);
const SWEEP_SOON: Duration = Duration::from_secs(60);

/// A sign-in card made before notices: an approval counted as waiting.
pub(crate) fn is_legacy(card: &Value) -> bool {
    card["kind"] == "approval" && card["payload"]["answerInPpm"] == "mcp_sign_in"
}

/// Whether the card is about an MCP server that needs a sign-in (a notice, or a legacy card).
pub(crate) fn is_notice(card: &Value) -> bool {
    is_legacy(card) || (card["kind"] == NOTICE_KIND && card["payload"]["mcpServer"].as_str().is_some_and(|s| !s.is_empty()))
}

/// The chats a sign-in card stands for. A card made before `mcpChats` existed stands for its own chat only.
pub(crate) fn chats(card: &Value) -> Vec<Value> {
    if let Some(list) = card["payload"]["mcpChats"].as_array().filter(|l| !l.is_empty()) {
        return list.clone();
    }
    let Some(session) = card["sessionId"].as_str().filter(|s| !s.is_empty()) else { return vec![] };
    let project = card["projectName"].as_str().or(card["payload"]["projectName"].as_str());
    let mut chat = json!({"sessionId": session, "projectName": project});
    if let Some(c) = card["payload"]["chat"].as_object() {
        chat["title"] = c.get("title").cloned().unwrap_or(Value::Null);
        chat["providerId"] = c.get("providerId").cloned().unwrap_or(Value::Null);
    }
    vec![chat]
}

/// The prefixes the CLI gives a server's tools (`mcp__<server>__<tool>`), plain and with a claude.ai connector's runs of
/// `_` collapsed and ends trimmed.
#[cfg_attr(not(test), allow(dead_code))] // read by the chat stream once chat/socket.rs calls `CallState::observe`
pub(crate) fn tool_prefixes(server: &str) -> Vec<String> {
    let plain: String = server.chars().map(|c| if c.is_ascii_alphanumeric() || c == '_' || c == '-' { c } else { '_' }).collect();
    let mut collapsed = String::new();
    for c in plain.chars() {
        if !(c == '_' && collapsed.ends_with('_')) {
            collapsed.push(c);
        }
    }
    let collapsed = collapsed.trim_matches('_').to_owned();
    let mut out: Vec<String> = Vec::new();
    for name in [plain, collapsed] {
        if !name.is_empty() && !out.contains(&format!("mcp__{name}__")) {
            out.push(format!("mcp__{name}__"));
        }
    }
    out
}

/// Which of `servers` the tool belongs to; `None` for a tool of none of them (or not an MCP tool).
#[cfg_attr(not(test), allow(dead_code))] // read by the chat stream once chat/socket.rs calls `CallState::observe`
pub(crate) fn server_of_tool(tool: &str, servers: &[String]) -> Option<String> {
    if !tool.starts_with("mcp__") {
        return None;
    }
    servers.iter().find(|s| tool_prefixes(s).iter().any(|p| tool.starts_with(p.as_str()))).cloned()
}

/// Whether an MCP tool's error reads like a lost sign-in. Words only, so a match is a reason to ask the CLI, never a
/// notice by itself.
#[cfg_attr(not(test), allow(dead_code))] // read by the chat stream once chat/socket.rs calls `CallState::observe`
pub(crate) fn looks_like_auth_failure(text: &str) -> bool {
    static RE: LazyLock<regex::Regex> = LazyLock::new(|| {
        regex::Regex::new(r"(?i)\b401\b[^\n]{0,40}\b(?:unauthori|auth)|unauthori[sz]ed|unauthenticated|needs[- ]auth|not (?:signed in|authenticated)|not_authed|invalid_auth|authentication (?:required|failed)|invalid[_ ]token|bad credentials|token (?:has )?expired|re-?authenticate").unwrap()
    });
    let head: String = text.chars().take(4000).collect();
    RE.is_match(&head)
}

/// PPM's own MCP servers: no OAuth, so never a sign-in to ask for.
#[cfg_attr(not(test), allow(dead_code))] // read by the chat stream once chat/socket.rs calls `CallState::observe`
pub(crate) fn is_ppm_own_server(name: &str) -> bool {
    name.len() > 3 && name[..3].eq_ignore_ascii_case("ppm") && matches!(name.as_bytes()[3], b'-' | b'_')
}

/// The most in-flight MCP calls remembered; past it the oldest are forgotten.
#[cfg_attr(not(test), allow(dead_code))] // read by the chat stream once chat/socket.rs calls `CallState::observe`
const IN_FLIGHT_MAX: usize = 200;

/// One chat's MCP calls, as far as sign-ins go: the servers its CLI reported at init, the calls still waiting for a
/// result, the servers already told about (once per chat while PPM runs) and those already checked with the CLI.
#[cfg_attr(not(test), allow(dead_code))] // read by the chat stream once chat/socket.rs calls `CallState::observe`
#[derive(Default)]
pub(crate) struct CallState {
    pub(crate) needs_auth: Vec<String>,
    pub(crate) connected: Vec<String>,
    in_flight: VecDeque<(String, String)>,
    noticed: HashSet<String>,
    checked: HashSet<String>,
}

/// What an event says: calls `refused` for want of a sign-in (each told once), or calls whose error `suspect`s one, to
/// be checked with the CLI (each checked once).
#[cfg_attr(not(test), allow(dead_code))] // read by the chat stream once chat/socket.rs calls `CallState::observe`
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct Blocked {
    pub(crate) refused: Vec<String>,
    pub(crate) suspect: Vec<String>,
}

#[cfg_attr(not(test), allow(dead_code))] // read by the chat stream once chat/socket.rs calls `CallState::observe`
impl CallState {
    fn told(&mut self, server: &str) -> Vec<String> {
        if is_ppm_own_server(server) || !self.noticed.insert(server.to_owned()) {
            return vec![];
        }
        vec![server.to_owned()]
    }

    /// A call refused for want of a sign-in, confirmed by the CLI: told once.
    pub(crate) fn confirm(&mut self, server: &str) -> Vec<String> {
        self.told(server)
    }

    /// Signed in again: a later refusal is news once more.
    pub(crate) fn signed_in(&mut self, server: &str) {
        self.noticed.remove(server);
        self.checked.remove(server);
    }

    /// Reads one stream event (`tool_use` / `tool_result`, as the chat's clients get them).
    pub(crate) fn observe(&mut self, ev: &Value) -> Blocked {
        match ev["type"].as_str() {
            Some("tool_use") => {
                let Some(tool) = ev["tool"].as_str().filter(|t| t.starts_with("mcp__")) else { return Blocked::default() };
                if let Some(server) = server_of_tool(tool, &self.needs_auth) {
                    return Blocked { refused: self.told(&server), suspect: vec![] };
                }
                if let Some(id) = ev["toolUseId"].as_str() {
                    self.in_flight.push_back((id.to_owned(), tool.to_owned()));
                    if self.in_flight.len() > IN_FLIGHT_MAX {
                        self.in_flight.pop_front();
                    }
                }
                Blocked::default()
            }
            Some("tool_result") => {
                let Some(id) = ev["toolUseId"].as_str() else { return Blocked::default() };
                let Some(at) = self.in_flight.iter().position(|(i, _)| i == id) else { return Blocked::default() };
                let (_, tool) = self.in_flight.remove(at).unwrap();
                let output = ev["output"].as_str().map(str::to_owned).unwrap_or_else(|| ev["output"].to_string());
                if ev["isError"] != true || !looks_like_auth_failure(&output) {
                    return Blocked::default();
                }
                let all: Vec<String> = self.connected.iter().chain(&self.needs_auth).cloned().collect();
                let Some(server) = server_of_tool(&tool, &all) else { return Blocked::default() };
                if is_ppm_own_server(&server) || self.noticed.contains(&server) || !self.checked.insert(server.clone()) {
                    return Blocked::default();
                }
                Blocked { refused: vec![], suspect: vec![server] }
            }
            _ => Blocked::default(),
        }
    }
}

const SELECT: &str = "SELECT c.*,p.name AS project_name FROM assistant_cards c LEFT JOIN projects p ON p.path=c.project_key";

/// The open notice of `server`, the one a chat that runs into it joins.
pub(crate) fn open_notice(db: &Connection, server: &str) -> Option<Value> {
    db.query_row(
        &format!(
            "{SELECT} WHERE c.status='open' AND c.kind=?1
               AND json_extract(CASE WHEN json_valid(c.payload_json) THEN c.payload_json END,'$.mcpServer')=?2
             ORDER BY c.created_at LIMIT 1"
        ),
        rusqlite::params![NOTICE_KIND, server],
        super::cards::render,
    )
    .optional()
    .ok()
    .flatten()
}

/// Every open sign-in card (notices and legacy cards), oldest first.
pub(crate) fn open_cards(db: &Connection) -> rusqlite::Result<Vec<Value>> {
    let mut q = db.prepare(&format!("{SELECT} WHERE c.status='open' AND c.kind IN ('failed','approval') ORDER BY c.created_at,c.rowid"))?;
    let rows = q.query_map([], super::cards::render)?.collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows.into_iter().filter(is_notice).collect())
}

/// `GET /api/assistant/cards/mcp-sign-in`: the open notices (oldest first). They wait on nobody, so `/cards/open` leaves
/// them out; a chat's sign-in bar reads them to show a server a call of that chat was refused for.
pub(crate) async fn list_route(axum::extract::State(s): axum::extract::State<Server>) -> api::Reply {
    api::db(s, |db| {
        let cards: Vec<Value> = open_cards(db)?.into_iter().filter(|c| c["kind"] == NOTICE_KIND).collect();
        Ok(api::ok(json!({ "cards": cards })))
    })
    .await
}

/// Moves an open card to `resolved` with `answer` and tells every screen.
async fn close_card(s: &Server, id: &str, answer: Value) -> bool {
    let id_owned = id.to_owned();
    let moved = api::db(s.clone(), move |db| {
        Ok(super::card_store::cas(db, &id_owned, "open", "resolved", Some(&answer), super::startup::now_ms())?)
    })
    .await;
    match moved {
        Ok(m) if m.ok => {
            if let Some(card) = m.card {
                super::card_store::announce(s, &card, m.waiting_moved, "changed").await;
            }
            true
        }
        _ => false,
    }
}

fn answer(by: &str, note: &str) -> Value {
    json!({"by": by, "channel": "ppm", "at": super::startup::now_ms(), "note": note})
}

/// A card's verdict for one chat: still needs a sign-in, no longer configured, or works again.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Verdict {
    Keep,
    NotConfigured,
    Works,
}

fn verdict_for(server: &str, servers: Option<&[Value]>) -> Verdict {
    let Some(servers) = servers else { return Verdict::Keep };
    match servers.iter().find(|s| s["name"] == server) {
        None => Verdict::NotConfigured,
        Some(s) if s["status"] == "disabled" => Verdict::NotConfigured,
        Some(s) if s["status"] == "connected" => Verdict::Works,
        _ => Verdict::Keep,
    }
}

type BoxFut<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// What a sweep reads and changes; the live server by default, swapped in tests.
pub(crate) trait SweepDeps: Sync {
    fn open_cards(&self) -> Vec<Value>;
    /// The card as it is now: asking the projects takes a while, and chats may join it meanwhile.
    fn current(&self, id: &str) -> Option<Value>;
    /// The folder a chat of `card` runs in; `None` once PPM lists none of its projects.
    fn project_path_of(&self, chat: &Value, card: &Value) -> Option<String>;
    /// The MCP servers a chat in `path` would see; `None` when it cannot be asked (no answer, or memory too low).
    fn servers_in<'a>(&'a self, path: &'a str) -> BoxFut<'a, Option<Vec<Value>>>;
    fn close<'a>(&'a self, id: &'a str, note: &'a str) -> BoxFut<'a, ()>;
    fn keep_chats<'a>(&'a self, id: &'a str, chats: Vec<Value>) -> BoxFut<'a, ()>;
}

/// Closes the notices that no longer ask for anything, and trims a notice's chats whose project no longer has the
/// server. Each project is asked once per sweep, one at a time (each question starts a Claude CLI). Answers how many it
/// closed and how many it trimmed.
pub(crate) async fn sweep(deps: &dyn SweepDeps) -> (usize, usize) {
    let mut asked: HashMap<String, Option<Vec<Value>>> = HashMap::new();
    let (mut closed, mut trimmed) = (0, 0);
    for card in deps.open_cards() {
        let Some(server) = card["payload"]["mcpServer"].as_str().filter(|s| !s.is_empty()).map(str::to_owned) else { continue };
        let list = chats(&card);
        if list.is_empty() {
            continue;
        }
        let mut gone: HashMap<String, Verdict> = HashMap::new();
        for chat in &list {
            let verdict = match deps.project_path_of(chat, &card) {
                None => Verdict::NotConfigured,
                Some(path) => {
                    if !asked.contains_key(&path) {
                        let answer = deps.servers_in(&path).await;
                        asked.insert(path.clone(), answer);
                    }
                    verdict_for(&server, asked[&path].as_deref())
                }
            };
            if verdict != Verdict::Keep {
                gone.insert(chat["sessionId"].as_str().unwrap_or("").to_owned(), verdict);
            }
        }
        if gone.is_empty() {
            continue;
        }
        // Read again: a chat that joined while the projects were asked was not judged, so it stays.
        let id = card["id"].as_str().unwrap_or("").to_owned();
        let Some(now) = deps.current(&id).filter(|c| c["status"] == "open") else { continue };
        let kept: Vec<Value> = chats(&now).into_iter().filter(|c| !gone.contains_key(c["sessionId"].as_str().unwrap_or(""))).collect();
        if kept.is_empty() {
            let note = if gone.values().any(|v| *v == Verdict::Works) { works_again_note(&server) } else { NOT_CONFIGURED_NOTE.to_owned() };
            deps.close(&id, &note).await;
            closed += 1;
        } else {
            deps.keep_chats(&id, kept).await;
            trimmed += 1;
        }
    }
    (closed, trimmed)
}

struct Live(Server);

impl Live {
    fn db(&self) -> Option<crate::storage::Db> {
        crate::storage::open_known(&self.0.home, Some(self.0.db_id)).ok()
    }
}

impl SweepDeps for Live {
    fn open_cards(&self) -> Vec<Value> {
        self.db().and_then(|db| open_cards(&db).ok()).unwrap_or_default()
    }
    fn current(&self, id: &str) -> Option<Value> {
        let db = self.db()?;
        super::card_store::read(&db, id).ok().flatten()
    }
    /// The chat's recorded folder while PPM still lists that project, else (a card made before chats were recorded) the
    /// project the card was filed under, else the project of that name.
    fn project_path_of(&self, chat: &Value, card: &Value) -> Option<String> {
        let db = self.db()?;
        let mut q = db.prepare("SELECT name,path FROM projects").ok()?;
        let projects: Vec<(String, String)> = q.query_map([], |r| Ok((r.get(0)?, r.get(1)?))).ok()?.flatten().collect();
        let key = crate::chat::remembered_approvals::project_key;
        if let Some(path) = chat["projectPath"].as_str().filter(|p| !p.is_empty()) {
            return projects.iter().find(|(_, p)| key(p) == key(path)).map(|(_, p)| p.clone());
        }
        if let (Some(filed), true) = (card["projectKey"].as_str(), chat["sessionId"] == card["sessionId"]) {
            if let Some((_, p)) = projects.iter().find(|(_, p)| key(p) == key(filed)) {
                return Some(p.clone());
            }
        }
        let name = chat["projectName"].as_str()?;
        projects.into_iter().find(|(n, _)| n == name).map(|(_, p)| p)
    }
    fn servers_in<'a>(&'a self, path: &'a str) -> BoxFut<'a, Option<Vec<Value>>> {
        Box::pin(async move {
            if memory_low(&self.0).await {
                return None;
            }
            crate::basic::mcp_auth::servers_in(&self.0, path).await.ok()
        })
    }
    fn close<'a>(&'a self, id: &'a str, note: &'a str) -> BoxFut<'a, ()> {
        Box::pin(async move {
            close_card(&self.0, id, answer("ppm", note)).await;
        })
    }
    fn keep_chats<'a>(&'a self, id: &'a str, chats: Vec<Value>) -> BoxFut<'a, ()> {
        Box::pin(async move {
            let id_owned = id.to_owned();
            let updated = api::db(self.0.clone(), move |db| {
                let raw: Option<String> =
                    db.query_row("SELECT payload_json FROM assistant_cards WHERE id=?1 AND status='open'", [&id_owned], |r| r.get(0)).optional()?;
                let Some(raw) = raw else { return Ok(None) };
                let mut payload: Value = serde_json::from_str(&raw).ok().filter(Value::is_object).unwrap_or_else(|| json!({}));
                payload["mcpChats"] = json!(chats);
                let n = db.execute(
                    "UPDATE assistant_cards SET payload_json=?1,updated_at=?2 WHERE id=?3 AND status='open'",
                    rusqlite::params![payload.to_string(), super::startup::now_ms(), id_owned],
                )?;
                Ok(if n > 0 { super::card_store::read(db, &id_owned)? } else { None })
            })
            .await;
            if let Ok(Some(card)) = updated {
                super::card_store::announce(&self.0, &card, false, "changed").await;
            }
        })
    }
}

/// Free commit under the user's block threshold (Settings → AI Provider): no probe starts then.
async fn memory_low(s: &Server) -> bool {
    let block = api::db(s.clone(), |db| {
        let raw: Option<String> = db.query_row("SELECT value FROM settings WHERE key='ai'", [], |r| r.get(0)).optional()?;
        let ai: Value = serde_json::from_str(raw.as_deref().unwrap_or("{}")).unwrap_or(Value::Null);
        Ok(crate::memory_guard::config::memory_guard_settings(&ai).block_free_gb)
    })
    .await
    .unwrap_or(crate::memory_guard::config::DEFAULT_MEMORY_BLOCK_FREE_GB);
    let free = tokio::task::spawn_blocking(|| crate::metrics::read_system_commit().map(|c| c.free_mb)).await.ok().flatten();
    free.is_some_and(|mb| crate::memory_guard::config::below_free_gb(mb, block))
}

/// Closes the sign-in cards an older PPM filed as approvals; answers how many it closed.
async fn close_legacy(s: &Server) -> usize {
    let ids: Vec<String> = Live(s.clone()).open_cards().into_iter().filter(is_legacy).filter_map(|c| c["id"].as_str().map(str::to_owned)).collect();
    let mut closed = 0;
    for id in ids {
        if close_card(s, &id, answer("ppm", LEGACY_NOTE)).await {
            closed += 1;
        }
    }
    closed
}

/// A server signed in to from any screen: every notice about it (and a legacy card) is settled.
pub(crate) async fn signed_in(s: &Server, server: &str) {
    let ids: Vec<String> = Live(s.clone())
        .open_cards()
        .into_iter()
        .filter(|c| c["payload"]["mcpServer"] == server)
        .filter_map(|c| c["id"].as_str().map(str::to_owned))
        .collect();
    for id in ids {
        close_card(s, &id, answer("user", &format!("Signed in to {server}"))).await;
    }
}

/// Closes the legacy cards, then checks the notices a minute after one is made or names another chat, and every half
/// hour while one is open. Nothing runs while no notice is open, and two sweeps never overlap (one task runs them).
pub(crate) fn start(s: Server) {
    tokio::spawn(async move {
        let legacy = close_legacy(&s).await;
        if legacy > 0 {
            log_info!("assistant-cards", "{legacy} MCP sign-in card(s) closed: signing in no longer waits on the user");
        }
        let mut changes = super::card_store::changes().subscribe();
        let mut every = tokio::time::interval(SWEEP_EVERY);
        every.tick().await;
        let mut soon: Option<tokio::time::Instant> = Some(tokio::time::Instant::now() + SWEEP_SOON);
        loop {
            let wait = soon.map_or_else(|| Box::pin(std::future::pending()) as Pin<Box<dyn Future<Output = ()> + Send>>, |at| Box::pin(tokio::time::sleep_until(at)));
            tokio::select! {
                _ = every.tick() => {}
                _ = wait => { soon = None; }
                change = changes.recv() => {
                    match change {
                        Ok(c) if matches!(c.change, "created" | "changed") && c.card["status"] == "open" && is_notice(&c.card) => {
                            soon.get_or_insert(tokio::time::Instant::now() + SWEEP_SOON);
                        }
                        Err(tokio::sync::broadcast::error::RecvError::Closed) => return,
                        _ => {}
                    }
                    continue;
                }
            }
            let live = Live(s.clone());
            if live.open_cards().is_empty() {
                continue;
            }
            let (closed, trimmed) = sweep(&live).await;
            if closed > 0 || trimmed > 0 {
                log_info!("assistant-cards", "MCP sign-in cards: {closed} closed, {trimmed} trimmed (no longer configured, or working again)");
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    #[test]
    fn tells_a_notice_and_a_legacy_card_from_any_other_card() {
        assert!(is_notice(&json!({"kind":"failed","payload":{"mcpServer":"vanta"}})));
        assert!(is_notice(&json!({"kind":"approval","payload":{"answerInPpm":"mcp_sign_in"}})));
        assert!(is_legacy(&json!({"kind":"approval","payload":{"answerInPpm":"mcp_sign_in"}})));
        assert!(!is_notice(&json!({"kind":"failed","payload":{"detected":true}})));
        assert!(!is_notice(&json!({"kind":"approval","payload":{"mcpServer":"vanta"}})));
    }

    #[test]
    fn a_card_without_mcp_chats_stands_for_its_own_chat() {
        let card = json!({"sessionId":"s1","projectName":"alpha","payload":{"chat":{"title":"T","providerId":"claude"}}});
        assert_eq!(chats(&card), vec![json!({"sessionId":"s1","projectName":"alpha","title":"T","providerId":"claude"})]);
        let listed = json!({"sessionId":"s1","payload":{"mcpChats":[{"sessionId":"a"},{"sessionId":"b"}]}});
        assert_eq!(chats(&listed).len(), 2);
        assert!(chats(&json!({"payload":{}})).is_empty());
    }

    #[test]
    fn a_tool_is_matched_to_its_server_by_the_clis_prefixes() {
        assert_eq!(tool_prefixes("claude.ai Vanta"), vec!["mcp__claude_ai_Vanta__".to_owned()]);
        assert_eq!(tool_prefixes("__a..b__"), vec!["mcp____a__b____".to_owned(), "mcp__a_b__".to_owned()]);
        let servers = vec!["linear".to_owned(), "claude.ai Vanta".to_owned()];
        assert_eq!(server_of_tool("mcp__linear__list_issues", &servers).as_deref(), Some("linear"));
        assert_eq!(server_of_tool("mcp__claude_ai_Vanta__tests", &servers).as_deref(), Some("claude.ai Vanta"));
        assert_eq!(server_of_tool("Bash", &servers), None);
        assert_eq!(server_of_tool("mcp__slack__post", &servers), None);
    }

    #[test]
    fn auth_failure_words_and_ppms_own_servers() {
        for t in ["HTTP 401 Unauthorized", "invalid_auth", "Bad credentials", "Your token has expired, please re-authenticate", "UNAUTHENTICATED"] {
            assert!(looks_like_auth_failure(t), "{t}");
        }
        for t in ["no such table", "404 not found", "timeout"] {
            assert!(!looks_like_auth_failure(t), "{t}");
        }
        assert!(is_ppm_own_server("ppm-db") && is_ppm_own_server("PPM_sessions"));
        assert!(!is_ppm_own_server("ppmx") && !is_ppm_own_server("linear") && !is_ppm_own_server("ppm"));
    }

    #[test]
    fn a_call_to_a_needs_auth_server_is_refused_once_per_chat() {
        let mut st = CallState { needs_auth: vec!["linear".into()], ..Default::default() };
        let call = json!({"type":"tool_use","tool":"mcp__linear__list","toolUseId":"t1"});
        assert_eq!(st.observe(&call).refused, vec!["linear".to_owned()]);
        assert_eq!(st.observe(&call), Blocked::default());
        st.signed_in("linear");
        assert_eq!(st.observe(&call).refused, vec!["linear".to_owned()]);
        // PPM's own server is never told.
        let mut own = CallState { needs_auth: vec!["ppm-db".into()], ..Default::default() };
        assert_eq!(own.observe(&json!({"type":"tool_use","tool":"mcp__ppm-db__db_query","toolUseId":"t"})), Blocked::default());
    }

    #[test]
    fn an_unauthorized_looking_error_of_a_connected_server_is_only_a_suspicion_checked_once() {
        let mut st = CallState { connected: vec!["github".into(), "ppm-db".into()], ..Default::default() };
        st.observe(&json!({"type":"tool_use","tool":"mcp__github__search","toolUseId":"a"}));
        let suspect = st.observe(&json!({"type":"tool_result","toolUseId":"a","isError":true,"output":"401 Unauthorized: auth required"}));
        assert_eq!(suspect, Blocked { refused: vec![], suspect: vec!["github".into()] });
        st.observe(&json!({"type":"tool_use","tool":"mcp__github__search","toolUseId":"b"}));
        assert_eq!(st.observe(&json!({"type":"tool_result","toolUseId":"b","isError":true,"output":"401 Unauthorized"})), Blocked::default());
        assert_eq!(st.confirm("github"), vec!["github".to_owned()]);
        assert!(st.confirm("github").is_empty());
        // A database's password error through PPM's own server, a result that is no error, a call never seen.
        st.observe(&json!({"type":"tool_use","tool":"mcp__ppm-db__db_query","toolUseId":"c"}));
        assert_eq!(st.observe(&json!({"type":"tool_result","toolUseId":"c","isError":true,"output":"password authentication failed"})), Blocked::default());
        assert_eq!(st.observe(&json!({"type":"tool_result","toolUseId":"zz","isError":true,"output":"401 Unauthorized"})), Blocked::default());
    }

    struct Fake {
        cards: Mutex<Vec<Value>>,
        servers: HashMap<String, Option<Vec<Value>>>,
        asked: Mutex<Vec<String>>,
        /// A chat that joins the first card while its projects are asked.
        joins: Mutex<Option<Value>>,
        closed: Mutex<Vec<(String, String)>>,
    }

    impl SweepDeps for Fake {
        fn open_cards(&self) -> Vec<Value> {
            self.cards.lock().unwrap().clone()
        }
        fn current(&self, id: &str) -> Option<Value> {
            self.cards.lock().unwrap().iter().find(|c| c["id"] == id).cloned()
        }
        fn project_path_of(&self, chat: &Value, _: &Value) -> Option<String> {
            chat["projectPath"].as_str().filter(|p| *p != "/gone").map(str::to_owned)
        }
        fn servers_in<'a>(&'a self, path: &'a str) -> BoxFut<'a, Option<Vec<Value>>> {
            Box::pin(async move {
                self.asked.lock().unwrap().push(path.to_owned());
                if let Some(chat) = self.joins.lock().unwrap().take() {
                    let mut cards = self.cards.lock().unwrap();
                    cards[0]["payload"]["mcpChats"].as_array_mut().unwrap().push(chat);
                }
                self.servers.get(path).cloned().flatten()
            })
        }
        fn close<'a>(&'a self, id: &'a str, note: &'a str) -> BoxFut<'a, ()> {
            Box::pin(async move {
                self.closed.lock().unwrap().push((id.to_owned(), note.to_owned()));
                self.cards.lock().unwrap().retain(|c| c["id"] != id);
            })
        }
        fn keep_chats<'a>(&'a self, id: &'a str, chats: Vec<Value>) -> BoxFut<'a, ()> {
            Box::pin(async move {
                let mut cards = self.cards.lock().unwrap();
                if let Some(c) = cards.iter_mut().find(|c| c["id"] == id) {
                    c["payload"]["mcpChats"] = json!(chats);
                }
            })
        }
    }

    fn chat(id: &str, path: &str) -> Value {
        json!({"sessionId": id, "projectName": "p", "projectPath": path})
    }
    fn card(id: &str, server: &str, chats: Vec<Value>) -> Value {
        json!({"id": id, "kind": "failed", "status": "open", "sessionId": chats[0]["sessionId"], "payload": {"mcpServer": server, "mcpChats": chats}})
    }
    fn fake(cards: Vec<Value>, servers: Vec<(&str, Option<Vec<Value>>)>) -> Fake {
        Fake {
            cards: Mutex::new(cards),
            servers: servers.into_iter().map(|(p, s)| (p.to_owned(), s)).collect(),
            asked: Mutex::default(),
            joins: Mutex::default(),
            closed: Mutex::default(),
        }
    }

    #[tokio::test]
    async fn a_notice_closes_once_no_chat_needs_it_and_keeps_the_chats_that_still_do() {
        let needs = Some(vec![json!({"name":"vanta","status":"needs-auth"})]);
        let works = Some(vec![json!({"name":"vanta","status":"connected"})]);
        let gone = Some(vec![json!({"name":"other","status":"connected"})]);
        let f = fake(
            vec![card("c1", "vanta", vec![chat("a", "/a"), chat("b", "/b")]), card("c2", "vanta", vec![chat("c", "/c")])],
            vec![("/a", gone), ("/b", needs), ("/c", works)],
        );
        assert_eq!(sweep(&f).await, (1, 1));
        assert_eq!(f.closed.lock().unwrap().clone(), vec![("c2".to_owned(), "vanta works again".to_owned())]);
        assert_eq!(chats(&f.current("c1").unwrap()), vec![chat("b", "/b")]);
    }

    #[tokio::test]
    async fn a_project_that_cannot_be_asked_keeps_its_chats_and_a_removed_one_lets_them_go() {
        let f = fake(vec![card("c1", "vanta", vec![chat("a", "/a")])], vec![("/a", None)]);
        assert_eq!(sweep(&f).await, (0, 0));
        let f = fake(vec![card("c1", "vanta", vec![chat("a", "/gone")])], vec![]);
        assert_eq!(sweep(&f).await, (1, 0));
        assert_eq!(f.closed.lock().unwrap()[0].1, NOT_CONFIGURED_NOTE);
    }

    #[tokio::test]
    async fn a_chat_that_joins_while_projects_are_asked_stays_and_each_project_is_asked_once() {
        let gone = Some(vec![]);
        let f = fake(vec![card("c1", "vanta", vec![chat("a", "/a"), chat("a2", "/a")])], vec![("/a", gone)]);
        *f.joins.lock().unwrap() = Some(chat("late", "/z"));
        assert_eq!(sweep(&f).await, (0, 1));
        assert_eq!(chats(&f.current("c1").unwrap()), vec![chat("late", "/z")]);
        assert_eq!(f.asked.lock().unwrap().clone(), vec!["/a".to_owned()]);
    }

    #[test]
    fn the_route_lists_only_open_notices() {
        let db = super::super::card_store::memory_db();
        let insert = |id: &str, kind: &str, status: &str, payload: Value| {
            db.execute(
                "INSERT INTO assistant_cards(id,kind,project_key,session_id,title,body,payload_json,status,wake,created_at,updated_at) VALUES(?1,?2,'/p','s','t','',?3,?4,'none',1,1)",
                rusqlite::params![id, kind, payload.to_string(), status],
            )
            .unwrap();
        };
        insert("n1", "failed", "open", json!({"mcpServer":"vanta"}));
        insert("n2", "failed", "resolved", json!({"mcpServer":"vanta"}));
        insert("r1", "failed", "open", json!({"detected":true}));
        insert("l1", "approval", "open", json!({"answerInPpm":"mcp_sign_in","mcpServer":"vanta"}));
        let ids: Vec<String> = open_cards(&db).unwrap().iter().map(|c| c["id"].as_str().unwrap().to_owned()).collect();
        assert_eq!(ids, vec!["n1".to_owned(), "l1".to_owned()]);
        assert_eq!(open_notice(&db, "vanta").unwrap()["id"], "n1");
        assert!(open_notice(&db, "linear").is_none());
    }
}
