pub(crate) mod settings;
pub(crate) mod persona;
pub(crate) mod remote_desktop_admin_unlock;
pub(crate) mod remote_desktop_links;
pub(crate) mod remote_desktop_passkeys;
pub(crate) mod console_account_jira_tools;
pub(crate) mod remote_desktop_show_desktop;
pub(crate) mod reply_language;
mod reply_language_detect;
pub(crate) mod mcp_tokens;
pub(crate) mod provenance;
pub(crate) mod notebook_tools;
pub(crate) mod watch_tools;
pub(crate) mod cli_reference;
pub(crate) mod hub_tools;
mod recent_answers;
pub(crate) mod standing_instruction;
pub(crate) mod rule_source;
mod agent_rules_tools;
mod report_wake;
mod card_priority;
pub(crate) mod org_tools;
pub(crate) mod manager_tools;
pub(crate) mod terminal_type_tool;
pub(crate) mod system_tools;
pub(crate) mod codex_quota_tools;
pub(crate) mod background_work_tool;
pub(crate) mod browser_grant_tool;
pub(crate) mod heavy_queue_tool;
pub(crate) mod tunnel_tools;
pub(crate) mod chat_read_tools;
pub(crate) mod chat_tools;
pub(crate) mod sql_write_target;
pub(crate) mod db_write_old_rows;
pub(crate) mod db_tools;
pub(crate) mod db_connection_tools;
pub(crate) mod mcp;
pub(crate) mod approval_broker;
// The Assistant's screen tools reach the user's device through these; the chat sockets register with `requesting_device`.
#[allow(dead_code)]
pub(crate) mod device_broker;
#[allow(dead_code)]
pub(crate) mod requesting_device;
#[allow(dead_code)]
pub(crate) mod open_tab_target;
#[allow(dead_code)]
pub(crate) mod tab_target;
pub(crate) mod ui_env;
pub(crate) mod ui_tools;
pub(crate) mod ui_path_tools;
pub(crate) mod ui_read_tab;
pub(crate) mod ui_command_tools;
pub(crate) mod full_mode;
pub(crate) mod save_listeners;
mod settings_read;
mod settings_changes;
// The settings tools' core: the Assistant's MCP endpoint calls `settings_tools` (see docs/p8-assistant-settings.md).
// Until that endpoint lands only the routes and the tests use it.
#[allow(dead_code)]
pub(crate) mod settings_catalog;
#[allow(dead_code)]
pub(crate) mod settings_entries;
pub(crate) mod settings_collab;
pub(crate) mod settings_approval_rules;
pub(crate) mod settings_voice;
pub(crate) mod settings_voice_gpu;
pub(crate) mod settings_ai_more;
pub(crate) mod settings_accounts;
mod settings_codex_credits;
pub(crate) mod settings_assistant_more;
pub(crate) mod settings_misc;
pub(crate) mod settings_learn_and_update_channel;
pub(crate) mod settings_autostart;
pub(crate) mod settings_overnight;
pub(crate) mod settings_actions;
#[allow(dead_code)]
pub(crate) mod settings_refused;
#[allow(dead_code)]
pub(crate) mod settings_log;
#[allow(dead_code)]
pub(crate) mod settings_route;
#[allow(dead_code)]
pub(crate) mod settings_apply;
#[allow(dead_code)]
pub(crate) mod settings_tools;
pub(crate) mod settings_write;
pub(crate) mod settings_install_tools;
// The Assistant's tool families (project, schedule, git): one confined route caller, one card vocabulary, one private-folder rule.
pub(crate) mod route_call;
pub(crate) mod private_paths;
pub(crate) mod tool_policy;
pub(crate) mod sent_file_grants;
pub(crate) mod readonly_shell;
pub(crate) mod shell_decision;
pub(crate) mod project_scope;
pub(crate) mod card_summary;
pub(crate) mod project_tools;
pub(crate) mod family;
pub(crate) mod schedule_tools;
pub(crate) mod git_support;
pub(crate) mod git_cards;
pub(crate) mod git_tools;
pub(crate) mod git_remote_tools;
pub(crate) mod git_history_tools;
/// The reserved project the Assistant's own chats live in; never a target of a tool.
pub(crate) const ASSISTANT_PROJECT: &str = "__assistant__";
pub(crate) mod cards;
pub(crate) mod card_draft_link;
pub(crate) mod card_task_closure;
mod card_ok;
pub(crate) mod card_effects;
pub(crate) mod card_grant;
pub(crate) mod card_actions;
pub(crate) mod card_forward;
pub(crate) mod card_open_chat;
pub(crate) mod mcp_sign_in_notice;
pub(crate) mod open_for_user;
pub(crate) mod user_devices;
pub(crate) mod card_live;
pub(crate) mod card_outbound;
pub(crate) mod card_reply_requests;
pub(crate) mod card_reply_migration;
pub(crate) mod card_reply_service;
pub(crate) mod card_reply_reminders;
pub(crate) mod card_reply_outbox;
pub(crate) mod card_owed_answer;
pub(crate) mod report_reply;
pub(crate) mod card_reply_tools;
pub(crate) mod card_followup;
pub(crate) mod card_followup_tracker;
pub(crate) mod task_words_followup;
mod followup_golden;
// The shared-context entry of a turn PPM starts on its own; `send_wake` (chat/socket.rs, main's wiring) is its caller.
pub(crate) mod age_text;
pub(crate) mod wake_context;
mod wake_context_golden;
pub(crate) mod forward_blocks;
pub(crate) mod chat_control;
mod card_images;
pub(crate) mod card_store;
pub(crate) mod card_awaiting_answer;
pub(crate) mod card_snooze;
pub(crate) mod card_snooze_choices;
pub(crate) mod card_snooze_service;
pub(crate) mod card_snooze_tool;
#[cfg(test)]
mod card_snooze_tests;
#[cfg(test)]
mod card_snooze_choices_tests;
pub(crate) mod card_notes;
pub(crate) mod card_lookup;
pub(crate) mod card_offer;
pub(crate) mod rules_change_tool;
pub(crate) mod rules_propose_tool;
pub(crate) mod report_duplicates;
pub(crate) mod report_tools;
pub(crate) mod report_update;
pub(crate) mod report_supersede_in_place;
pub(crate) mod full_mode_options;
pub(crate) mod report_cleanup;
pub(crate) mod card_button_check;
pub(crate) mod card_lint;
pub(crate) mod card_queue;
pub(crate) mod card_user_said;
pub(crate) mod card_glossary;
pub(crate) mod card_weekly_stats;
pub(crate) mod held_file;
pub(crate) mod child_rules;
pub(crate) mod card_reply_pick;
pub(crate) mod quiet_hours;
pub(crate) mod sessions;
pub(crate) mod managers;
pub(crate) mod manager_signals;
pub(crate) mod memory_wait_news;
pub(crate) mod live_state;
pub(crate) mod machine_back_news;
pub(crate) mod waiting_cards;
mod waiting_summary;
pub(crate) use managers::{
    announce_if_manager, announce_managers_for, current_or_retired_project as manager_project_key,
    forget_session_in_db as forget_manager_session_in_db,
};
pub(crate) mod digest_cards;
pub(crate) mod digest_sections;
pub(crate) mod telegram;
pub mod digest;
pub mod startup;
pub mod restart_news;
pub mod restart_scan;
pub(crate) mod restart_manager_notice;
pub mod wake;
pub mod watch;
use crate::{
    api::{self, Failure, Reply},
    Server,
};
use axum::{
    body::Bytes,
    extract::{Path, State},
    http::StatusCode,
    routing::{get, patch, post},
    Router,
};
use rusqlite::{params, Connection, OptionalExtension};
use serde_json::{json, Value};

