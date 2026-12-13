//! Per-account usage caps: a 5-hour, a weekly and (Claude) a Fable weekly ceiling, in whole percent, that PPM will not
//! spend an account past. Meant for accounts borrowed from someone else, who still needs what is left of them.
//!
//! The caps live in the account's own record (`usageCaps`, like Codex's `dailyGuardEnabled`); a missing value is 100,
//! and a cap of 100 changes nothing — the router's own 95 % / 100 % rules still apply. Below 100 an account at its cap
//! is left out of every pick (new chats, the next turn of a chat on it, retries, one-shots, a manual switch), and a
//! chat already on it moves at its next turn, never during one.
//!
//! A reading can be minutes old (the sweep runs every 5 minutes, longer under a 429), and a turn started now spends
//! before PPM sees it. So for a cap below 100 the decision is made on a projection: the last reading plus the recent
//! rate of rise over the reading's age and one more sweep interval. When only the projection crosses the cap
//! (`early`), the caller re-reads that one account before refusing (`reread_due`).
use rusqlite::Connection;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::{LazyLock, Mutex};

/// One sweep interval: how long a turn started now runs before PPM would see its effect.
const LOOK_AHEAD_MIN: f64 = 5.0;
/// Readings this far back may give the rate.
const RATE_SPAN_MS: i64 = 60 * 60_000;
/// Two readings closer than this give no rate (noise).
const RATE_MIN_GAP_MS: i64 = 2 * 60_000;
/// With no rate, a reading older than this is padded by `FLAT_MARGIN` points.
const FLAT_MARGIN_AFTER_MIN: f64 = 10.0;
const FLAT_MARGIN: f64 = 3.0;
/// A reset time this close to another names the same window.
const SAME_WINDOW_MS: i64 = 90_000;
/// How often one account may be re-read because it sits near its cap.
const REREAD_GAP: std::time::Duration = std::time::Duration::from_secs(60);
/// A reading older than this is worth re-reading before an early refusal.
const REREAD_AFTER_MS: i64 = 60_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Window {
    Session,
    Weekly,
    Fable,
}

impl Window {
    pub(crate) fn key(self) -> &'static str {
        match self {
            Window::Session => "session",
            Window::Weekly => "weekly",
            Window::Fable => "fable",
        }
    }
    pub(crate) fn label(self) -> &'static str {
        match self {
            Window::Session => "5-hour",
            Window::Weekly => "weekly",
            Window::Fable => "Fable weekly",
        }
    }
}

/// An account's caps, whole percent, 100 when unset.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Caps {
    pub session: u8,
    pub weekly: u8,
    pub fable: u8,
}

impl Caps {
    pub(crate) fn of(record: &Value) -> Caps {
        let get = |k: &str| record["usageCaps"][k].as_u64().filter(|v| (1..=100).contains(v)).map_or(100, |v| v as u8);
        Caps { session: get("session"), weekly: get("weekly"), fable: get("fable") }
    }
    fn get(&self, w: Window) -> u8 {
        match w {
            Window::Session => self.session,
            Window::Weekly => self.weekly,
            Window::Fable => self.fable,
        }
    }
    /// Any cap below 100: only then is the account checked at all.
    pub(crate) fn any(&self) -> bool {
        self.session < 100 || self.weekly < 100 || self.fable < 100
    }
}

