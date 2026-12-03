//! `ppm manager` (`b22b8718:src/cli/commands/manager-cmd.ts`): each project's manager chat, through
//! `/api/assistant/managers`. Server only: the role is checked against the live chats and
//! announced by the running PPM. `assign` and `unassign` are refused from an AI chat (advisory).

use super::project_ctx::{
    current_project_name, encode_uri_component, fail, print_table, resolve_chat_target,
    server_only_request, C_DIM, C_GREEN, C_RESET, C_YELLOW, DEFAULT_TIMEOUT,
};
use crate::cli::{
    client::{in_ai_chat, CliClient, CliContext},
    slice_d::{
        cmdr::{Cmd, Matches},
        js_field, js_truthy, pretty_json,
    },
};
use serde_json::{json, Value};

const SERVER_ONLY: &str = "Manager chats are set in the running PPM.";

fn managers_path(project: &str) -> String {
    format!("/assistant/managers/{}", encode_uri_component(project))
}

async fn api(client: &mut CliClient, method: &str, path: &str, body: Option<Value>) -> Value {
    match server_only_request(client, method, path, body, DEFAULT_TIMEOUT, SERVER_ONLY).await {
        Ok(v) => v,
        Err(e) => fail(&e.to_string()),
    }
}

fn refuse_in_ai_chat(command: &str, tool: &str) {
    if !in_ai_chat() {
        return;
    }
    fail(&format!(
        "ppm manager {command} is refused here from an AI chat: the manager chat is the one PPM \
         Assistant messages without asking. The PPM Assistant uses its {tool} tool (the user sees \
         a card); otherwise the user does it from the chat's menu in PPM, or runs the command."
    ));
}

/// `title ?? "(untitled)"`.
fn title_or_untitled(v: &Value) -> String {
    match v.get("title") {
        None | Some(Value::Null) => "(untitled)".to_owned(),
        Some(t) => crate::basic::settings_config::js_string(t),
    }
}

pub(super) fn family() -> Cmd {
    let chat_project = (
        "-p, --project <name>",
        "Project name or path (default: the project PPM recorded for the chat)",
    );
    let project = (
        "-p, --project <name>",
        "Project name or path (default: the current folder's project)",
    );
    Cmd::new(
        "manager",
        "Each project's manager chat: the chat PPM Assistant messages without asking",
    )
    .sub(Cmd::new("list", "List every project's manager chat").opt("--json", "Print JSON"))
    .sub(
        Cmd::new(
            "assign <session>",
            "Make an existing Claude chat its project's manager chat. Refused from an AI chat (use manager_assign)",
        )
        .opt(chat_project.0, chat_project.1)
        .opt("--replace", "Take the role from the project's current manager chat"),
    )
    .sub(
        Cmd::new(
            "unassign",
            "Stop a project's manager chat being the manager; the chat is kept. Refused from an AI chat (use manager_unassign)",
        )
        .opt(project.0, project.1),
    )
}

pub(super) async fn run(ctx: CliContext, m: &Matches) {
    match m.path.last().map(String::as_str) {
        Some("list") => list(ctx, m.flag("--json")).await,
        Some("assign") => assign(ctx, m).await,
        Some("unassign") => unassign(ctx, m).await,
        other => unreachable!("cmdr matched a manager path no handler owns: {other:?}"),
    }
}

async fn list(ctx: CliContext, as_json: bool) {
    let mut client = CliClient::new(ctx);
    let answer = api(&mut client, "GET", "/assistant/managers", None).await;
    let managers = answer["managers"].as_array().map(Vec::as_slice).unwrap_or(&[]);
    if as_json {
        println!("{}", pretty_json(&answer["managers"]));
        return;
    }
    if managers.is_empty() {
        println!(
            "{C_YELLOW}No manager chats yet.{C_RESET} Set one with `ppm manager assign <session> -p <project>` or from a chat's menu in PPM."
        );
        return;
    }
    let rows: Vec<Vec<String>> = managers
        .iter()
        .map(|m| {
            vec![
                js_field(m, "projectName"),
                title_or_untitled(m),
                js_field(m, "sessionId"),
                js_field(m, "phase"),
                js_field(m, "permissionMode"),
            ]
        })
        .collect();
    print_table(&["Project", "Chat", "Session", "State", "Mode"], &rows);
}

async fn assign(ctx: CliContext, m: &Matches) {
    refuse_in_ai_chat("assign", "manager_assign");
    let chat = resolve_chat_target(&ctx, m.arg(0).unwrap_or_default(), m.value("--project"))
        .unwrap_or_else(|e| fail(&e));
    let project = chat.project.clone();
    let mut client = CliClient::new(ctx);
    let check = api(
        &mut client,
        "GET",
        &format!(
            "{}/check?sessionId={}",
            managers_path(&project),
            encode_uri_component(&chat.id)
        ),
        None,
    )
    .await;
    if js_truthy(&check["already"]) {
        println!("{C_DIM}{} already is the manager chat of {project}.{C_RESET}", chat.id);
        return;
    }
    if js_truthy(&check["replaces"]) && !m.flag("--replace") {
        fail(&format!(
            "{project} already has a manager chat: \"{}\" ({}). Pass --replace to take the role \
             from it, or run `ppm manager unassign` first.",
            title_or_untitled(&check["replaces"]),
            js_field(&check["replaces"], "sessionId"),
        ));
    }
    let done = api(
        &mut client,
        "PUT",
        &managers_path(&project),
        Some(json!({ "sessionId": chat.id })),
    )
    .await;
    let replaced = match done.get("replaced") {
        Some(r) if js_truthy(r) => format!(
            " (replaces {}, which keeps its history)",
            crate::basic::settings_config::js_string(r)
        ),
        _ => String::new(),
    };
    println!(
        "{C_GREEN}Manager chat of {project}:{C_RESET} {}{replaced}",
        js_field(&done, "sessionId")
    );
    if check["permissionMode"] == "bypassPermissions" {
        println!("{C_YELLOW}This chat runs without approval prompts.{C_RESET}");
    }
}

async fn unassign(ctx: CliContext, m: &Matches) {
    refuse_in_ai_chat("unassign", "manager_unassign");
    let project = current_project_name(&ctx, m.value("--project")).unwrap_or_else(|e| fail(&e));
    let mut client = CliClient::new(ctx);
    let done = api(&mut client, "DELETE", &managers_path(&project), None).await;
    if js_truthy(&done["removed"]) {
        println!("{C_GREEN}Unassigned:{C_RESET} {project} has no manager chat now; the chat is kept.");
    } else {
        println!("{C_DIM}{project} had no manager chat; nothing changed.{C_RESET}");
    }
}
