//! Claude's per-model weekly limits ("Fable") and what a Fable reset gives back.
//!
//! Anthropic stopped filling `seven_day_opus` / `seven_day_sonnet` (both null) and reports a model's own weekly cap
//! only as a `limits[]` entry of kind `weekly_scoped`, named by `scope.model.display_name` — that is how "Fable"
//! arrives. Read by name, so the next model shows up without a code change. Port of TS `parseClaudeScopedLimits`
//! (`src/shared/usage-extra.ts`).
//!
//! A Fable reset (a `cedar_ember` grant with `gives_back_weekly`) gives back what Fable used of the weekly limit;
//! the usage read reports that as the grant's `percent_used.seven_day_overage_included` (TS `ClaudeLimitResetGrant`).
//! With no such number nothing says how much it would give back, and the answer says so rather than guess.
use serde_json::{json, Value};

/// What a Fable reset gives back, as the grant's `percentUsed` names it.
const GIVES_BACK_KEY: &str = "seven_day_overage_included";

/// `limits[]` → `weeklyScoped`: one weekly bucket per named model, `percent` (0–100) as a 0–1 fraction like every
/// other bucket. An entry with no model name is skipped: it would read as a second "Weekly" bar.
pub(crate) fn scoped_buckets(raw: &Value, now_ms: i64) -> Vec<Value> {
    let Some(limits) = raw["limits"].as_array() else { return vec![] };
    limits
        .iter()
        .filter(|l| l["kind"] == "weekly_scoped")
        .filter_map(|l| {
            let label = l["scope"]["model"]["display_name"].as_str().map(str::trim).filter(|s| !s.is_empty())?;
            let percent = l["percent"].as_f64()?;
            let resets = l["resets_at"].as_str().unwrap_or("");
            let mins = resets_in_minutes(resets, now_ms);
            Some(json!({
                "label": label, "utilization": percent / 100.0, "resetsAt": resets, "resetsInMinutes": Value::Null,
                "resetsInHours": (mins as f64 / 60.0 * 100.0).round() / 100.0, "windowHours": 168,
            }))
        })
        .collect()
}

fn resets_in_minutes(resets_at: &str, now_ms: i64) -> i64 {
    let at = chrono::DateTime::parse_from_rfc3339(resets_at).map(|t| t.timestamp_millis()).unwrap_or(0);
    ((at - now_ms).max(0) + 59_999) / 60_000
}

/// One account's Fable picture from its stored usage: its own weekly limit and what a Fable reset would give back.
/// `null` when the account reports neither.
pub(crate) fn summary(usage: &Value) -> Value {
    let fable = usage["weeklyScoped"].as_array().and_then(|b| b.iter().find(|b| b["label"].as_str().is_some_and(|l| l.eq_ignore_ascii_case("fable"))));
    let grants: Vec<&Value> = usage["limitResets"]["grants"]
        .as_array()
        .map(|g| g.iter().filter(|g| g["kind"] == "fable" && g["resetsLeft"].as_u64().unwrap_or(0) > 0).collect())
        .unwrap_or_default();
    if fable.is_none() && grants.is_empty() {
        return Value::Null;
    }
    let mut out = json!({});
    if let Some(b) = fable {
        out["weeklyPercentUsed"] = json!((b["utilization"].as_f64().unwrap_or(0.0) * 100.0).round() as i64);
        out["resetsAt"] = b["resetsAt"].clone();
    }
    let resets_left: u64 = grants.iter().map(|g| g["resetsLeft"].as_u64().unwrap_or(0)).sum();
    out["fableResetsLeft"] = json!(resets_left);
    if resets_left > 0 {
        let back = grants.iter().filter_map(|g| g["percentUsed"][GIVES_BACK_KEY].as_f64()).fold(None, |m: Option<f64>, v| Some(m.map_or(v, |m| m.max(v))));
        match back {
            Some(p) => out["fableResetGivesBackWeeklyPercent"] = json!(p.round() as i64),
            None => out["fableResetGivesBack"] = json!("unknown: the usage read gives no number for what Fable used of the weekly limit"),
        }
    }
    out
}

