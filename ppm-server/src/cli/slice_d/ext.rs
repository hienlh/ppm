//! Slice (d) Family 3 — `ppm ext` (`ext-cmd.ts`, `run-extension-command.ts`,
//! `raw-command-tokens.ts` and `extension-command-execute.ts`, `b22b8718`): extensions through
//! `/api/extensions` on the running PPM, and `ext run`, which runs a command an extension
//! declared and answers with the exit codes of the table in `run-extension-command.ts`.

use super::{
    cmdr::{Cmd, Matches},
    encode_uri_component, fail, js_field, js_number_string, ppm_api_request_with, ReqOpts,
    C_DIM, C_GREEN, C_RESET, LONG_REQUEST_TIMEOUT,
};
use crate::cli::client::{CliClient, ClientError, HttpErrorDetail};
use serde_json::{json, Value};
use std::{io::Write, time::Duration};

const LONG_HINT: &str = "PPM keeps installing in the background; check with `ppm ext list`.";
const TOGGLE_TIMEOUT: Duration = Duration::from_secs(120);
const DEFAULT_TIMEOUT: Duration = Duration::from_secs(30);

/// `EXECUTE_DEFAULT_TIMEOUT_MS` / `_MIN_` / `_MAX_` in `extension-command-execute.ts`.
pub(super) const EXECUTE_DEFAULT_TIMEOUT_MS: u64 = 60_000;
const EXECUTE_MIN_TIMEOUT_MS: f64 = 1_000.0;
const EXECUTE_MAX_TIMEOUT_MS: f64 = 600_000.0;
/// The extra time the CLI waits beyond the command's own budget, for the server to answer.
const ANSWER_MARGIN_MS: u64 = 5_000;

pub(super) fn family() -> Cmd {
    Cmd::new("ext", "Manage PPM extensions")
        .sub(Cmd::new(
            "install <name>",
            "Install an extension from npm (in the running PPM; may take minutes)",
        ))
        .sub(Cmd::new("remove <name>", "Remove an installed extension"))
        .sub(Cmd::new("list", "List installed extensions").opt("--json", "Print JSON"))
        .sub(Cmd::new(
            "enable <name>",
            "Enable an extension (its commands join every open palette)",
        ))
        .sub(Cmd::new(
            "disable <name>",
            "Disable an extension (its commands leave every open palette)",
        ))
        .sub(
            Cmd::new("run [command] [args...]", "Run a command an extension declared, on the running server")
                .opt("--json", "print the result as one line of JSON")
                // Optional value, so a missing one reaches the usage check (exit 2), not Commander.
                .opt("--timeout [ms]", "how long to wait for the command, in ms (1000 to 600000)")
                .arg_desc("command", "command id, as in the extension's contributes.commands")
                .arg_desc("args", "passed to the command as separate arguments")
                .allow_unknown_option()
                .allow_excess_arguments(),
        )
        .sub(Cmd::new("dev <path>", "Symlink a local extension for development"))
}

/// Whether the command is the machine-facing one (no `PPM vX` banner on its stdout).
pub(super) fn is_machine_facing(m: &Matches) -> bool {
    m.path.get(1).map(String::as_str) == Some("run")
}

/// `/extensions/<id>`, keeping the `/` of a scoped package name (`@scope/name`) as a separator.
fn ext_path(id: &str) -> String {
    let parts: Vec<String> = id.split('/').map(encode_uri_component).collect();
    format!("/extensions/{}", parts.join("/"))
}

fn arg<'a>(m: &'a Matches, i: usize) -> &'a str {
    m.arg(i).unwrap_or_default()
}

pub(super) async fn run(client: &mut CliClient, m: Matches, typed: &[String]) {
    let name = m.path.get(1).cloned().unwrap_or_default();
    match name.as_str() {
        "install" => install(client, arg(&m, 0)).await,
        "remove" => remove(client, arg(&m, 0)).await,
        "list" => list(client, m.flag("--json")).await,
        "enable" => toggle(client, arg(&m, 0), true).await,
        "disable" => toggle(client, arg(&m, 0), false).await,
        "run" => run_command(client, typed).await,
        "dev" => dev(client, arg(&m, 0)).await,
        other => unreachable!("not an ext command: {other}"),
    }
}

fn long_opts() -> ReqOpts<'static> {
    ReqOpts { progress: true, timeout_hint: Some(LONG_HINT), ..ReqOpts::default() }
}

