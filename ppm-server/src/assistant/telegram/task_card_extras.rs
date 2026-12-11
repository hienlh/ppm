//! Buttons and detail-filtering PPM Tasks adds to the Assistant's own task cards on Telegram
//! (`assistant-telegram-task-card-extras.ts`).
//!
//! - Handed-off work card (`payload.tasks`): an **Open chat · <ref>** button/link per task.
//! - "Made N task changes while you were away" card (`payload.taskChanges`): respects per-project
//!   `telegram_detail`, adds **Open chat · <ref>** per task, and offers a real **↶ Undo #<id>**
//!   button ONLY for changes whose line (`undo #<id>`) is actually visible in the card's Telegram HTML.
use super::{
    buttons::Codes,
    card_format::{one_line, visible_length, Detail, TELEGRAM_CARD_ROOM},
    followup_format::{place_link, PlacedLink},
    inbound::Action,
    send_queue::{outcome_of, SendQueue, Task},
    task_card::in_rows,
    task_common::{button_text, TaskOp, TaskPress},
    tasks_deck::format_task_ref,
};
use crate::{
    notifications::format::{notification_path, truncate_text},
    tasks::store,
    Server,
};
use rusqlite::{Connection, OptionalExtension};
use serde_json::{json, Value};
use std::{
    collections::HashSet,
    sync::{Arc, Mutex},
};

pub const CARD_OPEN_CHATS_MAX: usize = 8;
pub const CARD_UNDOS_MAX: usize = 25;

#[derive(Clone, Debug)]
pub struct TaskCardExtras {
    pub links: Vec<PlacedLink>,
    pub undos: Vec<i64>,
}

fn history_task_id(db: &Connection, history_id: i64) -> Option<String> {
    db.query_row("SELECT task_id FROM task_history WHERE id=?", [history_id], |r| {
        r.get::<_, Option<String>>(0)
    })
    .optional()
    .ok()
    .flatten()
    .flatten()
}

fn raw_task_brief(db: &Connection, task_id: &str) -> Option<(String, i64, String, Option<String>)> {
    db.query_row(
        "SELECT project_key, number, title, working_session_id FROM tasks WHERE id=?",
        [task_id],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
    )
    .optional()
    .ok()
    .flatten()
}

fn change_project(db: &Connection, change: &Value) -> Option<String> {
    if let Some(pk) = change["projectKey"].as_str().filter(|s| !s.is_empty()) {
        return Some(pk.to_owned());
    }
    let tid = change["taskId"]
        .as_str()
        .map(str::to_owned)
        .or_else(|| change["historyId"].as_i64().and_then(|hid| history_task_id(db, hid)))?;
    raw_task_brief(db, &tid).map(|(pk, _, _, _)| pk)
}

/// Rewrites `body` for a "while you were away" card (`payload.taskChanges`), obeying each
/// project's `telegram_detail` setting. Leaves every other card untouched.
pub fn card_for_telegram(db: &Connection, card: &Value) -> Value {
    let Some(changes) = card["payload"]["taskChanges"].as_array().filter(|a| !a.is_empty()) else {
        return card.clone();
    };
    let mut lines = vec!["Made in a turn PPM started, not one you wrote in:".to_owned()];
    for c in changes {
        let project_key = change_project(db, c);
        let history_id = c["historyId"].as_i64();
        let undo = history_id.map(|id| format!(" · undo #{id}")).unwrap_or_default();
        if let Some(pk) = project_key.as_deref() {
            if store::task_detail(db, pk) == Detail::Full {
                let summary = c["summary"].as_str().unwrap_or_default();
                lines.push(format!("- {summary}{undo}"));
                continue;
            }
        }
        let task = c["taskId"].as_str().and_then(|tid| raw_task_brief(db, tid));
        match task {
            None => {
                let where_str = project_key
                    .as_deref()
                    .map(|pk| format!(" in {}", store::project_name_for_key(db, pk)))
                    .unwrap_or_default();
                lines.push(format!("- A settings change{where_str} (details in PPM)"));
            }
            Some((pk, number, title, _)) => {
                let ref_str = c["ref"]
                    .as_str()
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned)
                    .unwrap_or_else(|| format_task_ref(number, &store::project_name_for_key(db, &pk)));
                let flat_title = one_line(&title);
                lines.push(format!("- {ref_str} \"{flat_title}\" (details in PPM)"));
            }
        }
    }
    if let Some(more) = card["payload"]["taskChangesMore"].as_u64().filter(|&n| n > 0) {
        lines.push(format!("- …and {more} more (see each task's History in PPM)"));
    }
    let mut out = card.clone();
    out["body"] = json!(lines.join("\n"));
    out
}

