//! `ppm chat` (`76b70b9d1:src/cli/commands/chat-cmd*.ts`): the commands on one chat or on a project's
//! chat list. Each calls the project-scoped route PPM's own screens call — through the running PPM
//! that holds the database, or the same route in this process after the direct-write notice — so the
//! checks are the server's.
//!
//! This file holds the command tree, `create`, `cleanup` and the commands that change one chat
//! (rename, pin, tag, read state, delete, fork, account). `chat_list.rs` is `list`, `chat_review.rs`
//! the Review tab's commands (`changes`, `turns`, `revert-turn`) and `chat_live.rs` the ones that talk
//! to a running turn (`stop`, `send`, `resume`) and `chat_mode.rs` is `mode`.

use super::chat_live;
use super::chat_mode;
use super::chat_list;
use super::chat_review;
use super::chat_trace;
use super::project_ctx::{
    current_project_name, encode_uri_component, fail, project_request, resolve_chat_target, ChatTarget, C_CYAN,
    C_GREEN, C_RESET, DEFAULT_TIMEOUT,
};
use super::schedule::js_num;
use crate::{
    cli::{
        client::{in_ai_chat, CliClient, CliContext},
        slice_d::{
            cmdr::{Cmd, Matches},
            js_field,
        },
    },
    schedules::definition::js_number_text,
};
use serde_json::{json, Map, Value};

pub(super) const PROJECT_FLAG: &str = "-p, --project <name>";
const CHAT_PROJECT: &str = "The chat's project (default: the one PPM recorded for it)";

/// `/chat/sessions/<id><sub>`, the chat's own routes.
pub(super) fn session_sub(id: &str, sub: &str) -> String {
    format!("/chat/sessions/{}{sub}", encode_uri_component(id))
}

/// A request to a project route; a refusal is `Error: <message>` and exit 1, as `run` makes it.
pub(super) async fn request(
    client: &mut CliClient,
    method: &str,
    project: &str,
    sub: &str,
    body: Option<Value>,
) -> Value {
    match project_request(client, method, project, sub, body, DEFAULT_TIMEOUT).await {
        Ok(v) => v,
        Err(e) => fail(&e.to_string()),
    }
}

/// A command on one chat: `<verb> <session-id> ...` with `-p`, the chat resolved before it acts.
fn on_chat(spec: &str, description: &str) -> Cmd {
    Cmd::new(spec, description).opt(PROJECT_FLAG, CHAT_PROJECT)
}

pub(super) fn family() -> Cmd {
    let manage = |spec: &str, d: &str| on_chat(spec, d);
    Cmd::new("chat", "Manage AI chat sessions")
        .sub(chat_list::list_command())
        .sub(
            Cmd::new("create", "Create a new chat session in a project")
                .opt(PROJECT_FLAG, "Project name or path (default: the current folder's project)")
                .opt("--provider <provider>", "AI provider (default: PPM's default provider)")
                .opt("-t, --title <title>", "The chat's title"),
        )
        .sub(chat_live::send_command())
        .sub(chat_live::resume_command())
        .sub(manage("rename <session-id> <title>", "Rename a chat"))
        .sub(manage("pin <session-id>", "Pin a chat to the top of its project's list"))
        .sub(manage("unpin <session-id>", "Unpin a chat"))
        .sub(manage("tag <session-id> <tag>", "Tag a chat with one of its project's tags (by name or number)"))
        .sub(manage("untag <session-id>", "Remove a chat's tag"))
        .sub(manage("read <session-id>", "Mark a chat as read"))
        .sub(manage("unread <session-id>", "Mark a chat as unread"))
        .sub(manage("stop <session-id>", "Stop the chat's running turn, as PPM's Stop button does"))
        .sub(manage(
            "delete <session-id>",
            "Delete a chat; a running turn is stopped first, and nothing is deleted if it does not stop",
        ))
        .sub(manage("fork <session-id>", "Start a new chat that carries this chat's title and settings"))
        .sub(manage("account <session-id> <account-id>", "Move a chat onto another account of its provider"))
        .sub(
            Cmd::new(
                "cleanup",
                "Delete a project's chats older than N days; pinned, manager, branched and running chats are kept",
            )
            .required_opt("--older-than <days>", "Age in days (at least 1)")
            .opt(PROJECT_FLAG, "Project name or path (default: the current folder's project)")
            .opt("--provider <id>", "Only this provider's chats (default: claude)"),
        )
        .sub(manage("mode <session-id> <mode>", &chat_mode::description()).opt("--reason <text>", "Why, shown on the card when the chat gets more rights"))
        .sub(chat_review::changes_command())
        .sub(chat_review::turns_command())
        .sub(chat_review::revert_turn_command())
        .sub(chat_trace::command())
}

