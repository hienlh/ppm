//! Slice (d) Family 2c — `ppm accounts` (`accounts-cmd.ts` and `utils/account-rows.ts`,
//! `b22b8718`): the Claude and Codex accounts chats rotate across, through `/api/accounts` and
//! `/api/codex-accounts`. Nothing here takes or prints a token.

use super::{
    cmdr::{Cmd, Matches},
    encode_uri_component, fail, js_field, js_truthy, js_value_string, json_number,
    ppm_api_request, pretty_json, settings::pad_end, C_DIM, C_GREEN, C_RED, C_RESET, C_YELLOW,
    DEFAULT_TIMEOUT,
};
use crate::cli::client::CliClient;
use serde_json::{json, Map, Value};
use std::time::Duration;

const CLAUDE_STRATEGIES: [&str; 3] = ["round-robin", "fill-first", "lowest-usage"];
const ENABLE_TIMEOUT: Duration = Duration::from_secs(90);

pub(super) fn family() -> Cmd {
    Cmd::new("accounts", "The Claude and Codex accounts chats rotate across")
        .sub(
            Cmd::new("list", "List the accounts (no credential is ever shown)")
                .opt("--provider <provider>", "claude or codex")
                .opt("--json", "Print JSON"),
        )
        .sub(Cmd::new("add", "How to add an account"))
        .sub(
            Cmd::new(
                "pick",
                "Claim the account the next new chat runs on (moves the rotation on)",
            )
            .opt_default("--provider <provider>", "claude or codex", "\"claude\""),
        )
        .sub(Cmd::new(
            "verify <id>",
            "Check a Claude account's sign-in again and refresh its profile",
        ))
        .sub(Cmd::new("rename <id> <label>", "Rename a Claude account"))
        .sub(Cmd::new(
            "priority <id> <n>",
            "Set which Claude account chats use first: the highest priority with room goes first (0 is the default)",
        ))
        .sub(Cmd::new(
            "enable <id>",
            "Put an account back in the rotation (a Claude sign-in is proved first)",
        ))
        .sub(Cmd::new("disable <id>", "Take an account out of the rotation"))
        .sub(
            Cmd::new(
                "remove <id>",
                "Remove an account and its stored sign-in (cannot be undone)",
            )
            .opt("--yes", "Confirm the removal"),
        )
        .sub(
            Cmd::new("settings", "Show or change how chats rotate across the accounts")
                .opt_default("--provider <provider>", "claude or codex", "\"claude\"")
                .opt("--strategy <strategy>", &CLAUDE_STRATEGIES.join(", "))
                .opt(
                    "--max-retry <n>",
                    "Claude: how many other accounts a failed turn tries",
                )
                .opt("--cooldown <on|off>", "Claude: rest an account that hit its limit"),
        )
}

pub(super) async fn run(client: &mut CliClient, m: Matches) {
    let path: Vec<&str> = m.path.iter().map(String::as_str).collect();
    match path.as_slice() {
        ["accounts", "list"] => list(client, &m).await,
        ["accounts", "add"] => println!(
            "Sign in from PPM → Settings → Accounts: a login or an API key is typed or approved there, never on a command line."
        ),
        ["accounts", "pick"] => pick(client, &m).await,
        ["accounts", "verify"] => verify(client, &m).await,
        ["accounts", "rename"] => rename(client, &m).await,
        ["accounts", "priority"] => priority(client, &m).await,
        ["accounts", "enable"] => enable_disable(client, &m, "enable", "active").await,
        ["accounts", "disable"] => enable_disable(client, &m, "disable", "disabled").await,
        ["accounts", "remove"] => remove(client, &m).await,
        ["accounts", "settings"] => account_settings(client, &m).await,
        other => unreachable!("cmdr matched a path no handler owns: {other:?}"),
    }
}

fn arg<'a>(m: &'a Matches, i: usize) -> &'a str {
    m.arg(i).expect("cmdr checked the required operands")
}

