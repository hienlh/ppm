//! The Assistant's read-only chat tools (`assistant-read-tools.ts`, `assistant-chat-page.ts`, pin `b22b8718`):
//! `chat_list_sessions`, `chat_search`, and `chat_read_messages`.
use super::{
    family::{clip, int_arg, slice16},
    project_scope::{resolve_in, resolve_session_target, Listed},
};
use crate::{
    api,
    basic::chat_search::{list_project_chats, search_project_chats, ListedChat},
    chat::history::{load_project_messages, page_messages},
    Server,
};
use serde_json::{json, Value};
use std::collections::HashSet;

pub(crate) const TOOLS: &[&str] = &["chat_list_sessions", "chat_search", "chat_read_messages"];

const MAX_SESSIONS_LISTED: i64 = 100;
const MAX_SEARCH_RESULTS: i64 = 50;
const MAX_MESSAGES_READ: i64 = 100;
const MAX_TITLE_CHARS: usize = 200;
const MAX_SNIPPET_CHARS: usize = 400;
const MAX_MESSAGE_CHARS: usize = 4_000;
const MESSAGE_BUDGET_BYTES: usize = 40 * 1024;
const MAX_SAFE_INTEGER: i64 = 9_007_199_254_740_991;

pub(crate) async fn call(s: &Server, name: &str, args: &Value) -> Result<(Value, Option<&'static str>), String> {
    match name {
        "chat_list_sessions" => chat_list_sessions(s, args).await,
        "chat_search" => chat_search(s, args).await,
        "chat_read_messages" => chat_read_messages(s, args).await,
        _ => Err(format!("Unknown chat read tool: {name}")),
    }
}

async fn registered_projects(s: &Server) -> Result<Vec<Listed>, String> {
    api::db(s.clone(), |db| {
        let mut st = db.prepare("SELECT name,path FROM projects WHERE name!='__assistant__' ORDER BY sort_order,rowid")?;
        let list = st
            .query_map([], |r| Ok(Listed { name: r.get(0)?, path: r.get(1)? }))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(list)
    })
    .await
    .map_err(|e| e.1)
}

fn rank_of(c: &ListedChat) -> u8 {
    if c.manager {
        0
    } else if c.pinned {
        1
    } else {
        2
    }
}

fn page_listed_chats(mut all: Vec<ListedChat>, query: &str, limit: usize, offset: usize) -> (Vec<Value>, bool) {
    // Match TS `listProjectSessions`: provider pages by activity desc (`offset..offset+limit`),
    // `hasMore = rawPage.length >= limit`, page 1 pulls in missing pinned/manager chats, then
    // sort manager -> pinned -> most recently active, then filter by title substring.
    all.sort_by(|a, b| b.activity_ms.cmp(&a.activity_ms).then_with(|| a.id.cmp(&b.id)));
    let raw_slice: Vec<ListedChat> = all.iter().skip(offset).take(limit).cloned().collect();
    let has_more = raw_slice.len() >= limit;

    let mut merged: Vec<ListedChat> = Vec::with_capacity(raw_slice.len() + 4);
    let mut seen: HashSet<String> = HashSet::new();
    if offset == 0 {
        for c in &all {
            if (c.manager || c.pinned) && seen.insert(c.id.clone()) {
                merged.push(c.clone());
            }
        }
    }
    for c in raw_slice {
        if seen.insert(c.id.clone()) {
            merged.push(c);
        }
    }
    merged.sort_by(|a, b| {
        rank_of(a)
            .cmp(&rank_of(b))
            .then_with(|| b.activity_ms.cmp(&a.activity_ms))
            .then_with(|| a.id.cmp(&b.id))
    });
    if !query.is_empty() {
        merged.retain(|c| c.title.to_lowercase().contains(query));
    }
    let list = merged
        .into_iter()
        .map(|s| {
            let mut obj = serde_json::Map::new();
            obj.insert("sessionId".into(), json!(s.id));
            obj.insert("providerId".into(), json!(s.provider_id));
            let title = if s.title.is_empty() { "(untitled)" } else { &s.title };
            obj.insert("title".into(), json!(clip(title, MAX_TITLE_CHARS)));
            obj.insert("lastActive".into(), s.last_active.map(Value::String).unwrap_or(Value::Null));
            if s.pinned {
                obj.insert("pinned".into(), json!(true));
            }
            if let Some(tag) = s.tag_name {
                obj.insert("tag".into(), json!(tag));
            }
            if let Some(design) = s.design_slug {
                obj.insert("design".into(), json!(design));
            }
            Value::Object(obj)
        })
        .collect();
    (list, has_more)
}

