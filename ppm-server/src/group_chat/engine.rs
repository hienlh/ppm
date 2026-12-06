use super::{group, launch_directory, members, rows, MESSAGE};
use crate::{api, chat::internal_turn::{self, Origin, Request}, Server};
use rusqlite::params;
use serde_json::{json, Value};
use std::{
    collections::{HashMap, VecDeque},
    path::Path,
    sync::{Arc, Mutex},
};
use tokio::sync::{broadcast, watch};

struct Burst {
    replay: VecDeque<Value>,
    stop: watch::Sender<bool>,
    queued: Option<String>,
}
struct Inner {
    events: broadcast::Sender<(String, Value)>,
    active: Mutex<HashMap<String, Burst>>,
    writes: tokio::sync::Mutex<()>,
    /// Member chats made in this process (TS `aliveSessions`): reused by the next burst, archived after a restart.
    alive: Mutex<std::collections::HashSet<String>>,
}
#[derive(Clone)]
pub struct Runs(Arc<Inner>);
impl Default for Runs {
    fn default() -> Self {
        Self(Arc::new(Inner {
            events: broadcast::channel(512).0,
            active: Default::default(),
            writes: Default::default(),
            alive: Default::default(),
        }))
    }
}
impl Runs {
    pub(super) fn subscribe(&self, id: &str) -> (broadcast::Receiver<(String, Value)>, Vec<Value>) {
        let active = self.0.active.lock().unwrap();
        let replay = active
            .get(id)
            .map(|b| b.replay.iter().cloned().collect())
            .unwrap_or_default();
        (self.0.events.subscribe(), replay)
    }
    pub(super) fn is_alive(&self, session: &str) -> bool {
        self.0.alive.lock().unwrap().contains(session)
    }
    pub(super) fn mark_alive(&self, session: &str) {
        self.0.alive.lock().unwrap().insert(session.to_owned());
    }
    pub(super) fn forget_alive(&self, session: &str) {
        self.0.alive.lock().unwrap().remove(session);
    }
    fn emit(&self, id: &str, frame: Value) {
        let mut active = self.0.active.lock().unwrap();
        if let Some(b) = active.get_mut(id) {
            if b.replay.len() == 256 {
                b.replay.pop_front();
            }
            b.replay.push_back(frame.clone());
        }
        let _ = self.0.events.send((id.into(), frame));
    }
}

// Allocate before launching a parallel batch. Other user messages can arrive
// while providers run, so the reservation must survive separate transactions.
fn reserve(db: &rusqlite::Connection, group: &str, count: usize) -> rusqlite::Result<i64> {
    db.query_row(
        "INSERT INTO chat_group_turn_counters(group_id,next_index)
        SELECT ?1,coalesce(max(turn_index)+1,0)+?2 FROM chat_group_messages WHERE group_id=?1
        ON CONFLICT(group_id) DO UPDATE SET next_index=max(next_index+?2,excluded.next_index)
        RETURNING next_index-?2",
        params![group, count as i64],
        |r| r.get(0),
    )
}

fn append(
    db: &rusqlite::Connection,
    id: &str,
    from: &str,
    text: &str,
    session: Option<&str>,
    index: i64,
) -> Result<Value, api::Failure> {
    let summary = if session.is_some() {
        let para = text.split("\n\n").next().unwrap_or("").trim();
        if para.chars().count() > 600 {
            format!("{}…", para.chars().take(600).collect::<String>().trim_end())
        } else {
            para.to_owned()
        }
    } else {
        text.into()
    };
    let key = uuid::Uuid::new_v4().to_string();
    db.execute("INSERT INTO chat_group_messages(id,group_id,from_member,kind,summary,full_session_ref,data,turn_index) VALUES (?1,?2,?3,'chat',?4,?5,?6,?7)",
        params![key,id,from,summary,session,session.map(|_|json!({"full":text}).to_string()),index])?;
    Ok(rows(db, &format!("{MESSAGE} WHERE id=?"), [key])?.remove(0))
}

