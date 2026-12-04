//! Slice (d) Family 6 — `ppm jira` (`jira-cmd.ts`, `jira-watcher-cmd.ts`, `b22b8718`): Jira configs,
//! watchers and tracked tickets, through `/api/jira` on the running PPM, so its watchers start and
//! stop at once and every open Jira panel refreshes. Only when no PPM holds the database do the
//! routes run here, after the direct-write notice.
//!
//! The API token is typed at a terminal (`--token-prompt`), never passed as an argument, and never
//! from an AI chat. A new site or email without a new token clears the saved one, in the route.
//! A pull runs only inside the running PPM: a watcher in debug mode starts a debug chat for each
//! new ticket, which must live in PPM, not in this command's process.

use super::{
    cmdr::{Cmd, Matches},
    console_table::{print_table, Cell, Row},
    ext::{js_stringify, request},
    fail, js_field, js_number_string, js_str_to_number, js_truthy, json_number, ppm_api_request_with,
    secret::prompt_secret,
    ReqOpts, C_CYAN, C_GREEN, C_RESET, C_YELLOW,
};
use crate::cli::{client::CliClient, slice_c::project_ctx};
use serde_json::{json, Map, Value};
use std::time::Duration;

const TIMEOUT: Duration = Duration::from_secs(30);
const MINUTE: Duration = Duration::from_secs(60);
const PULL_TIMEOUT: Duration = Duration::from_secs(300);
const WHERE: &str = "the Jira panel → Credentials";
const PULL_SERVER_ONLY: &str = "A pull runs inside the running PPM (it may start a debug chat for each new ticket).";

pub(super) fn family() -> Cmd {
    Cmd::new("jira", "Jira watcher utilities")
        .sub(
            Cmd::new("config", "Manage Jira configs")
                .sub(
                    Cmd::new(
                        "set <projectName>",
                        "Set a project's Jira site and email; a new site or email without a new token clears the saved token",
                    )
                    .required_opt("--url <url>", "Jira base URL (https://...)")
                    .required_opt("--email <email>", "Jira account email")
                    .opt("--token-prompt", "Type the API token at the terminal (required for a new config)")
                    .hidden_opt("--token <token>", "Refused: the token is typed with --token-prompt"),
                )
                .sub(Cmd::new("show <projectName>", "Show Jira config (token masked)"))
                .sub(Cmd::new("remove <projectName>", "Remove Jira config (cascades watchers + results)"))
                .sub(Cmd::new("test <projectName>", "Test Jira connection")),
        )
        .sub(
            Cmd::new("watch", "Manage Jira watchers")
                .sub(
                    Cmd::new("add", "Create a new watcher")
                        .required_opt("--config <id>", "Jira config ID")
                        .required_opt("--name <name>", "Watcher name")
                        .required_opt("--jql <jql>", "JQL filter query")
                        .opt_default("--interval <ms>", "Poll interval in ms", "\"120000\"")
                        .opt("--prompt <template>", "Custom prompt template")
                        .opt_default("--mode <mode>", "debug or notify", "\"debug\""),
                )
                .sub(
                    Cmd::new("list", "List watchers")
                        .opt("--config <id>", "Filter by config ID")
                        .opt("--json", "Print JSON"),
                )
                .sub(Cmd::new("enable <id>", "Enable watcher"))
                .sub(Cmd::new("disable <id>", "Disable watcher"))
                .sub(Cmd::new("remove <id>", "Delete watcher"))
                .sub(Cmd::new("test <id>", "Dry-run poll (show matches without creating tasks)"))
                .sub(Cmd::new("pull [id]", "Manual pull (one watcher or all enabled)")),
        )
        .sub(
            Cmd::new("results", "View Jira watch results")
                .runs()
                .opt("--watcher <id>", "Filter by watcher ID")
                .opt("--status <status>", "Filter by status")
                .sub(Cmd::new("delete <id>", "Soft-delete result")),
        )
        .sub(
            Cmd::new("track <issueKey>", "Manually track a Jira issue")
                .required_opt("--config <id>", "Jira config ID"),
        )
}

