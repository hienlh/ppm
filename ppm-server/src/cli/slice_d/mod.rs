//! Slice (d) `ppm` CLI command families, isolated under `cli/slice_d/` so the parallel CLI
//! foundation (`p15-cli`) merges without conflicts.
//!
//! Shared helpers here match `b22b8718`:
//! - `src/cli/commands/chat-cmd-request.ts` (`C`, `fail`)
//! - `src/cli/utils/ai-chat-refusal.ts` (`aiChatRefusalText`, `refuseInAiChat`)
//! - `src/cli/utils/settings-request.ts` (`ppmApiRequest`, `settingsRequest`)
//! - `src/cli/utils/config-key-path.ts` (`flattenConfig`, `getNestedValue`, `coerceConfigValue`)

mod accounts;
mod cloud;
mod console_table;
pub(crate) mod cmdr;
mod ext;
mod ext_alias;
mod forward;
mod group_chat;
mod jira;
pub(crate) mod jsc_json;
mod lsp;
mod mcp;
mod notify;
mod secret;
pub(crate) use secret::{ask_on_terminal, can_ask_on_terminal};
mod settings;
mod speech;
mod sse;
mod system;
mod table;
pub(crate) use table::{format_table, print_table};
mod teams;
mod vault;

use super::{
    client::{in_ai_chat, CliClient, CliContext, ClientError},
    direct,
};
use crate::{
    basic::{
        appearance::js_trim,
        settings_config::{js_number, js_string},
    },
    ops::upgrade::VERSION,
};
use percent_encoding::{utf8_percent_encode, AsciiSet, NON_ALPHANUMERIC};
use serde_json::{json, Map, Value};
use std::time::Duration;

pub(crate) const DEFAULT_TIMEOUT: Duration = Duration::from_secs(15);

pub(crate) const C_RESET: &str = "\x1b[0m";
pub(crate) const C_GREEN: &str = "\x1b[32m";
pub(crate) const C_RED: &str = "\x1b[31m";
pub(crate) const C_YELLOW: &str = "\x1b[33m";
pub(crate) const C_CYAN: &str = "\x1b[36m";
pub(crate) const C_DIM: &str = "\x1b[2m";

/// Exact JS `encodeURIComponent` unescaped set: `A-Z a-z 0-9 - _ . ! ~ * ' ( )`.
pub(crate) const ENCODE_URI_COMPONENT: &AsciiSet = &NON_ALPHANUMERIC
    .remove(b'-')
    .remove(b'_')
    .remove(b'.')
    .remove(b'!')
    .remove(b'~')
    .remove(b'*')
    .remove(b'\'')
    .remove(b'(')
    .remove(b')');

pub(crate) fn encode_uri_component(raw: &str) -> String {
    utf8_percent_encode(raw, ENCODE_URI_COMPONENT).to_string()
}

/// Family 1: theme, ai, keybindings, proxy, device-name, settings.
fn is_settings_family(cmd: &str) -> bool {
    matches!(
        cmd,
        "theme" | "ai" | "keybindings" | "proxy" | "device-name" | "settings"
    )
}

pub(crate) use ext_alias::alias_names as extension_alias_names;

/// Family 2: notify, telegram-bot, ppmbot (`notify.rs`), mcp, accounts.
fn is_notify_family(cmd: &str) -> bool {
    matches!(cmd, "notify" | "telegram-bot" | "ppmbot")
}

pub(crate) use ext_alias::{
    help_page as extension_alias_help_page, name_shape as extension_alias_name_shape, names_alias as names_extension_alias,
    root_help_rows as extension_alias_help_rows, run_alias as run_extension_alias,
};

pub(crate) fn owns_command(cmd: &str) -> bool {
    is_settings_family(cmd) || is_notify_family(cmd) || matches!(cmd, "mcp" | "accounts" | "ext" | "lsp" | "speech" | "vault" | "teams" | "group-chat" | "jira" | "cloud" | "forward" | "system")
}

fn family_tree(cmd: &str) -> cmdr::Cmd {
    match cmd {
        c if is_settings_family(c) => settings::family(c),
        c if is_notify_family(c) => notify::family(c),
        "mcp" => mcp::family(),
        "accounts" => accounts::family(),
        "ext" => ext::family(),
        "lsp" => lsp::family(),
        "speech" => speech::family(),
        "vault" => vault::family(),
        "teams" => teams::family(),
        "group-chat" => group_chat::family(),
        "jira" => jira::family(),
        "cloud" => cloud::family(),
        "forward" => forward::family(),
        "system" => system::family(),
        other => unreachable!("not a slice (d) command: {other}"),
    }
}