/// Computes `Open chat` links and candidate `Undo` history IDs for a task-related Assistant card. A manager's report that
/// names the chat doing its work (`openChat`) gets its Open chat first.
pub fn task_card_extras(
    db: &Connection,
    card: &Value,
    chat_link: &dyn Fn(&str, Option<&str>, &str) -> Option<String>,
) -> Option<TaskCardExtras> {
    let handed = card["payload"]["tasks"].as_array().map(Vec::as_slice).unwrap_or(&[]);
    let changes = card["payload"]["taskChanges"].as_array().map(Vec::as_slice).unwrap_or(&[]);
    let project_name = card["projectName"].as_str().filter(|s| !s.is_empty());
    let working = project_name.and_then(|_| {
        card.get("openChat")
            .filter(|v| v.is_object())
            .cloned()
            .or_else(|| crate::assistant::card_open_chat::resolve(&crate::assistant::card_open_chat::DbEnv(db), card))
    });
    if handed.is_empty() && changes.is_empty() && working.is_none() {
        return None;
    }
    let mut chats: Vec<(String, String, String)> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    let working_id = working.as_ref().and_then(|w| w["sessionId"].as_str()).map(str::to_owned);
    if let (Some(w), Some(project), Some(sid)) = (&working, project_name, &working_id) {
        chats.push((w["title"].as_str().unwrap_or("Chat").to_owned(), project.to_owned(), sid.clone()));
    }
    // The working chat already has its button: a task worked on in that same chat adds no second one.
    let is_working = |sid: &str| working_id.as_deref() == Some(sid);
    for t in handed {
        let (Some(tid), Some(sid)) = (t["taskId"].as_str(), t["sessionId"].as_str()) else {
            continue;
        };
        if !seen.insert(tid.to_owned()) {
            continue;
        }
        if is_working(sid) {
            continue;
        }
        let project = raw_task_brief(db, tid)
            .map(|(pk, _, _, _)| store::project_name_for_key(db, &pk))
            .or_else(|| card["projectName"].as_str().filter(|s| !s.is_empty()).map(str::to_owned));
        let ref_str = t["ref"].as_str().unwrap_or_default().to_owned();
        if let Some(project) = project {
            chats.push((ref_str, project, sid.to_owned()));
        }
    }
    for c in changes {
        let tid = c["taskId"]
            .as_str()
            .map(str::to_owned)
            .or_else(|| c["historyId"].as_i64().and_then(|hid| history_task_id(db, hid)));
        let Some(tid) = tid else { continue };
        if !seen.insert(tid.clone()) {
            continue;
        }
        let Some((pk, number, _, working)) = raw_task_brief(db, &tid) else { continue };
        let session_id = working
            .filter(|s| !s.is_empty())
            .or_else(|| store::manager_chat(db, &pk).map(|m| m.session_id));
        if let Some(sid) = session_id.filter(|s| !is_working(s)) {
            let project = store::project_name_for_key(db, &pk);
            chats.push((format_task_ref(number, &project), project, sid));
        }
    }
    let mut links = Vec::new();
    for (ref_str, project, sid) in chats.into_iter().take(CARD_OPEN_CHATS_MAX) {
        let provider = store::session_info(db, &sid).map(|i| i.provider_id);
        if let Some(url) = chat_link(&project, provider.as_deref(), &sid) {
            let label = format!("Open chat · {}", button_text(&ref_str, 30));
            links.push(place_link(&url, &label));
        }
    }
    let undos: Vec<i64> = changes
        .iter()
        .filter_map(|c| c["historyId"].as_i64())
        .take(CARD_UNDOS_MAX)
        .collect();
    Some(TaskCardExtras { links, undos })
}

