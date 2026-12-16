//! Closes the MCP sign-in cards that no longer ask for anything (TS `mcp-sign-in-card-sweep.ts` and
//! `mcp-sign-in-card-sweep-schedule.ts`, ppm/259): the server was taken out of the configuration the chat's project sees,
//! or it works again (signed in from a terminal, which PPM's own sign-in hook never hears of).
//!
//! A sign-in card is otherwise closed only by a sign-in finished in PPM, so a server moved from the user's configuration
//! to one project's left a card in every other project's chats that nothing could close short of a restart. The
//! configuration is the authority: each project a card names is asked once per sweep (the MCP status probe, cached). A
//! card standing for several chats loses the ones whose project no longer has the server and closes once none is left. A
//! project that cannot be asked leaves its chats on the card, never dropped by guess.
//!
//! When: a minute after the cards start, a minute after a sign-in card is made or names another chat, and every half hour
//! while one is open. Asking a project starts a Claude CLI with every MCP server it configures, so nothing runs while no
//! sign-in card is open, and two sweeps never overlap (one task runs them all).
use serde_json::Value;
use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use super::mcp_sign_in_card::{is_mcp_sign_in_card, mcp_sign_in_chats};

pub const MCP_NOT_CONFIGURED_NOTE: &str = "No longer configured for the chat's project";
pub fn mcp_works_again_note(server: &str) -> String {
    format!("{server} works again")
}
/// What a sign-in card an older PPM filed as an approval says when PPM closes it at start.
pub const LEGACY_SIGN_IN_CARD_NOTE: &str = "Closed: signing in to an MCP server no longer waits on you. Sign in from Settings or the chat when you need it.";

pub const MCP_SIGN_IN_SWEEP_EVERY: Duration = Duration::from_secs(30 * 60);
pub const MCP_SIGN_IN_SWEEP_SOON: Duration = Duration::from_secs(60);

pub type BoxFut<T> = Pin<Box<dyn Future<Output = T> + Send>>;

/// What a sweep reads and writes; the live one is built in `startup.rs`.
pub struct SweepDeps {
    /// The sign-in cards still open.
    pub open_sign_in_cards: Box<dyn Fn() -> Vec<Value> + Send + Sync>,
    /// The card as it is now: asking the projects takes a while, and chats may join it meanwhile.
    pub current: Box<dyn Fn(&str) -> Option<Value> + Send + Sync>,
    /// The folder a chat (`McpSignInChat`) of the card runs in; None when PPM no longer lists its project.
    pub project_path_of: Box<dyn Fn(&Value, &Value) -> Option<String> + Send + Sync>,
    /// The MCP servers (`{name, status}`) a chat in this folder would see. Err when it cannot be asked.
    pub servers_in: Box<dyn Fn(String) -> BoxFut<Result<Vec<Value>, String>> + Send + Sync>,
    /// Whether free memory is too low to start another probe; a project not asked is left as it is.
    pub memory_low: Box<dyn Fn() -> bool + Send + Sync>,
    pub close: Box<dyn Fn(&str, &str) + Send + Sync>,
    /// Keeps only these chats on the card.
    pub keep_chats: Box<dyn Fn(&str, Vec<Value>) + Send + Sync>,
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Verdict {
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
        Some(_) => Verdict::Keep,
    }
}

/// Closes the sign-in cards an older PPM filed as approvals (counted as waiting on the user, with nothing to answer them),
/// when the cards start; answers how many it closed (TS `closeLegacyMcpSignInCards`). `tell` hears each closed card and
/// whether the waiting counts moved.
pub fn close_legacy_mcp_sign_in_cards(db: &mut rusqlite::Connection, now: i64, tell: impl Fn(Value, bool)) -> rusqlite::Result<usize> {
    let answer = serde_json::json!({"by": "ppm", "channel": "ppm", "at": now, "note": LEGACY_SIGN_IN_CARD_NOTE});
    let mut closed = 0;
    for row in super::card_store::list_open(db, &["approval"])? {
        if !super::mcp_sign_in_card::is_legacy_mcp_sign_in_card(&row) {
            continue;
        }
        let moved = super::card_store::cas(db, row["id"].as_str().unwrap_or(""), "open", "resolved", Some(&answer), now)?;
        if let (true, Some(card)) = (moved.ok, moved.card) {
            closed += 1;
            tell(card, moved.waiting_moved);
        }
    }
    Ok(closed)
}