/// `/api/jira<sub>`, through the server or here.
async fn jira(
    client: &mut CliClient,
    method: &str,
    sub: &str,
    body: Option<Value>,
    timeout: Duration,
    opts: ReqOpts<'_>,
) -> Value {
    request(client, method, &format!("/jira{sub}"), body, timeout, opts).await
}

/// `Number(text)` as a JSON value (NaN and the infinities become `null`, as `JSON.stringify` has them).
fn number_json(text: &str) -> Value {
    json_number(js_str_to_number(text))
}

/// `String(Number(text))`: what a path or query shows of an id.
fn number_text(text: &str) -> String {
    js_number_string(js_str_to_number(text))
}

/// `a === b` for two JSON values.
fn strict_eq(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Number(x), Value::Number(y)) => x.as_f64() == y.as_f64(),
        (Value::Object(_), _) | (Value::Array(_), _) => false,
        _ => a == b,
    }
}

/// `projectNameOf`: a project given as a name or path, as the registered name (an empty one means
/// the project the current folder is in, as `resolveProject({ project: "" })` does).
fn project_name(client: &CliClient, name_or_path: &str) -> String {
    let found = if name_or_path.is_empty() {
        project_ctx::resolve_project(client.context(), None).map(|(name, _)| name)
    } else {
        project_ctx::project_name_of(client.context(), name_or_path)
    };
    found.unwrap_or_else(|e| fail(&e))
}

/// The database id of the project a command names, which Jira's routes key on.
async fn project_id_of(client: &mut CliClient, project: &str) -> Value {
    let name = project_name(client, project);
    let rows = jira(client, "GET", "/config/projects", None, TIMEOUT, ReqOpts::default()).await;
    let found = rows
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or_default()
        .iter()
        .find(|p| p.get("name").is_some_and(|n| n.as_str() == Some(name.as_str())));
    match found {
        Some(row) => row.get("id").cloned().unwrap_or(Value::Null),
        None => fail(&format!("Project \"{name}\" not found")),
    }
}

/// A value as a path segment (`/config/${projectId}`).
fn segment(v: &Value) -> String {
    match v {
        Value::Null => "null".to_owned(),
        other => super::js_value_string(other),
    }
}

/// `application/x-www-form-urlencoded` of one value, as `URLSearchParams` writes it.
fn form_encode(raw: &str) -> String {
    let mut out = String::new();
    for b in raw.bytes() {
        match b {
            b'*' | b'-' | b'.' | b'_' | b'0'..=b'9' | b'A'..=b'Z' | b'a'..=b'z' => out.push(char::from(b)),
            b' ' => out.push('+'),
            other => out.push_str(&format!("%{other:02X}")),
        }
    }
    out
}

/// `(text ?? "").slice(0, 50)`: the first 50 UTF-16 units; a pair cut in half prints as U+FFFD.
fn first_50_units(text: &str) -> String {
    let units: Vec<u16> = text.encode_utf16().take(50).collect();
    String::from_utf16_lossy(&units)
}

fn brief(w: &Value) -> Row {
    let field = |key: &str| w.get(key).cloned().map_or(Cell::Undefined, Cell::Json);
    vec![
        ("id", field("id")),
        ("config", field("jiraConfigId")),
        ("name", field("name")),
        ("jql", field("jql")),
        ("mode", field("mode")),
        ("intervalMs", field("intervalMs")),
        ("enabled", field("enabled")),
    ]
}

fn result_row(r: &Value) -> Row {
    let field = |key: &str| r.get(key).cloned().map_or(Cell::Undefined, Cell::Json);
    let summary = match r.get("issueSummary") {
        None | Some(Value::Null) => String::new(),
        Some(Value::String(s)) => first_50_units(s),
        Some(other) => first_50_units(&super::js_value_string(other)),
    };
    vec![
        ("id", field("id")),
        ("key", field("issueKey")),
        ("status", field("status")),
        ("summary", Cell::Json(Value::String(summary))),
        ("source", field("source")),
    ]
}

pub(super) async fn run(client: &mut CliClient, m: Matches) {
    match m.path.get(1).map(String::as_str) {
        Some("config") => config(client, &m).await,
        Some("watch") => watch(client, &m).await,
        Some("results") => results(client, &m).await,
        Some("track") => track(client, &m).await,
        other => unreachable!("not a jira command: {other:?}"),
    }
}