/// Default live chat link for a project + session on this server.
pub fn default_chat_link(project: &str, provider: Option<&str>, session_id: &str) -> Option<String> {
    if project.is_empty() || session_id.is_empty() {
        return None;
    }
    Some(format!(
        "http://localhost:{}{}",
        crate::notifications::port(),
        notification_path(project, session_id, provider, None)
    ))
}

fn undo_group(card_id: &str, chat_id: &str, history_id: i64) -> String {
    format!("task-undo:{card_id}:{chat_id}:{history_id}")
}

/// Matches `undo #<id>` as a whole number (`#12` must not match `#120`).
fn html_mentions_undo(html: &str, id: i64) -> bool {
    let needle = format!("undo #{id}");
    let mut start = 0;
    while let Some(pos) = html[start..].find(&needle) {
        let after = start + pos + needle.len();
        let next_is_digit = html.as_bytes().get(after).is_some_and(u8::is_ascii_digit);
        if !next_is_digit {
            return true;
        }
        start = after;
    }
    false
}

/// Button rows and inline link lines these extras add under a card in one chat.
pub fn task_card_rows(
    extras: &TaskCardExtras,
    card_id: &str,
    chat_id: &str,
    html: &str,
    codes: &Codes<Action>,
) -> (Vec<Value>, Vec<String>) {
    let undo_buttons: Vec<Value> = extras
        .undos
        .iter()
        .copied()
        .filter(|id| html_mentions_undo(html, *id))
        .map(|history_id| {
            let mut press = TaskPress::op(card_id, TaskOp::UndoHistory);
            press.history_id = Some(history_id);
            let group = undo_group(card_id, chat_id, history_id);
            json!({
                "text": format!("↶ Undo #{history_id}"),
                "callback_data": codes.mint(chat_id, &group, Action::Task(press)),
            })
        })
        .collect();
    let link_buttons: Vec<Value> = extras
        .links
        .iter()
        .filter_map(|l| {
            let (text, url) = l.button.as_ref()?;
            Some(json!({"text": text, "url": url}))
        })
        .collect();

    let mut inline = Vec::new();
    let mut length = visible_length(html);
    for l in &extras.links {
        let Some(line) = l.inline.as_deref() else { continue };
        let added = visible_length(line) + 1;
        if length + added > TELEGRAM_CARD_ROOM {
            break;
        }
        inline.push(line.to_owned());
        length += added;
    }

    let mut rows: Vec<Value> = Vec::new();
    for r in in_rows(&undo_buttons, 3) {
        rows.push(Value::Array(r));
    }
    for r in in_rows(&link_buttons, 2) {
        rows.push(Value::Array(r));
    }
    (rows, inline)
}