/// The Assistant's settings as the rest of PPM reads them (what the save bus hands its listeners).
pub(crate) fn current_settings(db: &Connection) -> Result<Value, Failure> {
    settings::current(db)
}

pub fn routes() -> Router<Server> {
    Router::new()
        .merge(cards::routes())
        .merge(managers::routes())
        .merge(telegram::routes())
        .route("/api/assistant/settings",get(settings::get).put(settings::put))
        .route("/api/assistant/settings-changes",get(settings_changes::list))
        .route("/api/assistant/settings-changes/{id}/undo",post(settings_changes::undo))
        .merge(sessions::routes())
        .route("/api/assistant/waiting", get(waiting))
        .route("/api/assistant/notes", get(list).post(add))
        .route("/api/assistant/notes/{id}", patch(edit).delete(remove))
}
fn row(r: &rusqlite::Row<'_>) -> rusqlite::Result<Value> {
    Ok(
        json!({"id":r.get::<_,i64>("id")?,"text":r.get::<_,String>("text")?,"source":r.get::<_,String>("source")?,"unverified":r.get::<_,bool>("unverified")?,"createdAt":r.get::<_,i64>("created_at")?,"updatedAt":r.get::<_,i64>("updated_at")?}),
    )
}
fn read(db: &Connection, id: i64) -> Result<Value, Failure> {
    db.query_row("SELECT * FROM assistant_notes WHERE id=?", [id], row)
        .optional()?
        .ok_or_else(|| Failure(StatusCode::NOT_FOUND, format!("No note #{id}.")))
}
fn note_id(raw: &str) -> Result<i64, Failure> {
    raw.parse::<i64>()
        .ok()
        .filter(|n| *n > 0 && *n <= 9007199254740991 && n.to_string() == raw)
        .ok_or_else(|| Failure(StatusCode::NOT_FOUND, "No such note".into()))
}
async fn list(State(s): State<Server>) -> Reply {
    api::db(s, |db| {
        let mut stmt = db.prepare("SELECT * FROM assistant_notes ORDER BY id")?;
        let notes = stmt
            .query_map([], row)?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        let used: usize = notes
            .iter()
            .map(|n| n["text"].as_str().unwrap().encode_utf16().count())
            .sum();
        Ok(api::ok(
            json!({"notes":notes,"used":used,"cap":4000,"noteMax":300}),
        ))
    })
    .await
}
enum Change {
    Add(String),
    Edit(i64, String),
    Verify(i64),
    Delete(i64),
}
fn checked(db: &Connection, raw: &str, exclude: i64) -> Result<String, Failure> {
    let text=raw.split(|c:char|matches!(c,'\u{0009}'..='\u{000D}'|'\u{0020}'|'\u{00A0}'|'\u{1680}'|'\u{2000}'..='\u{200A}'|'\u{2028}'|'\u{2029}'|'\u{202F}'|'\u{205F}'|'\u{3000}'|'\u{FEFF}')).filter(|s|!s.is_empty()).collect::<Vec<_>>().join(" ");
    let len = text.encode_utf16().count();
    if len == 0 {
        return Err(api::bad("A note needs some text."));
    }
    if len > 300 {
        return Err(api::bad(format!(
            "A note is at most 300 characters; this one has {len}. Shorten it."
        )));
    }
    let mut stmt = db.prepare("SELECT text FROM assistant_notes WHERE id!=?")?;
    let mut used = 0;
    for value in stmt.query_map([exclude], |r| r.get::<_, String>(0))? {
        used += value?.encode_utf16().count();
    }
    if used + len > 4000 {
        return Err(api::bad(format!("The notebook holds at most 4000 characters of these lines; {used} are used by other lines and this line has {len}. Delete or shorten old lines first.")));
    }
    Ok(text)
}
async fn change(s: Server, op: Change) -> Reply {
    let events = s.events.clone();
    api::db(s,move|db|{
        let tx=db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let now=jiff::Timestamp::now().as_millisecond();
        let note=match op{
            Change::Add(raw)=>{let text=checked(&tx,&raw,-1)?;tx.execute("INSERT INTO assistant_notes(text,source,unverified,created_at,updated_at) VALUES(?1,'user',0,?2,?2)",params![text,now])?;read(&tx,tx.last_insert_rowid())?}
            Change::Edit(id,raw)=>{read(&tx,id)?;let text=checked(&tx,&raw,id)?;tx.execute("UPDATE assistant_notes SET text=?,source='user',unverified=0,updated_at=? WHERE id=?",params![text,now,id])?;read(&tx,id)?}
            Change::Verify(id)=>{tx.execute("UPDATE assistant_notes SET unverified=0 WHERE id=?",[id])?;read(&tx,id)?}
            Change::Delete(id)=>{let old=read(&tx,id)?;tx.execute("DELETE FROM assistant_notes WHERE id=?",[id])?;old}
        };
        tx.commit()?;
        let _=events.send(json!({"type":"assistant:notes_changed"}).to_string());
        Ok(api::ok(json!({"note":note})))
    }).await
}
async fn add(State(s): State<Server>, raw: Bytes) -> Reply {
    let v: Value = serde_json::from_slice(&raw).unwrap_or(Value::Null);
    let text = v["text"]
        .as_str()
        .ok_or_else(|| api::bad("Body must be { text }"))?;
    change(s, Change::Add(text.into())).await
}
async fn edit(State(s): State<Server>, Path(id): Path<String>, raw: Bytes) -> Reply {
    let id = note_id(&id)?;
    let v: Value = serde_json::from_slice(&raw).unwrap_or(Value::Null);
    let op = match (v["text"].as_str(), v["verified"] == true) {
        (Some(t), false) => Change::Edit(id, t.into()),
        (None, true) => Change::Verify(id),
        _ => return Err(api::bad("Body must be { text } or { verified: true }")),
    };
    change(s, op).await
}
async fn remove(State(s): State<Server>, Path(id): Path<String>) -> Reply {
    change(s, Change::Delete(note_id(&id)?)).await
}

async fn waiting(State(s): State<Server>) -> Reply {
    api::db(s,|db|Ok(api::ok(waiting_counts(db)?))).await
}
fn waiting_counts(db:&Connection)->Result<Value,Failure>{
    let cards = report_cleanup::list_waiting(db, jiff::Timestamp::now().as_millisecond(), false)?;
    Ok(waiting_summary::summarize(&cards))
}