pub(crate) async fn dispatch(ctx: CliContext, cmd: &str, args: &[String]) {
    let root = cmdr::Cmd::program(
        "ppm",
        "Personal Project Manager — mobile-first web IDE",
        VERSION,
    )
    .sub(family_tree(cmd));
    let mut argv = vec![cmd.to_owned()];
    argv.extend(args.iter().cloned());
    let matched = cmdr::parse(&root, &argv).unwrap_or_else(|exit| exit.emit());
    // The root `preAction` hook: the banner, unless the command's own `--json` is set.
    // (`ext run` is machine-facing: its stdout is data, so no banner.)
    if !matched.flag("--json") && !(cmd == "ext" && ext::is_machine_facing(&matched)) {
        print_banner();
    }
    match cmd {
        c if is_settings_family(c) => settings::run(ctx, matched).await,
        c if is_notify_family(c) => notify::run(&mut CliClient::new(ctx), matched).await,
        "mcp" => mcp::run(&mut CliClient::new(ctx), matched).await,
        "ext" => ext::run(&mut CliClient::new(ctx), matched, &argv).await,
        "lsp" => lsp::run(&mut CliClient::new(ctx), matched).await,
        "speech" => speech::run(&mut CliClient::new(ctx), matched).await,
        "vault" => vault::run(&mut CliClient::new(ctx), matched).await,
        "teams" => teams::run(&mut CliClient::new(ctx), matched).await,
        "group-chat" => group_chat::run(&mut CliClient::new(ctx), matched).await,
        "jira" => jira::run(&mut CliClient::new(ctx), matched).await,
        "cloud" => cloud::run(ctx, matched).await,
        "forward" => forward::run(&mut CliClient::new(ctx), matched).await,
        "system" => system::run(&mut CliClient::new(ctx), matched).await,
        _ => accounts::run(&mut CliClient::new(ctx), matched).await,
    }
}

pub(crate) fn print_banner() {
    println!("  PPM v{VERSION}\n");
}

pub(crate) fn fail(message: &str) -> ! {
    eprintln!("{C_RED}Error:{C_RESET} {message}");
    std::process::exit(1);
}

pub(crate) fn ai_chat_refusal_text(what: &str, where_str: &str) -> String {
    format!(
        "{what} is changed in PPM → {where_str}; refused here from an AI chat (it may expose or persist access). Give the user the command, or ask them to change it there."
    )
}

pub(crate) fn refuse_in_ai_chat(what: &str, where_str: &str) {
    if in_ai_chat() {
        fail(&ai_chat_refusal_text(what, where_str));
    }
}

/// How a request may differ from the plain call (`PpmRequestOptions` in `settings-request.ts`):
/// a request that can take minutes (an extension, language server or model install) says so with
/// `progress`, and `timeout_hint` is added to the error when its time runs out.
#[derive(Clone, Copy, Default)]
pub(crate) struct ReqOpts<'a> {
    pub server_only: Option<&'a str>,
    pub progress: bool,
    pub timeout_hint: Option<&'a str>,
}

/// `request-progress.ts`'s ceiling for work that runs for minutes.
pub(crate) const LONG_REQUEST_TIMEOUT: Duration = Duration::from_secs(600);
const PROGRESS_EVERY: Duration = Duration::from_secs(15);

/// `withProgress`: a `… still working (Ns)` line on stderr every 15 s while `work` runs.
pub(crate) async fn with_progress<F: std::future::Future>(work: F, enabled: bool) -> F::Output {
    if !enabled {
        return work.await;
    }
    let started = std::time::Instant::now();
    tokio::pin!(work);
    let mut ticker = tokio::time::interval_at(tokio::time::Instant::now() + PROGRESS_EVERY, PROGRESS_EVERY);
    loop {
        tokio::select! {
            out = &mut work => return out,
            _ = ticker.tick() => {
                eprintln!("… still working ({}s)", (started.elapsed().as_millis() as f64 / 1000.0).round() as u64);
            }
        }
    }
}

