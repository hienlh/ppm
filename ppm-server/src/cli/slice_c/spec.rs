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

fn reset_task_path(project: &str, slug: &str, task_id: &str) -> Result<String, String> {
    if slug.is_empty() {
        return Err("Invalid spec name".to_owned());
    }
    if task_id.is_empty() {
        return Err("Unknown task".to_owned());
    }
    Ok(format!(
        "{}/{}/tasks/{}/reset",
        base(project),
        encode_uri_component(slug),
        encode_uri_component(task_id),
    ))
}

fn reset_result_message(view: &Value, task_id: &str) -> Result<String, String> {
    let Some(task) = view["tasks"]
        .as_array()
        .and_then(|rows| rows.iter().find(|t| t["id"].as_str() == Some(task_id)))
    else {
        return Err(format!("Unknown task: {task_id}"));
    };
    if js_truthy(&task["done"]) {
        if js_field(view, "checks") == "standard" {
            Ok(format!(
                "Task {task_id} reset. In Standard a ticked box in tasks.md still counts it as done: untick it to run it again."
            ))
        } else {
            Ok(format!(
                "Task {task_id} reset. It was already ticked in tasks.md when approved, so it still counts as done."
            ))
        }
    } else {
        Ok(format!("Task {task_id} is back to not started."))
    }
}