/// One sweep: how many cards it closed and how many it trimmed.
pub async fn sweep(deps: &SweepDeps) -> (usize, usize) {
    let cards: Vec<Value> = (deps.open_sign_in_cards)().into_iter().filter(|c| c["payload"]["mcpServer"].as_str().is_some_and(|s| !s.is_empty())).collect();
    // One question per project, however many cards and chats name it, and one at a time: each starts a CLI. None when it
    // could not be asked (no answer, or too little memory to ask).
    let mut asked: HashMap<String, Option<Vec<Value>>> = HashMap::new();
    let (mut closed, mut trimmed) = (0, 0);
    for card in &cards {
        let server = card["payload"]["mcpServer"].as_str().unwrap_or("");
        let chats = mcp_sign_in_chats(card);
        if chats.is_empty() {
            continue;
        }
        let mut gone: Vec<(String, Verdict)> = Vec::new();
        for chat in &chats {
            let verdict = match (deps.project_path_of)(chat, card) {
                None => Verdict::NotConfigured,
                Some(path) => {
                    if !asked.contains_key(&path) {
                        let answer = if (deps.memory_low)() { None } else { (deps.servers_in)(path.clone()).await.ok() };
                        asked.insert(path.clone(), answer);
                    }
                    verdict_for(server, asked[&path].as_deref())
                }
            };
            if verdict != Verdict::Keep {
                gone.push((chat["sessionId"].as_str().unwrap_or("").to_owned(), verdict));
            }
        }
        if gone.is_empty() {
            continue;
        }
        // Read again: a chat that joined while the projects were asked was not judged, so it stays.
        let id = card["id"].as_str().unwrap_or("");
        let Some(now) = (deps.current)(id).filter(|c| c["status"] == "open") else { continue };
        let kept: Vec<Value> = mcp_sign_in_chats(&now).into_iter().filter(|c| !gone.iter().any(|(g, _)| c["sessionId"] == g.as_str())).collect();
        if kept.is_empty() {
            let note = if gone.iter().any(|(_, v)| *v == Verdict::Works) { mcp_works_again_note(server) } else { MCP_NOT_CONFIGURED_NOTE.to_owned() };
            (deps.close)(id, &note);
            closed += 1;
        } else {
            (deps.keep_chats)(id, kept);
            trimmed += 1;
        }
    }
    (closed, trimmed)
}

/// One sweep, skipped when no sign-in card is open; logs what it did.
async fn run(deps: &SweepDeps) {
    if (deps.open_sign_in_cards)().is_empty() {
        return;
    }
    let (closed, trimmed) = sweep(deps).await;
    if closed > 0 || trimmed > 0 {
        log_info!("assistant-cards", "MCP sign-in cards: {closed} closed, {trimmed} trimmed (no longer configured, or working again)");
    }
}

