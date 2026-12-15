//! TS's shared usage layer (`services/provider-usage/`) for Codex: `getOrFetchUsage`, `refreshUsage`, the snapshot store
//! and the background sweep over `codexUsageSource`.
//!
//! Reads never wait on Codex when anything is known: memory first (5 minutes, a failure 30 s), then the newest stored
//! snapshot, and only then an app-server. The sweep keeps memory warm at start and every 5 minutes, so a read finds a
//! value. A failed read keeps answering the last stored reading.
use super::{codex_accounts, store};
use crate::{api, antigravity::usage as snapshots, Server};
use rusqlite::{Connection, OptionalExtension};
use serde_json::{json, Value};
use std::{
    collections::{HashMap, HashSet},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

const PROVIDER: &str = "codex";
/// TS `AMBIENT_ACCOUNT_KEY`: the `~/.codex` login, read when no Codex account is managed.
pub(crate) const AMBIENT: &str = "";
/// TS `USAGE_CACHE_TTL_MS`.
const USAGE_TTL: Duration = Duration::from_secs(300);
/// TS `USAGE_FAILURE_TTL_MS`.
const FAILURE_TTL: Duration = Duration::from_secs(30);
/// TS `FETCH_TIMEOUT_MS`.
const FETCH_TIMEOUT: Duration = Duration::from_secs(20);
/// TS `DEFAULT_POLL_INTERVAL_MS`.
pub(crate) const POLL_INTERVAL: Duration = Duration::from_secs(300);
/// TS `ACCOUNT_STAGGER_MS`.
const ACCOUNT_STAGGER: Duration = Duration::from_secs(1);

/// TS `usage-memory-cache.ts` plus `refreshUsage`'s in-flight map, per Codex account.
#[derive(Default)]
pub(crate) struct Cache {
    /// `None` is a remembered failure.
    entries: Mutex<HashMap<String, (Option<Value>, Instant)>>,
    /// One read per account at a time: when the last one ended and what it answered. A caller that waited behind a
    /// read takes that read's answer (TS's callers share the fetch in flight).
    slots: Mutex<HashMap<String, Arc<tokio::sync::Mutex<Option<(Instant, Value)>>>>>,
    /// Accounts whose last read failed, so only a change is logged (TS `failing`).
    failing: Mutex<HashSet<String>>,
}

impl Cache {
    fn fresh(&self, id: &str) -> Option<Value> {
        let entries = self.entries.lock().unwrap();
        entries.get(id).filter(|(_, expiry)| Instant::now() < *expiry).and_then(|(usage, _)| usage.clone())
    }
    fn recently_failed(&self, id: &str) -> bool {
        let entries = self.entries.lock().unwrap();
        entries.get(id).is_some_and(|(usage, expiry)| usage.is_none() && Instant::now() < *expiry)
    }
    fn set(&self, id: &str, usage: Value) {
        self.entries.lock().unwrap().insert(id.to_owned(), (Some(usage), Instant::now() + USAGE_TTL));
    }
    fn set_failed(&self, id: &str) {
        self.entries.lock().unwrap().insert(id.to_owned(), (None, Instant::now() + FAILURE_TTL));
    }
    /// TS `invalidateUsage`: memory only, so the next read takes the stored snapshot.
    #[cfg(test)]
    pub(crate) fn forget(&self, id: &str) {
        self.entries.lock().unwrap().remove(id);
    }
    fn slot(&self, id: &str) -> Arc<tokio::sync::Mutex<Option<(Instant, Value)>>> {
        self.slots.lock().unwrap().entry(id.to_owned()).or_default().clone()
    }
}

fn is_empty(v: &Value) -> bool {
    v.as_object().is_none_or(|m| m.is_empty())
}

/// TS `getOrFetchUsage`: memory, else the stored snapshot (held in memory from then on), else a read unless one just
/// failed.
pub(crate) async fn get_or_fetch(s: &Server, id: &str) -> Value {
    #[cfg(test)]
    if s.account_codex.take_changed_quota(id) {
        return refresh(s, id).await;
    }
    let cache = &s.account_codex.usage;
    if let Some(known) = cache.fresh(id).filter(|v| !is_empty(v)) {
        return known;
    }
    if let Some(stored) = read_stored(s, id).await.filter(|v| !is_empty(v)) {
        cache.set(id, stored.clone());
        return stored;
    }
    if cache.recently_failed(id) {
        return json!({});
    }
    refresh(s, id).await
}

/// TS `refreshUsage`: read the account now, cache and store it. A failure is remembered for 30 s and answered with
/// the last stored reading (or `{}`); concurrent callers share one read.
pub(crate) async fn refresh(s: &Server, id: &str) -> Value {
    #[cfg(test)]
    s.account_codex.take_changed_quota(id);
    let asked = Instant::now();
    let slot = s.account_codex.usage.slot(id);
    let mut last = slot.lock().await;
    if let Some((_, usage)) = last.as_ref().filter(|(ended, _)| *ended >= asked) {
        return usage.clone();
    }
    let cache = &s.account_codex.usage;
    let usage = match tokio::time::timeout(FETCH_TIMEOUT, fetch(s, id)).await.unwrap_or_else(|_| Err(format!("codex usage fetch timed out after {}ms", FETCH_TIMEOUT.as_millis()))) {
        Ok(mut usage) => {
            usage["lastFetchedAt"] = json!(chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis,true));
            cache.set(id, usage.clone());
            let (owned, stored) = (id.to_owned(), usage.clone());
            let _ = api::db(s.clone(), move |db| Ok(write_stored_db(db, &owned, &stored)?)).await;
            if cache.failing.lock().unwrap().remove(id) {
                log_info!("usage", "codex/{}: usage readable again", name(id));
            }
            usage
        }
        Err(e) => {
            cache.set_failed(id);
            if cache.failing.lock().unwrap().insert(id.to_owned()) {
                log_warn!("usage", "codex/{}: {e}", name(id));
            }
            read_stored(s, id).await.unwrap_or_else(|| json!({}))
        }
    };
    *last = Some((Instant::now(), usage.clone()));
    usage
}

