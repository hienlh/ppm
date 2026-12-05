use super::{group, launch_directory, members, rows, MESSAGE};
use crate::{accounts::CliLogin, api, claude::Connection, Server};
use rusqlite::params;
use serde_json::{json, Value};
use std::{
    collections::{HashMap, VecDeque},
    io,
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
}
#[derive(Clone)]
pub struct Runs(Arc<Inner>);
impl Default for Runs {
    fn default() -> Self {
        Self(Arc::new(Inner {
            events: broadcast::channel(512).0,
            active: Default::default(),
            writes: Default::default(),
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
        Ok(Some((cwd, roster, cap, content, message)))
    })
    .await?;
    let Some((cwd, roster, cap, content, message)) = burst else {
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
            loop {
                let reply = turn(&s, &id, &cwd, &roster, &text, cap);
                let result = tokio::select! {
                    result=reply=>result,
                    _=stop.changed()=>Ok(json!({"type":"group_done","reason":"stopped","turns":0,"costUsd":0})),
                };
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

async fn turn(
    s: &Server,
    id: &str,
    cwd: &Path,
    roster: &[Value],
    text: &str,
    cap: usize,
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
                let selected = route(s, id, cwd, roster, turns == 0).await?;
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
                    |(offset, speaker)| member_reply(s, id, cwd, speaker, start + offset as i64),
                ))
                .await?;
            cost += costs.iter().sum::<f64>();
        };
    Ok(json!({"type":"group_done","reason":reason,"turns":turns,"costUsd":cost}))
}

async fn route(
    s: &Server,
    id: &str,
    cwd: &Path,
    members: &[Value],
    first: bool,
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
    let cli = std::env::var_os("PPM_RS_CLAUDE_CLI").unwrap_or_else(|| "claude".into());
    let options = json!({"model":"claude-haiku-4-5","system":"Choose the next speakers.","prompt":prompt,"timeoutMs":120000});
    let answer =
        crate::claude::extension_completion_spawned(cli.as_ref(), cwd, &CliLogin::default(), &options)
            .await;
    Ok(answer
        .ok()
        .and_then(|v| v["text"].as_str().map(|text| parse_names(text, members)))
        .unwrap_or_default())
}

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
    cwd: &Path,
    speaker: &Value,
    index: i64,
) -> Result<f64, api::Failure> {
    let member = speaker["id"].as_str().unwrap_or_default().to_owned();
    let key = id.to_owned();
    let (session,resume,context)=api::db(s.clone(),move|db|{
        let tx=db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let prior:Option<String>=tx.query_row("SELECT session_id FROM chat_group_members WHERE group_id=? AND id=?",params![key,member],|r|r.get(0))?;
        let session=prior.clone().unwrap_or_else(||uuid::Uuid::new_v4().to_string());
        tx.execute("UPDATE chat_group_members SET session_id=? WHERE id=?",params![session,member])?;
        tx.execute("UPDATE chat_groups SET leader_session_id=? WHERE id=? AND EXISTS(SELECT 1 FROM chat_group_members WHERE id=? AND role='leader')",params![session,key,member])?;
        let mut messages=rows(&tx,&format!("{MESSAGE} WHERE group_id=? ORDER BY seq DESC LIMIT 20"),[key])?;
        messages.reverse();
        tx.commit()?;
        Ok((session,prior.is_some(),messages))
    }).await?;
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
    let (answer, cost) = provider(cwd, &session, resume, speaker["model"].as_str(), &prompt)
        .await
        .map_err(|e| api::bad(e.to_string()))?;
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

/// A speaker's CLI arguments. TS runs each turn through the Claude provider, so it loads `user` and `project` settings
/// only, never the project's `settings.local.json` (`CLAUDE_SETTING_SOURCES`).
fn provider_args<'a>(id: &'a str, resume: bool, model: Option<&'a str>) -> Vec<&'a str> {
    let mut args = vec![
        if resume { "--resume" } else { "--session-id" },
        id,
        "--permission-mode",
        "bypassPermissions",
    ];
    args.extend(crate::chat::claude_spawn::settings_scope_args(false, false));
    if let Some(model) = model {
        args.extend(["--model", model]);
    }
    args
}

#[cfg(test)]
mod provider_args_tests {
    /// Victor M1, group chats: a speaker's CLI never loads the project's `settings.local.json`.
    #[test]
    fn a_group_speaker_loads_user_and_project_settings_only() {
        for (resume, model) in [(false, None), (true, Some("sonnet"))] {
            let args = super::provider_args("s1", resume, model);
            let at = args.iter().position(|a| *a == "--setting-sources").expect("--setting-sources is passed");
            assert_eq!(args[at + 1], "user,project");
            assert!(!args.contains(&"--strict-mcp-config"));
        }
    }
}

async fn provider(
    cwd: &Path,
    id: &str,
    resume: bool,
    model: Option<&str>,
    prompt: &str,
) -> io::Result<(String, f64)> {
    let cli = std::env::var_os("PPM_RS_CLAUDE_CLI").unwrap_or_else(|| "claude".into());
    let args = provider_args(id, resume, model);
    let mut conn = Connection::spawn(cli.as_ref(), cwd, &CliLogin::default(), &args)?;
    conn.initialize().await?;
    conn.send(&json!({"type":"user","session_id":"","parent_tool_use_id":null,"message":{"role":"user","content":prompt}})).await?;
    loop {
        let f = conn.receive().await?;
        match f["type"].as_str(){
            Some("result")=>{
                conn.finish().await?;
                if f["subtype"]!="success"{return Err(io::Error::other(f["result"].as_str().unwrap_or("Group turn failed")))}
                return Ok((f["result"].as_str().unwrap_or("").trim().into(),f["total_cost_usd"].as_f64().unwrap_or(0.)));
            }
            Some("control_request")=>conn.send(&json!({"type":"control_response","response":{"subtype":"error","request_id":f["request_id"],"error":"Unsupported group control request"}})).await?,
            _=>{}
        }
    }
}