async fn config(client: &mut CliClient, m: &Matches) {
    let name = m.arg(0).unwrap_or_default();
    match m.path.get(2).map(String::as_str) {
        Some("set") => {
            if m.value("--token").is_some() {
                fail("The API token is never passed as an argument (it lands in shell history). Use --token-prompt.");
            }
            let project_id = project_id_of(client, name).await;
            let token = m
                .flag("--token-prompt")
                .then(|| prompt_secret("Jira API token: ", "The Jira API token", WHERE));
            if m.flag("--token-prompt") && token.as_deref().unwrap_or_default().is_empty() {
                fail("No token typed; nothing was changed.");
            }
            let url = m.value("--url").unwrap_or_default();
            let email = m.value("--email").unwrap_or_default();
            let mut body = Map::new();
            body.insert("baseUrl".into(), json!(url));
            body.insert("email".into(), json!(email));
            if let Some(t) = token.filter(|t| !t.is_empty()) {
                body.insert("token".into(), json!(t));
            }
            let path = format!("/config/{}", segment(&project_id));
            let saved = jira(client, "PUT", &path, Some(Value::Object(body)), TIMEOUT, ReqOpts::default()).await;
            println!("{C_GREEN}✓{C_RESET} Jira config saved for \"{name}\" (id: {})", js_field(&saved, "id"));
            if js_truthy(&saved["tokenCleared"]) {
                println!(
                    "{C_YELLOW}The site or email changed, so the saved API token was cleared. Enter the API token again:{C_RESET}"
                );
                println!("  ppm jira config set {name} --url {url} --email {email} --token-prompt");
            } else if !js_truthy(&saved["hasToken"]) {
                println!("{C_YELLOW}No API token is saved; enter it with --token-prompt.{C_RESET}");
            }
        }
        Some("show") => {
            let project_id = project_id_of(client, name).await;
            let configs = jira(client, "GET", "/config", None, TIMEOUT, ReqOpts::default()).await;
            let found = configs
                .as_array()
                .map(Vec::as_slice)
                .unwrap_or_default()
                .iter()
                .find(|c| c.get("projectId").is_some_and(|p| strict_eq(p, &project_id)));
            let Some(cfg) = found else {
                return println!("{C_YELLOW}No Jira config for \"{name}\"{C_RESET}");
            };
            println!("  ID:    {}", js_field(cfg, "id"));
            println!("  URL:   {}", js_field(cfg, "baseUrl"));
            println!("  Email: {}", js_field(cfg, "email"));
            let token = if js_truthy(&cfg["hasToken"]) {
                "****"
            } else {
                "(none — enter the API token again with --token-prompt)"
            };
            println!("  Token: {token}");
        }
        Some("remove") => {
            let project_id = project_id_of(client, name).await;
            let path = format!("/config/{}", segment(&project_id));
            jira(client, "DELETE", &path, None, TIMEOUT, ReqOpts::default()).await;
            println!("{C_GREEN}✓{C_RESET} Config removed for \"{name}\"");
        }
        Some("test") => {
            let project_id = project_id_of(client, name).await;
            let path = format!("/config/{}/test", segment(&project_id));
            jira(client, "POST", &path, Some(json!({})), MINUTE, ReqOpts::default()).await;
            println!("{C_GREEN}✓{C_RESET} Connection successful");
        }
        other => unreachable!("not a jira config command: {other:?}"),
    }
}