async fn install(client: &mut CliClient, name: &str) {
    println!("{C_DIM}Installing {name}...{C_RESET}");
    let manifest = request(
        client,
        "POST",
        "/extensions/install",
        Some(json!({ "name": name })),
        LONG_REQUEST_TIMEOUT,
        long_opts(),
    )
    .await;
    println!(
        "{C_GREEN}✓{C_RESET} Installed {}@{}",
        js_field(&manifest, "id"),
        js_field(&manifest, "version")
    );
}

async fn remove(client: &mut CliClient, name: &str) {
    request(client, "DELETE", &ext_path(name), None, DEFAULT_TIMEOUT, ReqOpts::default()).await;
    println!("{C_GREEN}✓{C_RESET} Removed {name}");
}

async fn list(client: &mut CliClient, json_out: bool) {
    let extensions = request(client, "GET", "/extensions", None, DEFAULT_TIMEOUT, ReqOpts::default()).await;
    if json_out {
        return println!("{}", js_stringify(&extensions, Some(2)));
    }
    let rows: Vec<&Value> = extensions.as_array().map(|a| a.iter().collect()).unwrap_or_default();
    if rows.is_empty() {
        return println!("{C_DIM}No extensions installed.{C_RESET}");
    }
    let text = |v: &Value, key: &str| v.get(key).and_then(Value::as_str).unwrap_or_default().to_owned();
    let truthy = |v: &Value, key: &str| v.get(key).is_some_and(super::js_truthy);
    let table: Vec<Vec<String>> = rows
        .iter()
        .map(|e| {
            vec![
                text(e, "id"),
                text(e, "version"),
                if truthy(e, "bundled") { "bundled" } else { "user" }.to_owned(),
                if truthy(e, "enabled") { "enabled" } else { "disabled" }.to_owned(),
                if truthy(e, "activated") { "active" } else { "inactive" }.to_owned(),
            ]
        })
        .collect();
    crate::cli::slice_c::project_ctx::print_table(
        &["ID", "Version", "Source", "Enabled", "Status"],
        &table,
    );
}

async fn toggle(client: &mut CliClient, name: &str, enabled: bool) {
    request(
        client,
        "PATCH",
        &ext_path(name),
        Some(json!({ "enabled": enabled })),
        TOGGLE_TIMEOUT,
        ReqOpts::default(),
    )
    .await;
    println!(
        "{C_GREEN}✓{C_RESET} {} {name}",
        if enabled { "Enabled" } else { "Disabled" }
    );
}

/// `path.resolve`: the path as typed made absolute against the working directory, `.` and `..`
/// folded, no trailing separator.
fn node_resolve(raw: &str) -> String {
    use std::path::{Component, Path, PathBuf};
    let p = Path::new(raw);
    let abs = if p.is_absolute() {
        p.to_path_buf()
    } else {
        std::env::current_dir().unwrap_or_else(|_| PathBuf::from("/")).join(p)
    };
    let mut out = PathBuf::new();
    for comp in abs.components() {
        match comp {
            Component::Prefix(pref) => out.push(pref.as_os_str()),
            Component::RootDir => out.push(comp.as_os_str()),
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            Component::Normal(seg) => out.push(seg),
        }
    }
    out.to_string_lossy().into_owned()
}

async fn dev(client: &mut CliClient, local_path: &str) {
    let absolute = node_resolve(local_path);
    let manifest = request(
        client,
        "POST",
        "/extensions/dev-link",
        Some(json!({ "path": absolute })),
        LONG_REQUEST_TIMEOUT,
        long_opts(),
    )
    .await;
    println!(
        "{C_GREEN}✓{C_RESET} Dev-linked {} → {absolute}",
        js_field(&manifest, "id")
    );
}

/// `ppmApiRequest` for a command that ends in `run()`'s `Error: …` line when the call fails.
pub(super) async fn request(
    client: &mut CliClient,
    method: &str,
    path: &str,
    body: Option<Value>,
    timeout: Duration,
    opts: ReqOpts<'_>,
) -> Value {
    match ppm_api_request_with(client, method, path, body, timeout, opts).await {
        Ok(v) => v,
        Err(message) => fail(&message),
    }
}

// =========================================================================
// ext run
// =========================================================================

/// `ExtRunTokens`: what `ppm ext run`'s own tokens say.
#[derive(Debug, Default, PartialEq, Eq)]
pub(super) struct RunTokens {
    pub command: Option<String>,
    pub args: Vec<String>,
    pub json: bool,
    pub timeout: Option<String>,
    /// Set when `--timeout` has no value after it.
    pub error: Option<String>,
}