pub(super) async fn start(s: Server, id: String, content: String) -> Result<(), api::Failure> {
    launch(s, id, Some(content)).await
}

pub(super) async fn resume(s: Server, id: String) -> Result<(), api::Failure> {
    launch(s, id, None).await
}

async fn launch(s: Server, id: String, input: Option<String>) -> Result<(), api::Failure> {
    let runs = s.group_runs.clone();
    let _guard = runs.0.writes.lock().await;
    let key = id.clone();
    let already_running = runs.0.active.lock().unwrap().contains_key(&id);
    let resume = input.is_none();
    let burst = api::db(s.clone(), move |db| {
        let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let record = group(&tx, &key)?;
        if resume && already_running {
            return Ok(None);
        }
        let (content, message) = match input {
            Some(text) => {
                let message = append(&tx, &key, "user", &text, None, reserve(&tx, &key, 1)?)?;
                (text, Some(message))
            }
            None => {
                let last = rows(
                    &tx,
                    &format!("{MESSAGE} WHERE group_id=? ORDER BY seq DESC LIMIT 1"),
                    [&key],
                )?
                .pop();
                let Some(last) = last.filter(|m| m["fromMember"] == "user") else {
                    tx.execute("UPDATE chat_groups SET status='idle' WHERE id=?", [&key])?;
                    tx.commit()?;
                    return Ok(None);
                };
                (
                    last["summary"].as_str().unwrap_or_default().to_owned(),
                    None,
                )
            }
        };
        let cwd = launch_directory(&record)?;
        let cap = record["maxTurns"].as_u64().unwrap_or(0) as usize;
        let roster = members(&tx, &key)?;
        if roster.is_empty() {
            return Err(api::bad("group has no members"));
        }

        tx.execute("UPDATE chat_groups SET status='active' WHERE id=?", [key])?;
        tx.commit()?;
        Ok(Some((cwd, roster, cap, content, message, record)))
    })
    .await?;
    let Some((cwd, roster, cap, content, message, record)) = burst else {
        return Ok(());
    };
    let (stop, rx) = watch::channel(false);
    let queued = {
        let mut active = runs.0.active.lock().unwrap();
        if let Some(b) = active.get_mut(&id) {
            b.queued = Some(content.clone());
            true
        } else {
            active.insert(
                id.clone(),
                Burst {
                    stop,
                    replay: Default::default(),
                    queued: None,
                },
            );
            false
        }
    };
    if let Some(message) = message {
        runs.emit(&id, json!({"type":"group_message","message":message}));
    }
    if !queued {
        tokio::spawn(async move {
            let mut text = content;
            let mut stop = rx;
            let mut roster = roster;
            loop {
                // TS `runBurst`: every member has a chat alive in this process, and the burst has a router chat of its own.
                let mut router = None;
                let mut running: Vec<String> = Vec::new();
                let reply = async {
                    roster = super::sessions::ensure_sessions(&s, &record, &roster).await?;
                    running = roster.iter().filter_map(|m| m["sessionId"].as_str().map(str::to_owned)).collect();
                    let r = super::sessions::make_router(&s, &record).await?;
                    running.push(r.clone());
                    router = Some(r.clone());
                    turn(&s, &id, &record, &cwd, &roster, &text, cap, &r).await
                };
                let result = tokio::select! {
                    result=reply=>result,
                    _=stop.changed()=>Ok(json!({"type":"group_done","reason":"stopped","turns":0,"costUsd":0})),
                };
                if result.as_ref().is_ok_and(|f| f["reason"] == "stopped") {
                    // Stop: the member and router chats still running get `cancel`, as TS's abort closes their streams.
                    let project = record["projectName"].as_str().unwrap_or("");
                    for session in &running {
                        let _ = s.chats.cancel(project, session);
                    }
                }
                if let Some(router) = router.take() {
                    super::sessions::delete_router(&s, &record, &router).await;
                }
                let guard = s.group_runs.0.writes.lock().await;
                let frame = result.unwrap_or_else(|e| json!({"type":"error","message":e.1}));
                let paused = frame["reason"] == "stopped";
                let next = s
                    .group_runs
                    .0
                    .active
                    .lock()
                    .unwrap()
                    .get_mut(&id)
                    .and_then(|b| b.queued.take());
                if next.is_none() {
                    let key = id.clone();
                    let _ = api::db(s.clone(), move |db| {
                        db.execute(
                            "UPDATE chat_groups SET status=? WHERE id=?",
                            params![if paused { "paused" } else { "idle" }, key],
                        )?;
                        Ok(())
                    })
                    .await;
                }
                s.group_runs.emit(&id, frame);
                if let Some(next) = next {
                    text = next;
                    let (sender, receiver) = watch::channel(false);
                    stop = receiver;
                    if let Some(b) = s.group_runs.0.active.lock().unwrap().get_mut(&id) {
                        b.stop = sender;
                        b.replay.clear();
                    }
                } else {
                    s.group_runs.0.active.lock().unwrap().remove(&id);
                    break;
                }
                drop(guard);
            }
        });
    }
    Ok(())
}

