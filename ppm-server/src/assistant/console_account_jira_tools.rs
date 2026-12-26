//! `console_host_off`, `account_set_enabled`, `account_pick`, `jira_config_test`: what `ppm console-host off`,
//! `ppm accounts enable/disable/pick` and `ppm jira config test` did from the Assistant's shell, which its narrow chat
//! token no longer lets through the server. Each calls the route (or, for the service, the control call) the command
//! called, in-process.
//!
//! Protection: switching the Remote Desktop service off always asks on a card, Full mode included, and only a press
//! counts (switching it back on needs an administrator); the account changes ask on a card as the Assistant's other
//! changes do; the Jira test only reads, so it runs at once. Nothing here hands out a token: an account is shown by its
//! id, label and status only, and the Jira test answers whether it connected or Jira's error.
use super::approval_broker::{self as broker, Ask, Verdict};
use super::card_summary::{exact_fact, fact};
use super::project_tools::encode_component;
use super::settings_route::{dispatch, dispatch_on, RouteResult};
use super::settings_write::{not_approved, Refusal};
use crate::{api, Server};
use rusqlite::OptionalExtension;
use serde_json::{json, Value};

pub(crate) const TOOLS: &[&str] = &["console_host_off", "account_set_enabled", "account_pick", "jira_config_test"];
const CONSOLE_ALWAYS: &str = "Switching the Remote Desktop service off always requires your approval: switching it back on needs an administrator.";

pub(crate) async fn call(s: &Server, session: &str, tool: &str, args: Value) -> Result<Value, Refusal> {
    match tool {
        "console_host_off" => console_host_off(s, session).await,
        "account_set_enabled" => account_set_enabled(s, session, &args).await,
        "account_pick" => account_pick(s, session).await,
        "jira_config_test" => jira_config_test(s, &args).await.map_err(Refusal::Text),
        _ => Err(Refusal::Text("Unknown tool".into())),
    }
}

pub(crate) fn console_off_ask() -> Ask {
    Ask {
        tool: "console_host_off",
        input: json!({}),
        summary: json!({"headline": "Switch the Remote Desktop service off", "facts": [
            fact("Service", "Remote Desktop for the sign-in, lock and UAC screens", None)],
            "warning": "Remote Desktop falls back to the old path, which cannot reach those screens, until an administrator switches the service back on."}),
        connection_id: None,
        touches_private: false,
        always_ask: Some(CONSOLE_ALWAYS.into()),
    }
}

async fn console_host_off(s: &Server, session: &str) -> Result<Value, Refusal> {
    let verdict = broker::request(s, super::ASSISTANT_PROJECT, session, console_off_ask()).await;
    // Only the user's own press: no paper or later policy may stand in for it.
    if !matches!(verdict, Verdict::Approved { auto: false }) {
        return Err(not_approved("switch the Remote Desktop service off", &verdict));
    }
    use crate::ops::console_host_pipe::{pipes, CONTROL_TIMEOUT};
    crate::ops::console_host_status::turn_off(&pipes(), CONTROL_TIMEOUT)
        .await
        .map_err(|why| Refusal::Text(format!("Could not switch the service off: {why}")))?;
    Ok(json!({"outcome": "off", "note": "The service is off. Remote Desktop uses the old path until an administrator switches it back on."}))
}

/// An account as the Assistant reads it: never its tokens or sign-in.
pub(crate) fn shown(a: &Value) -> Value {
    json!({"id": a["id"], "label": a["label"], "status": a["status"]})
}

fn name_of(a: &Value) -> String {
    a["label"].as_str().filter(|l| !l.is_empty()).or_else(|| a["id"].as_str()).unwrap_or("?").to_owned()
}

async fn claude_accounts(s: &Server) -> Result<Vec<Value>, Refusal> {
    let res = dispatch(s, "GET", "/api/accounts", None).await;
    if !res.ok {
        return Err(Refusal::Text(format!("PPM could not list the Claude accounts: {}", res.error_text())));
    }
    Ok(res.data.and_then(|d| d.as_array().cloned()).unwrap_or_default())
}

/// The one account `wanted` names: its id, else a label only one account has.
pub(crate) fn find_account<'a>(rows: &'a [Value], wanted: &str) -> Result<&'a Value, String> {
    if let Some(a) = rows.iter().find(|a| a["id"] == wanted) {
        return Ok(a);
    }
    let by_label: Vec<&Value> = rows.iter().filter(|a| a["label"].as_str().is_some_and(|l| l.eq_ignore_ascii_case(wanted))).collect();
    match by_label.as_slice() {
        [one] => Ok(*one),
        [] => Err(format!("No Claude account has the id or label \"{}\". chat_account_status lists them.", wanted.chars().take(80).collect::<String>())),
        _ => Err(format!("{} Claude accounts are labelled \"{wanted}\"; name it by its id.", by_label.len())),
    }
}