async fn chat_list_sessions(s: &Server, args: &Value) -> Result<(Value, Option<&'static str>), String> {
    let projects = registered_projects(s).await?;
    let project = resolve_in(&args["project"], &projects)?.clone();
    let limit = int_arg(args.get("limit"), 30, 1, MAX_SESSIONS_LISTED);
    let offset = int_arg(args.get("offset"), 0, 0, 1_000_000);
    let (Some(limit), Some(offset)) = (limit, offset) else {
        return Err(format!("`limit` must be 1–{MAX_SESSIONS_LISTED} and `offset` a whole number from 0."));
    };
    let query = match args.get("query") {
        None => String::new(),
        Some(v) => match v.as_str() {
            Some(text) => text.to_lowercase().trim().to_owned(),
            None => return Err("`query` must be text.".into()),
        },
    };
    let home = s.home.clone();
    let project_name = project.name.clone();
    let all = api::db(s.clone(), move |db| Ok(list_project_chats(db, &home, &project_name)?))
        .await
        .map_err(|e| e.1)?;
    let (list, has_more) = page_listed_chats(all, &query, limit as usize, offset as usize);
    let mut out = json!({
        "project": project.name,
        "sessions": list,
    });
    if has_more {
        out["nextOffset"] = json!(offset + limit);
    }
    Ok((out, Some("sessions")))
}

fn strip_mark_tags(text: &str) -> String {
    text.replace("<mark>", "").replace("</mark>", "")
}

async fn chat_search(s: &Server, args: &Value) -> Result<(Value, Option<&'static str>), String> {
    let projects = registered_projects(s).await?;
    let project = resolve_in(&args["project"], &projects)?.clone();
    let Some(raw_query) = args.get("query").and_then(Value::as_str).map(str::trim).filter(|q| !q.is_empty()) else {
        return Err("`query` is required: the words to look for.".into());
    };
    let Some(limit) = int_arg(args.get("limit"), 20, 1, MAX_SEARCH_RESULTS) else {
        return Err(format!("`limit` must be 1–{MAX_SEARCH_RESULTS}."));
    };
    let clipped_query = slice16(raw_query, 500);
    let (results, indexing) = search_project_chats(s, &project.name, &clipped_query, limit)
        .await
        .map_err(|e| e.1)?;
    let assistants: HashSet<String> = api::db(s.clone(), |db| {
        let mut st = db.prepare(
            "SELECT id FROM assistant_sessions UNION SELECT c.thread_id FROM assistant_sessions a JOIN codex_sessions c ON c.id=a.id WHERE c.thread_id IS NOT NULL",
        )?;
        let ids = st.query_map([], |r| r.get::<_, String>(0))?.collect::<rusqlite::Result<HashSet<_>>>()?;
        Ok(ids)
    })
    .await
    .unwrap_or_default();

    let hits: Vec<Value> = results
        .into_iter()
        .filter(|r| r["sessionId"].as_str().is_none_or(|id| !assistants.contains(id)))
        .map(|r| {
            let title_raw = r["title"].as_str().filter(|t| !t.is_empty()).unwrap_or("(untitled)");
            let snippet_raw = r["snippet"].as_str().unwrap_or("");
            let snippet_clean = strip_mark_tags(snippet_raw);
            let at = r["ts"].as_str().filter(|t| !t.is_empty()).map(|t| json!(t)).unwrap_or(Value::Null);
            json!({
                "sessionId": r["sessionId"],
                "providerId": r.get("providerId").cloned().unwrap_or(Value::Null),
                "title": clip(title_raw, MAX_TITLE_CHARS),
                "matchedIn": r["matchedIn"],
                "snippet": clip(&snippet_clean, MAX_SNIPPET_CHARS),
                "at": at,
            })
        })
        .collect();

    let mut out = json!({
        "project": project.name,
        "results": hits,
    });
    if indexing["running"] == true {
        let indexed = indexing["indexed"].as_i64().unwrap_or(0);
        let total = indexing["total"].as_i64().unwrap_or(0);
        out["note"] = json!(format!(
            "Message search is still indexing ({indexed} of {total} chats); results may be incomplete."
        ));
    }
    Ok((out, Some("results")))
}

