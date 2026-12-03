//! `ppm spec` (`b22b8718:src/cli/commands/spec-cmd.ts`): Spec mode from the shell. The user's
//! commands go to the running server like the Spec pane's buttons; `ppm spec call` is the AI's
//! door when its provider has no MCP: it posts to the same `/api/specs-mcp` with the chat's own
//! token from the environment, so it can do what the MCP tools do and nothing more.

use super::project_ctx::{
    encode_uri_component, path_resolve, read_projects_readonly, DEFAULT_TIMEOUT, C_CYAN, C_DIM,
    C_GREEN, C_RED, C_RESET, C_YELLOW,
};
use crate::cli::{
    client::{in_ai_chat, CliClient, CliContext},
    http_loopback::{self, parse_loopback_url},
    slice_d::{
        cmdr::{Cmd, Matches},
        js_field, js_truthy,
    },
};
use serde_json::{json, Value};
use std::{env, path::MAIN_SEPARATOR, time::Duration};

const C_BOLD: &str = "\x1b[1m";
const SPEC_TOKEN_ENV: &str = "PPM_SPEC_TOKEN";
const SPEC_URL_ENV: &str = "PPM_SPEC_URL";

/// `schedule-cmd-api.ts`'s `fail`: `✗ message` (this family does not use `Error:`).
fn fail(msg: &str) -> ! {
    eprintln!("{C_RED}✗{C_RESET} {msg}");
    std::process::exit(1);
}

/// Approvals and the check level are the user's: an AI chat's shell is told so.
fn user_only() {
    if in_ai_chat() {
        fail("Only the user approves a spec or changes its checks, in PPM. Submit the document with spec_submit and wait.");
    }
}

/// The project named, or the registered project holding the current directory.
fn project_name(ctx: &CliContext, named: Option<&str>) -> String {
    let projects = read_projects_readonly(ctx).unwrap_or_else(|e| fail(&e));
    if let Some(named) = named.filter(|n| !n.is_empty()) {
        let wanted = path_resolve(named);
        return match projects
            .iter()
            .find(|(name, path)| name == named || path_resolve(path) == wanted)
        {
            Some((name, _)) => name.clone(),
            None => fail(&format!("No project \"{named}\"")),
        };
    }
    let cwd = path_resolve(&env::current_dir().map(|p| p.to_string_lossy().into_owned()).unwrap_or_default());
    let cwd_text = cwd.to_string_lossy().into_owned();
    let mut inside: Vec<&(String, String)> = projects
        .iter()
        .filter(|(_, path)| {
            let root = path_resolve(path).to_string_lossy().into_owned();
            cwd_text == root || cwd_text.starts_with(&format!("{root}{MAIN_SEPARATOR}"))
        })
        .collect();
    // Longest project path first (the deepest enclosing project); the sort is stable.
    inside.sort_by_key(|(_, path)| {
        std::cmp::Reverse(path_resolve(path).to_string_lossy().encode_utf16().count())
    });
    match inside.first() {
        Some((name, _)) => name.clone(),
        None => fail("Not inside a PPM project; pass --project <name>."),
    }
}

fn base(project: &str) -> String {
    format!("/project/{}/specs", encode_uri_component(project))
}

async fn api(client: &mut CliClient, method: &str, path: &str, body: Option<Value>) -> Value {
    match client.request(method, path, body, DEFAULT_TIMEOUT).await {
        Ok(v) => v,
        Err(e) => fail(&e.to_string()),
    }
}