/// `parseExtRunTokens`: `--json` and `--timeout <ms>` (or `--timeout=<ms>`) belong to `ext run`
/// wherever they appear; the first other token is the command and the rest are its arguments.
/// After a `--`, everything is an argument as typed, including those two flags.
pub(super) fn parse_run_tokens(tokens: &[String]) -> RunTokens {
    let mut out = RunTokens::default();
    let mut pass_through = false;
    let mut i = 0;
    while i < tokens.len() {
        let token = &tokens[i];
        if !pass_through {
            if token == "--" {
                pass_through = true;
                i += 1;
                continue;
            }
            if token == "--json" {
                out.json = true;
                i += 1;
                continue;
            }
            if token == "--timeout" {
                let Some(value) = tokens.get(i + 1) else {
                    out.error = Some("--timeout needs a number of milliseconds".to_owned());
                    return out;
                };
                out.timeout = Some(value.clone());
                i += 2;
                continue;
            }
            if let Some(value) = token.strip_prefix("--timeout=") {
                out.timeout = Some(value.to_owned());
                i += 1;
                continue;
            }
        }
        if out.command.is_none() {
            out.command = Some(token.clone());
        } else {
            out.args.push(token.clone());
        }
        i += 1;
    }
    out
}

/// `clampExecuteTimeout` for a request that is a JS number: the default unless it is an integer,
/// else clamped to 1 s .. 10 min.
fn clamp_timeout(requested: f64) -> u64 {
    if !requested.is_finite() || requested.fract() != 0.0 {
        return EXECUTE_DEFAULT_TIMEOUT_MS;
    }
    requested.clamp(EXECUTE_MIN_TIMEOUT_MS, EXECUTE_MAX_TIMEOUT_MS) as u64
}

fn usage_error(message: &str) -> ! {
    eprintln!("{message}");
    std::process::exit(2);
}

/// The `.action` of `ext run`: reads its tokens as typed, then runs the command and exits.
async fn run_command(client: &mut CliClient, typed: &[String]) -> ! {
    let tokens = tokens_after(typed, &["ext", "run"]);
    let parsed = parse_run_tokens(&tokens);
    if let Some(error) = &parsed.error {
        usage_error(error);
    }
    let Some(command) = parsed.command.clone() else {
        usage_error("Usage: ppm ext run [--json] [--timeout <ms>] <command> [args...]");
    };
    let mut timeout_ms = EXECUTE_DEFAULT_TIMEOUT_MS;
    if let Some(raw) = &parsed.timeout {
        if raw.is_empty() || !raw.bytes().all(|b| b.is_ascii_digit()) {
            usage_error(&format!(
                "--timeout must be a whole number of milliseconds, not \"{raw}\""
            ));
        }
        timeout_ms = clamp_timeout(raw.parse::<f64>().unwrap_or(f64::INFINITY));
    }
    let args: Vec<Value> = parsed.args.iter().map(|a| Value::String(a.clone())).collect();
    let code = run_extension_command(client, &command, args, parsed.json, timeout_ms).await;
    std::process::exit(code);
}

/// `rawTokensAfter`: the tokens typed after the first occurrence of `path`.
pub(super) fn tokens_after(typed: &[String], path: &[&str]) -> Vec<String> {
    let mut i = 0;
    while i + path.len() <= typed.len() {
        if path.iter().enumerate().all(|(j, part)| typed[i + j] == *part) {
            return typed[i + path.len()..].to_vec();
        }
        i += 1;
    }
    Vec::new()
}

/// `formatCommandResult`: a string as it is, any other value as indented JSON, `null` as nothing
/// (`--json`: one line of JSON, `null` for nothing).
pub(super) fn format_command_result(result: &Value, json_mode: bool) -> String {
    if json_mode {
        return format!("{}\n", js_stringify(result, None));
    }
    match result {
        Value::Null => String::new(),
        Value::String(s) if s.ends_with('\n') => s.clone(),
        Value::String(s) => format!("{s}\n"),
        other => format!("{}\n", js_stringify(other, Some(2))),
    }
}

