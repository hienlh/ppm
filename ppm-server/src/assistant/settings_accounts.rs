//! Settings → Accounts for the PPM Assistant, past the Claude rotation strategy already in the catalog: the retry
//! count and cooldown parking, each account's name and on/off switch, Codex's and Antigravity's rotation, and
//! Codex's per-account daily guard. Every write is the pane's own route.
//!
//! Protection: switching an account on or off, changing a rotation and changing an account's priority decide which
//! subscription a chat spends, so they always ask with a card. Switching a daily guard off lets an account be spent past its daily share, so that
//! direction asks too. A name, the retry count and cooldown parking are direct. Signing in, adding, removing,
//! exporting and importing accounts stay refused (`accounts.sign_in`). Which chats run on an account now is a read-only
//! row per account (`…running_chats`), the twin of the chats chip in Settings → Accounts.
//!
//! Usage caps (5-hour, weekly, Claude's Fable weekly, and the two per-day caps) protect an account someone lent:
//! lowering one is direct, raising one asks, since it lets PPM spend more of that account. Antigravity's caps are
//! per model group (Gemini, Claude & GPT). Taking the per-day 5-hour cap off (null) is the highest raise there is.
use super::settings_catalog::{Entry, Spec, WriteCall};
use super::settings_entries::{put, Base};
use rusqlite::Connection;
use serde_json::{json, Value};

const CATEGORY: &str = "accounts";
const CHARGED: &str = "It changes which account a chat spends";
const STRATEGIES: [&str; 3] = ["round-robin", "fill-first", "lowest-usage"];
const STRATEGY_LABELS: &[(&str, &str)] = &[("round-robin", "Take turns"), ("fill-first", "Use one until it is full"), ("lowest-usage", "The least used")];

