use crate::{accounts::CliLogin, api, claude::Connection, Server};
use axum::{
    extract::{Path, Query, State},
    routing::get,
    Router,
};
use serde_json::{json, Value};
use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
};
use tokio::sync::Mutex as AsyncMutex;

#[derive(Clone, Default)]
pub struct Usage {
    cost: Arc<Mutex<f64>>,
    cached: Arc<Mutex<Value>>,
    refresh: Arc<AsyncMutex<()>>,
    /// One sweep of the Claude accounts at a time, poller and Settings' refresh alike (`accounts::sweep_claude_usage`).
    pub(crate) claude_sweep: Arc<AsyncMutex<crate::accounts::ClaudeSweep>>,
    /// When Settings' refresh button last swept, kept outside `claude_sweep` (TS `accountsRefreshedAt`).
    pub(crate) claude_refreshed: Arc<Mutex<Option<std::time::Instant>>>,
    /// The Claude accounts a `?refresh=1` read asked the usage API about, for tests.
    #[cfg(test)]
    refreshed: Arc<Mutex<Vec<String>>>,
}
impl Usage {
    pub fn add_cost(&self, cost: Option<f64>) {
        if let Some(n) = cost.filter(|n| n.is_finite() && *n > 0.0) {
            *self.cost.lock().unwrap() += n
        }
    }
}