/// Calls `/api<path>` through the running PPM server, falling back to the in-process Axum router
/// ONLY on [`ClientError::ServerDown`] when `server_only` is `None`.
pub(crate) async fn ppm_api_request(
    client: &mut CliClient,
    method: &str,
    path: &str,
    body: Option<Value>,
    timeout: Duration,
    server_only: Option<&str>,
) -> Result<Value, String> {
    ppm_api_request_with(
        client,
        method,
        path,
        body,
        timeout,
        ReqOpts { server_only, ..ReqOpts::default() },
    )
    .await
}

/// `ppm_api_request` with [`ReqOpts`].
pub(crate) async fn ppm_api_request_with(
    client: &mut CliClient,
    method: &str,
    path: &str,
    body: Option<Value>,
    timeout: Duration,
    opts: ReqOpts<'_>,
) -> Result<Value, String> {
    let send_body = method != "GET" && !(method == "DELETE" && body.is_none());
    let payload = if send_body {
        let val = body.unwrap_or_else(|| json!({}));
        Some(serde_json::to_vec(&val).unwrap_or_else(|_| b"{}".to_vec()))
    } else {
        None
    };
    let ct = if send_body {
        Some("application/json")
    } else {
        None
    };
    // A timed-out request names what to do about it (`timeoutHint`), after the message.
    let hinted = |e: ClientError| -> String {
        match (&e, opts.timeout_hint) {
            (ClientError::ServerTimeout(m), Some(hint)) => format!("{m}. {hint}"),
            _ => e.to_string(),
        }
    };

    if let Some(reason) = opts.server_only {
        match with_progress(
            client.request_raw(method, path, ct, payload.as_deref(), timeout),
            opts.progress,
        )
        .await
        {
            Ok(v) => Ok(v),
            Err(ClientError::ServerDown(_)) => Err(format!(
                "{reason} Start PPM (`ppm start`) and run this again."
            )),
            Err(other) => Err(hinted(other)),
        }
    } else {
        with_progress(
            direct::request_raw_with_fallback(client, method, path, ct, payload.as_deref(), timeout),
            opts.progress,
        )
        .await
        .map_err(hinted)
    }
}

pub(crate) async fn settings_request(
    client: &mut CliClient,
    method: &str,
    sub: &str,
    body: Option<Value>,
    timeout: Duration,
    server_only: Option<&str>,
) -> Result<Value, String> {
    ppm_api_request(
        client,
        method,
        &format!("/settings{sub}"),
        body,
        timeout,
        server_only,
    )
    .await
}

/// Dotted key prefix match (`configKeyHasPrefix` in `config-secret-keys.ts`), where `*` matches
/// any single segment.
pub(crate) fn config_key_has_prefix(key: &str, pattern: &str) -> bool {
    let k: Vec<&str> = key.split('.').collect();
    let p: Vec<&str> = pattern.split('.').collect();
    k.len() >= p.len()
        && p.iter()
            .zip(k.iter())
            .all(|(seg, part)| *seg == "*" || seg == part)
}

/// Exact port of `flattenConfig` (`src/cli/utils/config-key-path.ts`).
pub(crate) fn flatten_config(value: &Value) -> Map<String, Value> {
    fn walk(value: &Value, prefix: &str, out: &mut Map<String, Value>) {
        let Some(obj) = value.as_object() else {
            return;
        };
        for (k, v) in obj {
            let key = if prefix.is_empty() {
                k.clone()
            } else {
                format!("{prefix}.{k}")
            };
            if v.is_object() {
                walk(v, &key, out);
            } else {
                out.insert(key, v.clone());
            }
        }
    }
    let mut out = Map::new();
    walk(value, "", &mut out);
    out
}

/// Exact port of `getNestedValue` (`src/cli/utils/config-key-path.ts`).
pub(crate) fn get_nested_value<'a>(obj: &'a Value, key_path: &str) -> Option<&'a Value> {
    let mut current = obj;
    for part in key_path.split('.') {
        current = current.as_object()?.get(part)?;
    }
    Some(current)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ConfigValueType {
    String,
    Number,
    Boolean,
}

fn json_number(f: f64) -> Value {
    if f.fract() == 0.0 && f.abs() < 9.007_199_254_740_992e15 {
        json!(f as i64)
    } else {
        json!(f)
    }
}