async fn api(
    client: &mut CliClient,
    method: &str,
    path: &str,
    body: Option<Value>,
    timeout: Duration,
) -> Value {
    ppm_api_request(client, method, path, body, timeout, None)
        .await
        .unwrap_or_else(|e| fail(&e))
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Provider {
    Claude,
    Codex,
}

impl Provider {
    fn name(self) -> &'static str {
        match self {
            Provider::Claude => "claude",
            Provider::Codex => "codex",
        }
    }

    fn base(self) -> &'static str {
        match self {
            Provider::Claude => "/accounts",
            Provider::Codex => "/codex-accounts",
        }
    }
}

/// An account as `ppm accounts` prints it. A field the server left out stays out of the JSON
/// (`undefined` does not survive `JSON.stringify`).
struct Row {
    id: Value,
    provider: Provider,
    label: Option<Value>,
    email: Option<Value>,
    status: Option<Value>,
    note: Option<String>,
    /// A Claude account's priority when it is not the default 0.
    priority: Option<i64>,
}

impl Row {
    fn id_text(&self) -> String {
        js_value_string(&self.id)
    }

    fn json(&self) -> Value {
        let mut m = Map::new();
        m.insert("id".into(), self.id.clone());
        m.insert("provider".into(), json!(self.provider.name()));
        for (k, v) in [("label", &self.label), ("email", &self.email), ("status", &self.status)] {
            if let Some(v) = v {
                m.insert(k.into(), v.clone());
            }
        }
        m.insert("note".into(), self.note.as_ref().map_or(Value::Null, |n| json!(n)));
        if let Some(p) = self.priority {
            m.insert("priority".into(), json!(p));
        }
        Value::Object(m)
    }
}

/// `accountRow` for one `GET /api/accounts` entry.
fn claude_row(a: &Value) -> Row {
    let note = if js_truthy(&a["reauthRequired"]) {
        Some("sign in again".to_owned())
    } else if a.get("hasRefreshToken") == Some(&Value::Bool(false)) {
        Some("temporary (no refresh token)".to_owned())
    } else {
        None
    };
    Row {
        id: a.get("id").cloned().unwrap_or(Value::Null),
        provider: Provider::Claude,
        label: a.get("label").cloned(),
        email: a.get("email").cloned(),
        status: a.get("status").cloned(),
        note,
        priority: Some(crate::accounts::priority_of(a)).filter(|p| *p != 0),
    }
}

/// `accountRow` for one `GET /api/codex-accounts` entry.
fn codex_row(a: &Value) -> Row {
    let kind = if a.get("type").and_then(Value::as_str) == Some("apiKey") {
        "API key".to_owned()
    } else if js_truthy(&a["planType"]) {
        format!("ChatGPT {}", js_field(a, "planType"))
    } else {
        "ChatGPT".to_owned()
    };
    // `x.status ?? "active"`
    let status = match a.get("status") {
        None | Some(Value::Null) => json!("active"),
        Some(v) => v.clone(),
    };
    Row {
        id: a.get("id").cloned().unwrap_or(Value::Null),
        provider: Provider::Codex,
        label: a.get("label").cloned(),
        email: Some(Value::Null),
        status: Some(status),
        note: Some(if js_truthy(&a["signedOut"]) {
            "signed out: sign in again".to_owned()
        } else {
            kind
        }),
        priority: None,
    }
}

async fn list_accounts(client: &mut CliClient, provider: Option<Provider>) -> Vec<Row> {
    let mut rows = Vec::new();
    if provider != Some(Provider::Codex) {
        let claude = api(client, "GET", "/accounts", None, DEFAULT_TIMEOUT).await;
        rows.extend(claude.as_array().into_iter().flatten().map(claude_row));
    }
    if provider != Some(Provider::Claude) {
        let codex = api(client, "GET", "/codex-accounts", None, DEFAULT_TIMEOUT).await;
        rows.extend(codex["accounts"].as_array().into_iter().flatten().map(codex_row));
    }
    rows
}

