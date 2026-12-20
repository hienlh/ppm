//! `ppm usage [--hours <n>] [--by project|chat|model|account] [--top <n>] [--json]`: where Claude tokens went, from the
//! running server's `GET /api/usage/breakdown` (the same answer as the `usage_breakdown` tool). The reference has no such
//! command (`docs/deviations.md`).
use super::client::{in_ai_chat, CliClient, CliContext};
use serde_json::Value;
use std::time::Duration;

/// Reading a long chat's transcript can take a few seconds; the server answers from its cache afterwards.
const TIMEOUT: Duration = Duration::from_secs(120);

const HELP: &str = "Usage: ppm usage [options]\n\n\
    Where Claude tokens went over the last hours, counted from this machine's Claude\n\
    transcripts (an estimate; Codex and Antigravity chats are not included)\n\n\
    Options:\n\
    \x20 --hours <n>   How far back, in hours (default 48, at most 168)\n\
    \x20 --by <group>  project (default), chat, model or account\n\
    \x20 --top <n>     How many groups to list (default 10, at most 50)\n\
    \x20 --json        Print the JSON the usage_breakdown tool answers\n\
    \x20 -h, --help    display help for command";

fn fail(msg: &str) -> ! {
    eprintln!("Error: {msg}");
    std::process::exit(1);
}

#[derive(Debug, PartialEq)]
pub(crate) struct Options {
    pub hours: Option<String>,
    pub by: Option<String>,
    pub top: Option<String>,
    pub json: bool,
}

/// `--flag value` or `--flag=value`; anything else is refused by name.
pub(crate) fn parse(args: &[String]) -> Result<Options, String> {
    let mut o = Options { hours: None, by: None, top: None, json: false };
    let mut it = args.iter();
    while let Some(arg) = it.next() {
        let (flag, inline) = match arg.split_once('=') {
            Some((f, v)) if f.starts_with("--") => (f, Some(v.to_owned())),
            _ => (arg.as_str(), None),
        };
        let slot = match flag {
            "--json" if inline.is_none() => {
                o.json = true;
                continue;
            }
            "--hours" => &mut o.hours,
            "--by" => &mut o.by,
            "--top" => &mut o.top,
            other => return Err(format!("unknown option '{other}'")),
        };
        let value = match inline {
            Some(v) => v,
            None => it.next().cloned().ok_or_else(|| format!("option '{flag} <value>' argument missing"))?,
        };
        *slot = Some(value);
    }
    Ok(o)
}

/// `1234567` → `1.2M`, `45200` → `45k`.
fn short(n: u64) -> String {
    match n {
        0..=9_999 => n.to_string(),
        10_000..=999_999 => format!("{}k", n / 1_000),
        1_000_000..=9_999_999 => format!("{:.1}M", n as f64 / 1e6),
        10_000_000..=999_999_999 => format!("{}M", n / 1_000_000),
        _ => format!("{:.1}B", n as f64 / 1e9),
    }
}

fn tokens_line(t: &Value) -> String {
    let n = |k: &str| t[k].as_u64().unwrap_or(0);
    format!("in {} out {} cache-read {} cache-write {}", short(n("input")), short(n("output")), short(n("cache_read")), short(n("cache_write")))
}

/// `HH:MM` on this machine's clock for an RFC 3339 time; `earlier` when the answer has none.
fn local_time(rfc3339: Option<&str>) -> String {
    rfc3339
        .and_then(|s| chrono::DateTime::parse_from_rfc3339(s).ok())
        .map_or_else(|| "an earlier time".to_owned(), |d| d.with_timezone(&chrono::Local).format("%H:%M").to_string())
}

/// The answer as a table for a person.
pub(crate) fn render(v: &Value) -> String {
    let by = v["group_by"].as_str().unwrap_or("project");
    let mut out = format!(
        "Claude token use, last {} h, by {by} (estimate: {} sessions, {} tokens, about ${:.0} at list prices)\n\n",
        v["window"]["hours"].as_u64().unwrap_or(0),
        v["total"]["sessions"].as_u64().unwrap_or(0),
        short(v["total"]["tokens"]["all"].as_u64().unwrap_or(0)),
        v["total"]["cost_usd"].as_f64().unwrap_or(0.0),
    );
    if v["scan"]["stale"] == true {
        out.push_str(&format!("Stale result, measured at {} (a fresh scan is running).\n\n", local_time(v["scan"]["measured_at"].as_str())));
    }
    for g in v["groups"].as_array().into_iter().flatten() {
        out.push_str(&format!(
            "{:>5.1}%  {}  (${:.2})\n",
            g["share_pct"].as_f64().unwrap_or(0.0),
            g["label"].as_str().unwrap_or("?"),
            g["cost_usd"].as_f64().unwrap_or(0.0)
        ));
        let mut detail = tokens_line(&g["tokens"]);
        if let Some(id) = g["session_id"].as_str() {
            detail = format!("{id} · {} · {} · {detail}", g["project"].as_str().unwrap_or("?"), g["account"].as_str().unwrap_or("?"));
        }
        out.push_str(&format!("        {detail}\n"));
    }
    if v["other"].is_object() {
        out.push_str(&format!("{:>5.1}%  (other {} groups)\n", v["other"]["share_pct"].as_f64().unwrap_or(0.0), v["other"]["groups"].as_u64().unwrap_or(0)));
    }
    if v["groups"].as_array().is_none_or(|g| g.is_empty()) {
        out.push_str("No Claude usage found in the window.\n");
    }
    out.push_str("\nCost is the tokens at Anthropic's list prices (`ppm usage --json` has the price table); a subscription is not billed per token.\n");
    out
}