fn print_spec(v: &Value) {
    println!(
        "{C_BOLD}{}{C_RESET} {C_DIM}{}/ · {} · {}{C_RESET}",
        js_field(v, "title"),
        js_field(v, "folder"),
        js_field(v, "kind"),
        js_field(v, "checks")
    );
    for p in v["order"].as_array().map(Vec::as_slice).unwrap_or(&[]) {
        let key = p.as_str().unwrap_or_default();
        let ph = &v["phases"][key];
        let status = js_field(ph, "status");
        let submitted = js_truthy(&ph["submitted"]);
        let mark = if status == "approved" {
            format!("{C_GREEN}✓{C_RESET}")
        } else if submitted {
            format!("{C_YELLOW}●{C_RESET}")
        } else if status == "invalid" {
            format!("{C_RED}✗{C_RESET}")
        } else {
            "○".to_owned()
        };
        let what = if submitted { "waiting for approval".to_owned() } else { status };
        println!("  {mark} {} {C_DIM}{what}{C_RESET}", js_field(ph, "file"));
    }
    let tasks = v["tasks"].as_array().map(Vec::as_slice).unwrap_or(&[]);
    if !tasks.is_empty() {
        println!();
        for t in tasks {
            let done = js_truthy(&t["done"]);
            let status = js_field(t, "status");
            let box_ = if done {
                format!("{C_GREEN}[x]{C_RESET}")
            } else if status == "running" || status == "red" {
                format!("{C_CYAN}[~]{C_RESET}")
            } else if status == "failed" {
                format!("{C_RED}[!]{C_RESET}")
            } else {
                "[ ]".to_owned()
            };
            let wave = match t.get("wave") {
                Some(Value::Null) => String::new(),
                Some(Value::Number(n)) => {
                    format!("{C_DIM}w{}{C_RESET} ", n.as_f64().map_or(f64::NAN, |w| w + 1.0))
                }
                _ => format!("{C_DIM}wNaN{C_RESET} "),
            };
            let tail = if done {
                String::new()
            } else {
                match t.get("blockedReason") {
                    Some(r) if !r.is_null() => crate::basic::settings_config::js_string(r),
                    _ => js_field(t, "next"),
                }
            };
            println!(
                "  {box_} {wave}{}{}. {} {C_DIM}{tail}{C_RESET}",
                js_field(t, "id"),
                if js_truthy(&t["optional"]) { "*" } else { "" },
                js_field(t, "title")
            );
        }
    }
    if js_truthy(&v["run"]["active"]) {
        let state = if js_truthy(&v["runLive"]) {
            format!("{C_CYAN}Running{C_RESET}")
        } else {
            format!("{C_YELLOW}Run interrupted by a restart{C_RESET}")
        };
        println!("\n  {state}");
    }
}

/// `ppm spec call`: one `tools/call` to the spec endpoint with the chat's token.
async fn call_tool(tool: &str, json_arg: Option<&str>) {
    let url = env::var(SPEC_URL_ENV).ok().filter(|v| !v.is_empty());
    let token = env::var(SPEC_TOKEN_ENV).ok().filter(|v| !v.is_empty());
    let (Some(url), Some(token)) = (url, token) else {
        fail(&format!("{SPEC_TOKEN_ENV} is not set: `ppm spec call` works inside a PPM chat."));
    };
    let args: Value = match json_arg.filter(|j| !j.is_empty()) {
        Some(j) => serde_json::from_str(j)
            .unwrap_or_else(|_| fail("The arguments must be JSON, e.g. '{\"task\":\"1\"}'")),
        None => json!({}),
    };
    let did_not_answer = |why: &str| -> ! { fail(&format!("PPM did not answer: {why}")) };
    let parsed = url::Url::parse(&url).unwrap_or_else(|e| did_not_answer(&e.to_string()));
    let origin = format!(
        "{}://{}",
        parsed.scheme(),
        parsed.host_str().map_or(String::new(), |h| match parsed.port() {
            Some(p) => format!("{h}:{p}"),
            None => h.to_owned(),
        })
    );
    let Some(target) = parse_loopback_url(&origin) else {
        did_not_answer("the spec endpoint is not on a loopback address");
    };
    let path = match parsed.query() {
        Some(q) => format!("{}?{q}", parsed.path()),
        None => parsed.path().to_owned(),
    };
    let body = json!({
        "jsonrpc": "2.0", "id": 1, "method": "tools/call",
        "params": { "name": tool, "arguments": args },
    })
    .to_string();
    let auth = format!("Bearer {token}");
    let reply = http_loopback::request(
        &target,
        "POST",
        &path,
        &[("Content-Type", "application/json"), ("Authorization", &auth)],
        Some(body.as_bytes()),
        Duration::from_secs(3600),
    )
    .await
    .unwrap_or_else(|e| did_not_answer(&e.to_string()));
    // `if (!body) fail("HTTP <status>")`: a body that is not JSON, or JSON that is falsy (`null`,
    // `false`, `0`, `""`), is no answer.
    let answer = match serde_json::from_slice::<Value>(&reply.body) {
        Ok(v) if js_truthy(&v) => v,
        _ => fail(&format!("HTTP {}", reply.status)),
    };
    if let Some(err) = answer.get("error").filter(|e| js_truthy(e)) {
        fail(&js_field(err, "message"));
    }
    let text = answer["result"]["content"]
        .as_array()
        .map(|c| {
            c.iter()
                // `c.text ?? ""`: absent and `null` both read as empty.
                .map(|x| match x.get("text") {
                    None | Some(Value::Null) => String::new(),
                    Some(t) => crate::basic::settings_config::js_string(t),
                })
                .collect::<Vec<_>>()
                .join("\n")
        })
        .unwrap_or_default();
    if js_truthy(&answer["result"]["isError"]) {
        fail(&text);
    }
    println!("{text}");
}