/// `runExtensionCommand`: runs the command on the verified server and prints its result. Exit
/// codes: 0 success, 1 the server is not running, could not be verified or refused the token,
/// 2 the command never ran (not found, not active, host not ready, bad request), 3 it ran and
/// failed or timed out.
pub(super) async fn run_extension_command(
    client: &mut CliClient,
    command: &str,
    args: Vec<Value>,
    json_mode: bool,
    timeout_ms: u64,
) -> i32 {
    let body = serde_json::to_vec(&json!({ "command": command, "args": args, "timeoutMs": timeout_ms }))
        .unwrap_or_else(|_| b"{}".to_vec());
    let answer = client
        .request_raw_detailed(
            "POST",
            "/extensions/commands/execute",
            Some("application/json"),
            Some(&body),
            Duration::from_millis(timeout_ms + ANSWER_MARGIN_MS),
        )
        .await;
    match answer {
        Ok(data) => {
            let text = format_command_result(data.get("result").unwrap_or(&Value::Null), json_mode);
            if !text.is_empty() {
                let mut out = std::io::stdout();
                let _ = out.write_all(text.as_bytes());
                let _ = out.flush();
            }
            0
        }
        Err((error, detail)) => error_exit_code(&error, detail.as_ref()),
    }
}

fn eprint_line(text: &str) {
    if text.ends_with('\n') {
        eprint!("{text}");
    } else {
        eprintln!("{text}");
    }
}

/// The catch of `runExtensionCommand`: what the failure says on stderr, and the exit code.
fn error_exit_code(error: &ClientError, detail: Option<&HttpErrorDetail>) -> i32 {
    match error {
        // The server took the request and the CLI's own wait ran out: the command timing out.
        ClientError::ServerTimeout(m) => {
            eprint_line(m);
            3
        }
        ClientError::ServerDown(m) | ClientError::ServerRefused(m) => {
            eprint_line(m);
            1
        }
        ClientError::ServerHttp(m) => {
            if detail.is_some_and(|d| d.status == 401) {
                eprint_line("PPM refused the CLI's token (auth.token changed?)");
                return 1;
            }
            eprint_line(m);
            match detail.and_then(|d| d.code.as_deref()) {
                Some("COMMAND_FAILED") | Some("TIMEOUT") => 3,
                _ => 2,
            }
        }
    }
}

// =========================================================================
// JSON.stringify
// =========================================================================

/// `JSON.stringify(value, null, indent)` of a value parsed from JSON: object keys in JS order
/// (integer-like first), numbers as JS prints them.
pub(super) fn js_stringify(v: &Value, indent: Option<usize>) -> String {
    let mut out = String::new();
    write_value(&super::jsc_json::js_normalize(v), indent, 0, &mut out);
    out
}