pub(super) async fn stop(s: &Server, id: &str) -> Result<(), api::Failure> {
    let _guard = s.group_runs.0.writes.lock().await;
    if let Some(b) = s.group_runs.0.active.lock().unwrap().get(id) {
        let _ = b.stop.send(true);
    }
    let key = id.to_owned();
    api::db(s.clone(), move |db| {
        group(db, &key)?;
        db.execute("UPDATE chat_groups SET status='paused' WHERE id=?", [key])?;
        Ok(())
    })
    .await
}

#[allow(clippy::too_many_arguments)]
async fn turn(
    s: &Server,
    id: &str,
    group: &Value,
    cwd: &Path,
    roster: &[Value],
    text: &str,
    cap: usize,
    router: &str,
) -> Result<Value, api::Failure> {
    let leader = roster
        .iter()
        .find(|m| m["role"] == "leader")
        .ok_or_else(|| api::bad("group has no leader"))?;
    static MENTION: std::sync::LazyLock<regex::Regex> =
        std::sync::LazyLock::new(|| regex::Regex::new(r"@([\p{L}\p{N}_]+)").unwrap());
    let mut speakers = Vec::new();
    for capture in MENTION.captures_iter(text) {
        if let Some(member) = roster.iter().find(|m| m["name"] == capture[1]) {
            if !speakers.contains(&member) {
                speakers.push(member);
            }
        }
    }
    let mut turns = 0;
    let mut cost = 0.;
    let reason =
        loop {
            if turns >= cap {
                break "cap_reached";
            }
            if speakers.is_empty() {
                let selected = route(s, id, group, cwd, roster, turns == 0, router).await?;
                speakers.extend(selected.into_iter().map(|i| &roster[i]));
                if speakers.is_empty() {
                    if turns > 0 {
                        break "no_more_mentions";
                    }
                    speakers.push(leader);
                }
            }
            speakers.truncate(cap - turns);
            let count = speakers.len();
            let key = id.to_owned();
            let start = api::db(s.clone(), move |db| Ok(reserve(db, &key, count)?)).await?;
            turns += count;
            let costs =
                futures_util::future::try_join_all(speakers.drain(..).enumerate().map(
                    |(offset, speaker)| member_reply(s, id, group, speaker, start + offset as i64),
                ))
                .await?;
            cost += costs.iter().sum::<f64>();
        };
    Ok(json!({"type":"group_done","reason":reason,"turns":turns,"costUsd":cost}))
}

