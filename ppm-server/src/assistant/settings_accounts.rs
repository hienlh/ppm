//! Settings → Accounts for the PPM Assistant, past the Claude rotation strategy already in the catalog: the retry
//! count and cooldown parking, each account's name and on/off switch, Codex's and Antigravity's rotation, and
//! Codex's per-account daily guard. Every write is the pane's own route.
//!
//! Protection: switching an account on or off and changing a rotation decide which subscription a chat spends, so
//! they always ask with a card. Switching a daily guard off lets an account be spent past its daily share, so that
//! direction asks too. A name, the retry count and cooldown parking are direct. Signing in, adding, removing,
//! exporting and importing accounts stay refused (`accounts.sign_in`).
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

pub(super) fn account_rows(db: &Connection) -> Vec<Entry> {
    let mut out = vec![
        Base::direct("accounts.max_retry", CATEGORY, "Accounts → Claude → Max retries on another account (0 = none)", Spec::Int { min: 0, max: 20, unit: Some("retries") })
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
    for a in crate::accounts::store::all(db, "claude").unwrap_or_default() {
        let Some(id) = a["id"].as_str().map(str::to_owned) else { continue };
        let name = a["label"].as_str().filter(|l| !l.trim().is_empty()).map(str::to_owned).unwrap_or_else(|| id.chars().take(8).collect());
        let (r1, w1, r2, w2) = (id.clone(), id.clone(), id.clone(), id.clone());
        out.push(
            Base::direct(format!("accounts.claude.{id}.label"), CATEGORY, format!("Accounts → Claude → {name} → Name"), Spec::Text { max_length: 100, multiline: false })
                .with(move |db| claude_field(db, &r1, "label"), move |_, v| patch(format!("/api/accounts/{w1}"), json!({"label": v}))),
        );
        out.push(
            Base::card(format!("accounts.claude.{id}.enabled"), CATEGORY, format!("Accounts → Claude → {name} → On"), Spec::Boolean)
                .with(move |db| json!(claude_field(db, &r2, "status") != "disabled"), move |_, v| patch(format!("/api/accounts/{w2}"), status_body(v)))
                .reason(CHARGED),
        );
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
    }
    out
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
    const RESERVED: [&str; 11] = ["active", "settings", "pick", "test-raw-token", "export", "import", "test-export", "usage", "strategy", "api-key", "login"];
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
             CREATE TABLE antigravity_accounts(id TEXT PRIMARY KEY, label TEXT, email TEXT, plan_type TEXT, home TEXT NOT NULL, status TEXT NOT NULL DEFAULT 'active', added_at TEXT NOT NULL DEFAULT (datetime('now')));
             INSERT INTO managed_accounts VALUES('claude','c-1','{\"id\":\"c-1\",\"label\":\"Work\",\"status\":\"disabled\"}','x');
             INSERT INTO managed_accounts VALUES('codex','x-1','{\"id\":\"x-1\",\"label\":\"Plus\",\"status\":\"active\",\"dailyGuardEnabled\":true}','x');
             INSERT INTO antigravity_accounts(id,label,home) VALUES('default','Google','/h');",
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

    #[test]
    fn which_account_is_spent_always_asks_and_a_guard_asks_when_it_goes_off() {
        let db = scratch();
        for key in ["accounts.claude.c-1.enabled", "accounts.codex.x-1.enabled", "accounts.antigravity.default.enabled", "accounts.codex.strategy", "accounts.antigravity.strategy"] {
            assert_eq!(change_tier(&entry(&db, key), &json!(false), &json!(true)), Tier::Card, "{key}");
        }
        let guard = entry(&db, "accounts.codex.x-1.daily_guard");
        assert_eq!(change_tier(&guard, &json!(true), &json!(false)), Tier::Card);
        assert_eq!(change_tier(&guard, &json!(false), &json!(true)), Tier::Direct);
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