fn patch(path: String, body: Value) -> WriteCall {
    WriteCall { method: "PATCH", path, body }
}
/// A cap goes up: more of a lent account may be spent.
fn raised(before: &Value, after: &Value) -> bool {
    after.as_i64().unwrap_or(100) > before.as_i64().unwrap_or(100)
}
/// The Codex reserve goes down: more of the week may go to ordinary work.
fn lowered(before: &Value, after: &Value) -> bool {
    let off = i64::from(crate::accounts::codex_reserve::DEFAULT_PERCENT);
    after.as_i64().unwrap_or(off) < before.as_i64().unwrap_or(off)
}
/// The per-day 5-hour cap: null is off, and off lets the most be spent.
fn raised_daily_5h(before: &Value, after: &Value) -> bool {
    let eff = |v: &Value| v.as_i64().unwrap_or(i64::MAX);
    eff(after) > eff(before)
}
fn cap_spec(window: &str) -> Spec {
    if window == "daily5h" {
        Spec::OptionalInt { min: 1, max: 1000, unit: Some("% of a 5-hour window, added up since midnight"), unset: "No cap" }
    } else {
        Spec::Int { min: 1, max: 100, unit: Some("%") }
    }
}
/// A window's cap as the entry reads it.
fn cap_value(caps: &crate::accounts::usage_caps::Caps, window: &str) -> Value {
    match window {
        "session" => json!(caps.session),
        "weekly" => json!(caps.weekly),
        "dailyWeek" => json!(caps.daily_week),
        "daily5h" => json!(caps.daily_5h),
        _ => json!(caps.fable),
    }
}
/// The entry's `when` for a window: raising a cap asks.
fn raised_for(window: &'static str) -> impl Fn(&Value, &Value) -> bool + Send + Sync + 'static {
    move |before, after| if window == "daily5h" { raised_daily_5h(before, after) } else { raised(before, after) }
}
/// One cap entry: `window` is `session`, `weekly`, `fable`, `dailyWeek` or `daily5h`; `route` the account's PATCH path.
fn cap_entry(provider: &'static str, id: &str, name: &str, window: &'static str, title: &str, route: String) -> Entry {
    let (read_id, record_provider) = (id.to_owned(), provider);
    Base::direct(format!("accounts.{provider}.{id}.cap_{window}"), CATEGORY, format!("Accounts → {} → {name} → {title} cap", if provider == "codex" { "Codex" } else { "Claude" }), cap_spec(window)) // provider-lint: allow(accounts are Claude/Codex only, no agy/cursor accounts)
        .with(
            move |db| {
                let record = crate::accounts::store::account(db, record_provider, &read_id).ok().flatten().unwrap_or(Value::Null);
                cap_value(&crate::accounts::usage_caps::Caps::of(&record), window)
            },
            move |_, v| {
                let mut caps = serde_json::Map::new();
                caps.insert(window.to_owned(), v.clone());
                patch(route.clone(), json!({"usageCaps": Value::Object(caps)}))
            },
        )
        .when(raised_for(window), "when it raises the cap")
        .reason("It lets PPM spend more of this account")
        .noted("A cap the account's last usage reading has no figure for is not checked; the account's Usage reading says so.")
}
/// One Antigravity cap: a model group's window on an account, the machine's own sign-in (`default`) included.
fn agy_cap_entry(id: &str, name: &str, group: &'static str, window: &'static str, title: &str) -> Entry {
    let (read_id, route) = (id.to_owned(), format!("/api/antigravity-accounts/{id}"));
    let label = format!("Accounts → Antigravity → {name} → {} → {title} cap", crate::accounts::usage_caps::agy_group_label(group));
    Base::direct(format!("accounts.antigravity.{id}.{group}.cap_{window}"), CATEGORY, label, cap_spec(window))
        .with(
            move |db| {
                let record = crate::antigravity::get_account(db, &read_id).ok().flatten().unwrap_or(Value::Null);
                cap_value(&crate::accounts::usage_caps::agy_caps(&record, group), window)
            },
            move |_, v| {
                let (mut caps, mut groups) = (serde_json::Map::new(), serde_json::Map::new());
                caps.insert(window.to_owned(), v.clone());
                groups.insert(group.to_owned(), Value::Object(caps));
                patch(route.clone(), json!({"usageCaps": {"groups": Value::Object(groups)}}))
            },
        )
        .when(raised_for(window), "when it raises the cap")
        .reason("It lets PPM spend more of this account")
        .noted("A cap with no usage figure for that model group to check it against is not checked; the account card says so.")
}
/// Whether the account's last reading names this window: a Fable cap only for an account that reports Fable, a Codex
/// 5-hour cap unless the account is known to have only a weekly window.
fn claude_has_fable(db: &Connection, id: &str) -> bool {
    crate::accounts::claude_usage_latest(db, id).ok().is_some_and(|u| {
        u["weeklyScoped"].as_array().is_some_and(|b| b.iter().any(|b| b["label"].as_str().is_some_and(|l| l.eq_ignore_ascii_case("fable"))))
    })
}
fn codex_has_session(db: &Connection, id: &str) -> bool {
    match crate::accounts::usage_caps::codex_samples(db, id).ok().and_then(|s| s.into_iter().next()) {
        Some(s) => s.session.is_some() || s.weekly.is_none(),
        None => true,
    }
}
/// A read-only row: what the account card says about this account's usage reading and the caps it cannot check.
/// PPM reads usage from the provider itself, so there is nothing to set.
fn usage_status_entry(provider: &'static str, id: &str, name: &str, read: fn(&Connection, &str) -> String) -> Entry {
    let read_id = id.to_owned();
    let route = format!("/api/{}/{id}", if provider == "codex" { "codex-accounts" } else { "accounts" }); // provider-lint: allow(accounts are Claude/Codex only, no agy/cursor accounts)
    Base::direct(format!("accounts.{provider}.{id}.usage_status"), CATEGORY, format!("Accounts → {} → {name} → Usage reading", if provider == "codex" { "Codex" } else { "Claude" }), Spec::Text { max_length: 2000, multiline: true }) // provider-lint: allow(accounts are Claude/Codex only, no agy/cursor accounts)
        .with(move |db| json!(read(db, &read_id)), move |_, _| patch(route.clone(), json!({})))
        .never(|_| Some("Read only: PPM reads an account's usage from the provider itself."))
}
/// A read-only row: the chats running on this account now, as the "3 chats" chip in Settings → Accounts counts them.
fn running_chats_entry(provider: &'static str, id: &str, name: &str) -> Entry {
    let read_id = id.to_owned();
    let pane = match provider { "codex" => "Codex", "antigravity" => "Antigravity", _ => "Claude" }; // provider-lint: allow(the three account panes of Settings → Accounts)
    Base::direct(format!("accounts.{provider}.{id}.running_chats"), CATEGORY, format!("Accounts → {pane} → {name} → Chats running on it now"), Spec::Text { max_length: 4000, multiline: true })
        // Never called: `never` refuses every value first.
        .with(
            move |db| {
                let home = super::settings_voice_gpu::home_of(db);
                json!(crate::accounts::running_chats::running_on_text(db, provider, &read_id, |s| home.as_deref().is_some_and(|h| crate::session_trace::is_turn_running(h, s))))
            },
            |_, _| patch(String::new(), Value::Null),
        )
        .never(|_| Some("Read only: a chat runs on the account PPM picked for it; switch a chat's account from the chat itself."))
}
/// The cap lines of `capState.unchecked`, one per window PPM cannot check.
fn unchecked_lines(state: &Value) -> Vec<String> {
    state["unchecked"].as_array().into_iter().flatten().filter_map(|u| u["message"].as_str().map(str::to_owned)).collect()
}
fn percent(bucket: &Value) -> Option<String> {
    bucket["utilization"].as_f64().map(|u| format!("{}%", (u * 100.0).round()))
}
/// Claude: when usage was last read and from where, why the last read failed, and the caps it cannot check.
pub(crate) fn claude_usage_status(db: &Connection, id: &str) -> String {
    let usage = crate::accounts::claude_usage_latest(db, id).unwrap_or_default();
    let mut lines = Vec::new();
    match usage["lastFetchedAt"].as_str() {
        None => lines.push("Usage unknown - fallback under lowest-usage rotation.".to_owned()),
        Some(at) => {
            let windows: Vec<String> = [("5-hour", &usage["session"]), ("weekly", &usage["weekly"])]
                .into_iter()
                .filter_map(|(label, b)| percent(b).map(|p| format!("{label} {p}")))
                .collect();
            lines.push(format!("Last read {at}: {}.", if windows.is_empty() { "no figures".to_owned() } else { windows.join(", ") }));
            if usage["source"] == crate::accounts::claude_usage::SOURCE_RATE_LIMIT_HEADERS {
                lines.push(HEADERS_NOTE.to_owned());
            }
        }
    }
    if let Some(e) = crate::accounts::claude_usage::read_error(id) {
        lines.push(format!("The last read failed ({}): {}", e["at"].as_str().unwrap_or("?"), e["message"].as_str().unwrap_or("unknown error")));
    }
    let record = crate::accounts::store::account(db, "claude", id).ok().flatten().unwrap_or(Value::Null);
    if let Some(left) = crate::accounts::claude_usage::cooling_down(id) {
        lines.push(format!("Usage refresh rate-limited; retry in {} seconds.",left.as_secs().max(1)));
    }
    for other in crate::accounts::store::all(db,"claude").unwrap_or_default() {
        if other["id"] != id && crate::accounts::claude_usage::same_identity(&record,&other) {
            lines.push(format!("Same Claude account as {} ({}).",other["label"].as_str().unwrap_or("unnamed"),other["id"].as_str().unwrap_or("")));
        }
    }
    lines.extend(unchecked_lines(&crate::accounts::usage_caps::state_for(db, "claude", &record, chrono::Utc::now().timestamp_millis())));
    lines.join("\n")
}
/// Codex: the caps it cannot check. (The Daily guard paces every account with a weekly window, a 5-hour window beside
/// it or not (ppm/232), so a switched-on guard is never inert.)
fn codex_usage_status(db: &Connection, id: &str) -> String {
    let record = crate::accounts::store::account(db, "codex", id).ok().flatten().unwrap_or(Value::Null);
    let lines = unchecked_lines(&crate::accounts::usage_caps::state_for(db, "codex", &record, chrono::Utc::now().timestamp_millis()));
    if lines.is_empty() { "Every usage cap set is checked against the last reading.".into() } else { lines.join("\n") }
}
/// What the card says under the bars of an account read from a message's headers.
pub(crate) const HEADERS_NOTE: &str = "Read from a message's rate-limit headers: this account's token (a 1-year `claude setup-token` token) may not read Anthropic's usage endpoint, so only the 5-hour and weekly windows are known — no Fable or per-model limit, no free limit resets. Each read sends a one-token Haiku message, which spends a little of the account.";

fn status_body(v: &Value) -> Value {
    json!({"status": if v == &json!(true) { "active" } else { "disabled" }})
}
fn strategy() -> Spec {
    Spec::Enum { values: STRATEGIES.map(String::from).to_vec(), labels: STRATEGY_LABELS }
}
fn stored(db: &Connection, key: &str) -> Option<Value> {
    crate::basic::settings_store::get(db, key).ok().flatten()
}
fn ai_pointer(db: &Connection, pointer: &str) -> Value {
    stored(db, "ai").and_then(|ai| ai.pointer(pointer).cloned()).filter(|v| v.as_str().is_some_and(|s| STRATEGIES.contains(&s))).unwrap_or(json!("round-robin"))
}

pub(crate) fn account_rows(db: &Connection) -> Vec<Entry> {
    let mut out = vec![
        Base::direct("accounts.max_retry", CATEGORY, "Accounts → Claude → Max retries on another account after a provider failure (0 = all eligible accounts; pre-request caps do not count)", Spec::Int { min: 0, max: 20, unit: Some("retries") })
            .with(|db| crate::accounts::normalize_max_retry(stored(db, "account_max_retry")), |_, v| put("/api/accounts/settings", json!({"maxRetry": v}))),
        Base::direct("accounts.cooldown_enabled", CATEGORY, "Accounts → Claude → Park an account that hit its limit until it resets", Spec::Boolean)
            .with(|db| json!(stored(db, "account_cooldown_enabled") == Some(json!(true))), |_, v| put("/api/accounts/settings", json!({"cooldownEnabled": v}))),
        Base::card("accounts.codex.strategy", CATEGORY, "Accounts → Codex → Which account a chat uses", strategy())
            .with(|db| ai_pointer(db, "/providers/codex/account_strategy"), |_, v| put("/api/codex-accounts/strategy", json!({"strategy": v})))
            .reason(CHARGED),
        Base::card("accounts.antigravity.strategy", CATEGORY, "Accounts → Antigravity → Which account a chat uses", strategy())
            .with(|db| ai_pointer(db, "/providers/antigravity/account_strategy"), |_, v| put("/api/antigravity-accounts/strategy", json!({"strategy": v})))
            .reason(CHARGED),
    ];
    out.extend(super::settings_codex_credits::rows(db));
    for a in crate::accounts::store::all(db, "claude").unwrap_or_default() {
        let Some(id) = a["id"].as_str().map(str::to_owned) else { continue };
        let name = a["label"].as_str().filter(|l| !l.trim().is_empty()).map(str::to_owned).unwrap_or_else(|| id.chars().take(8).collect());
        let (r1, w1, r2, w2) = (id.clone(), id.clone(), id.clone(), id.clone());
        out.push(
            Base::direct(format!("accounts.claude.{id}.label"), CATEGORY, format!("Accounts → Claude → {name} → Name"), Spec::Text { max_length: 100, multiline: false })
                .with(move |db| claude_field(db, &r1, "label"), move |_, v| patch(format!("/api/accounts/{w1}"), json!({"label": v}))),
        );
        let (r5, w5) = (id.clone(), id.clone());
        out.push(
            Base::card(
                format!("accounts.claude.{id}.priority"),
                CATEGORY,
                format!("Accounts → Claude → {name} → Priority"),
                Spec::Int { min: crate::accounts::MIN_PRIORITY, max: crate::accounts::MAX_PRIORITY, unit: None },
            )
            .with(move |db| json!(crate::accounts::priority_of(&claude_field_record(db, &r5))), move |_, v| patch(format!("/api/accounts/{w5}"), json!({"priority": v})))
            .reason("It changes which account is charged")
            .noted("The account with the highest priority that still has room is used first; when it is full, chats move on to the next priority by themselves. Accounts with the same priority follow the rotation strategy. 0 is the default. It decides which subscription pays first, but each account's On switch and usage caps still apply."),
        );
        out.push(
            Base::card(format!("accounts.claude.{id}.enabled"), CATEGORY, format!("Accounts → Claude → {name} → On"), Spec::Boolean)
                .with(move |db| json!(claude_field(db, &r2, "status") != "disabled"), move |_, v| patch(format!("/api/accounts/{w2}"), status_body(v)))
                .reason(CHARGED),
        );
        let (r3, w3) = (id.clone(), id.clone());
        out.push(
            Base::direct(format!("accounts.claude.{id}.daily_guard"), CATEGORY, format!("Accounts → Claude → {name} → Daily guard"), Spec::Boolean)
                .with(
                    move |db| json!(crate::accounts::store::account(db, "claude", &r3).ok().flatten().is_some_and(|a| crate::accounts::daily_guard::enabled("claude", &a))),
                    move |_, v| patch(format!("/api/accounts/{w3}"), json!({"dailyGuardEnabled": v})),
                )
                .when(|_, after| after == &json!(false), "when it switches the guard off")
                .reason("It lets the account be spent past its daily share"),
        );
        out.push(cap_entry("claude", &id, &name, "session", "5-hour", format!("/api/accounts/{id}")));
        out.push(cap_entry("claude", &id, &name, "weekly", "Weekly", format!("/api/accounts/{id}")));
        out.push(cap_entry("claude", &id, &name, "dailyWeek", "Weekly per day", format!("/api/accounts/{id}")));
        out.push(cap_entry("claude", &id, &name, "daily5h", "5-hour per day", format!("/api/accounts/{id}")));
        // A Fable cap set before the account's reading lost its Fable figure (a 1-year token's has none) stays
        // readable and removable, as on the card.
        if claude_has_fable(db, &id) || crate::accounts::usage_caps::Caps::of(&a).fable < 100 {
            out.push(cap_entry("claude", &id, &name, "fable", "Fable weekly", format!("/api/accounts/{id}")));
        }
        out.push(usage_status_entry("claude", &id, &name, claude_usage_status));
        out.push(running_chats_entry("claude", &id, &name));
    }
    for a in crate::accounts::store::all(db, "codex").unwrap_or_default() {
        let Some(id) = a["id"].as_str().map(str::to_owned) else { continue };
        let name = a["label"].as_str().filter(|l| !l.trim().is_empty()).map(str::to_owned).unwrap_or_else(|| id.chars().take(8).collect());
        let (r1, w1, r2, w2) = (id.clone(), id.clone(), id.clone(), id.clone());
        out.push(
            Base::card(format!("accounts.codex.{id}.enabled"), CATEGORY, format!("Accounts → Codex → {name} → On"), Spec::Boolean)
                .with(move |db| json!(codex_field(db, &r1, "status") != "disabled"), move |_, v| patch(format!("/api/codex-accounts/{w1}"), status_body(v)))
                .reason(CHARGED),
        );
        out.push(
            Base::direct(format!("accounts.codex.{id}.daily_guard"), CATEGORY, format!("Accounts → Codex → {name} → Daily guard"), Spec::Boolean)
                .with(move |db| json!(codex_field(db, &r2, "dailyGuardEnabled") != false), move |_, v| patch(format!("/api/codex-accounts/{w2}"), json!({"dailyGuardEnabled": v})))
                .when(|_, after| after == &json!(false), "when it switches the guard off")
                .reason("It lets the account be spent past its daily share"),
        );
        let (r4, w4) = (id.clone(), id.clone());
        out.push(
            Base::direct(format!("accounts.codex.{id}.reserve_percent"), CATEGORY, format!("Accounts → Codex → {name} → Reserve for images, video and scripts"), Spec::Int { min: 0, max: 100, unit: Some("%") })
                .with(
                    move |db| {
                        let record = crate::accounts::store::account(db, "codex", &r4).ok().flatten().unwrap_or(Value::Null);
                        json!(crate::accounts::codex_reserve::percent_of(&record))
                    },
                    move |_, v| patch(format!("/api/codex-accounts/{w4}"), json!({"codexReserve": {"percent": v}})),
                )
                .when(lowered, "when it lowers the reserve")
                .reason("It lets code, tests and review spend more of the Codex week")
                .noted("The share of the weekly window kept for work only Codex can do (images, video, screenplay and video scripts). Ordinary work stops at 100 minus this. 0, the default, means no reserve: nothing is held back or moved."),
        );
        if codex_has_session(db, &id) {
            out.push(cap_entry("codex", &id, &name, "session", "5-hour", format!("/api/codex-accounts/{id}")));
        }
        out.push(cap_entry("codex", &id, &name, "weekly", "Weekly", format!("/api/codex-accounts/{id}")));
        out.push(cap_entry("codex", &id, &name, "dailyWeek", "Weekly per day", format!("/api/codex-accounts/{id}")));
        out.push(cap_entry("codex", &id, &name, "daily5h", "5-hour per day", format!("/api/codex-accounts/{id}")));
        out.push(usage_status_entry("codex", &id, &name, codex_usage_status));
        out.push(running_chats_entry("codex", &id, &name));
    }
    for (id, name) in antigravity_accounts(db) {
        let (r, w) = (id.clone(), id.clone());
        out.push(
            Base::card(format!("accounts.antigravity.{id}.enabled"), CATEGORY, format!("Accounts → Antigravity → {name} → On"), Spec::Boolean)
                .with(
                    move |db| json!(db.query_row("SELECT status FROM antigravity_accounts WHERE id=?1", [&r], |row| row.get::<_, String>(0)).map(|s| s != "disabled").unwrap_or(false)),
                    move |_, v| patch(format!("/api/antigravity-accounts/{w}"), status_body(v)),
                )
                .reason(CHARGED),
        );
        let (r4, w4) = (id.clone(), id.clone());
        out.push(
            Base::direct(format!("accounts.antigravity.{id}.daily_guard"), CATEGORY, format!("Accounts → Antigravity → {name} → Daily guard"), Spec::Boolean)
                .with(
                    move |db| json!(crate::antigravity::get_account(db, &r4).ok().flatten().is_some_and(|a| crate::accounts::daily_guard::enabled("antigravity", &a))),
                    move |_, v| patch(format!("/api/antigravity-accounts/{w4}"), json!({"dailyGuardEnabled": v})),
                )
                .when(|_, after| after == &json!(false), "when it switches the guard off")
                .reason("It lets the account be spent past its daily share"),
        );
        for group in [crate::accounts::usage_caps::AGY_GEMINI, crate::accounts::usage_caps::AGY_CLAUDE_GPT] {
            for (window, title) in [("session", "5-hour"), ("weekly", "Weekly"), ("dailyWeek", "Weekly per day"), ("daily5h", "5-hour per day")] {
                out.push(agy_cap_entry(&id, &name, group, window, title));
            }
        }
        out.push(running_chats_entry("antigravity", &id, &name));
    }
    out
}

fn claude_field_record(db: &Connection, id: &str) -> Value {
    crate::accounts::store::account(db, "claude", id).ok().flatten().unwrap_or(Value::Null)
}
fn claude_field(db: &Connection, id: &str, field: &str) -> Value {
    crate::accounts::store::account(db, "claude", id).ok().flatten().map(|a| a[field].clone()).unwrap_or(Value::Null)
}
fn codex_field(db: &Connection, id: &str, field: &str) -> Value {
    crate::accounts::store::account(db, "codex", id).ok().flatten().map(|a| a[field].clone()).unwrap_or(Value::Null)
}
fn antigravity_accounts(db: &Connection) -> Vec<(String, String)> {
    db.prepare("SELECT id, coalesce(label, substr(id,1,8)) FROM antigravity_accounts ORDER BY added_at")
        .and_then(|mut st| st.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?.collect())
        .unwrap_or_default()
}

/// An account's switch, name or daily guard (`PATCH /api/{accounts,codex-accounts,antigravity-accounts}/:id`): never
/// adding, removing, exporting or signing in, which are other routes (some of them one-segment paths PATCH also answers).
pub(crate) fn route_allowed(method: &str, path: &str) -> bool {
    const RESERVED: [&str; 12] = ["active", "settings", "pick", "test-raw-token", "export", "import", "test-export", "usage", "strategy", "api-key", "login", "running-chats"];
    method == "PATCH"
        && ["/api/accounts/", "/api/codex-accounts/", "/api/antigravity-accounts/"]
            .iter()
            .find_map(|prefix| path.strip_prefix(prefix))
            .is_some_and(|id| account_id(id) && !RESERVED.contains(&id))
}

/// An account id a rotation route may be called with: what the stores hand out (uuids, `default`), never a path.
pub(crate) fn account_id(id: &str) -> bool {
    (1..=64).contains(&id.len()) && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::assistant::settings_catalog::{change_tier, Lookup, Tier};
    use crate::assistant::settings_entries::lookup;

    fn scratch() -> Connection {
        let db = Connection::open_in_memory().unwrap();
        db.execute_batch(
            "CREATE TABLE settings(key TEXT PRIMARY KEY, value TEXT NOT NULL);
             CREATE TABLE managed_accounts(provider TEXT NOT NULL, id TEXT NOT NULL, metadata TEXT NOT NULL, credentials TEXT NOT NULL, PRIMARY KEY(provider,id));
             CREATE TABLE antigravity_accounts(id TEXT PRIMARY KEY, label TEXT, email TEXT, plan_type TEXT, home TEXT NOT NULL, status TEXT NOT NULL DEFAULT 'active', added_at TEXT NOT NULL DEFAULT (datetime('now')), usage_caps TEXT);
             INSERT INTO managed_accounts VALUES('claude','c-1','{\"id\":\"c-1\",\"label\":\"Work\",\"status\":\"disabled\"}','x');
             INSERT INTO managed_accounts VALUES('codex','x-1','{\"id\":\"x-1\",\"label\":\"Plus\",\"status\":\"active\",\"dailyGuardEnabled\":true}','x');
             INSERT INTO antigravity_accounts(id,label,home) VALUES('default','Google','/h');
             INSERT INTO antigravity_accounts(id,label,home,usage_caps) VALUES('g-1','Lan','/h1','{\"groups\":{\"claudeGpt\":{\"weekly\":70,\"daily5h\":150}}}');",
        )
        .unwrap();
        db
    }
    fn entry(db: &Connection, key: &str) -> Box<Entry> {
        match lookup(db, key) {
            Lookup::Setting(e) => e,
            _ => panic!("{key} is not a setting"),
        }
    }

    #[test]
    fn each_account_reads_its_state_and_writes_its_own_route() {
        let db = scratch();
        let on = entry(&db, "accounts.claude.c-1.enabled");
        assert_eq!(on.label, "Accounts → Claude → Work → On");
        assert_eq!((on.read)(&db), json!(false));
        assert_eq!((on.write)(&db, &json!(true)), WriteCall { method: "PATCH", path: "/api/accounts/c-1".into(), body: json!({"status":"active"}) });
        assert_eq!((entry(&db, "accounts.claude.c-1.label").write)(&db, &json!("Home")).body, json!({"label":"Home"}));
        assert_eq!((entry(&db, "accounts.codex.x-1.daily_guard").read)(&db), json!(true));
        assert_eq!((entry(&db, "accounts.antigravity.default.enabled").read)(&db), json!(true));
        assert_eq!((entry(&db, "accounts.codex.strategy").read)(&db), json!("round-robin"));
        assert_eq!((entry(&db, "accounts.max_retry").write)(&db, &json!(3)).body, json!({"maxRetry":3}));
        assert!(matches!(lookup(&db, "accounts.claude.c-2.enabled"), Lookup::Unknown));
    }

    /// The chip in Settings → Accounts has its twin for the Assistant: read freely on every provider, never written.
    #[test]
    fn each_account_says_which_chats_run_on_it_and_it_cannot_be_set() {
        let db = scratch();
        for key in ["accounts.claude.c-1.running_chats", "accounts.codex.x-1.running_chats", "accounts.antigravity.g-1.running_chats"] {
            let e = entry(&db, key);
            assert_eq!((e.read)(&db), json!("No chat is running on this account now."), "{key}");
            assert!((e.never.unwrap())(&json!("anything")).is_some(), "{key} is read only");
        }
        assert_eq!(entry(&db, "accounts.antigravity.g-1.running_chats").label, "Accounts → Antigravity → Lan → Chats running on it now");
        assert!(!route_allowed("PATCH", "/api/accounts/running-chats"), "the route is not an account id");
    }

    /// A new field on an account's PATCH route is a new setting: the Assistant must be able to read and set it too.
    /// Adding one to a `PATCH_FIELDS` list without a row here fails, naming the field and where to add the row.
    #[test]
    fn every_accounts_patch_field_has_a_catalog_row() {
        fn key(provider: &str, id: &str, field: &str) -> Option<String> {
            let suffix = match (provider, field) {
                (_, "status") => "enabled",
                (_, "dailyGuardEnabled") => "daily_guard",
                ("claude", "label") => "label",
                ("claude", "priority") => "priority",
                ("claude" | "codex", "usageCaps") => "cap_weekly",
                ("antigravity", "usageCaps") => "gemini.cap_weekly",
                ("codex", "codexReserve") => "reserve_percent",
                ("codex", "clearCreditHold") => "credit_hold",
                _ => return None,
            };
            Some(format!("accounts.{provider}.{id}.{suffix}"))
        }
        let db = scratch();
        let lists: [(&str, &str, &[&str]); 3] = [
            ("claude", "c-1", crate::accounts::CLAUDE_PATCH_FIELDS.as_slice()),
            ("codex", "x-1", crate::accounts::codex_accounts::PATCH_FIELDS.as_slice()),
            ("antigravity", "g-1", crate::antigravity::PATCH_FIELDS.as_slice()),
        ];
        for (provider, id, fields) in lists {
            for field in fields {
                let k = key(provider, id, field).unwrap_or_else(|| {
                    panic!("{provider} accounts' PATCH field `{field}` has no Assistant row: add one in assistant/settings_accounts.rs (account_rows) and map it in this test")
                });
                assert!(!matches!(lookup(&db, &k), Lookup::Unknown), "{k} (for {provider} PATCH field `{field}`) is not in the catalog");
            }
        }
    }

    /// Which account is tried first decides which subscription pays for every new chat, so changing it asks with a
    /// card, for the same reason as the rotation strategy; reading it is free.
    #[test]
    fn an_account_s_priority_reads_zero_by_default_and_changing_it_asks() {
        let db = scratch();
        let priority = entry(&db, "accounts.claude.c-1.priority");
        assert_eq!(priority.label, "Accounts → Claude → Work → Priority");
        assert_eq!((priority.read)(&db), json!(0), "an account nobody ranked");
        assert_eq!((priority.write)(&db, &json!(10)), WriteCall { method: "PATCH", path: "/api/accounts/c-1".into(), body: json!({"priority":10}) });
        assert_eq!(change_tier(&priority, &json!(0), &json!(10)), Tier::Card);
        assert_eq!(change_tier(&priority, &json!(10), &json!(0)), Tier::Card, "either direction asks");
        assert_eq!(priority.card_reason, Some("It changes which account is charged"));
        assert_eq!(priority.card_reason, entry(&db, "accounts.strategy").card_reason, "the strategy's own reason");
        assert!(priority.note.is_some());
        db.execute("UPDATE managed_accounts SET metadata='{\"id\":\"c-1\",\"label\":\"Work\",\"status\":\"active\",\"priority\":7}' WHERE id='c-1'", []).unwrap();
        assert_eq!((entry(&db, "accounts.claude.c-1.priority").read)(&db), json!(7));
        db.execute("UPDATE managed_accounts SET metadata='{\"id\":\"c-1\",\"label\":\"Work\",\"status\":\"active\",\"priority\":500}' WHERE id='c-1'", []).unwrap();
        assert_eq!((entry(&db, "accounts.claude.c-1.priority").read)(&db), json!(100), "a value out of range reads as the router uses it");
        assert!(matches!(lookup(&db, "accounts.codex.x-1.priority"), Lookup::Unknown), "Codex accounts have no priority");
    }

    #[test]
    fn a_usage_cap_is_lowered_directly_and_raising_one_asks() {
        let db = scratch();
        db.execute_batch(
            "CREATE TABLE managed_usage(id INTEGER PRIMARY KEY, account_id TEXT NOT NULL, recorded_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP, usage TEXT NOT NULL);
             UPDATE managed_accounts SET metadata='{\"id\":\"c-1\",\"label\":\"Work\",\"status\":\"active\",\"usageCaps\":{\"weekly\":95}}' WHERE id='c-1';",
        )
        .unwrap();
        let weekly = entry(&db, "accounts.claude.c-1.cap_weekly");
        assert_eq!(weekly.label, "Accounts → Claude → Work → Weekly cap");
        assert_eq!((weekly.read)(&db), json!(95));
        assert_eq!((entry(&db, "accounts.claude.c-1.cap_session").read)(&db), json!(100));
        assert_eq!((weekly.write)(&db, &json!(90)), WriteCall { method: "PATCH", path: "/api/accounts/c-1".into(), body: json!({"usageCaps":{"weekly":90}}) });
        assert_eq!(change_tier(&weekly, &json!(95), &json!(90)), Tier::Direct);
        assert_eq!(change_tier(&weekly, &json!(95), &json!(100)), Tier::Card);
        assert!(matches!(lookup(&db, "accounts.claude.c-1.cap_fable"), Lookup::Unknown), "no Fable bucket read yet");
        db.execute("INSERT INTO managed_usage(account_id,usage) VALUES('c-1','{\"weeklyScoped\":[{\"label\":\"Fable\",\"utilization\":0.2}]}')", []).unwrap();
        assert_eq!((entry(&db, "accounts.claude.c-1.cap_fable").read)(&db), json!(100));
        let codex = entry(&db, "accounts.codex.x-1.cap_session");
        assert_eq!((codex.write)(&db, &json!(80)).path, "/api/codex-accounts/x-1");
        assert_eq!(change_tier(&codex, &json!(80), &json!(85)), Tier::Card);
        assert!(matches!(lookup(&db, "accounts.codex.x-1.cap_fable"), Lookup::Unknown));
    }

    #[test]
    fn the_daily_caps_and_an_antigravity_account_s_group_caps_are_settings_too() {
        let db = scratch();
        db.execute("UPDATE managed_accounts SET metadata='{\"id\":\"c-1\",\"label\":\"Work\",\"status\":\"active\",\"usageCaps\":{\"dailyWeek\":20,\"daily5h\":150}}' WHERE id='c-1'", []).unwrap();
        let week = entry(&db, "accounts.claude.c-1.cap_dailyWeek");
        assert_eq!(week.label, "Accounts → Claude → Work → Weekly per day cap");
        assert_eq!((week.read)(&db), json!(20));
        assert_eq!((week.write)(&db, &json!(10)).body, json!({"usageCaps":{"dailyWeek":10}}));
        assert_eq!(change_tier(&week, &json!(20), &json!(10)), Tier::Direct);
        assert_eq!(change_tier(&week, &json!(20), &json!(100)), Tier::Card);
        let five = entry(&db, "accounts.claude.c-1.cap_daily5h");
        assert_eq!((five.read)(&db), json!(150));
        assert_eq!((five.write)(&db, &Value::Null).body, json!({"usageCaps":{"daily5h":null}}));
        assert_eq!(change_tier(&five, &json!(150), &json!(100)), Tier::Direct);
        assert_eq!(change_tier(&five, &json!(150), &json!(300)), Tier::Card);
        assert_eq!(change_tier(&five, &json!(150), &Value::Null), Tier::Card, "no cap is the highest");
        assert_eq!(change_tier(&five, &Value::Null, &json!(400)), Tier::Direct, "from no cap any cap is lower");
        assert_eq!((entry(&db, "accounts.codex.x-1.cap_daily5h").read)(&db), Value::Null);

        let gpt = entry(&db, "accounts.antigravity.g-1.claudeGpt.cap_weekly");
        assert_eq!(gpt.label, "Accounts → Antigravity → Lan → Claude and GPT models → Weekly cap");
        assert_eq!((gpt.read)(&db), json!(70));
        assert_eq!((entry(&db, "accounts.antigravity.g-1.gemini.cap_weekly").read)(&db), json!(100));
        assert_eq!((entry(&db, "accounts.antigravity.g-1.claudeGpt.cap_daily5h").read)(&db), json!(150));
        let w = (gpt.write)(&db, &json!(60));
        assert_eq!((w.method, w.path.as_str()), ("PATCH", "/api/antigravity-accounts/g-1"));
        assert_eq!(w.body, json!({"usageCaps":{"groups":{"claudeGpt":{"weekly":60}}}}));
        assert_eq!(change_tier(&gpt, &json!(70), &json!(80)), Tier::Card);
        let own = entry(&db, "accounts.antigravity.default.gemini.cap_weekly");
        assert_eq!(own.label, "Accounts → Antigravity → Google → Gemini models → Weekly cap");
        assert_eq!((own.read)(&db), json!(100));
        assert_eq!((own.write)(&db, &json!(80)).path, "/api/antigravity-accounts/default");
        assert_eq!(change_tier(&own, &json!(80), &json!(90)), Tier::Card, "raising the machine's own cap asks too");
    }

    /// What the card says about an account's usage reading is the Assistant's to read too, and nothing it can set.
    #[test]
    fn each_account_s_usage_reading_is_read_only_and_says_how_it_was_read() {
        let db = scratch();
        let none = entry(&db, "accounts.claude.c-1.usage_status");
        assert_eq!(none.label, "Accounts → Claude → Work → Usage reading");
        assert_eq!((none.read)(&db), json!("Usage unknown - fallback under lowest-usage rotation."));
        db.execute_batch(
            r#"CREATE TABLE managed_usage(id INTEGER PRIMARY KEY, account_id TEXT NOT NULL, recorded_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP, usage TEXT NOT NULL);
             UPDATE managed_accounts SET metadata='{"id":"c-1","label":"Work","status":"active","usageCaps":{"weekly":95,"fable":90}}' WHERE id='c-1';
             INSERT INTO managed_usage(account_id,usage) VALUES('c-1','{"lastFetchedAt":"2026-12-14T00:00:00.000Z","source":"rateLimitHeaders","session":{"utilization":0.42},"weekly":{"utilization":0.1}}');"#,
        )
        .unwrap();
        let e = entry(&db, "accounts.claude.c-1.usage_status");
        let text = (e.read)(&db);
        let text = text.as_str().unwrap();
        assert!(text.starts_with("Last read 2026-12-14T00:00:00.000Z: 5-hour 42%, weekly 10%."), "{text}");
        assert!(text.contains(HEADERS_NOTE), "{text}");
        assert!(text.contains("Work: Fable weekly cap 90% is not checked"), "{text}");
        assert!(!text.contains("weekly cap 95%"), "the weekly cap has a figure: {text}");
        assert!((e.never.unwrap())(&json!("anything")).is_some(), "read only");
        let codex = entry(&db, "accounts.codex.x-1.usage_status");
        assert_eq!(codex.label, "Accounts → Codex → Plus → Usage reading");
        assert_eq!((codex.read)(&db), json!("Every usage cap set is checked against the last reading."));
        assert!(entry(&db, "accounts.claude.c-1.cap_weekly").note.is_some());
        assert_eq!((entry(&db, "accounts.claude.c-1.cap_fable").read)(&db), json!(90), "a Fable cap with no Fable figure stays listed");
    }

    /// There is no reserve until someone sets one: setting or raising it is direct, and lowering it or switching it off asks.
    #[test]
    fn the_codex_reserve_is_off_by_default_and_lowering_it_asks() {
        let db = scratch();
        let reserve = entry(&db, "accounts.codex.x-1.reserve_percent");
        assert_eq!(reserve.label, "Accounts → Codex → Plus → Reserve for images, video and scripts");
        assert_eq!((reserve.read)(&db), json!(0), "an account nobody configured has no reserve");
        assert_eq!(
            (reserve.write)(&db, &json!(30)),
            WriteCall { method: "PATCH", path: "/api/codex-accounts/x-1".into(), body: json!({"codexReserve":{"percent":30}}) }
        );
        assert_eq!(change_tier(&reserve, &json!(0), &json!(30)), Tier::Direct, "turning it on is direct");
        assert_eq!(change_tier(&reserve, &json!(30), &json!(40)), Tier::Direct);
        assert_eq!(change_tier(&reserve, &json!(30), &json!(20)), Tier::Card);
        assert_eq!(change_tier(&reserve, &json!(30), &json!(0)), Tier::Card, "switching it off asks");
        assert!(reserve.note.is_some());
        db.execute("UPDATE managed_accounts SET metadata='{\"id\":\"x-1\",\"label\":\"Plus\",\"status\":\"active\",\"codexReserve\":{\"percent\":45}}' WHERE id='x-1'", []).unwrap();
        assert_eq!((entry(&db, "accounts.codex.x-1.reserve_percent").read)(&db), json!(45));
    }

    #[test]
    fn which_account_is_spent_always_asks_and_a_guard_asks_when_it_goes_off() {
        let db = scratch();
        for key in ["accounts.claude.c-1.enabled", "accounts.codex.x-1.enabled", "accounts.antigravity.default.enabled", "accounts.codex.strategy", "accounts.antigravity.strategy"] {
            assert_eq!(change_tier(&entry(&db, key), &json!(false), &json!(true)), Tier::Card, "{key}");
        }
        for key in ["accounts.codex.x-1.daily_guard", "accounts.claude.c-1.daily_guard", "accounts.antigravity.g-1.daily_guard"] {
            let guard = entry(&db, key);
            assert_eq!(change_tier(&guard, &json!(true), &json!(false)), Tier::Card, "{key}");
            assert_eq!(change_tier(&guard, &json!(false), &json!(true)), Tier::Direct, "{key}");
        }
        // Claude and Antigravity are off until switched on, Codex is on; a stored value wins either way.
        assert_eq!((entry(&db, "accounts.claude.c-1.daily_guard").read)(&db), json!(false));
        assert_eq!((entry(&db, "accounts.antigravity.g-1.daily_guard").read)(&db), json!(false));
        assert_eq!((entry(&db, "accounts.codex.x-1.daily_guard").read)(&db), json!(true));
        assert_eq!(change_tier(&entry(&db, "accounts.claude.c-1.label"), &json!("a"), &json!("b")), Tier::Direct);
        assert!(account_id("8d2f0a3e-0000-4000-8000-000000000001") && account_id("default"));
        assert!(!account_id("../x") && !account_id("") && !account_id("a/b"));
        assert!(route_allowed("PATCH", "/api/codex-accounts/x-1") && route_allowed("PATCH", "/api/antigravity-accounts/default"));
        for path in ["/api/accounts/export", "/api/accounts/a/b", "/api/accounts/../x", "/api/codex-accounts/api-key", "/api/antigravity-accounts/login"] {
            assert!(!route_allowed("PATCH", path), "{path}");
        }
        assert!(!route_allowed("DELETE", "/api/accounts/8d2f0a3e-0000-4000-8000-000000000001"));
    }
}