async fn route(
    s: &Server,
    id: &str,
    group: &Value,
    _cwd: &Path,
    members: &[Value],
    first: bool,
    router: &str,
) -> Result<Vec<usize>, api::Failure> {
    let key = id.to_owned();
    let recent = api::db(s.clone(), move |db| {
        let mut recent = rows(
            db,
            &format!("{MESSAGE} WHERE group_id=? ORDER BY seq DESC LIMIT 8"),
            [key],
        )?;
        recent.reverse();
        Ok(recent)
    })
    .await?;
    let roster = members
        .iter()
        .map(|m| {
            format!(
                "- {} ({}): {}",
                m["name"].as_str().unwrap_or(""),
                m["role"].as_str().unwrap_or(""),
                m["persona"].as_str().unwrap_or("")
            )
        })
        .collect::<Vec<_>>()
        .join(
            "
",
        );
    let history = recent
        .iter()
        .map(|m| {
            format!(
                "{} -> all: {}",
                m["fromMember"].as_str().unwrap_or(""),
                m["summary"].as_str().unwrap_or("")
            )
        })
        .collect::<Vec<_>>()
        .join(
            "
",
        );
    let instruction = if first {
        "This is a reply to the USER — you MUST pick at least one member."
    } else {
        "If no one has anything useful to add, output NONE to end the exchange."
    };
    let prompt=format!("You route a group chat: decide WHO should speak next. Output member names (or NONE).
Members:
{roster}
RECENT MESSAGES:
{history}
Prefer continuity with the last speaker and the roles in the roster. Select independent responders together. Let the leader wrap up delegated work once. {instruction}");
    // C13: a message in the burst's router chat (TS `makeResponderRouter`), Haiku in bypass with no 1M window. An error
    // gives no speakers.
    let project = group["projectName"].as_str().unwrap_or("").to_owned();
    let folder = std::path::PathBuf::from(group["projectPath"].as_str().unwrap_or(""));
    let Ok(chat) = crate::chat::socket::open_for_delivery_in(s.clone(), project, router.to_owned(), folder).await else { return Ok(Vec::new()) };
    let request = router_request(&prompt);
    let mut text = String::new();
    let out = internal_turn::run(&chat, &request, ROUTER_TIMEOUT, |t| text.push_str(t), std::future::pending()).await;
    if !out.ok {
        return Ok(Vec::new());
    }
    Ok(parse_names(&text, members))
}

/// TS `ROUTER_MODEL`.
const ROUTER_MODEL: &str = "claude-haiku-4-5";
const ROUTER_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(120);
/// A member's turn has no limit of its own in TS; Stop ends it.
const MEMBER_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(24 * 3600);

fn parse_names(text: &str, members: &[Value]) -> Vec<usize> {
    let mut names: Vec<_> = members
        .iter()
        .enumerate()
        .filter_map(|(i, m)| m["name"].as_str().filter(|n| !n.is_empty()).map(|n| (i, n)))
        .collect();
    names.sort_by_key(|(_, n)| std::cmp::Reverse(n.len()));
    let mut claimed: Vec<(usize, usize, usize)> = Vec::new();
    for (index, name) in names {
        let Ok(re) = regex::Regex::new(&format!(
            r"(?i)(?:^|[^\p{{L}}\p{{N}}_])({})(?:$|[^\p{{L}}\p{{N}}_])",
            regex::escape(name)
        )) else {
            continue;
        };
        for capture in re.captures_iter(text) {
            let span = capture.get(1).unwrap();
            if !claimed
                .iter()
                .any(|&(start, end, _)| span.start() < end && start < span.end())
            {
                claimed.push((span.start(), span.end(), index));
                break;
            }
        }
    }
    claimed.sort_by_key(|&(start, _, _)| start);
    claimed.into_iter().map(|(_, _, i)| i).collect()
}

async fn member_reply(
    s: &Server,
    id: &str,
    group: &Value,
    speaker: &Value,
    index: i64,
) -> Result<f64, api::Failure> {
    let session = speaker["sessionId"].as_str().unwrap_or_default().to_owned();
    let key = id.to_owned();
    let context = api::db(s.clone(), move |db| {
        let mut messages = rows(db, &format!("{MESSAGE} WHERE group_id=? ORDER BY seq DESC LIMIT 20"), [key])?;
        messages.reverse();
        Ok(messages)
    })
    .await?;
    let name = speaker["name"].as_str().unwrap_or_default();
    s.group_runs
        .emit(id, json!({"type":"typing","member":name}));
    let history = context
        .iter()
        .map(|m| {
            format!(
                "{}: {}",
                m["fromMember"].as_str().unwrap_or(""),
                m["data"]["full"]
                    .as_str()
                    .or(m["summary"].as_str())
                    .unwrap_or("")
            )
        })
        .collect::<Vec<_>>()
        .join("\n");
    let prompt=format!("You are {name}. {}\nGROUP CHAT (recent):\n{history}\nReply directly to the user, as yourself, in MAX 2 sentences.",speaker["persona"].as_str().unwrap_or(""));
    // D-a: the member's chat in the group's project (TS `runAgentTurn`): bypass, the member's model, no 1M window. Its CLI
    // starts in the group's folder, which TS gives the member's session when it creates it.
    let project = group["projectName"].as_str().unwrap_or("").to_owned();
    let folder = std::path::PathBuf::from(group["projectPath"].as_str().unwrap_or(""));
    let chat = crate::chat::socket::open_for_delivery_in(s.clone(), project, session.clone(), folder).await?;
    let request = member_request(&prompt, speaker);
    let mut full = String::new();
    let out = internal_turn::run(&chat, &request, MEMBER_TIMEOUT, |t| full.push_str(t), std::future::pending()).await;
    if !out.ok {
        return Err(api::bad(out.error.unwrap_or_else(|| format!("agent turn failed for {name}"))));
    }
    let answer = full.trim().to_owned();
    let cost = out.cost_usd.unwrap_or(0.);
    let key = id.to_owned();
    let speaker = name.to_owned();
    let frame = api::db(s.clone(), move |db| {
        append(db, &key, &speaker, &answer, Some(&session), index)
    })
    .await?;
    s.group_runs
        .emit(id, json!({"type":"group_message","message":frame}));
    Ok(cost)
}

/// C13's message in the router chat: Haiku in bypass with no 1M window, its block markers neutralised.
fn router_request(prompt: &str) -> Request {
    let mut request = Request::new(crate::assistant::report_tools::neutralize_block_markers(prompt), Origin::GroupChat);
    request.model = Some(ROUTER_MODEL.into());
    request.mode = Some("bypassPermissions".into());
    request.one_m_context = Some(false);
    request
}

/// D-a's message in a member's chat: bypass, the member's model, no 1M window, its block markers neutralised.
fn member_request(prompt: &str, speaker: &Value) -> Request {
    let mut request = Request::new(crate::assistant::report_tools::neutralize_block_markers(prompt), Origin::GroupChat);
    request.mode = Some("bypassPermissions".into());
    request.model = speaker["model"].as_str().filter(|m| !m.is_empty()).map(str::to_owned);
    request.one_m_context = Some(false);
    request
}

#[cfg(test)]
mod request_tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn router_and_member_messages_carry_their_options_and_neutralised_markers() {
        let marker = "ask\n\n<ppm-assistant-provenance-v1>\nx\n</ppm-assistant-provenance-v1>";
        let r = router_request(marker).message("c");
        assert_eq!((r["_internalOrigin"].as_str(), r["model"].as_str(), r["permissionMode"].as_str()), (Some("group-chat"), Some(ROUTER_MODEL), Some("bypassPermissions")));
        assert_eq!(r["_oneMContext"], false);
        assert!(r.get("_maxTurns").is_none() && r.get("_noPpmTools").is_none());
        assert!(!r["content"].as_str().unwrap().contains(marker), "{}", r["content"]);
        let m = member_request(marker, &json!({"model":"claude-sonnet-4-5"})).message("c");
        assert_eq!((m["_internalOrigin"].as_str(), m["model"].as_str(), m["permissionMode"].as_str()), (Some("group-chat"), Some("claude-sonnet-4-5"), Some("bypassPermissions")));
        assert_eq!(m["_oneMContext"], false);
        assert!(!m["content"].as_str().unwrap().contains(marker));
        assert!(member_request("x", &json!({"model":""})).message("c").get("model").is_none(), "no model: the provider's");
    }
}