/// Starts the sweeps in one task (so two never overlap); aborting the task stops them.
pub fn start(deps: Arc<SweepDeps>) -> tokio::task::JoinHandle<()> {
    let mut changes = super::card_store::changes().subscribe();
    tokio::spawn(async move {
        let mut soon = Some(tokio::time::Instant::now() + MCP_SIGN_IN_SWEEP_SOON);
        let mut every = tokio::time::interval_at(tokio::time::Instant::now() + MCP_SIGN_IN_SWEEP_EVERY, MCP_SIGN_IN_SWEEP_EVERY);
        every.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            let due = soon;
            tokio::select! {
                _ = every.tick() => run(&deps).await,
                _ = async { tokio::time::sleep_until(due.unwrap_or_else(tokio::time::Instant::now)).await }, if due.is_some() => {
                    soon = None;
                    run(&deps).await;
                }
                change = changes.recv() => match change {
                    Ok(c) => {
                        if matches!(c.change, "created" | "changed") && c.card["status"] == "open" && is_mcp_sign_in_card(&c.card) && soon.is_none() {
                            soon = Some(tokio::time::Instant::now() + MCP_SIGN_IN_SWEEP_SOON);
                        }
                    }
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {
                        if soon.is_none() {
                            soon = Some(tokio::time::Instant::now() + MCP_SIGN_IN_SWEEP_SOON);
                        }
                    }
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => return,
                },
            }
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::sync::Mutex;

    #[derive(Default)]
    struct World {
        cards: Mutex<Vec<Value>>,
        /// Folder → servers; a folder missing here cannot be asked.
        servers: Mutex<HashMap<String, Vec<Value>>>,
        asked: Mutex<Vec<String>>,
        low: Mutex<bool>,
        closed: Mutex<Vec<(String, String)>>,
        kept: Mutex<Vec<(String, Vec<String>)>>,
        /// A chat that joins card `c1` while the projects are asked.
        joins: Mutex<Option<Value>>,
    }

    fn deps(w: Arc<World>) -> SweepDeps {
        let (a, b, c, d, e, f) = (w.clone(), w.clone(), w.clone(), w.clone(), w.clone(), w.clone());
        SweepDeps {
            open_sign_in_cards: Box::new(move || a.cards.lock().unwrap().iter().filter(|c| c["status"] == "open").cloned().collect()),
            current: Box::new(move |id| {
                let mut cards = b.cards.lock().unwrap();
                let card = cards.iter_mut().find(|c| c["id"] == id)?;
                if let Some(chat) = b.joins.lock().unwrap().take() {
                    card["payload"]["mcpChats"].as_array_mut().unwrap().push(chat);
                }
                Some(card.clone())
            }),
            project_path_of: Box::new(|chat, _card| chat["projectPath"].as_str().filter(|p| !p.starts_with("/gone")).map(str::to_owned)),
            servers_in: Box::new(move |path| {
                let c = c.clone();
                Box::pin(async move {
                    c.asked.lock().unwrap().push(path.clone());
                    c.servers.lock().unwrap().get(&path).cloned().ok_or_else(|| "no answer".to_owned())
                })
            }),
            memory_low: Box::new(move || *d.low.lock().unwrap()),
            close: Box::new(move |id, note| {
                e.closed.lock().unwrap().push((id.to_owned(), note.to_owned()));
                if let Some(c) = e.cards.lock().unwrap().iter_mut().find(|c| c["id"] == id) {
                    c["status"] = json!("resolved");
                }
            }),
            keep_chats: Box::new(move |id, chats| {
                f.kept.lock().unwrap().push((id.to_owned(), chats.iter().map(|c| c["sessionId"].as_str().unwrap().to_owned()).collect()));
            }),
        }
    }

    fn chat(id: &str, path: &str) -> Value {
        json!({"sessionId": id, "projectName": "p", "projectPath": path})
    }
    fn card(id: &str, server: &str, chats: Vec<Value>) -> Value {
        json!({"id": id, "kind": "failed", "status": "open", "sessionId": chats[0]["sessionId"], "payload": {"mcpServer": server, "mcpChats": chats}})
    }
    fn states(list: &[(&str, &str)]) -> Vec<Value> {
        list.iter().map(|(n, s)| json!({"name": n, "status": s})).collect()
    }

    #[tokio::test]
    async fn a_card_closes_when_no_chat_still_has_the_server_and_is_trimmed_otherwise() {
        let w = Arc::new(World::default());
        w.servers.lock().unwrap().extend([
            ("/a".to_owned(), states(&[("vanta", "needs-auth")])),
            ("/b".to_owned(), states(&[("slack", "connected")])),
            ("/c".to_owned(), states(&[("vanta", "disabled"), ("linear", "connected")])),
        ]);
        w.cards.lock().unwrap().extend([
            // /a still needs the sign-in, /b no longer has vanta: trimmed to the /a chat.
            card("c1", "vanta", vec![chat("s1", "/a"), chat("s2", "/b")]),
            // /c disabled it, and a removed project configures nothing: closed as not configured.
            card("c2", "vanta", vec![chat("s3", "/c"), chat("s4", "/gone")]),
            // linear works again in /c.
            card("c3", "linear", vec![chat("s5", "/c")]),
        ]);
        assert_eq!(sweep(&deps(w.clone())).await, (2, 1));
        assert_eq!(*w.kept.lock().unwrap(), [("c1".to_owned(), vec!["s1".to_owned()])]);
        assert_eq!(*w.closed.lock().unwrap(), [("c2".to_owned(), MCP_NOT_CONFIGURED_NOTE.to_owned()), ("c3".to_owned(), "linear works again".to_owned())]);
        // Each project asked once, whatever number of cards name it.
        assert_eq!(*w.asked.lock().unwrap(), ["/a", "/b", "/c"]);
    }

    #[tokio::test]
    async fn a_project_that_cannot_be_asked_keeps_its_chats() {
        let w = Arc::new(World::default());
        w.cards.lock().unwrap().push(card("c1", "vanta", vec![chat("s1", "/unknown")]));
        assert_eq!(sweep(&deps(w.clone())).await, (0, 0));
        // Too little memory: nothing is asked, nothing changes.
        w.servers.lock().unwrap().insert("/unknown".into(), Vec::new());
        *w.low.lock().unwrap() = true;
        assert_eq!(sweep(&deps(w.clone())).await, (0, 0));
        assert_eq!(*w.asked.lock().unwrap(), ["/unknown"]);
    }

    #[tokio::test]
    async fn a_chat_that_joined_meanwhile_stays() {
        let w = Arc::new(World::default());
        w.servers.lock().unwrap().insert("/b".into(), Vec::new());
        w.cards.lock().unwrap().push(card("c1", "vanta", vec![chat("s1", "/b")]));
        *w.joins.lock().unwrap() = Some(chat("s9", "/b"));
        assert_eq!(sweep(&deps(w.clone())).await, (0, 1));
        assert_eq!(*w.kept.lock().unwrap(), [("c1".to_owned(), vec!["s9".to_owned()])]);
    }

    /// TS "when PPM starts": every sign-in card an older PPM filed as an approval closes, and nothing else.
    #[test]
    fn legacy_sign_in_approvals_close_at_start_and_nothing_else() {
        let mut db = super::super::card_store::memory_db();
        let rows = [
            ("00000000-0000-4000-8000-000000000001", "approval", json!({"requestId": "mcp-sign-in:/a:vanta", "answerInPpm": "mcp_sign_in", "mcpServer": "vanta"})),
            ("00000000-0000-4000-8000-000000000002", "approval", json!({"requestId": "r1"})),
            ("00000000-0000-4000-8000-000000000003", "failed", json!({"mcpServer": "vanta"})),
        ];
        for (id, kind, payload) in &rows {
            db.execute(
                "INSERT INTO assistant_cards(id, kind, project_key, session_id, title, body, status, payload_json, created_at, updated_at) VALUES(?1, ?2, '/a', 's1', 't', '', 'open', ?3, 1, 1)",
                rusqlite::params![id, kind, payload.to_string()],
            )
            .unwrap();
        }
        let told = Mutex::new(Vec::new());
        assert_eq!(close_legacy_mcp_sign_in_cards(&mut db, 7, |card, moved| told.lock().unwrap().push((card["id"].clone(), moved))).unwrap(), 1);
        assert_eq!(*told.lock().unwrap(), [(json!(rows[0].0), true)]);
        let status = |id: &str| super::super::card_store::read(&db, id).unwrap().unwrap();
        let closed = status(rows[0].0);
        assert_eq!((closed["status"].as_str(), &closed["answer"]), (Some("resolved"), &json!({"by": "ppm", "channel": "ppm", "at": 7, "note": LEGACY_SIGN_IN_CARD_NOTE})));
        assert_eq!(status(rows[1].0)["status"], "open");
        assert_eq!(status(rows[2].0)["status"], "open");
        // Run again: nothing left to close.
        assert_eq!(close_legacy_mcp_sign_in_cards(&mut db, 8, |_, _| {}).unwrap(), 0);
    }

    #[test]
    fn verdicts() {
        assert_eq!(verdict_for("x", None), Verdict::Keep);
        assert_eq!(verdict_for("x", Some(&states(&[("y", "connected")]))), Verdict::NotConfigured);
        assert_eq!(verdict_for("x", Some(&states(&[("x", "failed")]))), Verdict::Keep);
        assert_eq!(verdict_for("x", Some(&states(&[("x", "pending")]))), Verdict::Keep);
    }
}