/// `providerOption`: a value that is given has to name a provider.
fn provider_option(value: Option<&str>) -> Option<Provider> {
    match value {
        None => None,
        Some("claude") => Some(Provider::Claude),
        Some("codex") => Some(Provider::Codex),
        Some(_) => fail("--provider is claude or codex"),
    }
}

/// An option declared with a default of `"claude"`: not given means claude.
fn provider_or_claude(m: &Matches) -> Provider {
    provider_option(Some(m.value("--provider").unwrap_or("claude"))).expect("a provider was named")
}

/// `findAccount`: a full id, or the unique start (4+ characters) of one.
fn find_account(rows: Vec<Row>, id_or_prefix: &str) -> Row {
    let mut rows = rows;
    if let Some(at) = rows.iter().position(|r| r.id_text() == id_or_prefix) {
        return rows.swap_remove(at);
    }
    let long_enough = id_or_prefix.encode_utf16().count() >= 4;
    let found: Vec<usize> = if long_enough {
        (0..rows.len()).filter(|i| rows[*i].id_text().starts_with(id_or_prefix)).collect()
    } else {
        Vec::new()
    };
    match found.as_slice() {
        [one] => rows.swap_remove(*one),
        [] => fail(&format!("No account \"{id_or_prefix}\" (see `ppm accounts list`)")),
        _ => fail(&format!(
            "\"{id_or_prefix}\" is the start of more than one account; give more of its id"
        )),
    }
}

async fn list(client: &mut CliClient, m: &Matches) {
    let rows = list_accounts(client, provider_option(m.value("--provider"))).await;
    if m.flag("--json") {
        let all: Vec<Value> = rows.iter().map(Row::json).collect();
        return println!("{}", pretty_json(&Value::Array(all)));
    }
    if rows.is_empty() {
        println!("{C_DIM}No accounts. Sign in from PPM → Settings → Accounts.{C_RESET}");
    }
    for r in &rows {
        let text = |v: &Option<Value>| match v {
            None | Some(Value::Null) => String::new(),
            Some(v) => js_value_string(v),
        };
        let status = r.status.as_ref().map(js_value_string).unwrap_or_default();
        let email = match &r.email {
            Some(e) if js_truthy(e) => format!(" <{}>", js_value_string(e)),
            _ => String::new(),
        };
        let note = match &r.note {
            Some(n) if !n.is_empty() => format!("  {C_YELLOW}{n}{C_RESET}"),
            _ => String::new(),
        };
        let note = match r.priority {
            Some(p) => format!("  {C_DIM}priority {p}{C_RESET}{note}"),
            None => note,
        };
        println!(
            "{}  {} {} {}{email}{note}",
            r.id_text(),
            pad_end(r.provider.name(), 6),
            pad_end(&status, 8),
            text(&r.label)
        );
    }
}

async fn pick(client: &mut CliClient, m: &Matches) {
    let p = provider_or_claude(m);
    let picked = api(
        client,
        "POST",
        &format!("{}/pick", p.base()),
        Some(json!({})),
        DEFAULT_TIMEOUT,
    )
    .await;
    if picked.is_object() || picked.is_array() {
        let label = match picked.get("label") {
            None | Some(Value::Null) => String::new(),
            Some(v) => js_value_string(v),
        };
        println!("{}  {label}", js_field(&picked, "id"));
    } else if picked == json!("timeout") {
        println!("{C_DIM}The usage check timed out; no account was picked.{C_RESET}");
    } else {
        println!("{C_DIM}No {} account can serve a chat right now.{C_RESET}", p.name());
    }
}

async fn verify(client: &mut CliClient, m: &Matches) {
    let rows = list_accounts(client, None).await;
    let a = find_account(rows, arg(m, 0));
    if a.provider != Provider::Claude {
        fail("Only a Claude account is checked this way; a Codex account is checked on its next turn");
    }
    let r = api(
        client,
        "POST",
        &format!("/accounts/{}/verify", encode_uri_component(&a.id_text())),
        Some(json!({})),
        DEFAULT_TIMEOUT,
    )
    .await;
    if js_truthy(&r["valid"]) {
        let email = if js_truthy(&r["email"]) {
            format!(" ({})", js_field(&r, "email"))
        } else {
            String::new()
        };
        println!("{C_GREEN}Valid{C_RESET}{email}");
    } else {
        println!("{C_RED}Not valid{C_RESET}: sign in again in Settings → Accounts");
    }
}