/// Exact port of `coerceConfigValue` (`src/cli/utils/config-key-path.ts`).
pub(crate) fn coerce_config_value(
    existing: Option<&Value>,
    raw: &str,
    declared: Option<ConfigValueType>,
) -> Result<Value, String> {
    let held = match existing {
        None | Some(Value::Null) => declared,
        Some(Value::Bool(_)) => Some(ConfigValueType::Boolean),
        Some(Value::Number(_)) => Some(ConfigValueType::Number),
        Some(Value::String(_)) => Some(ConfigValueType::String),
        Some(Value::Object(_)) | Some(Value::Array(_)) => {
            return Err("holds a group of settings, not one value; set one of its keys".into());
        }
    };
    match held {
        Some(ConfigValueType::Number) => {
            let n = if js_trim(raw).is_empty() {
                None
            } else {
                js_number(raw)
            };
            n.map(json_number)
                .ok_or_else(|| format!("expects a number, got \"{raw}\""))
        }
        Some(ConfigValueType::Boolean) => match raw {
            "true" | "1" => Ok(Value::Bool(true)),
            "false" | "0" => Ok(Value::Bool(false)),
            _ => Err(format!("expects true or false, got \"{raw}\"")),
        },
        Some(ConfigValueType::String) => Ok(Value::String(raw.to_owned())),
        None => Err("is not a setting".into()),
    }
}

/// `String(value)` for a parsed JSON value. Numbers print as JavaScript prints them: plain
/// digits from 1e-6 up to (not including) 1e21, exponent form (`1e+21`, `1.5e-7`) outside.
pub(crate) fn js_value_string(v: &Value) -> String {
    match v {
        Value::Number(n) => n.as_f64().map_or_else(|| js_string(v), js_number_string),
        Value::Array(items) => items
            .iter()
            .map(|i| if i.is_null() { String::new() } else { js_value_string(i) })
            .collect::<Vec<_>>()
            .join(","),
        other => js_string(other),
    }
}

/// `Number.prototype.toString()` for a finite number.
pub(crate) fn js_number_string(f: f64) -> String {
    if f == 0.0 {
        return "0".into();
    }
    if !f.is_finite() {
        return if f.is_nan() { "NaN" } else if f > 0.0 { "Infinity" } else { "-Infinity" }.into();
    }
    let sign = if f < 0.0 { "-" } else { "" };
    // Rust's `{:e}` is the shortest round-trip digits, like JS: `d.ddde<exp>`.
    let sci = format!("{:e}", f.abs());
    let (mantissa, exp) = sci.split_once('e').expect("exponent form");
    let digits: String = mantissa.chars().filter(|c| *c != '.').collect();
    let k = digits.len() as i32;
    // The value is 0.<digits> × 10^n.
    let n = exp.parse::<i32>().expect("exponent") + 1;
    let body = if k <= n && n <= 21 {
        format!("{digits}{}", "0".repeat((n - k) as usize))
    } else if 0 < n && n <= 21 {
        format!("{}.{}", &digits[..n as usize], &digits[n as usize..])
    } else if -6 < n && n <= 0 {
        format!("0.{}{digits}", "0".repeat((-n) as usize))
    } else {
        let e = n - 1;
        let sign_e = if e < 0 { '-' } else { '+' };
        if k == 1 {
            format!("{digits}e{sign_e}{}", e.abs())
        } else {
            format!("{}.{}e{sign_e}{}", &digits[..1], &digits[1..], e.abs())
        }
    };
    format!("{sign}{body}")
}