async fn watch(client: &mut CliClient, m: &Matches) {
    let id = m.arg(0).unwrap_or_default();
    match m.path.get(2).map(String::as_str) {
        Some("add") => {
            let mut body = Map::new();
            body.insert("configId".into(), number_json(m.value("--config").unwrap_or_default()));
            body.insert("name".into(), json!(m.value("--name").unwrap_or_default()));
            body.insert("jql".into(), json!(m.value("--jql").unwrap_or_default()));
            body.insert("intervalMs".into(), number_json(m.value("--interval").unwrap_or("120000")));
            if let Some(prompt) = m.value("--prompt") {
                body.insert("promptTemplate".into(), json!(prompt));
            }
            body.insert("mode".into(), json!(m.value("--mode").unwrap_or("debug")));
            let w = jira(client, "POST", "/watchers", Some(Value::Object(body)), TIMEOUT, ReqOpts::default()).await;
            println!("{C_GREEN}✓{C_RESET} Watcher created (id: {})", js_field(&w, "id"));
        }
        Some("list") => {
            let config_ids: Vec<String> = match m.value("--config").filter(|c| !c.is_empty()) {
                Some(c) => vec![number_text(c)],
                None => {
                    let configs = jira(client, "GET", "/config", None, TIMEOUT, ReqOpts::default()).await;
                    configs
                        .as_array()
                        .map(Vec::as_slice)
                        .unwrap_or_default()
                        .iter()
                        .map(|c| segment(c.get("id").unwrap_or(&Value::Null)))
                        .collect()
                }
            };
            let mut list: Vec<Value> = Vec::new();
            for config_id in config_ids {
                let path = format!("/watchers?configId={config_id}");
                let page = jira(client, "GET", &path, None, TIMEOUT, ReqOpts::default()).await;
                list.extend(page.as_array().cloned().unwrap_or_default());
            }
            if m.flag("--json") {
                return println!("{}", js_stringify(&Value::Array(list), Some(2)));
            }
            if list.is_empty() {
                return println!("No watchers found.");
            }
            let rows: Vec<Row> = list.iter().map(brief).collect();
            print_table(&rows);
        }
        Some(verb @ ("enable" | "disable")) => {
            let enabled = verb == "enable";
            let path = format!("/watchers/{}", number_text(id));
            jira(client, "PUT", &path, Some(json!({ "enabled": enabled })), TIMEOUT, ReqOpts::default()).await;
            println!("{C_GREEN}✓{C_RESET} Watcher {id} {}", if enabled { "enabled" } else { "disabled" });
        }
        Some("remove") => {
            jira(client, "DELETE", &format!("/watchers/{}", number_text(id)), None, TIMEOUT, ReqOpts::default()).await;
            println!("{C_GREEN}✓{C_RESET} Watcher {id} deleted");
        }
        Some("test") => {
            let w = jira(client, "GET", &format!("/watchers/{}", number_text(id)), None, TIMEOUT, ReqOpts::default()).await;
            let mut body = Map::new();
            for (key, from) in [("configId", "jiraConfigId"), ("jql", "jql")] {
                if let Some(v) = w.get(from) {
                    body.insert(key.into(), v.clone());
                }
            }
            let res = jira(client, "POST", "/watchers/test-jql", Some(Value::Object(body)), MINUTE, ReqOpts::default()).await;
            let issues: &[Value] = match &res["issues"] {
                Value::Array(items) => items,
                _ => fail("Cannot read properties of undefined (reading 'length')"),
            };
            println!("Found {} issues (showing {}):", js_field(&res, "total"), issues.len());
            for issue in issues {
                let Some(fields) = issue.get("fields").filter(|f| f.is_object()) else {
                    fail("Cannot read properties of undefined (reading 'summary')")
                };
                println!("  {C_CYAN}{}{C_RESET} {}", js_field(issue, "key"), js_field(fields, "summary"));
            }
        }
        Some("pull") => {
            let opts = ReqOpts { server_only: Some(PULL_SERVER_ONLY), ..ReqOpts::default() };
            let named = (!id.is_empty()).then_some(id);
            let res = match named {
                Some(id) => {
                    let path = format!("/watchers/{}/pull", number_text(id));
                    jira(client, "POST", &path, Some(json!({})), PULL_TIMEOUT, opts).await
                }
                None => jira(client, "POST", "/watchers/pull-all", Some(json!({})), PULL_TIMEOUT, opts).await,
            };
            println!(
                "{C_GREEN}✓{C_RESET} Pulled {} new issue(s){}",
                js_field(&res, "newIssues"),
                if named.is_some() { "" } else { " total" }
            );
        }
        other => unreachable!("not a jira watch command: {other:?}"),
    }
}