fn name(id: &str) -> &str {
    if id.is_empty() { "ambient" } else { id }
}

/// TS `codexUsageSource.fetch`: the ambient `~/.codex` login, or one managed account (an account removed since it was
/// listed is a failure, so nothing is stored for it).
async fn fetch(s: &Server, id: &str) -> Result<Value, String> {
    #[cfg(test)]
    return codex_accounts::test_read(s, id).await;
    #[cfg(not(test))]
    {
        if id == AMBIENT {
            let cwd = s.home.join("one-shot");
            std::fs::create_dir_all(&cwd).map_err(|e| e.to_string())?;
            let mut cli = crate::codex::Client::open(&cwd).await.map_err(|e| e.to_string())?;
            let read = cli.request("account/rateLimits/read", json!({})).await;
            cli.close().await;
            return Ok(crate::chat::codex_usage::quota(&read.map_err(|e| e.to_string())?));
        }
        let owned = id.to_owned();
        let account = api::db(s.clone(), move |db| store::account(db, "codex", &owned))
            .await
            .map_err(|e| e.1)?
            .ok_or_else(|| format!("codex account {id} no longer exists"))?;
        codex_accounts::quota(&account).await.map_err(|e| e.1)
    }
}

/// TS `sweepSource`: every Codex account in turn (or the ambient login when none is managed), a second apart.
pub(crate) async fn sweep(s: &Server) {
    let ids: Vec<String> = match api::db(s.clone(), |db| store::all(db, "codex")).await {
        Ok(rows) if !rows.is_empty() => rows.iter().filter_map(|a| a["id"].as_str().map(str::to_owned)).collect(),
        Ok(_) => vec![AMBIENT.to_owned()],
        Err(_) => return,
    };
    for (i, id) in ids.iter().enumerate() {
        if i > 0 {
            tokio::time::sleep(ACCOUNT_STAGGER).await;
        }
        refresh(s, id).await;
    }
}

/// TS `startProviderUsagePolling` for Codex: sweep at once, then `interval` after each pass ends.
pub(crate) async fn poll(s: Server, interval: Duration) {
    loop {
        sweep(&s).await;
        tokio::time::sleep(interval).await;
    }
}