async fn rename(client: &mut CliClient, m: &Matches) {
    let (id, label) = (arg(m, 0), arg(m, 1));
    let rows = list_accounts(client, None).await;
    let a = find_account(rows, id);
    if a.provider != Provider::Claude {
        fail("A Codex account is renamed in Settings → Accounts");
    }
    api(
        client,
        "PATCH",
        &format!("/accounts/{}", encode_uri_component(&a.id_text())),
        Some(json!({ "label": label })),
        DEFAULT_TIMEOUT,
    )
    .await;
    println!("{C_GREEN}Renamed:{C_RESET} {} → {label}", a.id_text());
}

/// The `<n>` of `ppm accounts priority`: a whole number inside the range the server takes.
fn parse_priority(raw: &str) -> Result<i64, String> {
    let (min, max) = (crate::accounts::MIN_PRIORITY, crate::accounts::MAX_PRIORITY);
    raw.parse::<i64>()
        .ok()
        .filter(|n| (min..=max).contains(n))
        .ok_or_else(|| format!("<n> is a whole number from {min} to {max}"))
}

async fn priority(client: &mut CliClient, m: &Matches) {
    let (id, raw) = (arg(m, 0), arg(m, 1));
    let n = parse_priority(raw).unwrap_or_else(|e| fail(&e));
    let rows = list_accounts(client, None).await;
    let a = find_account(rows, id);
    if a.provider != Provider::Claude {
        fail("Priority is a Claude setting; Codex accounts rotate by their own strategy");
    }
    api(
        client,
        "PATCH",
        &format!("/accounts/{}", encode_uri_component(&a.id_text())),
        Some(json!({ "priority": n })),
        DEFAULT_TIMEOUT,
    )
    .await;
    println!("{C_GREEN}Priority:{C_RESET} {} → {n}", a.id_text());
}

async fn enable_disable(client: &mut CliClient, m: &Matches, name: &str, status: &str) {
    let rows = list_accounts(client, None).await;
    let a = find_account(rows, arg(m, 0));
    api(
        client,
        "PATCH",
        &format!("{}/{}", a.provider.base(), encode_uri_component(&a.id_text())),
        Some(json!({ "status": status })),
        ENABLE_TIMEOUT,
    )
    .await;
    let done = if name == "enable" { "Enabled" } else { "Disabled" };
    println!("{C_GREEN}{done}:{C_RESET} {}", a.id_text());
}

async fn remove(client: &mut CliClient, m: &Matches) {
    let rows = list_accounts(client, None).await;
    let a = find_account(rows, arg(m, 0));
    if !m.flag("--yes") {
        // `a.label ?? a.id`
        let name = match &a.label {
            None | Some(Value::Null) => a.id_text(),
            Some(v) => js_value_string(v),
        };
        fail(&format!("This forgets {name} and its sign-in for good; run again with --yes"));
    }
    api(
        client,
        "DELETE",
        &format!("{}/{}", a.provider.base(), encode_uri_component(&a.id_text())),
        None,
        DEFAULT_TIMEOUT,
    )
    .await;
    println!("{C_GREEN}Removed:{C_RESET} {}", a.id_text());
}