fn write_value(v: &Value, indent: Option<usize>, depth: usize, out: &mut String) {
    let newline = |out: &mut String, depth: usize| {
        if let Some(n) = indent {
            out.push('\n');
            out.push_str(&" ".repeat(n * depth));
        }
    };
    match v {
        Value::Null => out.push_str("null"),
        Value::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
        Value::Number(n) => out.push_str(&js_number_string(n.as_f64().unwrap_or(0.0))),
        Value::String(s) => out.push_str(&serde_json::to_string(s).unwrap_or_default()),
        Value::Array(items) if items.is_empty() => out.push_str("[]"),
        Value::Array(items) => {
            out.push('[');
            for (i, item) in items.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                newline(out, depth + 1);
                write_value(item, indent, depth + 1, out);
            }
            newline(out, depth);
            out.push(']');
        }
        Value::Object(map) if map.is_empty() => out.push_str("{}"),
        Value::Object(map) => {
            out.push('{');
            for (i, (key, value)) in map.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                newline(out, depth + 1);
                out.push_str(&serde_json::to_string(key).unwrap_or_default());
                out.push(':');
                if indent.is_some() {
                    out.push(' ');
                }
                write_value(value, indent, depth + 1, out);
            }
            newline(out, depth);
            out.push('}');
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tokens(t: &[&str]) -> Vec<String> {
        t.iter().map(|s| (*s).to_owned()).collect()
    }

    #[test]
    fn run_tokens_take_json_and_timeout_wherever_they_appear() {
        let p = parse_run_tokens(&tokens(&["midday.list", "--json", "a", "--timeout", "5000", "b"]));
        assert_eq!(p.command.as_deref(), Some("midday.list"));
        assert_eq!(p.args, ["a", "b"]);
        assert!(p.json);
        assert_eq!(p.timeout.as_deref(), Some("5000"));
        let p = parse_run_tokens(&tokens(&["--timeout=7", "cmd"]));
        assert_eq!((p.timeout.as_deref(), p.command.as_deref()), (Some("7"), Some("cmd")));
    }

    #[test]
    fn after_a_double_dash_everything_is_an_argument() {
        let p = parse_run_tokens(&tokens(&["cmd", "--", "--json", "--timeout", "1"]));
        assert_eq!(p.args, ["--json", "--timeout", "1"]);
        assert!(!p.json && p.timeout.is_none());
        let p = parse_run_tokens(&tokens(&["--", "--json", "x"]));
        assert_eq!((p.command.as_deref(), p.args), (Some("--json"), vec!["x".to_owned()]));
    }

    #[test]
    fn a_timeout_with_no_value_is_an_error() {
        let p = parse_run_tokens(&tokens(&["cmd", "--timeout"]));
        assert_eq!(p.error.as_deref(), Some("--timeout needs a number of milliseconds"));
    }

    #[test]
    fn the_timeout_is_clamped_and_a_huge_one_falls_back_to_the_default() {
        assert_eq!(clamp_timeout(5.0), 1_000);
        assert_eq!(clamp_timeout(30_000.0), 30_000);
        assert_eq!(clamp_timeout(9e9), 600_000);
        // Number("1" + "0".repeat(400)) is Infinity, which is not an integer: the default.
        assert_eq!(clamp_timeout(f64::INFINITY), EXECUTE_DEFAULT_TIMEOUT_MS);
        assert_eq!(format!("1{}", "0".repeat(400)).parse::<f64>().unwrap(), f64::INFINITY);
    }

    #[test]
    fn tokens_are_read_after_the_first_occurrence_of_the_path() {
        let typed = tokens(&["ext", "run", "ext", "run", "x"]);
        assert_eq!(tokens_after(&typed, &["ext", "run"]), ["ext", "run", "x"]);
        assert!(tokens_after(&tokens(&["ext", "--", "run"]), &["ext", "run"]).is_empty());
    }

    #[test]
    fn results_print_as_the_cli_prints_them() {
        assert_eq!(format_command_result(&Value::Null, false), "");
        assert_eq!(format_command_result(&Value::Null, true), "null\n");
        assert_eq!(format_command_result(&json!("hi"), false), "hi\n");
        assert_eq!(format_command_result(&json!("hi\n"), false), "hi\n");
        assert_eq!(format_command_result(&json!("hi"), true), "\"hi\"\n");
        assert_eq!(
            format_command_result(&json!({"a": [1, 2.5], "b": {}, "c": []}), false),
            "{\n  \"a\": [\n    1,\n    2.5\n  ],\n  \"b\": {},\n  \"c\": []\n}\n"
        );
        assert_eq!(
            format_command_result(&json!({"b": 1.0, "a": 1e21, "10": 2, "2": 3}), true),
            "{\"2\":3,\"10\":2,\"b\":1,\"a\":1e+21}\n"
        );
    }

    #[test]
    fn exit_codes_follow_the_error_code_table() {
        let http = |status, code: Option<&str>| {
            error_exit_code(
                &ClientError::ServerHttp("m".into()),
                Some(&HttpErrorDetail { status, code: code.map(str::to_owned) }),
            )
        };
        assert_eq!(http(500, Some("COMMAND_FAILED")), 3);
        assert_eq!(http(504, Some("TIMEOUT")), 3);
        for code in ["BAD_REQUEST", "ORIGIN_REFUSED", "NOT_ACTIVE", "NOT_FOUND", "HOST_NOT_READY"] {
            assert_eq!(http(400, Some(code)), 2, "{code}");
        }
        // No code, or one that is not in the table, is "the command never ran".
        assert_eq!(http(500, None), 2);
        assert_eq!(http(500, Some("EXOTIC")), 2);
        assert_eq!(http(401, Some("COMMAND_FAILED")), 1);
        assert_eq!(error_exit_code(&ClientError::ServerTimeout("t".into()), None), 3);
        assert_eq!(error_exit_code(&ClientError::ServerDown("d".into()), None), 1);
        assert_eq!(error_exit_code(&ClientError::ServerRefused("r".into()), None), 1);
    }

    #[test]
    fn scoped_names_keep_their_slash_in_the_path() {
        assert_eq!(ext_path("@ppm/ext-git-graph"), "/extensions/%40ppm/ext-git-graph");
        assert_eq!(ext_path("a b"), "/extensions/a%20b");
    }

    #[test]
    fn dev_paths_are_made_absolute_and_folded() {
        assert_eq!(node_resolve("/a/b/../c/./d/"), "/a/c/d");
        assert!(node_resolve("x").ends_with("/x"));
        assert_eq!(node_resolve("/"), "/");
    }
}
