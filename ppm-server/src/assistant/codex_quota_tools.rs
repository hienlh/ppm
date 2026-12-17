//! The PPM Assistant's read tools on the Codex week: where each account stands against its reserve and daily guard,
//! the chats that declared what their work is this week, and the account's weekly curve. Both read PPM's stored
//! readings (nothing is fetched, nothing is changed) and ask nothing. The reserve itself is set through the account
//! settings (`accounts.codex.<id>.reserve_percent`), where lowering it asks with a card.
use crate::accounts::{codex_daily_guard, codex_reserve, store, usage_caps};
use crate::{api, Server};
use serde_json::{json, Value};

const MAX_CHATS: usize = 40;
const MAX_POINTS: usize = 60;
const WEEK_MS: i64 = 7 * 24 * 60 * 60 * 1000;

fn iso(ms: i64) -> String {
    chrono::DateTime::from_timestamp_millis(ms).map(|d| d.to_rfc3339_opts(chrono::SecondsFormat::Millis, true)).unwrap_or_default()
}

/// A stored reading in the shape `codex_usage::quota` gives, so the guard and reserve can judge it.
fn quota_of(sample: &usage_caps::Sample) -> Value {
    let bucket = |b: &usage_caps::Bucket, hours: f64| json!({"utilization": b.util, "windowHours": hours, "resetsAt": b.resets_ms.map(iso).unwrap_or_default()});
    json!({
        "session": sample.session.as_ref().map(|b| bucket(b, 5.0)),
        "weekly": sample.weekly.as_ref().map(|b| bucket(b, 168.0)),
    })
}

fn percent(util: f64) -> i64 {
    (util * 100.0).round() as i64
}

/// `codex_quota_status`: one entry per Codex account and the chats that declared a kind of work this week.
pub(crate) async fn status(s: &Server) -> Result<String, String> {
    let now = chrono::Utc::now().timestamp_millis();
    let out = api::db(s.clone(), move |db| {
        let mut accounts = Vec::new();
        for a in store::all(db, "codex")? {
            let id = a["id"].as_str().unwrap_or_default().to_owned();
            let latest = usage_caps::codex_samples(db, &id).ok().and_then(|v| v.into_iter().next());
            let quota = latest.as_ref().map(quota_of).unwrap_or(Value::Null);
            let reserve_percent = codex_reserve::percent_of(&a);
            let used = quota["weekly"]["utilization"].as_f64();
            let waived = codex_reserve::stored_waiver(db, &id, &quota, now);
            let line = 100 - i64::from(reserve_percent);
            let guard = codex_daily_guard::verdict(&quota, now, codex_daily_guard::paces_with_session(&a));
            accounts.push(json!({
                "account": a["label"],
                "id": id.chars().take(8).collect::<String>(),
                "status": a["status"],
                "lastReadAt": latest.as_ref().map(|l| iso(l.at_ms)),
                "weeklyUsedPercent": used.map(percent),
                "weekResetsAt": quota["weekly"]["resetsAt"],
                "reserve": {
                    "percent": reserve_percent,
                    "ordinaryWorkMayUseUpToPercent": line,
                    "waiverForThisWeek": waived,
                    "ordinaryWorkBlockedNow": used.is_some_and(|u| reserve_percent > 0 && percent(u) >= line && waived != Some(true)),
                },
                "dailyGuard": {
                    "on": a["dailyGuardEnabled"] != false,
                    "paceWithSession": codex_daily_guard::paces_with_session(&a),
                    "weekday": guard.as_ref().map(|g| g.day),
                    "allowedPercentToday": guard.as_ref().map(|g| percent(g.cap)),
                    "blockedNow": guard.as_ref().map(|g| g.blocked),
                    "notApplied": codex_daily_guard::inactive_reason(&a, &quota),
                },
            }));
        }
        let since = iso(now - WEEK_MS);
        let mut stmt = db.prepare(
            "SELECT k.id, s.title, s.project, k.kind, k.origin, k.reason, s.created FROM chat_work_kinds k JOIN chat_sessions s ON s.id=k.id
             WHERE s.created >= ?1 ORDER BY s.created DESC LIMIT ?2",
        )?;
        let chats: Vec<Value> = stmt
            .query_map(rusqlite::params![since, MAX_CHATS as i64], |r| {
                Ok(json!({
                    "chat": r.get::<_, String>(0)?.chars().take(8).collect::<String>(),
                    "title": r.get::<_, String>(1)?,
                    "project": r.get::<_, Option<String>>(2)?,
                    "kind": r.get::<_, String>(3)?,
                    "declaredBy": r.get::<_, String>(4)?,
                    "reason": r.get::<_, Option<String>>(5)?,
                    "created": r.get::<_, String>(6)?,
                }))
            })?
            .collect::<Result<_, _>>()?;
        Ok(json!({
            "accounts": accounts,
            "chatsThatDeclaredAKind": chats,
            "notes": [
                "Figures come from PPM's last stored reading of each account, not a fresh one.",
                "A kind is what the chat's creator said its work is; PPM cannot check it. media, script and codex-only may spend the reserve; code, test, review and ops may not.",
                "A chat a person opened has no kind and is never held back by the reserve.",
                "Change the reserve with the account setting accounts.codex.<id>.reserve_percent (lowering it asks the user on a card)."
            ],
        }))
    })
    .await
    .map_err(|e| e.1)?;
    serde_json::to_string_pretty(&out).map_err(|e| e.to_string())
}

/// `codex_usage_curve`: an account's stored weekly readings, thinned to at most 60 points, oldest first.
pub(crate) async fn curve(s: &Server, args: &Value) -> Result<String, String> {
    let wanted = args["account"].as_str().map(|a| a.trim().to_ascii_lowercase()).filter(|a| !a.is_empty());
    let hours = args["hours"].as_i64().unwrap_or(168).clamp(1, 168);
    let now = chrono::Utc::now().timestamp_millis();
    let out = api::db(s.clone(), move |db| {
        let all = store::all(db, "codex")?;
        let Some(account) = all
            .iter()
            .find(|a| wanted.as_deref().is_none_or(|w| a["id"].as_str().is_some_and(|id| id.to_ascii_lowercase().starts_with(w))))
        else {
            return Ok(json!({"error": "No Codex account matches."}));
        };
        let id = account["id"].as_str().unwrap_or_default();
        let from = now - hours * 60 * 60 * 1000;
        let mut samples: Vec<usage_caps::Sample> = usage_caps::codex_samples(db, id).unwrap_or_default().into_iter().filter(|s| s.at_ms >= from).collect();
        samples.reverse();
        let total = samples.len();
        let step = total.div_ceil(MAX_POINTS).max(1);
        let mut points: Vec<Value> = samples
            .iter()
            .enumerate()
            .filter(|(i, _)| i % step == 0 || *i + 1 == total)
            .map(|(_, s)| json!({"at": iso(s.at_ms), "weeklyPercent": s.weekly.map(|b| percent(b.util)), "fiveHourPercent": s.session.map(|b| percent(b.util))}))
            .collect();
        points.dedup();
        Ok(json!({
            "account": account["label"],
            "windowHours": hours,
            "readings": total,
            "points": points,
            "note": "Stored readings only: an unchanged stretch is one reading, so a flat line may hide time. Line this curve up with when chats started to see which work spent it.",
        }))
    })
    .await
    .map_err(|e| e.1)?;
    serde_json::to_string_pretty(&out).map_err(|e| e.to_string())
}