async fn account_set_enabled(s: &Server, session: &str, args: &Value) -> Result<Value, Refusal> {
    let Some(wanted) = args["account"].as_str().map(str::trim).filter(|w| !w.is_empty() && w.chars().count() <= 200) else {
        return Err(Refusal::Text("`account` must be an account's id or label (see chat_account_status).".into()));
    };
    let Some(enabled) = args["enabled"].as_bool() else {
        return Err(Refusal::Text("`enabled` must be true or false.".into()));
    };
    let rows = claude_accounts(s).await?;
    let account = find_account(&rows, wanted).map_err(Refusal::Text)?;
    let (id, name) = (account["id"].as_str().unwrap_or_default().to_owned(), name_of(account));
    let status = if enabled { "active" } else { "disabled" };
    if account["status"] == status {
        return Ok(json!({"outcome": "unchanged", "account": shown(account)}));
    }
    let mut summary = json!({"headline": format!("{} the Claude account {name}", if enabled { "Turn on" } else { "Turn off" }),
        "facts": [fact("Account", &name, None), exact_fact("ID", &id, None),
                  fact("Now", account["status"].as_str().unwrap_or("unknown"), None)]});
    if !enabled {
        summary["warning"] = json!("Chats stop using this account until it is turned back on.");
    }
    let ask = Ask { tool: "account_set_enabled", input: json!({"id": id, "enabled": enabled}), summary,
        connection_id: None, touches_private: false, always_ask: None };
    let verdict = broker::request(s, super::ASSISTANT_PROJECT, session, ask).await;
    if !matches!(verdict, Verdict::Approved { .. }) {
        return Err(not_approved(if enabled { "turn the account on" } else { "turn the account off" }, &verdict));
    }
    let res = dispatch(s, "PATCH", &format!("/api/accounts/{}", encode_component(&id)), Some(json!({"status": status}).to_string())).await;
    if !res.ok {
        return Err(Refusal::Text(format!("The account was not changed: {}", res.error_text())));
    }
    Ok(json!({"outcome": if enabled { "enabled" } else { "disabled" }, "account": {"id": id, "label": account["label"], "status": status}}))
}

async fn account_pick(s: &Server, session: &str) -> Result<Value, Refusal> {
    let summary = json!({"headline": "Pick the Claude account for the next chat", "facts": [
        fact("Effect", "PPM's account rotation moves on, as a new chat would move it", None)]});
    let ask = Ask { tool: "account_pick", input: json!({}), summary, connection_id: None, touches_private: false, always_ask: None };
    let verdict = broker::request(s, super::ASSISTANT_PROJECT, session, ask).await;
    if !matches!(verdict, Verdict::Approved { .. }) {
        return Err(not_approved("pick the next Claude account", &verdict));
    }
    let res = dispatch(s, "POST", "/api/accounts/pick", Some("{}".into())).await;
    if !res.ok {
        return Err(Refusal::Text(format!("No account was picked: {}", res.error_text())));
    }
    Ok(pick_answer(res.data.as_ref()))
}

/// What the pick route answered, as the CLI prints it: the account, a usage check that timed out, or none free.
pub(crate) fn pick_answer(data: Option<&Value>) -> Value {
    match data {
        Some(a) if a.is_object() => json!({"outcome": "picked", "account": shown(a)}),
        Some(Value::String(t)) if t == "timeout" => json!({"outcome": "timeout", "note": "The usage check timed out; no account was picked."}),
        _ => json!({"outcome": "none", "note": "No Claude account can serve a chat right now."}),
    }
}

async fn jira_config_test(s: &Server, args: &Value) -> Result<Value, String> {
    let Some(project) = args["project"].as_str().map(str::trim).filter(|p| !p.is_empty()).map(str::to_owned) else {
        return Err("`project` is required: the name of a registered project (see projects_list).".into());
    };
    let name = project.clone();
    let id = api::db(s.clone(), move |db| Ok(db.query_row("SELECT rowid FROM projects WHERE name=?1", [&name], |r| r.get::<_, i64>(0)).optional()?))
        .await
        .map_err(|e| e.1)?
        .ok_or_else(|| format!("No registered project is named \"{}\".", project.chars().take(80).collect::<String>()))?;
    let router = crate::jira::routes().with_state(s.clone());
    let res = dispatch_on(router, "POST", &format!("/api/jira/config/{id}/test"), Some("{}".into())).await;
    jira_answer(&project, &res)
}

/// The test route's answer for the AI: connected, or the route's own error (it never carries the token).
pub(crate) fn jira_answer(project: &str, res: &RouteResult) -> Result<Value, String> {
    if res.ok && res.data.as_ref().is_some_and(|d| d["connected"] == true) {
        Ok(json!({"connected": true, "project": project}))
    } else {
        Err(format!("The Jira connection of \"{project}\" did not work: {}", res.error_text()))
    }
}

#[cfg(test)]
#[path = "console_account_jira_tools_tests.rs"]
mod tests;