pub(super) async fn run(ctx: CliContext, m: &Matches) {
    let verb: Vec<&str> = m.path.iter().skip(1).map(String::as_str).collect();
    match verb.as_slice() {
        ["list"] => return chat_list::run(ctx, m).await,
        ["create"] => return create(ctx, m).await,
        ["cleanup"] => return cleanup(ctx, m).await,
        ["send"] => return chat_live::send(ctx, m).await,
        ["resume"] => return chat_live::resume(ctx, m).await,
        ["trace"] => return chat_trace::run(ctx, m).await,
        _ => {}
    }
    let mut client = CliClient::new(ctx);
    let id = m.arg(0).unwrap_or_default();
    let t = resolve_chat_target(client.context(), id, m.value("--project")).unwrap_or_else(|e| fail(&e));
    let c = &mut client;
    match verb.as_slice() {
        ["rename"] => {
            let title = m.arg(1).unwrap_or_default();
            request(c, "PATCH", &t.project, &session_sub(&t.id, ""), Some(json!({ "title": title }))).await;
            println!("{C_GREEN}Renamed:{C_RESET} {} → {title}", t.id);
        }
        ["pin"] => {
            request(c, "PUT", &t.project, &session_sub(&t.id, "/pin"), None).await;
            println!("{C_GREEN}Pinned:{C_RESET} {}", t.id);
        }
        ["unpin"] => {
            request(c, "DELETE", &t.project, &session_sub(&t.id, "/pin"), None).await;
            println!("{C_GREEN}Unpinned:{C_RESET} {}", t.id);
        }
        ["tag"] => {
            let tag = m.arg(1).unwrap_or_default();
            let tag_id = tag_id_of(c, &t.project, tag).await;
            request(c, "PATCH", &t.project, &session_sub(&t.id, "/tag"), Some(json!({ "tagId": tag_id }))).await;
            println!("{C_GREEN}Tagged:{C_RESET} {} → {tag}", t.id);
        }
        ["untag"] => {
            request(c, "DELETE", &t.project, &session_sub(&t.id, "/tag"), None).await;
            println!("{C_GREEN}Untagged:{C_RESET} {}", t.id);
        }
        ["read"] => {
            request(c, "POST", &t.project, &session_sub(&t.id, "/read"), None).await;
            println!("{C_GREEN}Marked read:{C_RESET} {}", t.id);
        }
        ["unread"] => {
            request(c, "POST", &t.project, &session_sub(&t.id, "/unread"), Some(json!({ "projectName": t.project }))).await;
            println!("{C_GREEN}Marked unread:{C_RESET} {}", t.id);
        }
        ["stop"] => chat_live::stop(c, &t).await,
        ["delete"] => {
            let query = format!("?stopRunning=1{}", provider_param(&t, "&"));
            request(c, "DELETE", &t.project, &format!("{}{query}", session_sub(&t.id, "")), None).await;
            println!("{C_GREEN}Deleted:{C_RESET} {}", t.id);
        }
        ["fork"] => {
            let query = provider_param(&t, "?");
            let s = request(c, "POST", &t.project, &format!("{}{query}", session_sub(&t.id, "/fork")), None).await;
            println!("{C_GREEN}Forked:{C_RESET} {} → {C_CYAN}{}{C_RESET}", t.id, js_field(&s, "id"));
        }
        ["account"] => {
            let account = m.arg(1).unwrap_or_default();
            request(c, "PUT", &t.project, &session_sub(&t.id, "/account"), Some(json!({ "accountId": account }))).await;
            println!("{C_GREEN}Account:{C_RESET} {} → {account}", t.id);
        }
        ["changes", rest] => chat_review::changes(c, &t, m, rest).await,
        ["turns"] => chat_review::turns(c, &t, m).await,
        ["revert-turn"] => chat_review::revert_turn(c, &t, m).await,
        ["mode"] => chat_mode::run(c, &t, m).await,
        other => unreachable!("cmdr matched a chat path no handler owns: {other:?}"),
    }
}