// ── The snapshot store (TS `usage-snapshot-store.ts`), rows of provider 'codex' in `claude_limit_snapshots` ──

struct Row {
    five_hour_util: Option<f64>,
    five_hour_resets_at: Option<String>,
    weekly_util: Option<f64>,
    weekly_resets_at: Option<String>,
    extra_json: Option<String>,
    recorded_at: String,
}

/// TS `getLatestSnapshotForAccount` / `getLatestLimitSnapshot` (the ambient login: the newest Codex row of any account).
fn latest(db: &Connection, id: &str) -> rusqlite::Result<Option<Row>> {
    snapshots::ensure_snapshots_table(db)?;
    let sql = "SELECT five_hour_util, five_hour_resets_at, weekly_util, weekly_resets_at, extra_json, recorded_at
               FROM claude_limit_snapshots WHERE provider = ?1 AND (?2 IS NULL OR account_id = ?2)
               ORDER BY recorded_at DESC, id DESC LIMIT 1";
    let account = (id != AMBIENT).then_some(id);
    db.query_row(sql, rusqlite::params![PROVIDER, account], |r| {
        Ok(Row {
            five_hour_util: r.get(0)?,
            five_hour_resets_at: r.get(1)?,
            weekly_util: r.get(2)?,
            weekly_resets_at: r.get(3)?,
            extra_json: r.get(4)?,
            recorded_at: r.get(5)?,
        })
    })
    .optional()
}

/// TS `snapshotToUsage` with `deserializeUsageExtra` (Codex rows carry no per-model limits).
fn to_usage(row: &Row) -> Value {
    let at = if row.recorded_at.ends_with('Z') { row.recorded_at.clone() } else { format!("{}Z", row.recorded_at.replace(' ', "T")) };
    let mut out = json!({ "lastFetchedAt": at });
    for (util, resets, hours, bucket, flat) in [
        (row.five_hour_util, &row.five_hour_resets_at, 5, "session", "fiveHour"),
        (row.weekly_util, &row.weekly_resets_at, 168, "weekly", "sevenDay"),
    ] {
        let Some(util) = util else { continue };
        let resets = resets.as_deref().unwrap_or("");
        out[bucket] = snapshots::recompute_stored_bucket(util, resets, hours);
        out[flat] = json!(util);
        if !resets.is_empty() {
            out[format!("{flat}ResetsAt")] = json!(resets);
        }
    }
    let extra = row.extra_json.as_deref().and_then(|j| serde_json::from_str::<Value>(j).ok()).unwrap_or(Value::Null);
    if extra["codexRateLimits"].is_object() { out["codexRateLimits"] = extra["codexRateLimits"].clone(); }
    if extra["resetCredits"].is_object() {
        out["resetCredits"] = extra["resetCredits"].clone();
    }
    for key in ["activeAccountId", "activeAccountLabel"] {
        if extra[key].as_str().is_some_and(|v| !v.is_empty()) {
            out[key] = extra[key].clone();
        }
    }
    out
}

/// TS `serializeUsageExtra`, for what a Codex reading carries.
fn extra_of(usage: &Value) -> Option<String> {
    let mut extra = serde_json::Map::new();
    if usage["codexRateLimits"].is_object() { extra.insert("codexRateLimits".into(), usage["codexRateLimits"].clone()); }
    if usage["resetCredits"].is_object() {
        extra.insert("resetCredits".into(), usage["resetCredits"].clone());
    }
    for key in ["activeAccountId", "activeAccountLabel"] {
        if usage[key].as_str().is_some_and(|v| !v.is_empty()) {
            extra.insert(key.into(), usage[key].clone());
        }
    }
    (!extra.is_empty()).then(|| Value::Object(extra).to_string())
}

/// TS `usageExtraSignature`: the credits left and when the next lapses, and the account.
fn signature(extra: Option<&str>) -> String {
    let e = extra.and_then(|j| serde_json::from_str::<Value>(j).ok()).unwrap_or(Value::Null);
    let credits = match e["resetCredits"].as_object() {
        Some(c) => format!("{}@{}", c.get("available").cloned().unwrap_or(Value::Null), c.get("nextExpiresAt").and_then(Value::as_str).unwrap_or("")),
        None => String::new(),
    };
    let (id, label) = (e["activeAccountId"].as_str().unwrap_or(""), e["activeAccountLabel"].as_str().unwrap_or(""));
    let account = if id.is_empty() && label.is_empty() { String::new() } else { format!("|{id}:{label}") };
    format!("|{credits}{account}|{}", e["codexRateLimits"])
}