pub(crate) async fn cmd_usage(ctx: CliContext, args: &[String]) {
    if args.iter().any(|a| a == "-h" || a == "--help") {
        println!("{HELP}");
        return;
    }
    // This answer names every project's chats. An AI chat reads the usage_breakdown tool instead, which names only its own project's.
    if in_ai_chat() {
        fail("`ppm usage` lists every project's chats and is for the user at a terminal; an AI chat uses the usage_breakdown tool.");
    }
    let o = parse(args).unwrap_or_else(|e| fail(&e));
    let mut query: Vec<String> = Vec::new();
    for (key, value) in [("hours", &o.hours), ("by", &o.by), ("top", &o.top)] {
        if let Some(v) = value {
            // The server checks the values; only characters that could break the query are refused here.
            if !v.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_') {
                fail(&format!("invalid value for --{key}"));
            }
            query.push(format!("{key}={v}"));
        }
    }
    let path = if query.is_empty() { "/usage/breakdown".to_owned() } else { format!("/usage/breakdown?{}", query.join("&")) };
    let mut client = CliClient::new(ctx);
    let answer = client.request("GET", &path, None, TIMEOUT).await.unwrap_or_else(|e| fail(&e.to_string()));
    if o.json {
        println!("{}", serde_json::to_string_pretty(&answer).unwrap_or_default());
    } else {
        print!("{}", render(&answer));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn args(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn options_take_a_value_after_a_space_or_an_equals_sign() {
        let o = parse(&args(&["--hours", "24", "--by=chat", "--top", "5", "--json"])).unwrap();
        assert_eq!(o, Options { hours: Some("24".into()), by: Some("chat".into()), top: Some("5".into()), json: true });
        assert_eq!(parse(&[]).unwrap(), Options { hours: None, by: None, top: None, json: false });
    }

    #[test]
    fn an_unknown_option_or_a_missing_value_is_refused() {
        assert_eq!(parse(&args(&["--bogus"])).unwrap_err(), "unknown option '--bogus'");
        assert!(parse(&args(&["--hours"])).unwrap_err().contains("argument missing"));
        assert!(parse(&args(&["--json=1"])).is_err());
    }

    #[test]
    fn the_table_shows_share_label_tokens_and_for_a_chat_its_id_project_and_account() {
        let v = json!({
            "group_by": "chat", "window": {"hours": 48}, "total": {"sessions": 2, "cost_usd": 3577.4, "tokens": {"all": 8_054_834_938u64}},
            "groups": [{"share_pct": 15.9, "cost_usd": 12.346, "label": "Status summary", "session_id": "213a63e0", "project": "nxsys", "account": "Alden",
                        "tokens": {"input": 4_000, "output": 1_003_000, "cache_read": 976_700_000u64, "cache_write": 8_710_000}}],
            "other": {"groups": 3, "share_pct": 84.1},
        });
        let text = render(&v);
        assert!(text.contains("last 48 h, by chat") && text.contains("8.1B tokens"), "{text}");
        assert!(text.contains(" 15.9%  Status summary  ($12.35)") && text.contains("about $3577 at list prices"), "{text}");
        assert!(text.contains("213a63e0 · nxsys · Alden · in 4000 out 1.0M cache-read 976M cache-write 8.7M"), "{text}");
        assert!(text.contains(" 84.1%  (other 3 groups)") && text.contains("list prices"), "{text}");
    }

    #[test]
    fn a_stale_result_says_when_it_was_measured_and_a_fresh_one_says_nothing() {
        let at = "2026-12-20T01:07:00Z";
        let local = chrono::DateTime::parse_from_rfc3339(at).unwrap().with_timezone(&chrono::Local).format("%H:%M").to_string();
        let stale = render(&json!({"group_by": "project", "window": {"hours": 1}, "total": {"sessions": 0, "tokens": {"all": 0}}, "groups": [],
                                   "scan": {"stale": true, "measured_at": at}}));
        assert!(stale.contains(&format!("Stale result, measured at {local} (a fresh scan is running).")), "{stale}");
        let fresh = render(&json!({"group_by": "project", "window": {"hours": 1}, "total": {"sessions": 0, "tokens": {"all": 0}}, "groups": [],
                                   "scan": {"stale": false, "measured_at": at}}));
        assert!(!fresh.contains("Stale"), "{fresh}");
        // A stale answer with no usable time still says it is stale.
        assert!(render(&json!({"scan": {"stale": true}})).contains("measured at an earlier time"));
    }

    #[test]
    fn an_empty_answer_says_so() {
        let text = render(&json!({"group_by": "project", "window": {"hours": 1}, "total": {"sessions": 0, "tokens": {"all": 0}}, "groups": []}));
        assert!(text.contains("No Claude usage found"), "{text}");
    }
}