pub(super) fn family() -> Cmd {
    let project = ("--project <name>", "Project name (default: the one holding the current directory)");
    let named = ("--project <name>", "Project name");
    Cmd::new("spec", "Spec mode: requirements → design → tasks, approved step by step")
        .sub(Cmd::new("list", "Specs of a project").opt(project.0, project.1))
        .sub(Cmd::new("status <slug>", "Documents, tasks and waves of one spec").opt(named.0, named.1))
        .sub(
            Cmd::new("new <title>", "Start a spec (its chat is the one you open on it in PPM)")
                .opt(named.0, named.1)
                .opt_default("--kind <kind>", "feature | bugfix | quick", "\"feature\"")
                .opt_default("--checks <checks>", "standard | thorough", "\"standard\"")
                .opt("--design-first", "Write design.md before requirements.md"),
        )
        .sub(
            Cmd::new("approve <slug> <phase>", "Approve requirements, design, tasks or drawing")
                .opt(named.0, named.1)
                .opt("--quiet", "Do not tell the spec's chat to go on"),
        )
        .sub(
            Cmd::new("checks <slug> <level>", "Switch between standard and thorough checks")
                .opt(named.0, named.1),
        )
        .sub(
            Cmd::new("run <slug>", "Run every open task, wave by wave, each in a chat of its own")
                .opt(named.0, named.1)
                .opt("--provider <id>", "Provider for the task chats (default: the spec chat's)"),
        )
        .sub(
            Cmd::new("stop <slug>", "Stop a run; running tasks go back to not started")
                .opt(named.0, named.1),
        )
        .sub(Cmd::new(
            "call <tool> [json]",
            "For an AI chat without MCP: call a spec tool (spec_status, spec_submit, task_start, task_done, task_red, task_green, suite_check)",
        ))
}

pub(super) async fn run(ctx: CliContext, m: &Matches) {
    let leaf = m.path.last().cloned().unwrap_or_default();
    if leaf == "call" {
        return call_tool(m.arg(0).unwrap_or_default(), m.arg(1)).await;
    }
    let slug = m.arg(0).unwrap_or_default().to_owned();
    // `approve` and `checks` are the user's: refused from an AI chat before anything else.
    if leaf == "approve" || leaf == "checks" {
        user_only();
    }
    let project = project_name(&ctx, m.value("--project"));
    let spec_base = base(&project);
    let slug_path = format!("{spec_base}/{}", encode_uri_component(&slug));
    let mut client = CliClient::new(ctx);
    let c = &mut client;
    match leaf.as_str() {
        "list" => {
            let list = api(c, "GET", &spec_base, None).await;
            let specs = list.as_array().map(Vec::as_slice).unwrap_or(&[]);
            if specs.is_empty() {
                println!("No specs.");
                return;
            }
            for s in specs {
                let at = if js_field(s, "current") == "execution" {
                    format!("{}/{} tasks", js_field(s, "tasksDone"), js_field(s, "tasksTotal"))
                } else {
                    js_field(s, "current")
                };
                let waiting = if js_truthy(&s["waitingForYou"]) { " · waiting for you" } else { "" };
                println!(
                    "{}  {C_BOLD}{}{C_RESET}  {C_DIM}{} · {} · {at}{waiting}{C_RESET}",
                    js_field(s, "slug"),
                    js_field(s, "title"),
                    js_field(s, "kind"),
                    js_field(s, "checks")
                );
            }
        }
        "status" => print_spec(&api(c, "GET", &slug_path, None).await),
        "new" => {
            let body = json!({
                "title": slug,
                "kind": m.value("--kind").unwrap_or("feature"),
                "checks": m.value("--checks").unwrap_or("standard"),
                "workflow": if m.flag("--design-first") { "design-first" } else { "requirements-first" },
            });
            print_spec(&api(c, "POST", &spec_base, Some(body)).await);
        }
        "approve" => {
            let phase = m.arg(1).unwrap_or_default();
            let r = api(
                c,
                "POST",
                &format!("{slug_path}/approve/{}", encode_uri_component(phase)),
                Some(json!({ "continue": !m.flag("--quiet") })),
            )
            .await;
            println!("{C_GREEN}✓{C_RESET} {}", js_field(&r, "message"));
        }
        "checks" => {
            let level = m.arg(1).unwrap_or_default();
            print_spec(&api(c, "PUT", &format!("{slug_path}/checks"), Some(json!({ "checks": level }))).await);
        }
        "run" => {
            let mut body = json!({ "mode": "sessions" });
            if let Some(provider) = m.value("--provider").filter(|p| !p.is_empty()) {
                body["providerId"] = json!(provider);
            }
            let r = api(c, "POST", &format!("{slug_path}/run"), Some(body)).await;
            println!("{C_GREEN}✓{C_RESET} {}", js_field(&r, "message"));
        }
        "stop" => {
            let r = api(c, "POST", &format!("{slug_path}/stop"), None).await;
            println!("{C_GREEN}✓{C_RESET} {}", js_field(&r, "message"));
        }
        other => unreachable!("cmdr matched a spec path no handler owns: {other:?}"),
    }
}