/// TS `hasChanged`.
fn changed(usage: &Value, last: &Row, extra: Option<&str>) -> bool {
    let moved = |fresh: Option<f64>, stored: Option<f64>| fresh.is_some_and(|f| stored.is_none_or(|s| (f - s).abs() > 0.001));
    let reset_moved = |fresh: Option<&str>, stored: &Option<String>| fresh.is_some_and(|f| !f.is_empty() && f != stored.as_deref().unwrap_or(""));
    moved(usage.pointer("/session/utilization").and_then(Value::as_f64), last.five_hour_util)
        || moved(usage.pointer("/weekly/utilization").and_then(Value::as_f64), last.weekly_util)
        || reset_moved(usage.pointer("/session/resetsAt").and_then(Value::as_str), &last.five_hour_resets_at)
        || reset_moved(usage.pointer("/weekly/resetsAt").and_then(Value::as_str), &last.weekly_resets_at)
        || signature(extra) != signature(last.extra_json.as_deref())
}

/// TS `writeStoredUsage`: a row only when something moved, else the account's newest row is touched; a reading with
/// no bucket is not stored.
fn write_stored_db(db: &Connection, id: &str, usage: &Value) -> rusqlite::Result<()> {
    let any = ["session", "weekly", "weeklyOpus", "weeklySonnet", "resetCredits", "codexRateLimits"].iter().any(|k| !usage[*k].is_null())
        || usage["weeklyScoped"].as_array().is_some_and(|a| !a.is_empty());
    if !any {
        return Ok(());
    }
    let extra = extra_of(usage);
    let account = (id != AMBIENT).then_some(id);
    if let Some(last) = latest(db, id)? {
        if !changed(usage, &last, extra.as_deref()) {
            if let Some(account) = account {
                db.execute(
                    "UPDATE claude_limit_snapshots SET recorded_at = datetime('now')
                     WHERE id = (SELECT id FROM claude_limit_snapshots WHERE account_id = ?1 AND provider = ?2 ORDER BY recorded_at DESC, id DESC LIMIT 1)",
                    rusqlite::params![account, PROVIDER],
                )?;
            }
            return Ok(());
        }
    }
    db.execute(
        "INSERT INTO claude_limit_snapshots
         (provider, account_id, five_hour_util, five_hour_resets_at, weekly_util, weekly_resets_at,
          weekly_opus_util, weekly_opus_resets_at, weekly_sonnet_util, weekly_sonnet_resets_at, extra_json)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
        rusqlite::params![
            PROVIDER,
            account,
            usage.pointer("/session/utilization").and_then(Value::as_f64),
            usage.pointer("/session/resetsAt").and_then(Value::as_str),
            usage.pointer("/weekly/utilization").and_then(Value::as_f64),
            usage.pointer("/weekly/resetsAt").and_then(Value::as_str),
            usage.pointer("/weeklyOpus/utilization").and_then(Value::as_f64),
            usage.pointer("/weeklyOpus/resetsAt").and_then(Value::as_str),
            usage.pointer("/weeklySonnet/utilization").and_then(Value::as_f64),
            usage.pointer("/weeklySonnet/resetsAt").and_then(Value::as_str),
            extra,
        ],
    )?;
    // TS `cleanupOldLimitSnapshots`.
    db.execute("DELETE FROM claude_limit_snapshots WHERE recorded_at < datetime('now', '-7 days')", [])?;
    Ok(())
}

async fn read_stored(s: &Server, id: &str) -> Option<Value> {
    let owned = id.to_owned();
    api::db(s.clone(), move |db| Ok(latest(db, &owned)?.map(|r| to_usage(&r)))).await.ok().flatten()
}