async fn reset_task_via_client(
    client: &mut CliClient,
    project: &str,
    slug: &str,
    task_id: &str,
) -> Result<String, String> {
    let path = reset_task_path(project, slug, task_id)?;
    let view = client
        .request("POST", &path, None, DEFAULT_TIMEOUT)
        .await
        .map_err(|e| e.to_string())?;
    reset_result_message(&view, task_id)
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
        .sub(
            Cmd::new("reset <slug> <task-id>", "Put one task back to not started")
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
    // `approve`, `checks` and `reset` are the user's: refused from an AI chat before anything else.
    if leaf == "approve" || leaf == "checks" || leaf == "reset" {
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
        "reset" => {
            let task_id = m.arg(1).unwrap_or_default();
            let msg = reset_task_via_client(c, &project, &slug, task_id)
                .await
                .unwrap_or_else(|e| fail(&e));
            println!("{C_GREEN}✓{C_RESET} {msg}");
        }
        other => unreachable!("cmdr matched a spec path no handler owns: {other:?}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        cli::slice_d::cmdr,
        ops::{
            cli_hello::{start_cli_hello_listener, unmark_edge_forwarded_port},
            endpoint_file::{publish_server_endpoint_for_pid, PublishEndpointInfo},
            upgrade::VERSION,
        },
    };
    use axum::{
        extract::OriginalUri,
        http::{HeaderMap, Method},
        routing::any,
        Json, Router,
    };
    use sha2::{Digest, Sha256};
    use std::{
        net::SocketAddr,
        sync::{Arc, Mutex},
    };
    use tokio::net::TcpListener;

    fn parse_spec(args: &[&str]) -> Result<Matches, cmdr::Exit> {
        let root = Cmd::program("ppm", "Personal Project Manager", VERSION).sub(family());
        let mut argv = vec!["spec".to_owned()];
        argv.extend(args.iter().map(|s| (*s).to_owned()));
        cmdr::parse(&root, &argv)
    }

    fn cli_ctx(home: &std::path::Path, instance_id: Option<&str>) -> CliContext {
        CliContext {
            home: home.to_path_buf(),
            profile: None,
            db_file: "ppm-rs.db".into(),
            db_path: home.join("ppm-rs.db"),
            strict_instance: instance_id.map(str::to_owned),
        }
    }

    #[test]
    fn spec_reset_help_and_usage_errors() {
        let group_help = parse_spec(&["--help"]).expect_err("help exits");
        assert_eq!(group_help.code, 0);
        assert!(
            group_help
                .stdout
                .contains("  reset [options] <slug> <task-id>  Put one task back to not started\n"),
            "{}",
            group_help.stdout
        );

        let help = parse_spec(&["reset", "--help"]).expect_err("help exits");
        assert_eq!(help.code, 0);
        assert!(help.stdout.contains("Usage: ppm spec reset [options] <slug> <task-id>\n"), "{}", help.stdout);
        assert!(help.stdout.contains("Put one task back to not started"), "{}", help.stdout);
        assert!(help.stdout.contains("--project <name>"), "{}", help.stdout);

        let no_slug = parse_spec(&["reset"]).expect_err("missing slug");
        assert_eq!(no_slug.code, 1);
        assert!(no_slug.stderr.contains("missing required argument 'slug'"), "{}", no_slug.stderr);

        let no_task = parse_spec(&["reset", "my-spec"]).expect_err("missing task-id");
        assert_eq!(no_task.code, 1);
        assert!(no_task.stderr.contains("missing required argument 'task-id'"), "{}", no_task.stderr);

        let extra = parse_spec(&["reset", "my-spec", "1", "extra"]).expect_err("too many args");
        assert_eq!(extra.code, 1);
        assert!(extra.stderr.contains("too many arguments for 'reset'"), "{}", extra.stderr);

        let matched = parse_spec(&["reset", "my-spec", "3", "--project", "demo"]).expect("parses");
        assert_eq!(matched.path.last().map(String::as_str), Some("reset"));
        assert_eq!(matched.arg(0), Some("my-spec"));
        assert_eq!(matched.arg(1), Some("3"));
        assert_eq!(matched.value("--project"), Some("demo"));
    }

    #[test]
    fn reset_task_path_encodes_segments_and_refuses_empty_inputs() {
        assert_eq!(
            reset_task_path("my proj", "dark-mode", "2").unwrap(),
            "/project/my%20proj/specs/dark-mode/tasks/2/reset"
        );
        assert_eq!(
            reset_task_path("demo", "dark-mode", "bad/id").unwrap(),
            "/project/demo/specs/dark-mode/tasks/bad%2Fid/reset"
        );
        assert_eq!(reset_task_path("demo", "", "1").unwrap_err(), "Invalid spec name");
        assert_eq!(reset_task_path("demo", "dark-mode", "").unwrap_err(), "Unknown task");
    }

    #[test]
    fn reset_result_message_reports_unknown_task_and_done_caveats() {
        let todo = json!({
            "checks": "thorough",
            "tasks": [{"id": "1", "status": "todo", "done": false}]
        });
        assert_eq!(
            reset_result_message(&todo, "1").unwrap(),
            "Task 1 is back to not started."
        );
        assert_eq!(reset_result_message(&todo, "99").unwrap_err(), "Unknown task: 99");

        let standard_ticked = json!({
            "checks": "standard",
            "tasks": [{"id": "1", "status": "done", "done": true}]
        });
        assert!(reset_result_message(&standard_ticked, "1")
            .unwrap()
            .contains("In Standard a ticked box in tasks.md still counts it as done"));

        let thorough_predone = json!({
            "checks": "thorough",
            "tasks": [{"id": "1", "status": "done", "done": true}]
        });
        assert!(reset_result_message(&thorough_predone, "1")
            .unwrap()
            .contains("already ticked in tasks.md when approved"));
    }

    #[tokio::test]
    async fn reset_task_via_client_calls_exact_reset_route() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("home");
        let s = crate::test_server(&home);
        let db = crate::storage::open_known(&s.home, Some(s.db_id)).unwrap();
        db.execute("UPDATE auth SET token = 'test-token'", []).unwrap();

        let recorded: Arc<Mutex<Vec<(String, String, Option<String>, Option<String>)>>> =
            Arc::new(Mutex::new(Vec::new()));
        let rec_clone = recorded.clone();
        let app = Router::new().fallback(any(move |method: Method, uri: OriginalUri, headers: HeaderMap| {
            let rec_clone = rec_clone.clone();
            async move {
                let auth = headers
                    .get("authorization")
                    .and_then(|v| v.to_str().ok())
                    .map(str::to_owned);
                let xreq = headers
                    .get("x-ppm-request")
                    .and_then(|v| v.to_str().ok())
                    .map(str::to_owned);
                rec_clone
                    .lock()
                    .unwrap()
                    .push((method.to_string(), uri.0.to_string(), auth, xreq));
                Json(json!({
                    "ok": true,
                    "data": {
                        "checks": "standard",
                        "tasks": [{"id": "2", "status": "todo", "done": false}]
                    }
                }))
            }
        }));

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let hello_port = start_cli_hello_listener(s.clone(), port)
            .await
            .expect("hello listener");
        let _ep = publish_server_endpoint_for_pid(
            &home,
            std::process::id(),
            &PublishEndpointInfo {
                port,
                host: "127.0.0.1",
                db_file: "ppm-rs.db",
                version: VERSION,
                instance_id: &s.instance_id,
                hello_port: Some(hello_port),
            },
        )
        .unwrap();
        let handle = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let mut client = CliClient::new(cli_ctx(&home, Some(&s.instance_id)));
        let msg = reset_task_via_client(&mut client, "my proj", "my-spec", "2")
            .await
            .unwrap();
        assert_eq!(msg, "Task 2 is back to not started.");

        let calls = recorded.lock().unwrap();
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].0, "POST");
        assert_eq!(calls[0].1, "/api/project/my%20proj/specs/my-spec/tasks/2/reset");
        assert_eq!(calls[0].2.as_deref(), Some("Bearer test-token"));
        assert_eq!(calls[0].3.as_deref(), Some("1"));
        handle.abort();
        // The hello listener marked the port; forget it, or a later test bound to the same number finds it marked (ppm/114).
        unmark_edge_forwarded_port(port);
    }

    /// The live-server test checks what PPM answers, not the loopback transport. On the busy Mac a full run has seen
    /// a connection to the scratch server reset now and then (`Connection reset by peer`) after an earlier request
    /// went through; the cause was not found. A reset task stays reset, so a request whose connection was reset is
    /// sent again, at most three times.
    fn connection_was_reset(err: &str) -> bool {
        err.contains("did not answer (Connection reset by peer")
    }

    async fn reset_on_live_server(client: &mut CliClient, project: &str, slug: &str, task_id: &str) -> Result<String, String> {
        for _ in 0..3 {
            match reset_task_via_client(client, project, slug, task_id).await {
                Err(e) if connection_was_reset(&e) => tokio::time::sleep(std::time::Duration::from_millis(100)).await,
                other => return other,
            }
        }
        reset_task_via_client(client, project, slug, task_id).await
    }

    async fn get_on_live_server(client: &mut CliClient, path: &str) -> Value {
        for _ in 0..3 {
            match client.request("GET", path, None, DEFAULT_TIMEOUT).await {
                Err(e) if connection_was_reset(&e.to_string()) => tokio::time::sleep(std::time::Duration::from_millis(100)).await,
                other => return other.unwrap(),
            }
        }
        client.request("GET", path, None, DEFAULT_TIMEOUT).await.unwrap()
    }

    #[tokio::test]
    async fn reset_task_via_client_resets_live_spec_task_and_rejects_bad_ids() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("home");
        let proj = tmp.path().join("proj");
        std::fs::create_dir_all(&proj).unwrap();
        let s = crate::test_server(&home);
        let proj_str = proj.to_string_lossy().into_owned();
        let free_port = {
            let probe = TcpListener::bind("127.0.0.1:0").await.unwrap();
            probe.local_addr().unwrap().port()
        };
        {
            let s_init = s.clone();
            let proj_init = proj_str.clone();
            tokio::task::spawn_blocking(move || {
                let mut db = crate::storage::open_known(&s_init.home, Some(s_init.db_id)).unwrap();
                db.execute("UPDATE auth SET token = 'test-token'", []).unwrap();
                db.execute(
                    "INSERT OR REPLACE INTO settings(key, value) VALUES('port', ?1)",
                    [free_port.to_string()],
                )
                .unwrap();
                db.execute(
                    "INSERT INTO projects(name,path,sort_order) VALUES('demo',?1,0)",
                    [&proj_init],
                )
                .unwrap();
                crate::specs::create_in_project(
                    &mut db,
                    &s_init,
                    "demo",
                    &proj_init,
                    &json!({"kind": "quick"}),
                    "Reset CLI Spec",
                )
                .unwrap();
            })
            .await
            .unwrap();
        }

        let slug = "reset-cli-spec";
        let state_file = home
            .join("specs")
            .join(&format!("{:x}", Sha256::digest(proj_str.as_bytes()))[..16])
            .join(format!("{slug}.json"));
        let mut state: Value = serde_json::from_str(&std::fs::read_to_string(&state_file).unwrap()).unwrap();
        state["tasks"]["1"] = json!({"status": "running"});
        std::fs::write(&state_file, state.to_string()).unwrap();

        // Offline: refuses when no PPM server runs and does not touch the spec state file.
        {
            let mut offline = CliClient::new(cli_ctx(&home, None));
            let err = reset_task_via_client(&mut offline, "demo", slug, "1")
                .await
                .unwrap_err();
            assert!(err.contains("No PPM is running"), "{err}");
            let unchanged: Value =
                serde_json::from_str(&std::fs::read_to_string(&state_file).unwrap()).unwrap();
            assert_eq!(unchanged["tasks"]["1"]["status"], "running");
        }

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let hello_port = start_cli_hello_listener(s.clone(), port)
            .await
            .expect("hello listener");
        let _ep = publish_server_endpoint_for_pid(
            &home,
            std::process::id(),
            &PublishEndpointInfo {
                port,
                host: "127.0.0.1",
                db_file: "ppm-rs.db",
                version: VERSION,
                instance_id: &s.instance_id,
                hello_port: Some(hello_port),
            },
        )
        .unwrap();
        let app = crate::build_app(s.clone(), s.instance_id.clone(), false);
        let handle = tokio::spawn(async move {
            let _ = axum::serve(
                listener,
                app.into_make_service_with_connect_info::<SocketAddr>(),
            )
            .await;
        });

        let mut client = CliClient::new(cli_ctx(&home, Some(&s.instance_id)));

        // Non-numeric, path-like, empty, and out-of-range task ids all fail clearly and leave task 1 running.
        assert_eq!(
            reset_on_live_server(&mut client, "demo", slug, "bad")
                .await
                .unwrap_err(),
            "Unknown task"
        );
        assert_eq!(
            reset_on_live_server(&mut client, "demo", slug, "..")
                .await
                .unwrap_err(),
            "Unknown task"
        );
        assert_eq!(
            reset_on_live_server(&mut client, "demo", slug, "")
                .await
                .unwrap_err(),
            "Unknown task"
        );
        assert_eq!(
            reset_on_live_server(&mut client, "demo", slug, "99")
                .await
                .unwrap_err(),
            "Unknown task: 99"
        );
        assert_eq!(
            reset_on_live_server(&mut client, "demo", "no-such", "1")
                .await
                .unwrap_err(),
            "Spec not found: no-such"
        );
        let still_running: Value = get_on_live_server(&mut client, &format!("/project/demo/specs/{slug}")).await;
        assert_eq!(still_running["tasks"][0]["status"], "running");

        // Valid reset clears task 1 back to not started (`todo`) and persists on disk.
        let msg = reset_on_live_server(&mut client, "demo", slug, "1")
            .await
            .unwrap();
        assert_eq!(msg, "Task 1 is back to not started.");
        let after: Value = get_on_live_server(&mut client, &format!("/project/demo/specs/{slug}")).await;
        assert_eq!(after["tasks"][0]["status"], "todo");
        assert!(after["tasks"][0]["run"].is_null());
        let saved: Value =
            serde_json::from_str(&std::fs::read_to_string(&state_file).unwrap()).unwrap();
        assert_eq!(saved["tasks"], json!({}));

        // Repeated reset on an already not-started task still succeeds.
        assert_eq!(
            reset_on_live_server(&mut client, "demo", slug, "1")
                .await
                .unwrap(),
            "Task 1 is back to not started."
        );
        handle.abort();
        unmark_edge_forwarded_port(port);
    }
}