async fn results(client: &mut CliClient, m: &Matches) {
    if m.path.get(2).map(String::as_str) == Some("delete") {
        let id = m.arg(0).unwrap_or_default();
        jira(client, "DELETE", &format!("/results/{}", number_text(id)), None, TIMEOUT, ReqOpts::default()).await;
        return println!("{C_GREEN}✓{C_RESET} Result {id} deleted");
    }
    let mut query: Vec<String> = Vec::new();
    if let Some(w) = m.value("--watcher").filter(|w| !w.is_empty()) {
        query.push(format!("watcherId={}", form_encode(&number_text(w))));
    }
    if let Some(s) = m.value("--status").filter(|s| !s.is_empty()) {
        query.push(format!("status={}", form_encode(s)));
    }
    let search = query.join("&");
    let path = if search.is_empty() { "/results".to_owned() } else { format!("/results?{search}") };
    let list = jira(client, "GET", &path, None, TIMEOUT, ReqOpts::default()).await;
    let list: &[Value] = list.as_array().map(Vec::as_slice).unwrap_or_default();
    if list.is_empty() {
        return println!("No results.");
    }
    let rows: Vec<Row> = list.iter().map(result_row).collect();
    print_table(&rows);
}

async fn track(client: &mut CliClient, m: &Matches) {
    let key = m.arg(0).unwrap_or_default();
    let body = json!({ "configId": number_json(m.value("--config").unwrap_or_default()), "issueKey": key });
    match ppm_api_request_with(client, "POST", "/jira/results/manual", Some(body), MINUTE, ReqOpts::default()).await {
        Ok(res) => println!("{C_GREEN}✓{C_RESET} Tracking {}", js_field(&res, "issueKey")),
        Err(message) if message.to_lowercase().contains("already tracked") => {
            println!("{C_YELLOW}Already tracked{C_RESET}")
        }
        Err(message) => fail(&message),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_watcher_row_keeps_every_column_even_when_the_field_is_missing() {
        let row = brief(&json!({"id": 3, "jiraConfigId": 1, "name": "n", "enabled": false}));
        let keys: Vec<&str> = row.iter().map(|(k, _)| *k).collect();
        assert_eq!(keys, ["id", "config", "name", "jql", "mode", "intervalMs", "enabled"]);
        assert!(matches!(row[3].1, Cell::Undefined));
        assert!(matches!(row[0].1, Cell::Json(_)));
    }

    #[test]
    fn a_result_summary_is_cut_at_fifty_utf16_units() {
        let row = result_row(&json!({"id": 1, "issueKey": "A-1", "status": "new", "issueSummary": "é".repeat(60), "source": "poll"}));
        match &row[3].1 {
            Cell::Json(Value::String(s)) => assert_eq!(s.chars().count(), 50),
            _ => panic!("summary is text"),
        }
        // 49 letters then an emoji: its high half survives the cut and prints as U+FFFD.
        let cut = first_50_units(&format!("{}😀tail", "a".repeat(49)));
        assert_eq!(cut, format!("{}\u{FFFD}", "a".repeat(49)));
        let none = result_row(&json!({"id": 2, "issueSummary": null}));
        assert!(matches!(&none[3].1, Cell::Json(Value::String(s)) if s.is_empty()));
        assert!(matches!(none[1].1, Cell::Undefined));
    }

    #[test]
    fn ids_read_as_javascript_numbers() {
        assert_eq!(number_text("12"), "12");
        assert_eq!(number_text(""), "0");
        assert_eq!(number_text("abc"), "NaN");
        assert_eq!(number_text("0x10"), "16");
        assert_eq!(number_json("abc"), Value::Null);
        assert_eq!(number_json("7"), json!(7));
    }

    #[test]
    fn a_query_value_is_form_encoded_like_urlsearchparams() {
        assert_eq!(form_encode("in progress"), "in+progress");
        assert_eq!(form_encode("a&b=c/é*"), "a%26b%3Dc%2F%C3%A9*");
    }

    #[test]
    fn project_ids_compare_the_way_strict_equality_does() {
        assert!(strict_eq(&json!(1), &json!(1.0)));
        assert!(!strict_eq(&json!(1), &json!("1")));
        assert!(!strict_eq(&json!([1]), &json!([1])));
        assert!(strict_eq(&json!("a"), &json!("a")));
        assert_eq!(segment(&json!(7)), "7");
        assert_eq!(segment(&Value::Null), "null");
    }
}