pub(crate) fn stored(db: &Connection, id: &str) -> rusqlite::Result<Value> {
    Ok(latest(db, id)?.map(|row| to_usage(&row)).unwrap_or_else(|| json!({})))
}

/// A rolling notification is sparse and bucket scoped. A null reason replaces the last reason;
/// it never clears the separate durable hold. Null credit/window data does not erase known readings.
fn merge_sparse(old: &mut Value, new: &Value) {
    if let Some(fields)=new.as_object() {
        if !old.is_object() { *old=json!({}); }
        for (key,value) in fields {
            if value.is_object() { merge_sparse(&mut old[key],value); }
            else if key=="rateLimitReachedType" || !value.is_null() || old.get(key).is_none() { old[key]=value.clone(); }
        }
    }
}
pub(crate) async fn observe(s: &Server, id: &str, params: &Value) {
    let prior = s.account_codex.usage.fresh(id).or(read_stored(s,id).await).unwrap_or_else(||json!({}));
    let mut raw = prior["codexRateLimits"].clone();
    if !raw.is_object() { raw = json!({}); }
    let next = crate::chat::codex_usage::quota(params);
    let snap = &next["codexRateLimits"]["rateLimits"];
    if let Some(bucket) = snap["limitId"].as_str() {
        if !raw["rateLimitsByLimitId"].is_object() { raw["rateLimitsByLimitId"] = json!({}); }
        if raw["rateLimits"]["limitId"].as_str() == Some(bucket) {
            merge_sparse(&mut raw["rateLimits"],snap);
        }
        merge_sparse(&mut raw["rateLimitsByLimitId"][bucket],snap);
    }
    if raw["rateLimits"].is_null() { raw["rateLimits"] = snap.clone(); }
    let mut usage = crate::chat::codex_usage::quota(&raw);
    usage["activeAccountId"] = json!(id);
    s.account_codex.usage.set(id, usage.clone());
    let owned = id.to_owned();
    let _ = api::db(s.clone(), move |db| Ok(write_stored_db(db, &owned, &usage)?)).await;
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn sparse_non_primary_bucket_preserves_credits_spend_controls_and_reset() {
        let mut bucket=json!({"credits":{"hasCredits":false,"balance":"25.5"},"individualLimit":{"used":"7"},"primary":{"usedPercent":3,"resetsAt":1797930786i64},"rateLimitReachedType":"workspace_member_credits_depleted"});
        merge_sparse(&mut bucket,&json!({"credits":null,"individualLimit":null,"primary":{"usedPercent":4},"rateLimitReachedType":null}));
        assert_eq!(bucket["credits"]["balance"],"25.5");
        assert_eq!(bucket["primary"]["resetsAt"],1797930786i64);
        assert_eq!(bucket["primary"]["usedPercent"],4);
        assert!(bucket["rateLimitReachedType"].is_null());
    }
    #[test]
    fn credit_only_and_multi_bucket_readings_survive_storage_without_becoming_five_hour_limits() {
        let temp=tempfile::tempdir().unwrap();let s=crate::test_server(temp.path().to_path_buf());let db=s._db_anchor.lock().unwrap();
        let fixtures:Value=serde_json::from_str(include_str!("codex_credit_fixtures.json")).unwrap();
        let mut raw=fixtures["success"].clone();
        raw["rateLimitsByLimitId"]=json!({"premium":fixtures["depletion"]["rateLimits"]});
        raw["rateLimitsByLimitId"]["premium"]["individualLimit"]=json!({"unit":"credit","limit":"100","used":"25.5","remainingPercent":74,"resetsAt":1797930786i64});
        raw["ordinaryUsageAllowed"]=Value::Null;
        let q=crate::chat::codex_usage::quota(&raw);
        write_stored_db(&db,"fixture-account",&q).unwrap();
        assert_eq!(stored(&db,"fixture-account").unwrap()["codexRateLimits"],raw);
        let q=crate::chat::codex_usage::quota(&fixtures["depletion"]);
        write_stored_db(&db,"fixture-account",&q).unwrap();
        let restored=stored(&db,"fixture-account").unwrap();
        assert_eq!(restored["codexRateLimits"]["rateLimits"]["rateLimitReachedType"],"workspace_member_credits_depleted");
        assert!(restored.get("fiveHour").is_none());
    }

    fn server(dir: &std::path::Path) -> Server {
        let s = crate::test_server(dir);
        crate::accounts::seed_codex_account(&s, "c0", std::path::Path::new("/homes/c0"));
        s
    }
    fn weekly(used: f64) -> Value {
        json!({"sevenDay":used,"weekly":{"utilization":used,"windowHours":168.0,"resetsAt":"2026-12-14T00:00:00.000Z"},"activeAccountId":"c0","activeAccountLabel":"Work"})
    }
    fn stored_rows(s: &Server) -> Vec<(Option<String>, Option<f64>, Option<String>)> {
        let db = s._db_anchor.lock().unwrap();
        snapshots::ensure_snapshots_table(&db).unwrap();
        let mut q = db.prepare("SELECT account_id, weekly_util, extra_json FROM claude_limit_snapshots WHERE provider='codex' ORDER BY id").unwrap();
        q.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))).unwrap().map(Result::unwrap).collect()
    }
    fn weekly_of(v: &Value) -> f64 {
        v["weekly"]["utilization"].as_f64().unwrap_or(-1.0)
    }

    /// TS `getOrFetchUsage`: a reading taken within 5 minutes answers from memory, with no read.
    #[tokio::test]
    async fn a_fresh_reading_is_answered_from_memory() {
        let dir = tempfile::tempdir().unwrap();
        let s = server(dir.path());
        s.account_codex.set_quota("c0", weekly(0.25));
        assert_eq!(weekly_of(&get_or_fetch(&s, "c0").await), 0.25);
        s.account_codex.set_quota_quietly("c0", weekly(0.75));
        assert_eq!(weekly_of(&get_or_fetch(&s, "c0").await), 0.25, "still the cached reading");
        assert_eq!(s.account_codex.usage_reads(), 1);
    }

    /// Memory that lapsed (or was dropped) is answered from the stored snapshot, as TS promotes it; with nothing stored
    /// the account is read again.
    #[tokio::test]
    async fn a_lapsed_reading_is_answered_from_the_store_then_read_again_when_nothing_is_stored() {
        let dir = tempfile::tempdir().unwrap();
        let s = server(dir.path());
        s.account_codex.set_quota("c0", weekly(0.25));
        get_or_fetch(&s, "c0").await;
        s.account_codex.set_quota_quietly("c0", weekly(0.75));
        s.account_codex.usage.forget("c0");
        let stored = get_or_fetch(&s, "c0").await;
        assert_eq!(weekly_of(&stored), 0.25, "the stored snapshot, not a read");
        assert!(stored["lastFetchedAt"].as_str().is_some_and(|t| t.ends_with('Z')));
        assert_eq!(stored["activeAccountLabel"], "Work");
        assert_eq!(s.account_codex.usage_reads(), 1);

        // A server that never stored this account reads it.
        let dir = tempfile::tempdir().unwrap();
        let s = server(dir.path());
        s.account_codex.set_quota("c0", weekly(0.5));
        assert_eq!(weekly_of(&get_or_fetch(&s, "c0").await), 0.5);
        assert_eq!(s.account_codex.usage_reads(), 1);
    }

    /// TS `refreshUsage` (`/chat/usage?refresh=1`, the sweep): reads now even when memory is fresh, and stores a row
    /// only when something moved (otherwise the newest row is touched).
    #[tokio::test]
    async fn a_refresh_reads_now_and_stores_only_a_change() {
        let dir = tempfile::tempdir().unwrap();
        let s = server(dir.path());
        s.account_codex.set_quota("c0", weekly(0.25));
        get_or_fetch(&s, "c0").await;
        refresh(&s, "c0").await;
        assert_eq!(s.account_codex.usage_reads(), 2);
        assert_eq!(stored_rows(&s).len(), 1, "an unchanged reading adds no row");
        s.account_codex.set_quota_quietly("c0", weekly(0.75));
        assert_eq!(weekly_of(&refresh(&s, "c0").await), 0.75);
        assert_eq!(weekly_of(&get_or_fetch(&s, "c0").await), 0.75, "the refresh is what memory now holds");
        let rows = stored_rows(&s);
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[1].0.as_deref(), Some("c0"));
        assert_eq!(rows[1].1, Some(0.75));
        assert_eq!(rows[1].2.as_deref(), Some(r#"{"activeAccountId":"c0","activeAccountLabel":"Work"}"#));
    }

    /// TS: a failed read answers the last stored reading, and is remembered for 30 s so the next reads do not ask again.
    #[tokio::test]
    async fn a_failed_read_keeps_the_last_stored_reading() {
        let dir = tempfile::tempdir().unwrap();
        let s = server(dir.path());
        s.account_codex.set_quota("c0", weekly(0.25));
        get_or_fetch(&s, "c0").await;
        s.account_codex.fail_reads("c0");
        assert_eq!(weekly_of(&refresh(&s, "c0").await), 0.25, "the stored reading, not {{}}");
        assert_eq!(weekly_of(&get_or_fetch(&s, "c0").await), 0.25);
        assert_eq!(s.account_codex.usage_reads(), 2, "the failure is not retried on the next read");
        assert_eq!(stored_rows(&s).len(), 1, "a failure stores nothing");

        // With nothing stored, a failure answers {} and is not retried within 30 s.
        let dir = tempfile::tempdir().unwrap();
        let s = server(dir.path());
        s.account_codex.fail_reads("c0");
        assert_eq!(get_or_fetch(&s, "c0").await, json!({}));
        assert_eq!(get_or_fetch(&s, "c0").await, json!({}));
        assert_eq!(s.account_codex.usage_reads(), 1);
    }

    /// TS's in-flight map: callers asking while a read runs share it.
    #[tokio::test]
    async fn concurrent_reads_of_one_account_share_one_read() {
        let dir = tempfile::tempdir().unwrap();
        let s = server(dir.path());
        s.account_codex.set_quota("c0", weekly(0.25));
        s.account_codex.set_read_delay(50);
        let (a, b, c) = tokio::join!(get_or_fetch(&s, "c0"), refresh(&s, "c0"), refresh(&s, "c0"));
        assert!([a, b, c].iter().all(|v| weekly_of(v) == 0.25));
        assert_eq!(s.account_codex.usage_reads(), 1);
    }

    /// The stored row round-trips what a Codex reading carries: both windows, the reset credits and the account.
    #[test]
    fn a_stored_row_reads_back_both_windows_and_the_reset_credits() {
        let db = Connection::open_in_memory().unwrap();
        let usage = json!({"fiveHour":0.1,"sevenDay":0.4,
            "session":{"utilization":0.1,"resetsAt":"2099-01-01T05:00:00.000Z"},
            "weekly":{"utilization":0.4,"resetsAt":"2099-01-07T00:00:00.000Z"},
            "resetCredits":{"available":2,"nextExpiresAt":"2099-02-01T00:00:00.000Z","nextCreditId":"r1"},
            "activeAccountId":"c0","activeAccountLabel":"Work"});
        write_stored_db(&db, "c0", &usage).unwrap();
        let back = to_usage(&latest(&db, "c0").unwrap().unwrap());
        assert_eq!(back["fiveHour"], 0.1);
        assert_eq!(back["sevenDayResetsAt"], "2099-01-07T00:00:00.000Z");
        assert_eq!(back["session"]["windowHours"], 5);
        assert_eq!(back["weekly"]["windowHours"], 168);
        assert_eq!(back["resetCredits"]["nextCreditId"], "r1");
        assert_eq!(back["activeAccountLabel"], "Work");
        // The ambient login reads the newest Codex row of any account; another provider's rows are not Codex's.
        assert_eq!(to_usage(&latest(&db, AMBIENT).unwrap().unwrap())["sevenDay"], 0.4);
        assert!(latest(&db, "c1").unwrap().is_none());
        // A credit spent is a change, even with the same figures.
        let mut spent = usage.clone();
        spent["resetCredits"]["available"] = json!(1);
        write_stored_db(&db, "c0", &spent).unwrap();
        write_stored_db(&db, "c0", &json!({})).unwrap();
        let rows: i64 = db.query_row("SELECT count(*) FROM claude_limit_snapshots", [], |r| r.get(0)).unwrap();
        assert_eq!(rows, 2, "the spent credit is a row; an empty reading is not");
    }

    /// The table is shared: Claude and Antigravity rows are never read as Codex's, and a Codex row as TS wrote it (an
    /// import) reads back with its reset credits and account.
    #[test]
    fn only_codex_rows_are_read_and_a_ts_row_reads_back() {
        let db = Connection::open_in_memory().unwrap();
        snapshots::ensure_snapshots_table(&db).unwrap();
        db.execute_batch(
            r#"INSERT INTO claude_limit_snapshots(provider, account_id, weekly_util, recorded_at) VALUES
                 ('claude', 'c0', 0.9, datetime('now')), ('antigravity', NULL, 0.8, datetime('now'));
               INSERT INTO claude_limit_snapshots(provider, account_id, five_hour_util, five_hour_resets_at, weekly_util, weekly_resets_at, extra_json, recorded_at)
               VALUES ('codex', 'c0', 0.05, '2099-01-01T05:00:00.000Z', 0.25, '2099-01-07T00:00:00.000Z',
                 '{"resetCredits":{"available":1,"nextExpiresAt":"2099-02-01T00:00:00.000Z","title":"Reset","nextCreditId":"r1","credits":[{"id":"r1","title":"Reset","expiresAt":"2099-02-01T00:00:00.000Z"}]},"activeAccountId":"c0","activeAccountLabel":"Work"}',
                 datetime('now', '-1 hour'));"#,
        )
        .unwrap();
        let read = to_usage(&latest(&db, "c0").unwrap().unwrap());
        assert_eq!(read["sevenDay"], 0.25, "the Codex row, not the newer Claude one");
        assert_eq!(read["fiveHour"], 0.05);
        assert!(read["lastFetchedAt"].as_str().is_some_and(|t| t.ends_with('Z') && t.contains('T')));
        assert_eq!(read["resetCredits"]["credits"][0]["id"], "r1");
        assert_eq!(read["activeAccountLabel"], "Work");
        assert_eq!(to_usage(&latest(&db, AMBIENT).unwrap().unwrap())["sevenDay"], 0.25, "the login: Codex rows only");
        // An unchanged reading as TS shaped it adds no row.
        write_stored_db(&db, "c0", &read).unwrap();
        let codex: i64 = db.query_row("SELECT count(*) FROM claude_limit_snapshots WHERE provider='codex'", [], |r| r.get(0)).unwrap();
        assert_eq!(codex, 1);
    }

    /// TS `startProviderUsagePolling`: the server sweeps Codex at start, every account in turn, into the store.
    #[tokio::test]
    async fn the_server_sweeps_every_codex_account_at_start() {
        let dir = tempfile::tempdir().unwrap();
        let s = server(dir.path());
        crate::accounts::seed_codex_account(&s, "c1", std::path::Path::new("/homes/c1"));
        s.account_codex.set_quota("c0", weekly(0.25));
        s.account_codex.set_quota("c1", weekly(0.5));
        crate::spawn_usage_pollers(&s);
        let deadline = Instant::now() + Duration::from_secs(10);
        while stored_rows(&s).len() < 2 {
            assert!(Instant::now() < deadline, "the poller stored {:?}", stored_rows(&s));
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        let rows = stored_rows(&s);
        assert_eq!((rows[0].0.as_deref(), rows[1].0.as_deref()), (Some("c0"), Some("c1")));
    }

    /// With no managed account the sweep reads the ambient `~/.codex` login.
    #[tokio::test]
    async fn with_no_codex_account_the_sweep_reads_the_ambient_login() {
        let dir = tempfile::tempdir().unwrap();
        let s = crate::test_server(dir.path());
        s.account_codex.set_quota_quietly(AMBIENT, json!({"sevenDay":0.3,"weekly":{"utilization":0.3,"resetsAt":""}}));
        sweep(&s).await;
        assert_eq!(stored_rows(&s), vec![(None, Some(0.3), None)]);
        assert_eq!(weekly_of(&get_or_fetch(&s, AMBIENT).await), 0.3);
        assert_eq!(s.account_codex.usage_reads(), 1);
    }
}