/// Every Claude account's limits as last read, for the PPM Assistant (`settings_get` with area `accounts`): the 5-hour
/// and weekly use, and the Fable picture. Labels only, never an e-mail or a token.
pub(crate) fn accounts_usage(db: &rusqlite::Connection) -> Value {
    let accounts = super::store::all(db, "claude").unwrap_or_default();
    let rows: Vec<Value> = accounts
        .iter()
        .filter_map(|a| {
            let id = a["id"].as_str()?;
            let usage = super::claude_usage::latest(db, id).unwrap_or(Value::Null);
            let pct = |b: &Value| b["utilization"].as_f64().map(|u| (u * 100.0).round() as i64);
            let mut row = json!({"accountId": id, "label": a["label"].as_str().filter(|l| !l.trim().is_empty()).unwrap_or(&id[..id.len().min(8)])});
            if let Some(at) = usage["lastFetchedAt"].as_str() {
                row["readAt"] = json!(at);
            }
            for (key, name) in [("session", "fiveHourPercentUsed"), ("weekly", "weeklyPercentUsed")] {
                if let Some(p) = pct(&usage[key]) {
                    row[name] = json!(p);
                }
            }
            let fable = summary(&usage);
            if !fable.is_null() {
                row["fable"] = fable;
            }
            Some(row)
        })
        .collect();
    json!(rows)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What `settings_get` (area `accounts`) tells the Assistant: labels and percentages from the last reading, never
    /// an e-mail; an account never read is listed with no numbers.
    #[test]
    fn the_assistant_reads_each_accounts_last_numbers_and_fable() {
        let db = rusqlite::Connection::open_in_memory().unwrap();
        db.execute_batch(
            "CREATE TABLE managed_accounts(provider TEXT NOT NULL, id TEXT NOT NULL, metadata TEXT NOT NULL, credentials TEXT NOT NULL, PRIMARY KEY(provider,id));
             CREATE TABLE managed_usage(id INTEGER PRIMARY KEY, account_id TEXT NOT NULL, recorded_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP, usage TEXT NOT NULL);",
        )
        .unwrap();
        for (id, label) in [("acc-1", "Work"), ("acc-2", "")] {
            db.execute("INSERT INTO managed_accounts VALUES('claude',?1,?2,'x')", [id, &json!({"id":id,"label":label,"email":"someone@example.invalid"}).to_string()]).unwrap();
        }
        let usage = json!({"lastFetchedAt":"2026-12-12T08:00:00Z","session":{"utilization":0.084},"weekly":{"utilization":0.61},
            "weeklyScoped":[{"label":"Fable","utilization":0.42,"resetsAt":"2026-12-14T07:00:00Z"}],
            "limitResets":{"grants":[{"kind":"fable","resetsLeft":1,"percentUsed":{"seven_day_overage_included":31}}]}});
        db.execute("INSERT INTO managed_usage(account_id,usage) VALUES('acc-1',?1)", [usage.to_string()]).unwrap();
        let rows = accounts_usage(&db);
        assert_eq!(rows[0], json!({"accountId":"acc-1","label":"Work","readAt":"2026-12-12T08:00:00Z","fiveHourPercentUsed":8,"weeklyPercentUsed":61,
            "fable":{"weeklyPercentUsed":42,"resetsAt":"2026-12-14T07:00:00Z","fableResetsLeft":1,"fableResetGivesBackWeeklyPercent":31}}));
        assert_eq!(rows[1], json!({"accountId":"acc-2","label":"acc-2"}));
        assert!(!rows.to_string().contains("example.invalid"), "no e-mail reaches the Assistant");
    }

    #[test]
    fn only_named_weekly_scoped_limits_become_buckets() {
        let raw = json!({"limits":[
            {"kind":"weekly_scoped","percent":42,"resets_at":"2026-12-14T07:00:00.123456+00:00","scope":{"model":{"display_name":" Fable "}}},
            {"kind":"weekly_scoped","percent":10,"resets_at":"2026-12-14T07:00:00Z","scope":{}},
            {"kind":"five_hour","percent":9,"scope":{"model":{"display_name":"Fable"}}},
            {"kind":"weekly_scoped","percent":"7","scope":{"model":{"display_name":"Other"}}}
        ],"seven_day_opus":null});
        let now = chrono::DateTime::parse_from_rfc3339("2026-12-13T07:00:00Z").unwrap().timestamp_millis();
        let b = scoped_buckets(&raw, now);
        assert_eq!(b.len(), 1);
        assert_eq!(b[0]["label"], "Fable");
        assert_eq!(b[0]["utilization"], json!(0.42));
        assert_eq!(b[0]["resetsInHours"], json!(24.02));
        assert_eq!(b[0]["windowHours"], json!(168));
        assert!(scoped_buckets(&json!({"limits":null}), now).is_empty());
    }

    #[test]
    fn a_fable_reset_gives_back_what_fable_used_of_the_week_or_says_it_cannot_tell() {
        let fable = json!([{"label":"Fable","utilization":0.42,"resetsAt":"2026-12-14T07:00:00Z"}]);
        let grant = |left: u64, pct: Value| json!({"kind":"fable","resetsLeft":left,"percentUsed":pct});
        let usage = json!({"weeklyScoped": fable, "limitResets":{"grants":[grant(2, json!({"seven_day_overage_included":31.4,"five_hour":80})), grant(1, json!({}))]}});
        let s = summary(&usage);
        assert_eq!(s["weeklyPercentUsed"], json!(42));
        assert_eq!(s["resetsAt"], "2026-12-14T07:00:00Z");
        assert_eq!(s["fableResetsLeft"], json!(3));
        assert_eq!(s["fableResetGivesBackWeeklyPercent"], json!(31));

        let unknown = summary(&json!({"weeklyScoped": fable, "limitResets":{"grants":[grant(1, json!({"five_hour":80}))]}}));
        assert!(unknown["fableResetGivesBack"].as_str().unwrap().starts_with("unknown"));
        assert!(unknown.get("fableResetGivesBackWeeklyPercent").is_none());

        let no_grants = summary(&json!({"weeklyScoped": fable}));
        assert_eq!(no_grants["fableResetsLeft"], json!(0));
        assert!(no_grants.get("fableResetGivesBack").is_none());
        assert_eq!(summary(&json!({"weekly":{"utilization":0.5}})), Value::Null);
    }
}