pub fn routes() -> Router<Server> {
    Router::new().route("/api/project/{name}/chat/usage", get(read))
}
fn snapshot(limits: &Value) -> Value {
    let mut v = json!({});
    let now = jiff::Timestamp::now();
    for (key, name, hours) in [
        ("five_hour", "session", 5),
        ("seven_day", "weekly", 168),
        ("seven_day_opus", "weeklyOpus", 168),
        ("seven_day_sonnet", "weeklySonnet", 168),
    ] {
        let item = &limits[key];
        if !item.is_object() {
            continue;
        }
        let utilization = item["utilization"].as_f64().unwrap_or(0.0) / 100.0;
        let resets = item["resets_at"].as_str().unwrap_or("");
        let millis = resets
            .parse::<jiff::Timestamp>()
            .ok()
            .map(|t| (t.as_millisecond() - now.as_millisecond()).max(0))
            .unwrap_or(0);
        let minutes = (millis + 59999) / 60000;
        v[name] = json!({"utilization":utilization,"resetsAt":resets,"windowHours":hours,"resetsInMinutes":(hours==5).then_some(minutes),"resetsInHours":(hours>5).then_some((minutes as f64/60.0*100.0).round()/100.0)});
        if key == "five_hour" || key == "seven_day" {
            let prefix = if hours == 5 { "fiveHour" } else { "sevenDay" };
            v[prefix] = json!(utilization);
            v[format!("{prefix}ResetsAt")] = json!(resets);
        }
        v["lastFetchedAt"] = json!(now.to_string());
    }
    v
}
async fn refresh(s: &Server) -> std::io::Result<()> {
    let _lock = s.usage.refresh.lock().await;
    // `ai.claude_sdk_host` on: as TS, which never asks the CLI. `refreshUsageNow` reads the CLI's own login
    // (`fetchLegacyClaudeUsage`) and asks the usage API over HTTP, and the answer is that reading as stored.
    if crate::chat::sdk_host::enabled() {
        let token = crate::accounts::claude_legacy_access_token().ok_or_else(|| std::io::Error::other("no ambient Claude login"))?;
        let (usage, _) = crate::accounts::claude_usage_for_token(&token).await.map_err(|e| std::io::Error::other(e.1))?;
        *s.usage.cached.lock().unwrap() = usage;
        return Ok(());
    }
    let cli = std::env::var_os("PPM_RS_CLAUDE_CLI").unwrap_or_else(|| "claude".into());
    let cwd = s.home.join("one-shot");
    std::fs::create_dir_all(&cwd)?;
    let mut conn = Connection::spawn(
        cli.as_ref(),
        &cwd,
        &CliLogin::default(),
        &[
            "--tools",
            "",
            "--strict-mcp-config",
            "--no-session-persistence",
            "--setting-sources",
            "",
        ],
    )?;
    conn.initialize().await?;
    let data = conn
        .initialize_with(json!({"subtype":"get_usage","skip_behaviors":true}))
        .await?;
    if data["rate_limits_available"] == true {
        *s.usage.cached.lock().unwrap() = snapshot(&data["rate_limits"]);
    }
    conn.finish().await
}
async fn read(
    State(s): State<Server>,
    Path(project): Path<String>,
    Query(q): Query<HashMap<String, String>>,
) -> api::Reply {
    let home = s.home.clone();
    let route_project = project.clone();
    api::db(s.clone(), move |db| api::chat_project_path(db, &home, &project)).await?;
    if q.get("providerId").is_some_and(|v| v == "codex") {
        use crate::accounts::codex_usage_cache::{refresh, AMBIENT};
        if q.get("refresh").is_some_and(|v| !v.is_empty()) {
            // TS: every Codex account (or the ambient login when none is managed) is read live, side by side, since
            // dropping memory alone would answer the stored snapshot again.
            let mut ids: Vec<String> = api::db(s.clone(), |db| crate::accounts::store::all(db, "codex"))
                .await?
                .iter()
                .filter_map(|a| a["id"].as_str().map(str::to_owned))
                .collect();
            if ids.is_empty() {
                ids.push(AMBIENT.to_owned());
            }
            futures_util::future::join_all(ids.iter().map(|id| refresh(&s, id))).await;
        }
        // TS `readUsageSnapshot` → `CodexProvider.getUsage`; a failure answers {}.
        let session = q.get("session").map(String::as_str).filter(|v| !v.is_empty());
        let account = q.get("accountId").map(String::as_str).filter(|v| !v.is_empty());
        let value = crate::accounts::codex_accounts::chat_usage(&s, session, account).await.unwrap_or_else(|_| json!({}));
        return Ok(api::ok(if value.is_object() { value } else { json!({}) }));
    }
    if q.get("providerId").is_some_and(|v| v == "antigravity") {
        let refresh = q.get("refresh").is_some_and(|v| !v.is_empty());
        let session = q.get("session").map(String::as_str).filter(|v| !v.is_empty());
        let account = q.get("accountId").map(String::as_str).filter(|v| !v.is_empty());
        return Ok(api::ok(
            crate::antigravity::panel_usage(&s, session, account, refresh).await,
        ));
    }
    if q.get("providerId").is_some_and(|v| v != "claude") {
        return Ok(api::ok(json!({})));
    }
    let session = q.get("session").map(String::as_str).filter(|v| !v.is_empty()).map(str::to_owned);
    let asked = q.get("accountId").map(String::as_str).filter(|v| !v.is_empty()).map(str::to_owned);
    let forced = q.get("refresh").is_some_and(|v| !v.is_empty());
    let chosen = api::db(s.clone(), move |db| claude_account(db, &route_project, session.as_deref(), asked.as_deref())).await?;
    let mut result = match chosen {
        // Managed accounts exist and a turn could run on none of them: the next turn is refused, so nothing is answered.
        Chosen::NoneUsable => json!({}),
        Chosen::Account(id) => {
            if forced {
                // The same OAuth usage read the poller stores, for the one account this answer is about.
                #[cfg(test)]
                s.usage.refreshed.lock().unwrap().push(id.clone());
                let read = crate::accounts::claude_usage_sample(s.clone(), id.clone());
                let _ = tokio::time::timeout(std::time::Duration::from_secs(15), read).await;
            }
            api::db(s.clone(), move |db| {
                let label = crate::accounts::store::account(db, "claude", &id)?.and_then(|a| a.get("label").cloned());
                Ok(claude_answer(&id, label.as_ref(), &crate::accounts::claude_usage_latest(db, &id)?))
            })
            .await?
        }
        Chosen::Unmanaged => {
            // No managed Claude account: the CLI's own login is the only one there is.
            if forced {
                let _ = tokio::time::timeout(std::time::Duration::from_secs(10), refresh(&s)).await;
            }
            let mut cached = s.usage.cached.lock().unwrap().clone();
            if !cached.is_object() {
                cached = json!({});
            }
            if !q.contains_key("session") {
                if let Some(id) = q.get("accountId").filter(|v| !v.is_empty()) {
                    cached["activeAccountId"] = json!(id);
                }
            }
            cached
        }
    };
    let cost = *s.usage.cost.lock().unwrap();
    if cost > 0.0 {
        result["totalCostUsd"] = json!(cost);
    }
    Ok(api::ok(result))
}