/// A field interpolated into a JS template string: absent prints as `undefined`, `null` as `null`.
pub(crate) fn js_field(v: &Value, key: &str) -> String {
    v.get(key).map(js_value_string).unwrap_or_else(|| "undefined".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_field_converts_the_way_javascript_arithmetic_does() {
        let n = |v: Value| js_to_number(Some(&v));
        assert!(js_to_number(None).is_nan());
        assert_eq!(n(json!(null)), 0.0);
        assert_eq!(n(json!(true)), 1.0);
        assert_eq!(n(json!(false)), 0.0);
        assert_eq!(n(json!(2.5)), 2.5);
        assert_eq!(n(json!("")), 0.0);
        assert_eq!(n(json!("  ")), 0.0);
        assert_eq!(n(json!(" 12 ")), 12.0);
        assert_eq!(n(json!("0x10")), 16.0);
        assert_eq!(n(json!("0o17")), 15.0);
        assert_eq!(n(json!("0B101")), 5.0);
        assert!(n(json!("0x+10")).is_nan());
        assert!(n(json!("0x")).is_nan());
        assert!(n(json!("0xg")).is_nan());
        assert!(n(json!("-0x10")).is_nan());
        // Past 64 bits a literal is the nearest double (ties to even); only 2^1024 is infinite.
        let two64 = 18_446_744_073_709_551_616.0_f64;
        assert_eq!(n(json!("0x10000000000000000")), two64);
        assert_eq!(n(json!("0x10000000000000800")), two64);
        assert_eq!(n(json!("0x10000000000000801")), two64 + 4096.0);
        assert_eq!(n(json!(format!("0x{}", "f".repeat(256)))), f64::INFINITY);
        assert_eq!(n(json!(format!("0x7{}", "f".repeat(255)))), 2f64.powi(1023));
        // Bun sums a long literal digit by digit from the back: just below the 2^1024 tie that is
        // Infinity where a single rounding would say f64::MAX.
        let max = format!("{}{}", "1".repeat(53), "0".repeat(971));
        assert_eq!(n(json!(format!("0b{max}"))), f64::MAX);
        assert_eq!(n(json!(format!("0b{}0{}", "1".repeat(53), "1".repeat(970)))), f64::INFINITY);
        assert_eq!(n(json!("1e3")), 1000.0);
        assert_eq!(n(json!("Infinity")), f64::INFINITY);
        assert_eq!(n(json!("-Infinity")), f64::NEG_INFINITY);
        assert_eq!(n(json!("1e999")), f64::INFINITY);
        assert!(n(json!("12px")).is_nan());
        assert!(n(json!("1_0")).is_nan());
        assert_eq!(n(json!([])), 0.0);
        assert_eq!(n(json!([7])), 7.0);
        assert!(n(json!([1, 2])).is_nan());
        assert!(n(json!({})).is_nan());
    }

    #[test]
    fn numbers_print_the_way_javascript_prints_them() {
        for (f, want) in [
            (0.0, "0"),
            (-0.0, "0"),
            (1.0, "1"),
            (-12.0, "-12"),
            (0.5, "0.5"),
            (123.456, "123.456"),
            (1e20, "100000000000000000000"),
            (1e21, "1e+21"),
            (1.5e21, "1.5e+21"),
            (123456789012345680000.0, "123456789012345680000"),
            (0.000001, "0.000001"),
            (0.0000001, "1e-7"),
            (1.5e-7, "1.5e-7"),
            (-2.5e-10, "-2.5e-10"),
            (9007199254740993.0, "9007199254740992"),
            (f64::MAX, "1.7976931348623157e+308"),
            (5e-324, "5e-324"),
        ] {
            assert_eq!(js_number_string(f), want, "for {f:e}");
        }
        assert_eq!(js_value_string(&json!([1, null, 1e20, "x"])), "1,,100000000000000000000,x");
    }
}

/// `Number(text)` for any string: slice (c)'s one reading of it (blank is 0, `Infinity` spells as
/// itself, a radix literal follows Bun, decimal text may overflow to infinity, anything else NaN).
pub(crate) use super::slice_c::schedule::js_num as js_str_to_number;

/// The number JS arithmetic and `>` make of a field (`undefined` is NaN, `null` 0, `true` 1, text
/// is read as `Number(text)`, an array through its comma-joined text, an object is NaN). Pass
/// `v.get(key)` so a missing key stays apart from an explicit `null`.
pub(crate) fn js_to_number(v: Option<&Value>) -> f64 {
    match v {
        None => f64::NAN,
        Some(Value::Null) => 0.0,
        Some(Value::Bool(b)) => f64::from(u8::from(*b)),
        Some(Value::Number(n)) => n.as_f64().unwrap_or(f64::NAN),
        Some(Value::String(s)) => js_str_to_number(s),
        Some(array @ Value::Array(_)) => js_str_to_number(&js_value_string(array)),
        Some(Value::Object(_)) => f64::NAN,
    }
}

/// JS truthiness of a parsed JSON value.
pub(crate) fn js_truthy(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().is_some_and(|f| f != 0.0 && !f.is_nan()),
        Value::String(s) => !s.is_empty(),
        Value::Array(_) | Value::Object(_) => true,
    }
}

pub(crate) fn pretty_json(v: &Value) -> String {
    serde_json::to_string_pretty(v).unwrap_or_else(|_| v.to_string())
}