async fn account_settings(client: &mut CliClient, m: &Matches) {
    let p = provider_or_claude(m);
    let truthy = |long: &str| m.value(long).filter(|v| !v.is_empty());
    if let Some(strategy) = truthy("--strategy") {
        if !CLAUDE_STRATEGIES.contains(&strategy) {
            fail(&format!("--strategy is one of {}", CLAUDE_STRATEGIES.join(", ")));
        }
    }
    if p == Provider::Codex {
        if truthy("--max-retry").is_some() || truthy("--cooldown").is_some() {
            fail("--max-retry and --cooldown are Claude settings");
        }
        if let Some(strategy) = truthy("--strategy") {
            api(
                client,
                "PUT",
                "/codex-accounts/strategy",
                Some(json!({ "strategy": strategy })),
                DEFAULT_TIMEOUT,
            )
            .await;
        }
        let held = api(client, "GET", "/codex-accounts", None, DEFAULT_TIMEOUT).await;
        return println!("Strategy: {}", js_field(&held, "strategy"));
    }
    let mut body = Map::new();
    if let Some(strategy) = truthy("--strategy") {
        body.insert("strategy".into(), json!(strategy));
    }
    if let Some(raw) = m.value("--max-retry") {
        if raw.is_empty() || !raw.bytes().all(|b| b.is_ascii_digit()) {
            fail("--max-retry takes a whole number");
        }
        body.insert("maxRetry".into(), json_number(raw.parse::<f64>().unwrap_or(f64::INFINITY)));
    }
    if let Some(raw) = m.value("--cooldown") {
        if raw != "on" && raw != "off" {
            fail("--cooldown takes on or off");
        }
        body.insert("cooldownEnabled".into(), json!(raw == "on"));
    }
    let s = if body.is_empty() {
        api(client, "GET", "/accounts/settings", None, DEFAULT_TIMEOUT).await
    } else {
        api(client, "PUT", "/accounts/settings", Some(Value::Object(body)), DEFAULT_TIMEOUT).await
    };
    println!(
        "Strategy:  {}\nMax retry: {}\nCooldown:  {}\nActive:    {}",
        js_field(&s, "strategy"),
        js_field(&s, "maxRetry"),
        if js_truthy(&s["cooldownEnabled"]) { "on" } else { "off" },
        js_field(&s, "activeCount")
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rows() -> Vec<Row> {
        vec![
            claude_row(&json!({"id": "abcd1111", "label": "Work", "email": "w@x.io", "status": "active"})),
            claude_row(&json!({"id": "abcd2222", "label": null, "email": null, "status": "disabled", "hasRefreshToken": false})),
            codex_row(&json!({"id": "cx-1", "label": "Codex", "type": "chatgpt", "planType": "plus"})),
        ]
    }

    #[test]
    fn notes_follow_the_ts_rules() {
        let r = rows();
        assert_eq!(r[0].note, None);
        assert_eq!(r[1].note.as_deref(), Some("temporary (no refresh token)"));
        assert_eq!(r[2].note.as_deref(), Some("ChatGPT plus"));
        let reauth = claude_row(&json!({"id": "a", "reauthRequired": true, "hasRefreshToken": false}));
        assert_eq!(reauth.note.as_deref(), Some("sign in again"));
        let key = codex_row(&json!({"id": "k", "type": "apiKey", "signedOut": false}));
        assert_eq!(key.note.as_deref(), Some("API key"));
        let out = codex_row(&json!({"id": "k", "type": "apiKey", "signedOut": true}));
        assert_eq!(out.note.as_deref(), Some("signed out: sign in again"));
    }

    #[test]
    fn json_leaves_out_what_the_server_did_not_send() {
        let r = claude_row(&json!({"id": "a", "status": "active"}));
        assert_eq!(r.json().to_string(), r#"{"id":"a","provider":"claude","status":"active","note":null}"#);
        let c = codex_row(&json!({"id": "c", "label": "L"}));
        assert_eq!(
            c.json().to_string(),
            r#"{"id":"c","provider":"codex","label":"L","email":null,"status":"active","note":"ChatGPT"}"#
        );
    }

    #[test]
    fn priority_is_a_whole_number_in_the_servers_range() {
        assert_eq!(parse_priority("10"), Ok(10));
        assert_eq!(parse_priority("0"), Ok(0));
        assert_eq!(parse_priority("-5"), Ok(-5));
        for bad in ["", "abc", "1.5", "101", "-101", "1e1", " 3"] {
            assert!(parse_priority(bad).is_err(), "{bad:?}");
        }
    }

    fn argv(a: &[&str]) -> Vec<String> {
        a.iter().map(|s| s.to_string()).collect()
    }

    fn root() -> Cmd {
        Cmd::program("ppm", "x", "9.9.9").sub(family())
    }

    /// `-5` is a value, not an option, once it goes through the parser the real command line uses.
    #[test]
    fn a_negative_priority_reaches_the_command_as_an_operand() {
        match super::super::cmdr::parse(&root(), &argv(&["accounts", "priority", "abcd1111", "-5"])) {
            Ok(m) => {
                assert_eq!(m.path, vec!["accounts", "priority"]);
                assert_eq!((m.arg(0), m.arg(1)), (Some("abcd1111"), Some("-5")));
                assert_eq!(parse_priority(m.arg(1).unwrap()), Ok(-5));
            }
            Err(_) => panic!("`accounts priority abcd1111 -5` was refused by the parser"),
        }
        assert!(super::super::cmdr::parse(&root(), &argv(&["accounts", "priority", "abcd1111"])).is_err(), "<n> is required");
    }

    /// Both CLI references are written by hand now that no generator is left, so each `ppm accounts` command must be in
    /// them with the name, operands and description its `Cmd` has.
    #[test]
    fn every_account_command_is_in_both_cli_references() {
        const ASSISTANT: &str = include_str!("../../assistant/cli-reference.md");
        const SKILL: &str = include_str!("../../../assets/skills/ppm/references/cli-reference.md");
        let help = |args: &[&str]| match super::super::cmdr::parse(&root(), &argv(args)) {
            Err(e) => e.stdout,
            Ok(_) => panic!("{args:?} printed no help"),
        };
        let listing = help(&["accounts", "--help"]);
        let names: Vec<&str> = listing
            .lines()
            .skip_while(|l| *l != "Commands:")
            .skip(1)
            .filter(|l| l.starts_with("  ") && !l.starts_with("   "))
            .filter_map(|l| l.split_whitespace().next())
            .filter(|n| *n != "help")
            .collect();
        assert!(names.contains(&"priority") && names.len() >= 10, "{names:?}");
        for name in names {
            let text = help(&["accounts", name, "--help"]);
            let mut parts = text.split("\n\n");
            let usage = parts.next().unwrap().trim_start_matches("Usage: ppm accounts ").to_owned();
            let desc = parts.next().unwrap().replace('\n', " ");
            let operands = usage.strip_prefix(name).unwrap().replace(" [options]", "");
            assert!(ASSISTANT.contains(&format!("ppm accounts {name}{operands}\n  {desc}\n")), "assistant cli-reference.md lacks `{name}{operands}`: {desc}");
            assert!(SKILL.contains(&format!("### `ppm accounts {name}`\n\n{desc}\n")), "skill cli-reference.md lacks `{name}`: {desc}");
        }
    }

    #[test]
    fn a_priority_shows_in_the_row_json_only_when_it_is_not_the_default() {
        let none = claude_row(&json!({"id": "a", "status": "active", "priority": 0}));
        assert_eq!(none.json().to_string(), r#"{"id":"a","provider":"claude","status":"active","note":null}"#);
        let set = claude_row(&json!({"id": "a", "status": "active", "priority": 10}));
        assert_eq!(set.json()["priority"], 10);
        let edited = claude_row(&json!({"id": "a", "status": "active", "priority": 500}));
        assert_eq!(edited.json()["priority"], 100, "the number the router uses");
        assert_eq!(codex_row(&json!({"id": "c"})).json().get("priority"), None);
    }

    #[test]
    fn find_account_takes_an_exact_id_or_a_unique_prefix_of_four_or_more() {
        assert_eq!(find_account(rows(), "abcd1111").id_text(), "abcd1111");
        assert_eq!(find_account(rows(), "abcd2").id_text(), "abcd2222");
        assert_eq!(find_account(rows(), "cx-1").id_text(), "cx-1");
    }
}