/// `&providerId=<id>` (or `?providerId=...`) when the chat's provider is recorded, else nothing.
fn provider_param(t: &ChatTarget, lead: &str) -> String {
    t.provider_id
        .as_deref()
        .filter(|p| !p.is_empty())
        .map(|p| format!("{lead}providerId={}", encode_uri_component(p)))
        .unwrap_or_default()
}

/// A tag given by name (case-blind) or by number, among the project's tags.
async fn tag_id_of(client: &mut CliClient, project: &str, name_or_id: &str) -> Value {
    let listed = request(client, "GET", project, "/tags", None).await;
    let tags = listed["tags"].as_array().map(Vec::as_slice).unwrap_or(&[]);
    let lower = name_or_id.to_lowercase();
    let by_name = tags.iter().find(|t| t["name"].as_str().is_some_and(|n| n.to_lowercase() == lower));
    let by_id = (!name_or_id.is_empty() && name_or_id.bytes().all(|b| b.is_ascii_digit()))
        .then(|| {
            let wanted = js_num(name_or_id);
            tags.iter().find(|t| t["id"].as_f64() == Some(wanted))
        })
        .flatten();
    match by_name.or(by_id).map(|t| t["id"].clone()).filter(|id| !id.is_null()) {
        Some(id) => id,
        None => fail(&format!(
            "No tag \"{name_or_id}\" in project {project}; see `ppm tags list -p {project}`"
        )),
    }
}

async fn create(ctx: CliContext, m: &Matches) {
    let project = current_project_name(&ctx, m.value("--project")).unwrap_or_else(|e| fail(&e));
    let mut client = CliClient::new(ctx);
    let mut body = Map::new();
    if let Some(p) = m.value("--provider").filter(|p| !p.is_empty()) {
        body.insert("providerId".into(), json!(p));
    }
    if let Some(t) = m.value("--title").filter(|t| !t.is_empty()) {
        body.insert("title".into(), json!(t));
    }
    let session = request(&mut client, "POST", &project, "/chat/sessions", Some(Value::Object(body))).await;
    println!("{C_GREEN}Created session:{C_RESET} {C_CYAN}{}{C_RESET}", js_field(&session, "id"));
    println!("Provider: {}", js_field(&session, "providerId"));
    println!("Project: {project}");
}

async fn cleanup(ctx: CliContext, m: &Matches) {
    // Advisory: the shell's approval card is the control; a clean-up sweeps many chats at once.
    if in_ai_chat() {
        fail("Not run: an AI chat does not clean up chats in bulk. Give the user the command, or delete chats one at a time.");
    }
    let raw = m.value("--older-than").unwrap_or_default();
    let days = js_num(raw);
    if !(days.is_finite() && days.fract() == 0.0) || days < 1.0 {
        fail("--older-than must be a whole number of days, at least 1");
    }
    let days = js_number_text(days);
    let project = current_project_name(&ctx, m.value("--project")).unwrap_or_else(|e| fail(&e));
    let provider = m
        .value("--provider")
        .filter(|p| !p.is_empty())
        .map(|p| format!("&providerId={}", encode_uri_component(p)))
        .unwrap_or_default();
    let mut client = CliClient::new(ctx);
    let r = request(
        &mut client,
        "DELETE",
        &project,
        &format!("/chat/sessions?olderThanDays={days}{provider}"),
        None,
    )
    .await;
    println!(
        "{C_GREEN}Deleted:{C_RESET} {} of {} chats older than {days} days in {project}",
        js_field(&r, "deleted"),
        js_field(&r, "total")
    );
}