/// The managed Claude account a usage answer is about, as TS's `readUsageSnapshot` picks it: the chat's
/// binding when it has one (a session's binding is authoritative, a client-supplied id never overrides it),
/// the tab's `?accountId` when there is no session, otherwise the account that ran last. A binding to an account
/// that is gone, switched off or needing a new sign-in counts as none, and so does that kind of account as the one
/// that ran last: a session's answer only ever names an account its next turn could use (`NoneUsable` when there is
/// none). `Unmanaged` when no managed Claude account exists.
///
/// Unlike TS, a session counts only when it is a chat of the route's own project: another project's
/// session (or an id that names no chat) is treated as no session, so its account, label and quota are
/// never answered and `?refresh=1` never reads them (docs/deviations.md). The binding is looked up under
/// the session's own id, as `getSessionAccount` does, never through a Codex thread id.
enum Chosen {
    Account(String),
    NoneUsable,
    Unmanaged,
}

fn claude_account(
    db: &rusqlite::Connection,
    project: &str,
    session: Option<&str>,
    asked: Option<&str>,
) -> Result<Chosen, api::Failure> {
    use rusqlite::OptionalExtension;
    let rows = crate::accounts::store::all(db, "claude")?;
    if rows.is_empty() {
        return Ok(Chosen::Unmanaged);
    }
    let session = match session {
        Some(id) => db
            .query_row(
                "SELECT 1 FROM chat_sessions WHERE id=?1 AND project IS nullif(?2,?3) AND id NOT IN (SELECT id FROM internal_chats)",
                rusqlite::params![id, project, crate::assistant::sessions::PROJECT],
                |_| Ok(()),
            )
            .optional()?
            .map(|()| id),
        None => None,
    };
    let named = match session {
        Some(id) => db
            .query_row(
                "SELECT account FROM managed_session_accounts WHERE provider='claude' AND session=?1",
                [id],
                |r| r.get::<_, String>(0),
            )
            .optional()?,
        None => asked.map(str::to_owned),
    };
    // A binding the next turn would drop (the account was deleted, switched off or needs a new sign-in) answers as no
    // binding, through `session_login`'s own test: the dialog must show the account that turn will run on, not a
    // frozen reading of one that is gone (ppm/184). A tab's own `?accountId` is not a binding and stays as asked.
    let named = if session.is_some() { named.filter(|id| crate::accounts::binding_usable(&rows, id)) } else { named };
    if let Some(id) = named {
        return Ok(Chosen::Account(id));
    }
    // TS keeps the last pick in memory; the stored stand-in is the account whose turn ran last. For a session it is
    // the last of the accounts its next turn could pick (`session_login` never picks the others).
    let mut last: Option<&Value> = None;
    for a in &rows {
        let id = a["id"].as_str().unwrap_or("");
        if session.is_some() && !crate::accounts::binding_usable(&rows, id) {
            continue;
        }
        if last.is_none_or(|l| a["lastUsedAt"].as_i64().unwrap_or(0) > l["lastUsedAt"].as_i64().unwrap_or(0)) {
            last = Some(a);
        }
    }
    Ok(last.and_then(|a| a["id"].as_str()).map_or(Chosen::NoneUsable, |id| Chosen::Account(id.to_owned())))
}