fn tool_names(events: Option<&Value>) -> Vec<String> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for ev in events.and_then(Value::as_array).into_iter().flatten() {
        if ev["type"].as_str() == Some("tool_use") {
            if let Some(tool) = ev["tool"].as_str() {
                if seen.insert(tool.to_owned()) {
                    out.push(tool.to_owned());
                }
            }
        }
    }
    out
}

fn message_view(m: &Value) -> Value {
    let tools = tool_names(m.get("events"));
    let at = m["timestamp"].as_str().filter(|s| !s.is_empty()).map(|s| json!(s)).unwrap_or(Value::Null);
    let text = clip(m["content"].as_str().unwrap_or(""), MAX_MESSAGE_CHARS);
    let mut obj = serde_json::Map::new();
    obj.insert("role".into(), m.get("role").cloned().unwrap_or(Value::Null));
    obj.insert("at".into(), at);
    obj.insert("text".into(), json!(text));
    if !tools.is_empty() {
        obj.insert("tools".into(), json!(tools));
    }
    Value::Object(obj)
}

fn budget_messages(page_start: usize, total: usize, slice: &[Value]) -> (usize, usize, Vec<Value>) {
    let mut kept = Vec::new();
    let mut bytes = 0usize;
    for m in slice.iter().rev() {
        let view = message_view(m);
        bytes += serde_json::to_string(&view).map(|s| s.len()).unwrap_or(0);
        if bytes > MESSAGE_BUDGET_BYTES && !kept.is_empty() {
            break;
        }
        kept.push(view);
    }
    kept.reverse();
    let start = page_start + (slice.len() - kept.len());
    (start, total, kept)
}

pub(crate) struct ChatPage {
    pub session_id: String,
    pub provider_id: &'static str,
    pub start: usize,
    pub total: usize,
    pub messages: Vec<Value>,
}

/// Shared chat-page reader for `chat_read_messages` and `ui_read_tab` (`assistant-chat-page.ts`).
pub(crate) async fn read_chat_page(
    s: &Server,
    project: &Listed,
    session_id_arg: &Value,
    provider_arg: Option<&Value>,
    limit: usize,
    before: Option<usize>,
) -> Result<ChatPage, String> {
    let sid_arg = session_id_arg.clone();
    let provider_arg = provider_arg.cloned();
    let proj_for_db = project.clone();
    let ppm_home = s.home.clone();
    let target = api::db(s.clone(), move |db| {
        Ok(resolve_session_target(db, &ppm_home, &proj_for_db, &sid_arg, provider_arg.as_ref()))
    })
    .await
    .map_err(|e| e.1)??;

    let server = s.clone();
    let project_path = project.path.clone();
    let session_id = target.session_id.clone();
    let provider_id = target.provider_id;
    let all = tokio::task::spawn_blocking(move || load_project_messages(&server, &project_path, &session_id, provider_id))
        .await
        .map_err(|e| e.to_string())?
        .map_err(|e| e.1)?;

    let (page_start, total, slice) = page_messages(&all, limit, before);
    let (start, total, messages) = budget_messages(page_start, total, slice);
    Ok(ChatPage {
        session_id: target.session_id,
        provider_id: target.provider_id,
        start,
        total,
        messages,
    })
}