/// Undoes one listed AI task change as the user and removes ONLY that button from the card's keyboard.
pub fn press_task_card_undo(
    server: &Server,
    queue: &SendQueue,
    codes: &Codes<Action>,
    chat_id: &str,
    press: &TaskPress,
    group: &str,
    cq: &Value,
    now_ms: i64,
) -> String {
    let Some(history_id) = press.history_id else {
        return "This button is no longer valid.".into();
    };
    if group != undo_group(&press.ref_id, chat_id, history_id) {
        return "This button is no longer valid.".into();
    }
    codes.drop_group(group);
    let toast = match store::undo_from_telegram(server, history_id, now_ms) {
        Ok(_) => format!("Undone #{history_id}"),
        Err(msg) => format!("Not undone: {}", truncate_text(&msg, 120)),
    };
    let pressed_data = cq["data"].as_str().unwrap_or_default();
    if let (Some(message_id), Some(kb)) = (
        cq["message"]["message_id"].as_i64(),
        cq["message"]["reply_markup"]["inline_keyboard"].as_array(),
    ) {
        let rows: Vec<Value> = kb
            .iter()
            .filter_map(|row| {
                let kept: Vec<Value> = row
                    .as_array()?
                    .iter()
                    .filter(|b| b["callback_data"].as_str() != Some(pressed_data))
                    .cloned()
                    .collect();
                (!kept.is_empty()).then_some(Value::Array(kept))
            })
            .collect();
        let markup = json!({"inline_keyboard": rows});
        let chat_s = chat_id.to_owned();
        let attempts = Arc::new(Mutex::new(0u32));
        let task = Task {
            key: None,
            final_: true,
            label: "undo button".into(),
            run: Arc::new(move |client| {
                let (chat, markup, attempts) = (chat_s.clone(), markup.clone(), attempts.clone());
                Box::pin(async move {
                    let n = {
                        let mut a = attempts.lock().unwrap();
                        *a += 1;
                        *a
                    };
                    let res = client.edit_message_reply_markup(&chat, message_id, Some(&markup)).await;
                    outcome_of(&res.map(|_| ()), n)
                })
            }),
            on_dropped: None,
        };
        queue.enqueue(chat_id, task);
    }
    toast
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::assistant::telegram::buttons::Take;

    #[test]
    fn a_report_naming_its_working_chat_gets_an_open_chat_with_no_task() {
        let db = Connection::open_in_memory().unwrap();
        let card = json!({"kind":"needs_decision","projectName":"alpha","projectKey":"/alpha","sessionId":"mgr",
            "payload":{"aboutChat":{"sessionId":"worker"}},
            "openChat":{"sessionId":"worker","providerId":"claude","title":"Fix the login","via":"chat"}});
        let link = |project: &str, _: Option<&str>, sid: &str| Some(format!("http://localhost:8080/project/{project}?openChat={sid}"));
        let extras = task_card_extras(&db, &card, &link).expect("an Open chat");
        let text = format!("{:?}", extras.links);
        assert_eq!(extras.links.len(), 1, "{text}");
        assert!(text.contains("Open chat · Fix the login") && text.contains("openChat=worker"), "{text}");
        let mut plain = card.clone();
        plain.as_object_mut().unwrap().remove("openChat");
        plain["payload"] = json!({});
        assert!(task_card_extras(&db, &plain, &link).is_none());
    }

    fn labels(rows: &[Value]) -> Vec<String> {
        rows.iter()
            .filter_map(Value::as_array)
            .flatten()
            .filter_map(|b| b["text"].as_str().map(str::to_owned))
            .collect()
    }

    #[test]
    fn undo_buttons_match_whole_numbers_and_use_independent_groups() {
        let codes = Codes::system_clock();
        let html = "- nxsys/2 \"Dọn log\": urgency · undo #120\n- …and 3 more";
        let extras = TaskCardExtras { links: Vec::new(), undos: vec![12, 120] };
        let (rows, _) = task_card_rows(&extras, "card-1", "1", html, &codes);
        assert_eq!(labels(&rows), vec!["↶ Undo #120"]);

        let store = Codes::system_clock();
        let (rows2, _) = task_card_rows(
            &TaskCardExtras { links: Vec::new(), undos: vec![7, 8] },
            "card-1",
            "1",
            "undo #7 undo #8",
            &store,
        );
        let flat: Vec<&Value> = rows2.iter().filter_map(Value::as_array).flatten().collect();
        assert_eq!(flat.len(), 2);
        let d0 = flat[0]["callback_data"].as_str().unwrap();
        let d1 = flat[1]["callback_data"].as_str().unwrap();
        match store.peek(Some(d0), "1") {
            Take::Ok { action: Action::Task(p), group } => {
                store.drop_group(&group);
                assert_eq!(p.ref_id, "card-1");
                assert_eq!(p.op, TaskOp::UndoHistory);
                assert_eq!(p.history_id, Some(7));
            }
            _ => panic!("expected UndoHistory #7"),
        }
        assert!(matches!(store.peek(Some(d0), "1"), Take::No));
        assert!(matches!(store.peek(Some(d1), "1"), Take::Ok { .. }));
    }

    #[test]
    fn inline_links_respect_card_room_and_https_links_become_url_buttons() {
        let codes = Codes::system_clock();
        let body = "x".repeat(TELEGRAM_CARD_ROOM - 120);
        let links: Vec<PlacedLink> = (0..8)
            .map(|i| PlacedLink {
                button: None,
                inline: Some(format!(
                    "Open chat · ppm/{i}: http://localhost:8080/project/ppm?openChat=claude/session-{i}"
                )),
            })
            .collect();
        let (_, inline) = task_card_rows(&TaskCardExtras { links, undos: Vec::new() }, "c1", "1", &body, &codes);
        assert!(!inline.is_empty() && inline.len() < 8);
        let joined = std::iter::once(body).chain(inline).collect::<Vec<_>>().join("\n");
        assert!(visible_length(&joined) <= TELEGRAM_CARD_ROOM);

        let (rows, inline2) = task_card_rows(
            &TaskCardExtras {
                links: vec![PlacedLink {
                    button: Some(("Open chat · ppm/1".into(), "https://ppm.example.com/x".into())),
                    inline: None,
                }],
                undos: Vec::new(),
            },
            "c1",
            "1",
            "",
            &codes,
        );
        assert_eq!(labels(&rows), vec!["Open chat · ppm/1"]);
        assert!(inline2.is_empty());
    }

    #[test]
    fn card_for_telegram_respects_per_project_detail_setting() {
        let dir = tempfile::tempdir().unwrap();
        let db = crate::storage::open(dir.path()).unwrap();
        db.execute("INSERT INTO projects(name,path,sort_order) VALUES('demo','/p/demo',0)", []).unwrap();
        db.execute("INSERT INTO task_projects(project_key,project_path,enabled) VALUES('/p/demo','/p/demo',1)", []).unwrap();
        db.execute("INSERT INTO task_statuses(id,project_key,name,base_group) VALUES('s1','/p/demo','To do','not_started')", []).unwrap();
        db.execute(
            "INSERT INTO tasks(id,project_key,number,title,status_id,urgency,importance,created_at,updated_at) VALUES('t1','/p/demo',1,'Payroll fix','s1','today','should',1,1)",
            [],
        )
        .unwrap();
        db.execute(
            "INSERT INTO manager_chats(project_key,project_path,session_id,provider_id,assigned_by,assigned_at,telegram_detail) VALUES('/p/demo','/p/demo','mgr-1','claude','user',1,'full')",
            [],
        )
        .unwrap();
        let card = json!({
            "body": "hub fallback",
            "payload": {
                "taskChanges": [
                    {"historyId": 41, "taskId": "t1", "ref": "demo/1", "summary": "demo/1 \"Payroll fix\": notes changed to ACME salaries", "projectKey": "/p/demo"},
                    {"historyId": null, "taskId": null, "ref": null, "summary": "demo settings: statuses changed", "projectKey": "/p/demo"}
                ],
                "taskChangesMore": 3
            }
        });
        let full = card_for_telegram(&db, &card);
        assert_eq!(
            full["body"].as_str().unwrap().lines().collect::<Vec<_>>(),
            vec![
                "Made in a turn PPM started, not one you wrote in:",
                "- demo/1 \"Payroll fix\": notes changed to ACME salaries · undo #41",
                "- demo settings: statuses changed",
                "- …and 3 more (see each task's History in PPM)",
            ]
        );

        db.execute("UPDATE manager_chats SET telegram_detail='title' WHERE project_key='/p/demo'", []).unwrap();
        let title_only = card_for_telegram(&db, &card);
        let body = title_only["body"].as_str().unwrap();
        assert_eq!(
            body.lines().skip(1).take(2).collect::<Vec<_>>(),
            vec![
                "- demo/1 \"Payroll fix\" (details in PPM)",
                "- A settings change in demo (details in PPM)",
            ]
        );
        assert!(!body.contains("ACME"));
        let (rows, _) = task_card_rows(&TaskCardExtras { links: Vec::new(), undos: vec![41] }, "c", "1", body, &Codes::system_clock());
        assert!(rows.is_empty());

        let other = json!({"body": "plain", "payload": {}});
        assert_eq!(card_for_telegram(&db, &other), other);
    }
}