/// TS's `getCachedUsage` + `readUsageSnapshot` shape for one account's stored reading: the buckets with
/// their countdowns worked out now (as `dbBucketToLimitBucket` does), the 5h / weekly figures the footer
/// rings read, and the account they belong to. `limitResets` stays out, as it does in TS.
fn claude_answer(id: &str, label: Option<&Value>, stored: &Value) -> Value {
    let mut v = json!({ "activeAccountId": id });
    if let Some(label) = label.filter(|l| l.is_string()) {
        v["activeAccountLabel"] = label.clone();
    }
    if let Some(at) = stored.get("lastFetchedAt").filter(|t| t.is_string()) {
        v["lastFetchedAt"] = at.clone();
    }
    let now = chrono::Utc::now().timestamp_millis();
    for key in ["session", "weekly", "weeklyOpus", "weeklySonnet"] {
        let b = &stored[key];
        if !b.is_object() {
            continue;
        }
        let hours = if key == "session" { 5 } else { 168 };
        let resets = b["resetsAt"].as_str().unwrap_or("");
        let left = chrono::DateTime::parse_from_rfc3339(resets).map_or(0, |t| t.timestamp_millis() - now);
        let minutes = if left > 0 { (left + 59_999) / 60_000 } else { 0 };
        v[key] = json!({
            "utilization": b["utilization"],
            "resetsAt": resets,
            "resetsInMinutes": (hours <= 5).then_some(minutes),
            "resetsInHours": (hours > 5).then_some((minutes as f64 / 60.0 * 100.0).round() / 100.0),
            "windowHours": hours,
        });
    }
    if let Some(scoped) = stored.get("weeklyScoped").and_then(Value::as_array) {
        // Counted down against now, as the buckets above are.
        v["weeklyScoped"] = Value::Array(
            scoped
                .iter()
                .map(|b| {
                    crate::accounts::claude_usage::weekly_bucket(
                        b["label"].as_str(),
                        b["utilization"].as_f64().unwrap_or(0.0),
                        b["resetsAt"].as_str().unwrap_or(""),
                        now,
                    )
                })
                .collect(),
        );
    }
    for (bucket, prefix) in [("session", "fiveHour"), ("weekly", "sevenDay")] {
        if v[bucket].is_object() {
            v[prefix] = v[bucket]["utilization"].clone();
            v[format!("{prefix}ResetsAt")] = v[bucket]["resetsAt"].clone();
        }
    }
    v
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{body::Body, http::{Request, StatusCode}};
    use tower::ServiceExt;

    const A: &str = "aaaaaaaa-0000-4000-8000-000000000001";
    const B: &str = "bbbbbbbb-0000-4000-8000-000000000002";

    fn account(id: &str, label: Option<&str>, last_used: i64, status: &str) -> Value {
        json!({"id":id,"label":label,"email":format!("{id}@example.test"),"status":status,"lastUsedAt":last_used,"priority":0,"totalRequests":0})
    }
    fn usage(five: f64, week: f64) -> Value {
        json!({
            "lastFetchedAt":"2026-12-05T01:00:00Z",
            "session":{"utilization":five,"resetsAt":"2099-01-01T05:00:00+00:00","resetsInMinutes":1,"resetsInHours":null,"windowHours":5},
            "weekly":{"utilization":week,"resetsAt":"2099-01-07T00:00:00+00:00","resetsInMinutes":null,"resetsInHours":1.0,"windowHours":168},
            "limitResets":{"grants":[]}
        })
    }
    async fn seed(s: &Server, accounts: Vec<Value>, rows: Vec<(&'static str, Value)>, binds: Vec<(&'static str, &'static str)>) {
        api::db(s.clone(), move |db| {
            for a in &accounts {
                db.execute("INSERT INTO managed_accounts(provider,id,metadata,credentials) VALUES('claude',?,?,'')", rusqlite::params![a["id"].as_str(), a.to_string()])?;
            }
            for (id, u) in &rows {
                db.execute("INSERT INTO managed_usage(account_id,usage) VALUES(?,?)", rusqlite::params![id, u.to_string()])?;
            }
            for (session, id) in &binds {
                // A chat of the route's project (the Assistant's, stored with no project).
                db.execute("INSERT OR IGNORE INTO chat_sessions(id,project,title,created) VALUES(?,NULL,'t','2026-12-05T00:00:00Z')", [session])?;
                db.execute("INSERT INTO managed_session_accounts(session,provider,account) VALUES(?,'claude',?)", rusqlite::params![session, id])?;
            }
            Ok(())
        })
        .await
        .unwrap();
    }
    async fn exec(s: &Server, statements: &'static [&'static str]) {
        api::db(s.clone(), move |db| {
            for sql in statements {
                db.execute(sql, [])?;
            }
            Ok(())
        })
        .await
        .unwrap();
    }
    async fn get(s: &Server, query: &str) -> Value {
        get_in(s, crate::assistant::sessions::PROJECT, query).await
    }
    async fn get_in(s: &Server, project: &str, query: &str) -> Value {
        let uri = format!("/api/project/{project}/chat/usage?providerId=claude{query}");
        let resp = routes().with_state(s.clone()).oneshot(Request::get(uri).body(Body::empty()).unwrap()).await.unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let body: Value = serde_json::from_slice(&axum::body::to_bytes(resp.into_body(), 1 << 20).await.unwrap()).unwrap();
        body["data"].clone()
    }

    #[tokio::test]
    async fn claude_usage_reports_the_account_the_chat_runs_on() {
        let tmp = tempfile::tempdir().unwrap();
        let s = crate::test_server(tmp.path());
        // A ran most recently, B is the one session S is bound to.
        seed(&s, vec![account(A, Some("Alpha"), 200, "active"), account(B, None, 100, "active")],
            vec![(A, usage(0.10, 0.20)), (B, usage(0.08, 0.42))], vec![("S", B)]).await;

        let bound = get(&s, "&session=S").await;
        assert_eq!(bound["activeAccountId"], B);
        assert!(bound.get("activeAccountLabel").is_none(), "a null label is left out: {bound}");
        assert_eq!(bound["fiveHour"], 0.08);
        assert_eq!(bound["sevenDay"], 0.42);
        assert_eq!(bound["fiveHourResetsAt"], "2099-01-01T05:00:00+00:00");
        assert_eq!(bound["sevenDayResetsAt"], "2099-01-07T00:00:00+00:00");
        assert_eq!(bound["session"]["utilization"], 0.08);
        assert_eq!(bound["weekly"]["windowHours"], 168);
        assert_eq!(bound["lastFetchedAt"], "2026-12-05T01:00:00Z");
        // Reset countdowns are worked out when read, not when stored.
        assert!(bound["session"]["resetsInMinutes"].as_i64().unwrap() > 1000);
        assert!(bound["weekly"]["resetsInHours"].as_f64().unwrap() > 1000.0);
        assert!(bound["weekly"]["resetsInMinutes"].is_null());
        // TS's /chat/usage never carried limitResets.
        assert!(bound.get("limitResets").is_none());

        // No session: the account the tab asked about.
        let picked = get(&s, &format!("&accountId={A}")).await;
        assert_eq!(picked["activeAccountId"], A);
        assert_eq!(picked["activeAccountLabel"], "Alpha");
        assert_eq!(picked["fiveHour"], 0.10);
        // A session's binding wins over a client-supplied id.
        assert_eq!(get(&s, &format!("&session=S&accountId={A}")).await["activeAccountId"], B);
        // Neither: the account that ran last.
        let last = get(&s, "").await;
        assert_eq!(last["activeAccountId"], A);
        assert_eq!(last["sevenDay"], 0.20);
        // An unbound session falls back the same way.
        assert_eq!(get(&s, "&session=unbound").await["activeAccountId"], A);
    }

    #[test]
    fn claude_answer_counts_each_scoped_limit_down_against_now() {
        let stored = json!({"weekly":{"utilization":0.1,"resetsAt":"2099-01-07T00:00:00Z"},
            "weeklyScoped":[{"label":"Fable","utilization":0.25,"resetsAt":"2099-01-07T00:00:00Z","resetsInHours":1.0,"windowHours":168},
                            {"label":"Gone","utilization":0.5,"resetsAt":"2020-01-01T00:00:00Z"}]});
        let answer = claude_answer("a", None, &stored);
        let scoped = answer["weeklyScoped"].as_array().unwrap();
        assert_eq!((scoped[0]["label"].as_str(), scoped[0]["utilization"].as_f64()), (Some("Fable"), Some(0.25)));
        assert!(scoped[0]["resetsInHours"].as_f64().unwrap() > 1000.0, "worked out now, not the stored 1.0: {scoped:?}");
        assert_eq!(scoped[0]["windowHours"], 168);
        assert_eq!(scoped[1]["resetsInHours"], 0.0, "a window that has passed counts down to 0");
        assert!(claude_answer("a", None, &json!({"weekly":stored["weekly"]})).get("weeklyScoped").is_none());
    }

    #[tokio::test]
    async fn a_binding_the_next_turn_would_drop_is_not_answered() {
        let tmp = tempfile::tempdir().unwrap();
        let s = crate::test_server(tmp.path());
        // ppm/184: S is bound to B, which was deleted (its last reading is still stored); T to C, which is switched off;
        // U to D, which must sign in again. `session_login` drops all three at the next turn, so the dialog answers the
        // account that ran last, with its own label and reading, never the dead account's frozen one.
        let (c, d) = ("cccccccc-0000-4000-8000-000000000003", "dddddddd-0000-4000-8000-000000000004");
        // The dropped accounts C and D ran MORE recently than the usable A: they must not come back as the fallback.
        let mut reauth = account(d, Some("Delta"), 500, "active");
        reauth["reauthRequired"] = json!(true);
        seed(&s, vec![account(A, Some("Alpha"), 20, "active"), account(c, Some("Gamma"), 600, "disabled"), reauth],
            vec![(A, usage(0.10, 0.20)), (B, usage(0.80, 0.16)), (c, usage(0.30, 0.30)), (d, usage(0.40, 0.40))],
            vec![("S", B), ("T", c), ("U", d)]).await;
        for session in ["S", "T", "U"] {
            let answer = get(&s, &format!("&session={session}")).await;
            assert_eq!(answer["activeAccountId"], A, "{session}: {answer}");
            assert_eq!(answer["activeAccountLabel"], "Alpha");
            assert_eq!(answer["fiveHour"], 0.10);
        }
        // Only the account that is read is refreshed, never a dropped one.
        get(&s, "&session=T&refresh=1").await;
        get(&s, "&session=U&refresh=1").await;
        assert_eq!(*s.usage.refreshed.lock().unwrap(), vec![A.to_string(), A.to_string()]);
        // A tab's own choice is not a binding: it is answered as asked.
        assert_eq!(get(&s, &format!("&accountId={c}")).await["activeAccountId"], c);
    }

    #[tokio::test]
    async fn a_session_with_no_usable_account_is_answered_nothing() {
        let tmp = tempfile::tempdir().unwrap();
        let s = crate::test_server(tmp.path());
        // Accounts exist but none could run a turn: the answer is empty (not the CLI login's cache) and nothing is read.
        seed(&s, vec![account(A, Some("Alpha"), 20, "disabled"), account(B, None, 10, "disabled")],
            vec![(A, usage(0.10, 0.20))], vec![("S", B)]).await;
        assert_eq!(get(&s, "&session=S").await, json!({}));
        assert_eq!(get(&s, "&session=S&refresh=1").await, json!({}));
        assert!(s.usage.refreshed.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn claude_usage_names_an_account_with_no_reading_yet() {
        let tmp = tempfile::tempdir().unwrap();
        let s = crate::test_server(tmp.path());
        seed(&s, vec![account(A, Some("Alpha"), 1, "active")], vec![], vec![]).await;
        assert_eq!(get(&s, "").await, json!({"activeAccountId":A,"activeAccountLabel":"Alpha"}));
    }

    #[tokio::test]
    async fn claude_usage_without_managed_accounts_is_empty() {
        let tmp = tempfile::tempdir().unwrap();
        let s = crate::test_server(tmp.path());
        assert_eq!(get(&s, "&session=S").await, json!({}));
    }

    /// Two projects, each with a chat bound to its own account: P1's `S1` runs on A, P2's `S2` on B.
    async fn two_projects(tmp: &std::path::Path) -> Server {
        let s = crate::test_server(tmp.join("home"));
        seed(&s, vec![account(A, Some("Alpha"), 200, "active"), account(B, Some("Beta"), 100, "active")],
            vec![(A, usage(0.10, 0.20)), (B, usage(0.08, 0.42))], vec![]).await;
        exec(&s, &[
            "INSERT INTO projects(name,path,sort_order) VALUES('p1','/scratch/p1',0),('p2','/scratch/p2',1)",
            "INSERT INTO chat_sessions(id,project,title,created) VALUES('S1','p1','t','2026-12-05T00:00:00Z'),('S2','p2','t','2026-12-05T00:00:00Z')",
            "INSERT INTO managed_session_accounts(session,provider,account) VALUES('S1','claude','aaaaaaaa-0000-4000-8000-000000000001'),('S2','claude','bbbbbbbb-0000-4000-8000-000000000002')",
        ]).await;
        s
    }

    #[tokio::test]
    async fn another_projects_session_is_answered_as_no_session() {
        let tmp = tempfile::tempdir().unwrap();
        let s = two_projects(tmp.path()).await;
        // In its own project the binding answers.
        assert_eq!(get_in(&s, "p2", "&session=S2").await["activeAccountId"], B);
        // Through p1's route, S2 is no session of p1: B's id, label and quota never come back.
        let foreign = get_in(&s, "p1", "&session=S2").await;
        assert_eq!(foreign["activeAccountId"], A, "the account that ran last, not S2's binding: {foreign}");
        assert_eq!(foreign["activeAccountLabel"], "Alpha");
        assert_eq!(foreign["fiveHour"], 0.10);
        // With no session of its own the tab's account is honoured, as for a tab with no session at all.
        let asked = get_in(&s, "p1", "&session=S2&accountId=aaaaaaaa-0000-4000-8000-000000000001").await;
        assert_eq!(asked["activeAccountId"], A);
        // An id that names no chat at all is no session either.
        assert_eq!(get_in(&s, "p1", "&session=nobody").await["activeAccountId"], A);
    }

    #[tokio::test]
    async fn another_projects_session_is_never_refreshed() {
        let tmp = tempfile::tempdir().unwrap();
        let s = two_projects(tmp.path()).await;
        get_in(&s, "p1", "&session=S2&refresh=1").await;
        assert_eq!(*s.usage.refreshed.lock().unwrap(), vec![A.to_string()], "only the account answered is read");
        get_in(&s, "p2", "&session=S2&refresh=1").await;
        assert_eq!(s.usage.refreshed.lock().unwrap().last().map(String::as_str), Some(B));
    }

    #[tokio::test]
    async fn the_binding_is_read_under_the_sessions_own_id_first() {
        let tmp = tempfile::tempdir().unwrap();
        let s = crate::test_server(tmp.path());
        // S is bound to B. A Codex chat C whose thread id is also "S" is bound to A.
        seed(&s, vec![account(A, None, 100, "active"), account(B, None, 200, "active")], vec![], vec![("S", B), ("C", A)]).await;
        exec(&s, &["INSERT INTO codex_sessions(id,thread_id) VALUES('C','S')"]).await;
        assert_eq!(get(&s, "&session=S").await["activeAccountId"], B);
        // A chat with no binding of its own does not take a Codex thread's: it falls back like TS (B ran last).
        exec(&s, &[
            "INSERT INTO chat_sessions(id,project,title,created) VALUES('U',NULL,'t','2026-12-05T00:00:00Z'),('D',NULL,'t','2026-12-05T00:00:00Z')",
            "INSERT INTO codex_sessions(id,thread_id) VALUES('D','U')",
            "INSERT INTO managed_session_accounts(session,provider,account) VALUES('D','claude','aaaaaaaa-0000-4000-8000-000000000001')",
        ]).await;
        assert_eq!(get(&s, "&session=U").await["activeAccountId"], B);
    }

    // ── Codex (TS `CodexProvider.getUsage` through `readUsageSnapshot`) ──

    fn codex_quota(id: &str, week: f64) -> Value {
        json!({"sevenDay":week,"weekly":{"utilization":week,"resetsAt":"2099-01-07T00:00:00.000Z","windowHours":168.0},"activeAccountId":id,"activeAccountLabel":"ChatGPT Plus"})
    }
    async fn codex_accounts(s: &Server, accounts: &[(&'static str, &'static str)]) {
        let accounts = accounts.to_vec();
        api::db(s.clone(), move |db| {
            for (id, status) in &accounts {
                let record = json!({"id":id,"label":format!("Label {id}"),"type":"chatgpt","home":format!("/homes/{id}"),"status":status,"dailyGuardEnabled":false});
                db.execute("INSERT INTO managed_accounts(provider,id,metadata,credentials) VALUES('codex',?,?,'')", rusqlite::params![id, record.to_string()])?;
            }
            Ok(())
        })
        .await
        .unwrap();
    }
    async fn codex(s: &Server, query: &str) -> Value {
        let uri = format!("/api/project/{}/chat/usage?providerId=codex{query}", crate::assistant::sessions::PROJECT);
        let resp = routes().with_state(s.clone()).oneshot(Request::get(uri).body(Body::empty()).unwrap()).await.unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let body: Value = serde_json::from_slice(&axum::body::to_bytes(resp.into_body(), 1 << 20).await.unwrap()).unwrap();
        body["data"].clone()
    }

    /// A chat bound to an account reports that account's usage under its own label, never the `~/.codex` login's;
    /// a binding stored under the chat's PPM id is found through its Codex thread id too.
    #[tokio::test]
    async fn codex_usage_reports_the_account_the_chat_is_bound_to() {
        let tmp = tempfile::tempdir().unwrap();
        let s = crate::test_server(tmp.path());
        codex_accounts(&s, &[("c0", "active"), ("c1", "active")]).await;
        s.account_codex.set_quota("c0", codex_quota("c0", 0.2));
        s.account_codex.set_quota("c1", codex_quota("c1", 0.7));
        s.account_codex.set_quota("", codex_quota("", 0.99));
        exec(&s, &[
            "INSERT INTO managed_session_accounts(session,provider,account) VALUES('S','codex','c1')",
            "INSERT INTO chat_sessions(id,project,title,created) VALUES('S',NULL,'t','2026-12-08T00:00:00Z')",
            "INSERT INTO codex_sessions(id,thread_id) VALUES('S','T')",
        ]).await;
        for session in ["S", "T"] {
            let usage = codex(&s, &format!("&session={session}")).await;
            assert_eq!(usage["sevenDay"], 0.7, "{session}: {usage}");
            assert_eq!(usage["activeAccountId"], "c1");
            assert_eq!(usage["activeAccountLabel"], "Label c1");
        }
        // A session's binding wins over the tab's ?accountId; with no session the tab's pick is read.
        assert_eq!(codex(&s, "&session=S&accountId=c0").await["activeAccountId"], "c1");
        assert_eq!(codex(&s, "&accountId=c0").await["sevenDay"], 0.2);
        // An id that names no account answers nothing, never another account or the login.
        assert_eq!(codex(&s, "&accountId=gone").await, json!({}));
        exec(&s, &["INSERT INTO managed_session_accounts(session,provider,account) VALUES('R','codex','removed')"]).await;
        assert_eq!(codex(&s, "&session=R").await, json!({}));
        assert_eq!(s.account_codex.usage_reads(), 2, "c1 and c0 once each; the login is never read");
    }

    /// TS `peekCodexAccount`: a chat not bound yet is told which account will answer without its quota being read —
    /// the one servable account, or under fill-first the first; otherwise nothing.
    #[tokio::test]
    async fn an_unbound_codex_chat_is_told_its_account_without_reading_it() {
        let tmp = tempfile::tempdir().unwrap();
        let s = crate::test_server(tmp.path());
        codex_accounts(&s, &[("c0", "disabled"), ("c1", "active")]).await;
        s.account_codex.set_quota("", codex_quota("", 0.99));
        let named = json!({"activeAccountId":"c1","activeAccountLabel":"Label c1"});
        assert_eq!(codex(&s, "&session=new").await, named);
        assert_eq!(codex(&s, "").await, named);
        // Two servable accounts under round-robin: no one account can be named.
        codex_accounts(&s, &[("c2", "active")]).await;
        assert_eq!(codex(&s, "&session=new").await, json!({}));
        // Fill-first names the first.
        exec(&s, &[r#"INSERT OR REPLACE INTO settings(key,value) VALUES('ai','{"providers":{"codex":{"account_strategy":"fill-first"}}}')"#]).await;
        assert_eq!(codex(&s, "").await, named);
        // A signed-out account is never named; a parked one only when every servable account is parked.
        s.account_codex.refuse("c1", None);
        assert_eq!(codex(&s, "").await["activeAccountId"], "c2");
        s.account_codex.clear_refusal("c1");
        s.account_codex.refuse("c1", Some(chrono::Utc::now().timestamp() + 3600));
        assert_eq!(codex(&s, "").await["activeAccountId"], "c2");
        s.account_codex.refuse("c2", Some(chrono::Utc::now().timestamp() + 3600));
        assert_eq!(codex(&s, "").await["activeAccountId"], "c1");
        assert_eq!(s.account_codex.usage_reads(), 0, "a peek reads no quota");
    }

    /// The `~/.codex` login is reported only when no account is managed, or every one is switched off.
    #[tokio::test]
    async fn codex_usage_falls_back_to_the_codex_login_only_with_no_enabled_account() {
        let tmp = tempfile::tempdir().unwrap();
        let s = crate::test_server(tmp.path());
        s.account_codex.set_quota("", codex_quota("", 0.3));
        assert_eq!(codex(&s, "&session=new").await["sevenDay"], 0.3);
        codex_accounts(&s, &[("c0", "disabled")]).await;
        assert_eq!(codex(&s, "").await["sevenDay"], 0.3);
        // A disabled account bound to the chat is still that chat's account.
        exec(&s, &["INSERT INTO managed_session_accounts(session,provider,account) VALUES('S','codex','c0')"]).await;
        s.account_codex.set_quota("c0", codex_quota("c0", 0.6));
        assert_eq!(codex(&s, "&session=S").await["sevenDay"], 0.6);
    }

    /// TS `?refresh=1`: every managed account is read live — not the `~/.codex` login, which is read only when no
    /// account is managed.
    #[tokio::test]
    async fn a_codex_refresh_reads_every_account_and_not_the_login() {
        let tmp = tempfile::tempdir().unwrap();
        let s = crate::test_server(tmp.path());
        s.account_codex.set_quota("", codex_quota("", 0.3));
        codex(&s, "&refresh=1").await;
        assert_eq!(s.account_codex.usage_reads(), 1, "no account managed: the login is read");
        codex_accounts(&s, &[("c0", "active"), ("c1", "active")]).await;
        s.account_codex.set_quota("c0", codex_quota("c0", 0.2));
        s.account_codex.set_quota("c1", codex_quota("c1", 0.4));
        exec(&s, &["INSERT INTO managed_session_accounts(session,provider,account) VALUES('S','codex','c0')"]).await;
        assert_eq!(codex(&s, "&session=S&refresh=1").await["sevenDay"], 0.2);
        assert_eq!(s.account_codex.usage_reads(), 3, "c0 and c1 read once each, the login not again");
    }
}