async fn chat_read_messages(s: &Server, args: &Value) -> Result<(Value, Option<&'static str>), String> {
    let projects = registered_projects(s).await?;
    let project = resolve_in(&args["project"], &projects)?.clone();

    let limit = int_arg(args.get("limit"), 30, 1, MAX_MESSAGES_READ);
    let before = match args.get("before") {
        None | Some(Value::Null) => Some(None),
        Some(v) => int_arg(Some(v), 0, 0, MAX_SAFE_INTEGER).map(Some),
    };
    let (Some(limit), Some(before)) = (limit, before) else {
        return Err(format!("`limit` must be 1–{MAX_MESSAGES_READ} and `before` a whole number from 0."));
    };

    let page = read_chat_page(
        s,
        &project,
        &args["sessionId"],
        args.get("providerId"),
        limit as usize,
        before.map(|b| b as usize),
    )
    .await?;

    let mut out = json!({
        "project": project.name,
        "sessionId": page.session_id,
        "providerId": page.provider_id,
        "start": page.start,
        "total": page.total,
        "messages": page.messages,
    });
    if page.start > 0 {
        out["olderMessages"] = json!(format!("{} older; call again with before: {}", page.start, page.start));
    }
    Ok((out, None))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strip_mark_tags_removes_highlight_wrappers() {
        assert_eq!(strip_mark_tags("hello <mark>world</mark> and <mark>rust</mark>"), "hello world and rust");
    }

    #[test]
    fn budget_messages_keeps_newest_oldest_first_and_extracts_unique_tools() {
        let msgs = vec![
            json!({"role":"user","timestamp":"2026-12-01T00:00:00Z","content":"hi"}),
            json!({
                "role":"assistant","timestamp":"2026-12-01T00:00:01Z","content":"done",
                "events":[
                    {"type":"tool_use","tool":"Read"},
                    {"type":"tool_use","tool":"Bash"},
                    {"type":"tool_use","tool":"Read"}
                ]
            }),
        ];
        let (start, total, out) = budget_messages(0, 2, &msgs);
        assert_eq!((start, total), (0, 2));
        assert_eq!(out[0], json!({"role":"user","at":"2026-12-01T00:00:00Z","text":"hi"}));
        assert_eq!(out[1], json!({"role":"assistant","at":"2026-12-01T00:00:01Z","text":"done","tools":["Read","Bash"]}));

        // Oversized older message gets cut, keeping newest that fits
        let big = "a".repeat(3500);
        let many: Vec<Value> = (0..20)
            .map(|i| json!({"role":"user","timestamp":"2026-12-01T00:00:00Z","content":format!("{i}-{big}")}))
            .collect();
        let (start, total, out) = budget_messages(5, 25, &many);
        assert!(start > 5);
        assert_eq!(total, 25);
        assert!(out.len() < many.len());
        assert_eq!(start + out.len(), 25);
    }

    #[test]
    fn page_listed_chats_ranks_manager_then_pinned_then_activity_and_filters() {
        let chats = vec![
            ListedChat { id: "c1".into(), provider_id: "claude".into(), title: "Old pinned".into(), last_active: Some("2026-01-01T00:00:00Z".into()), activity_ms: 100, pinned: true, manager: false, tag_name: Some("bug".into()), design_slug: None },
            ListedChat { id: "c2".into(), provider_id: "claude".into(), title: "Newest plain".into(), last_active: Some("2026-01-03T00:00:00Z".into()), activity_ms: 300, pinned: false, manager: false, tag_name: None, design_slug: Some("home".into()) },
            ListedChat { id: "c3".into(), provider_id: "claude".into(), title: "Manager chat".into(), last_active: Some("2026-01-02T00:00:00Z".into()), activity_ms: 200, pinned: false, manager: true, tag_name: None, design_slug: None },
        ];
        let (list, has_more) = page_listed_chats(chats.clone(), "", 10, 0);
        assert!(!has_more);
        let ids: Vec<&str> = list.iter().filter_map(|v| v["sessionId"].as_str()).collect();
        assert_eq!(ids, vec!["c3", "c1", "c2"]);
        assert_eq!(list[1]["pinned"], json!(true));
        assert_eq!(list[1]["tag"], json!("bug"));
        assert_eq!(list[2]["design"], json!("home"));

        let (filtered, _) = page_listed_chats(chats.clone(), "plain", 10, 0);
        assert_eq!(filtered.len(), 1);
        assert_eq!(filtered[0]["sessionId"], json!("c2"));

        let (p1, more1) = page_listed_chats(chats, "", 1, 0);
        assert!(more1);
        // Page 1 at offset=0 pulls in manager & pinned too, matching TS listProjectSessions
        assert_eq!(p1.len(), 3);
    }
}