/// Merges `patch` (`{"session": 95, "weekly": null, ...}`) into `record["usageCaps"]`. `null` puts a window back to
/// 100. Codex has no Fable window (`fable_allowed`).
pub(crate) fn apply_patch(record: &mut Value, patch: &Value, fable_allowed: bool) -> Result<(), String> {
    let Some(map) = patch.as_object() else {
        return Err("usageCaps must be an object".into());
    };
    let mut caps = record["usageCaps"].as_object().cloned().unwrap_or_default();
    for (k, v) in map {
        if !matches!(k.as_str(), "session" | "weekly") && !(fable_allowed && k == "fable") {
            return Err(format!("usageCaps.{k} is not a cap this account has"));
        }
        if v.is_null() {
            caps.remove(k);
            continue;
        }
        let Some(n) = v.as_u64().filter(|n| (1..=100).contains(n)) else {
            return Err(format!("usageCaps.{k} must be a whole number from 1 to 100"));
        };
        if n == 100 {
            caps.remove(k);
        } else {
            caps.insert(k.clone(), json!(n));
        }
    }
    if caps.is_empty() {
        if let Some(o) = record.as_object_mut() {
            o.remove("usageCaps");
        }
    } else {
        record["usageCaps"] = Value::Object(caps);
    }
    Ok(())
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Bucket {
    /// 0–1.
    pub util: f64,
    pub resets_ms: Option<i64>,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Sample {
    pub at_ms: i64,
    pub session: Option<Bucket>,
    pub weekly: Option<Bucket>,
    pub fable: Option<Bucket>,
}

impl Sample {
    fn bucket(&self, w: Window) -> Option<Bucket> {
        match w {
            Window::Session => self.session,
            Window::Weekly => self.weekly,
            Window::Fable => self.fable,
        }
    }
}

fn parse_ms(text: &str) -> Option<i64> {
    if text.is_empty() {
        return None;
    }
    if let Ok(t) = chrono::DateTime::parse_from_rfc3339(text) {
        return Some(t.timestamp_millis());
    }
    // SQLite's `CURRENT_TIMESTAMP` / `datetime('now')`: UTC with no zone.
    chrono::NaiveDateTime::parse_from_str(text, "%Y-%m-%d %H:%M:%S").ok().map(|t| t.and_utc().timestamp_millis())
}

fn bucket_of(v: &Value) -> Option<Bucket> {
    let util = v["utilization"].as_f64()?;
    Some(Bucket { util, resets_ms: v["resetsAt"].as_str().and_then(parse_ms) })
}

/// A stored reading (`session`, `weekly`, `weeklyScoped[]`) taken at `at_ms`.
pub(crate) fn sample_of(usage: &Value, at_ms: i64) -> Sample {
    let fable = usage["weeklyScoped"]
        .as_array()
        .and_then(|b| b.iter().find(|b| b["label"].as_str().is_some_and(|l| l.eq_ignore_ascii_case("fable"))))
        .and_then(bucket_of);
    Sample { at_ms, session: bucket_of(&usage["session"]), weekly: bucket_of(&usage["weekly"]), fable }
}

/// Why an account is held back.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct CapBlock {
    pub window: Window,
    pub cap: u8,
    /// Percent, as last read.
    pub used: f64,
    /// Percent, projected to the next reading.
    pub projected: f64,
    /// Percentage points per minute, when two readings gave one.
    pub rate: Option<f64>,
    /// Minutes since the reading.
    pub age_min: f64,
    pub resets_ms: Option<i64>,
    /// Only the projection crossed the cap, not the reading itself.
    pub early: bool,
}

/// The rate of rise of window `w`, in points per minute, from the oldest reading of the same window within the last
/// hour that is at least 2 minutes older than `newest`. Never negative: a 5-hour window falls as old use drops out.
fn rate(w: Window, newest: &Sample, history: &[Sample]) -> Option<f64> {
    let now_b = newest.bucket(w)?;
    let same = |b: &Bucket| match (b.resets_ms, now_b.resets_ms) {
        (Some(a), Some(c)) => (a - c).abs() <= SAME_WINDOW_MS,
        (None, None) => true,
        _ => false,
    };
    let older = history
        .iter()
        .filter(|s| s.at_ms <= newest.at_ms - RATE_MIN_GAP_MS && s.at_ms >= newest.at_ms - RATE_SPAN_MS)
        .filter_map(|s| s.bucket(w).filter(same).map(|b| (s.at_ms, b)))
        .min_by_key(|(at, _)| *at)?;
    let minutes = (newest.at_ms - older.0) as f64 / 60_000.0;
    Some(((now_b.util - older.1.util) * 100.0 / minutes).max(0.0))
}

fn window_block(w: Window, cap: u8, newest: &Sample, history: &[Sample], now_ms: i64) -> Option<CapBlock> {
    if cap >= 100 {
        return None;
    }
    let b = newest.bucket(w)?;
    // A window that has reset since the reading is empty until it is read again.
    if b.resets_ms.is_some_and(|r| r <= now_ms) {
        return None;
    }
    let used = b.util * 100.0;
    let age_min = ((now_ms - newest.at_ms).max(0)) as f64 / 60_000.0;
    let cap_f = f64::from(cap);
    let r = rate(w, newest, history);
    let projected = match r {
        Some(r) => used + r * (age_min + LOOK_AHEAD_MIN),
        None if age_min > FLAT_MARGIN_AFTER_MIN => used + FLAT_MARGIN,
        None => used,
    };
    // Whole percent, as the bars show it: 94.6 % reads as 95 and is at a 95 cap.
    let reached = used.round() >= cap_f;
    if !reached && projected < cap_f {
        return None;
    }
    Some(CapBlock { window: w, cap, used, projected, rate: r, age_min, resets_ms: b.resets_ms, early: !reached })
}

/// What holds the account back, if anything: of the windows over their cap, the one that resets last (the account
/// is free only once every one of them is). The Fable window counts only for a Fable turn.
pub(crate) fn verdict(caps: &Caps, newest: Option<&Sample>, history: &[Sample], now_ms: i64, fable_turn: bool) -> Option<CapBlock> {
    let newest = newest?;
    if !caps.any() {
        return None;
    }
    let windows: &[Window] = if fable_turn { &[Window::Session, Window::Weekly, Window::Fable] } else { &[Window::Session, Window::Weekly] };
    windows
        .iter()
        .filter_map(|w| window_block(*w, caps.get(*w), newest, history, now_ms))
        .max_by_key(|b| b.resets_ms.unwrap_or(i64::MAX))
}

/// "back 21:40" / "back Mon 07:00", in the server's local time.
fn back_at(resets_ms: Option<i64>, now_ms: i64) -> Option<String> {
    use chrono::TimeZone;
    let at = chrono::Local.timestamp_millis_opt(resets_ms?).single()?;
    Some(if resets_ms? - now_ms < 20 * 3_600_000 { at.format("%H:%M").to_string() } else { at.format("%a %H:%M").to_string() })
}

/// One account's line: "Lan: weekly cap 95% (96% used, back Mon 07:00)".
pub(crate) fn describe(label: &str, b: &CapBlock, now_ms: i64) -> String {
    let mut parts = vec![format!("{}% used", b.used.round())];
    if b.early {
        match b.rate {
            Some(r) => parts.push(format!("rising {r:.1}%/min, held back early")),
            None => parts.push("reading is old, held back early".into()),
        }
    }
    if let Some(back) = back_at(b.resets_ms, now_ms) {
        parts.push(format!("back {back}"));
    }
    format!("{label}: {} cap {}% ({})", b.window.label(), b.cap, parts.join(", "))
}

/// The refusal when no account of `provider` is under its caps. Its first line is the turn-stop bar's headline.
pub(crate) fn refusal_message(provider: &str, blocked: &[(String, CapBlock)], now_ms: i64) -> String {
    let lines: Vec<String> = blocked.iter().map(|(label, b)| describe(label, b, now_ms)).collect();
    format!("Every {provider} account is at its usage cap.\n{}. Raise a cap in Settings → Accounts, or wait.", lines.join("; "))
}

/// The status a refused turn carries: the chat shows `error_accounts_capped` for it.
pub(crate) const REFUSAL_STATUS: axum::http::StatusCode = axum::http::StatusCode::CONFLICT;
pub(crate) const STOP_SUBTYPE: &str = "error_accounts_capped";

pub(crate) fn refusal(provider: &str, blocked: &[(String, CapBlock)], now_ms: i64) -> crate::api::Failure {
    crate::api::Failure(REFUSAL_STATUS, refusal_message(provider, blocked, now_ms))
}

pub(crate) fn is_refusal(f: &crate::api::Failure) -> bool {
    f.0 == REFUSAL_STATUS && f.1.contains("account is at its usage cap.")
}

fn block_json(b: &CapBlock, label: &str, now_ms: i64) -> Value {
    json!({
        "window": b.window.key(), "cap": b.cap, "used": (b.used * 10.0).round() / 10.0,
        "projected": (b.projected * 10.0).round() / 10.0, "rate": b.rate.map(|r| (r * 100.0).round() / 100.0),
        "ageMinutes": (b.age_min * 10.0).round() / 10.0, "early": b.early,
        "resetsAt": b.resets_ms.and_then(|ms| chrono::DateTime::from_timestamp_millis(ms)).map(|t| t.to_rfc3339_opts(chrono::SecondsFormat::Secs, true)),
        "message": describe(label, b, now_ms),
    })
}

/// `capState` for the account card: what holds it back for every turn, and what holds it back for Fable turns only.
pub(crate) fn state_json(record: &Value, newest: Option<&Sample>, history: &[Sample], now_ms: i64) -> Value {
    let caps = Caps::of(record);
    let label = record["label"].as_str().or(record["email"].as_str()).unwrap_or("This account");
    let all = verdict(&caps, newest, history, now_ms, false);
    let fable = if all.is_none() { verdict(&caps, newest, history, now_ms, true).filter(|b| b.window == Window::Fable) } else { None };
    json!({
        "blocked": all.as_ref().map(|b| block_json(b, label, now_ms)),
        "fableBlocked": fable.as_ref().map(|b| block_json(b, label, now_ms)),
    })
}

/// A model id that runs on the Fable weekly limit.
pub(crate) fn is_fable_model(model: Option<&str>) -> bool {
    model.is_some_and(|m| m.to_ascii_lowercase().contains("fable"))
}

// ---- Readings from the database ----------------------------------------------------------------------------------

const HISTORY_ROWS: i64 = 16;

/// A Claude account's newest reading and the ones before it, newest first (`managed_usage`, one row per sample).
pub(crate) fn claude_samples(db: &Connection, id: &str) -> rusqlite::Result<Vec<Sample>> {
    let mut stmt = db.prepare("SELECT recorded_at, usage FROM managed_usage WHERE account_id=? ORDER BY id DESC LIMIT ?")?;
    let rows = stmt.query_map(rusqlite::params![id, HISTORY_ROWS], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?;
    let mut out = Vec::new();
    for row in rows {
        let (recorded, raw) = row?;
        let Ok(usage) = serde_json::from_str::<Value>(&raw) else { continue };
        let Some(at) = usage["lastFetchedAt"].as_str().and_then(parse_ms).or_else(|| parse_ms(&recorded)) else { continue };
        out.push(sample_of(&usage, at));
    }
    Ok(out)
}

/// A Codex account's stored readings, newest first (`claude_limit_snapshots`, provider `codex`). A run of unchanged
/// readings is one row whose `recorded_at` moves forward, so the newest row's time is the last read.
pub(crate) fn codex_samples(db: &Connection, id: &str) -> rusqlite::Result<Vec<Sample>> {
    crate::antigravity::usage::ensure_snapshots_table(db)?;
    let mut stmt = db.prepare(
        "SELECT recorded_at, five_hour_util, five_hour_resets_at, weekly_util, weekly_resets_at FROM claude_limit_snapshots
         WHERE provider='codex' AND account_id=? ORDER BY recorded_at DESC, id DESC LIMIT ?",
    )?;
    let rows = stmt.query_map(rusqlite::params![id, HISTORY_ROWS], |r| {
        Ok((r.get::<_, String>(0)?, r.get::<_, Option<f64>>(1)?, r.get::<_, Option<String>>(2)?, r.get::<_, Option<f64>>(3)?, r.get::<_, Option<String>>(4)?))
    })?;
    let mut out = Vec::new();
    for row in rows {
        let (recorded, fh, fh_reset, wk, wk_reset) = row?;
        let Some(at) = parse_ms(&recorded) else { continue };
        let b = |u: Option<f64>, r: Option<String>| u.map(|util| Bucket { util, resets_ms: r.as_deref().and_then(parse_ms) });
        out.push(Sample { at_ms: at, session: b(fh, fh_reset), weekly: b(wk, wk_reset), fable: None });
    }
    Ok(out)
}

fn samples(db: &Connection, provider: &str, id: &str) -> Vec<Sample> {
    let read = if provider == "codex" { codex_samples(db, id) } else { claude_samples(db, id) }; // provider-lint: allow(accounts are Claude/Codex only, no agy/cursor accounts)
    read.unwrap_or_default()
}

/// What holds `record` back now, from its stored readings. Unset caps cost no read.
pub(crate) fn block_for(db: &Connection, provider: &str, record: &Value, now_ms: i64, fable_turn: bool) -> Option<CapBlock> {
    let caps = Caps::of(record);
    if !caps.any() {
        return None;
    }
    let s = samples(db, provider, record["id"].as_str().unwrap_or_default());
    verdict(&caps, s.first(), s.get(1..).unwrap_or(&[]), now_ms, fable_turn)
}

/// `capState` of `record` from its stored readings.
pub(crate) fn state_for(db: &Connection, provider: &str, record: &Value, now_ms: i64) -> Value {
    if !Caps::of(record).any() {
        return json!({"blocked": null, "fableBlocked": null});
    }
    let s = samples(db, provider, record["id"].as_str().unwrap_or_default());
    state_json(record, s.first(), s.get(1..).unwrap_or(&[]), now_ms)
}

/// The label a refusal names an account by.
pub(crate) fn label_of(record: &Value) -> String {
    record["label"].as_str().filter(|l| !l.trim().is_empty()).or(record["email"].as_str()).map(str::to_owned).unwrap_or_else(|| record["id"].as_str().unwrap_or("").chars().take(8).collect())
}

// ---- Re-reading an account near its cap --------------------------------------------------------------------------

static REREAD: LazyLock<Mutex<HashMap<String, std::time::Instant>>> = LazyLock::new(Default::default);

/// Whether `block` came from the projection on a reading old enough to be worth refreshing, and the account has not
/// been re-read in the last minute. Claims the slot when it answers true.
pub(crate) fn reread_due(provider: &str, id: &str, block: &CapBlock) -> bool {
    if !block.early || block.age_min * 60_000.0 < REREAD_AFTER_MS as f64 {
        return false;
    }
    let mut map = REREAD.lock().unwrap();
    let key = format!("{provider}/{id}");
    if map.get(&key).is_some_and(|at| at.elapsed() < REREAD_GAP) {
        return false;
    }
    map.insert(key, std::time::Instant::now());
    true
}

/// Re-reads every Claude account that is held back only by a projection on an old reading, so the pick that follows
/// decides on fresh numbers. A token cooling down after a 429 is not asked.
pub(crate) async fn reread_claude_near_line(s: &crate::Server, fable_turn: bool) {
    let now = chrono::Utc::now().timestamp_millis();
    let due = crate::api::db(s.clone(), move |db| {
        let mut due = Vec::new();
        for a in super::store::all(db, "claude")? {
            if a["status"] == "disabled" || a["reauthRequired"] == true {
                continue;
            }
            let id = a["id"].as_str().unwrap_or_default().to_owned();
            if let Some(b) = block_for(db, "claude", &a, now, fable_turn) {
                if reread_due("claude", &id, &b) {
                    due.push(id);
                }
            }
        }
        Ok(due)
    })
    .await
    .unwrap_or_default();
    for id in due {
        if let Some(token) = super::claude_usage::access_token(s.clone(), id.clone()).await {
            if super::claude_usage::cooling_down(&token).is_some() {
                continue;
            }
        }
        let _ = super::claude_usage::sample(s.clone(), id).await;
    }
}

/// The Claude accounts that could serve but for their caps, labelled, for a refusal. Empty when caps are not why.
pub(crate) fn claude_capped(db: &Connection, now_ms: i64, fable_turn: bool) -> Result<Vec<(String, CapBlock)>, crate::api::Failure> {
    let mut out = Vec::new();
    for a in super::store::all(db, "claude")? {
        if a["status"] == "disabled" || a["reauthRequired"] == true {
            continue;
        }
        if let Some(b) = block_for(db, "claude", &a, now_ms, fable_turn) {
            out.push((label_of(&a), b));
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    const MIN: i64 = 60_000;

    fn s(at_min: i64, session: f64, weekly: f64) -> Sample {
        let resets = Some(10_000 * MIN);
        Sample { at_ms: at_min * MIN, session: Some(Bucket { util: session, resets_ms: resets }), weekly: Some(Bucket { util: weekly, resets_ms: resets }), fable: None }
    }
    fn caps(session: u8, weekly: u8) -> Caps {
        Caps { session, weekly, fable: 100 }
    }

    #[test]
    fn caps_default_to_100_and_only_whole_numbers_1_to_100_are_kept() {
        assert_eq!(Caps::of(&json!({})), Caps { session: 100, weekly: 100, fable: 100 });
        assert!(!Caps::of(&json!({"usageCaps":{"session":0,"weekly":101}})).any());
        let mut r = json!({"id":"a"});
        apply_patch(&mut r, &json!({"session":95,"weekly":90}), false).unwrap();
        assert_eq!(Caps::of(&r), Caps { session: 95, weekly: 90, fable: 100 });
        apply_patch(&mut r, &json!({"session":null}), false).unwrap();
        assert_eq!(r["usageCaps"], json!({"weekly":90}));
        apply_patch(&mut r, &json!({"weekly":100}), false).unwrap();
        assert!(r.get("usageCaps").is_none());
        for bad in [json!({"session":0}), json!({"session":101}), json!({"session":95.5}), json!({"session":"95"}), json!({"daily":50}), json!({"fable":50}), json!(5)] {
            assert!(apply_patch(&mut r, &bad, false).is_err(), "{bad}");
        }
        apply_patch(&mut r, &json!({"fable":80}), true).unwrap();
        assert_eq!(Caps::of(&r).fable, 80);
    }

    #[test]
    fn an_uncapped_account_is_never_held_here() {
        let newest = s(100, 0.99, 0.99);
        assert_eq!(verdict(&caps(100, 100), Some(&newest), &[], 100 * MIN, true), None);
    }

    #[test]
    fn a_reading_at_the_cap_holds_in_whole_percent() {
        let newest = s(100, 0.946, 0.1);
        let b = verdict(&caps(95, 100), Some(&newest), &[], 100 * MIN, false).unwrap();
        assert_eq!((b.window, b.cap, b.early), (Window::Session, 95, false));
        assert!(verdict(&caps(96, 100), Some(&newest), &[], 100 * MIN, false).is_none());
    }

    /// The design's worked example: 91 % read 4 minutes ago, 88 % five minutes before that, cap 95.
    #[test]
    fn the_projection_holds_back_early_on_a_rising_window() {
        let history = [s(91, 0.1, 0.88)];
        let newest = s(96, 0.1, 0.91);
        let b = verdict(&caps(100, 95), Some(&newest), &history, 100 * MIN, false).unwrap();
        assert!(b.early);
        assert!((b.rate.unwrap() - 0.6).abs() < 1e-9);
        assert!((b.projected - 96.4).abs() < 1e-9, "{}", b.projected);
        // Read again just now, still 91 %: the rise is now 3 points over 9 minutes, 91 + 0.33 × 5 ≈ 92.7, under the cap.
        let fresh = s(100, 0.1, 0.91);
        assert!(verdict(&caps(100, 95), Some(&fresh), &[s(91, 0.1, 0.88)], 100 * MIN, false).is_none());
    }

    #[test]
    fn a_falling_window_has_no_rate_below_zero() {
        let history = [s(80, 0.9, 0.1)];
        let newest = s(90, 0.5, 0.1);
        assert_eq!(rate(Window::Session, &newest, &history), Some(0.0));
    }

    #[test]
    fn with_no_rate_an_old_reading_is_padded_and_a_fresh_one_is_not() {
        let newest = s(100, 0.1, 0.92);
        assert!(verdict(&caps(100, 95), Some(&newest), &[], 105 * MIN, false).is_none(), "5 minutes old: no pad");
        let b = verdict(&caps(100, 95), Some(&newest), &[], 115 * MIN, false).unwrap();
        assert!(b.early && b.rate.is_none() && (b.projected - 95.0).abs() < 1e-9);
    }

    #[test]
    fn readings_of_another_window_give_no_rate() {
        let mut old = s(91, 0.1, 0.10);
        old.weekly = Some(Bucket { util: 0.10, resets_ms: Some(1) });
        let newest = s(96, 0.1, 0.91);
        assert_eq!(rate(Window::Weekly, &newest, &[old]), None);
    }

    #[test]
    fn a_window_that_has_reset_since_the_reading_is_free() {
        let mut newest = s(100, 0.99, 0.1);
        newest.session = Some(Bucket { util: 0.99, resets_ms: Some(101 * MIN) });
        assert!(verdict(&caps(95, 100), Some(&newest), &[], 102 * MIN, false).is_none());
        assert!(verdict(&caps(95, 100), Some(&newest), &[], 100 * MIN, false).is_some());
    }

    #[test]
    fn a_fable_cap_holds_only_fable_turns() {
        let mut newest = s(100, 0.1, 0.1);
        newest.fable = Some(Bucket { util: 0.97, resets_ms: Some(10_000 * MIN) });
        let c = Caps { session: 100, weekly: 100, fable: 95 };
        assert!(verdict(&c, Some(&newest), &[], 100 * MIN, false).is_none());
        assert_eq!(verdict(&c, Some(&newest), &[], 100 * MIN, true).unwrap().window, Window::Fable);
        let state = state_json(&json!({"label":"Lan","usageCaps":{"fable":95}}), Some(&newest), &[], 100 * MIN);
        assert!(state["blocked"].is_null());
        assert_eq!(state["fableBlocked"]["window"], "fable");
    }

    #[test]
    fn the_block_that_resets_last_is_the_one_named() {
        let mut newest = s(100, 0.99, 0.99);
        newest.session = Some(Bucket { util: 0.99, resets_ms: Some(200 * MIN) });
        newest.weekly = Some(Bucket { util: 0.99, resets_ms: Some(5_000 * MIN) });
        assert_eq!(verdict(&caps(95, 95), Some(&newest), &[], 100 * MIN, false).unwrap().window, Window::Weekly);
    }

    #[test]
    fn a_stored_reading_is_read_with_its_fable_bucket() {
        let usage = json!({"session":{"utilization":0.5,"resetsAt":"2026-12-13T20:00:00Z"},"weekly":{"utilization":0.2},
            "weeklyScoped":[{"label":"Sonnet","utilization":0.1},{"label":"Fable","utilization":0.4,"resetsAt":"2026-12-14T00:00:00+00:00"}]});
        let sample = sample_of(&usage, 7);
        assert_eq!(sample.session.unwrap().util, 0.5);
        assert!(sample.session.unwrap().resets_ms.is_some());
        assert_eq!(sample.fable.unwrap().util, 0.4);
        assert_eq!(parse_ms("2026-12-13 12:00:00"), Some(chrono::DateTime::parse_from_rfc3339("2026-12-13T12:00:00Z").unwrap().timestamp_millis()));
    }

    #[test]
    fn the_refusal_names_each_account_and_is_recognised() {
        let newest = s(100, 0.1, 0.96);
        let b = verdict(&caps(100, 95), Some(&newest), &[], 100 * MIN, false).unwrap();
        let f = refusal("Claude", &[("Lan".into(), b)], 100 * MIN);
        assert!(is_refusal(&f));
        assert!(f.1.starts_with("Every Claude account is at its usage cap.\nLan: weekly cap 95% (96% used"), "{}", f.1);
        assert!(!is_refusal(&crate::api::bad("No account is available.")));
    }

    #[test]
    fn a_reread_is_claimed_once_a_minute_and_only_for_an_early_block_on_an_old_reading() {
        let mut b = CapBlock { window: Window::Weekly, cap: 95, used: 91.0, projected: 96.0, rate: Some(0.6), age_min: 4.0, resets_ms: None, early: true };
        assert!(reread_due("claude", "reread-test", &b));
        assert!(!reread_due("claude", "reread-test", &b), "claimed");
        b.age_min = 0.5;
        assert!(!reread_due("claude", "reread-test-2", &b), "fresh");
        b.age_min = 4.0;
        b.early = false;
        assert!(!reread_due("claude", "reread-test-3", &b), "reading itself is over: re-reading cannot help");
    }

    #[test]
    fn fable_models_are_told_apart() {
        assert!(is_fable_model(Some("claude-fable-5-2")));
        assert!(!is_fable_model(Some("claude-opus-5-5")) && !is_fable_model(None));
    }
}
