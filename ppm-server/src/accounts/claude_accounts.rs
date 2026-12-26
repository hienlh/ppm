use super::store;
use crate::{api, basic::settings_store, notifications::http, Server};
use axum::{
    extract::{Path, State},
    http::StatusCode,
    Json,
};
use serde_json::{json, Value};

pub(super) async fn list(State(s): State<Server>) -> api::Reply {
    let home = s.home.clone();
    api::db(s, move |db| {
        let mut records = store::all(db, "claude")?;
        let identities = records.clone();
        for a in &mut records {
            let id = a["id"].as_str().unwrap_or_default().to_owned();
            let token = store::tokens(db, &home, "claude", &id)?.unwrap_or_default();
            a["hasRefreshToken"] = json!(token["refreshToken"]
                .as_str()
                .is_some_and(|t| !t.is_empty()));
            a["grantExpiresAt"] = a["refreshExpiresAt"]
                .as_i64()
                .or_else(|| a["grantedAt"].as_i64().map(|v| v + 28 * 86_400))
                .into();
            a["sameAccountAs"] = json!(identities.iter().filter(|other| other["id"] != a["id"] && super::claude_usage::same_identity(a, other)).map(|other| json!({"id":other["id"],"label":other["label"]})).collect::<Vec<_>>());
            a["usageCooldownSeconds"] = json!(super::claude_usage::cooling_down(&id).map(|d| d.as_secs()));
            a["usageCooldownSource"] = json!(super::claude_usage::cooldown_source(&id));
            a["usageEarlyRetryAvailable"] = json!(super::usage_reset_retry::available(db, &id, chrono::Utc::now().timestamp_millis())?.is_some());
            // A refusal that holds the account (`retry::park`): chats skip it until then, and the card says why.
            let held = settings_store::get(db, &format!("claude_limit_until/{id}"))?
                .and_then(|v| v.as_i64())
                .filter(|t| *t > chrono::Utc::now().timestamp());
            a["limitUntil"] = json!(held);
            a["limitReason"] = match held {
                Some(_) => settings_store::get(db, &format!("claude_limit_reason/{id}"))?.unwrap_or(Value::Null),
                None => Value::Null,
            };
            a["capState"] = super::usage_caps::state_for(db, "claude", a, chrono::Utc::now().timestamp_millis());
            a["dailyGuardEnabled"] = json!(super::daily_guard::enabled("claude", a));
        }
        Ok(api::ok(json!(records)))
    })
    .await
}

/// A cooldown that has run out puts the account back to active, as the reference does whenever it
/// picks an account; one whose expired token cannot be renewed is switched off instead.
pub(super) fn clear_expired_cooldowns(db: &rusqlite::Connection, home: &std::path::Path, counts: &super::retry::RetryCounts) -> Result<(), api::Failure> {
    let now = chrono::Utc::now().timestamp();
    for mut a in store::all(db, "claude")? {
        if a["status"] != "cooldown" || a["cooldownUntil"].as_i64().is_none_or(|t| t > now) {
            continue;
        }
        let id = a["id"].as_str().unwrap_or_default().to_owned();
        counts.reset(&id);
        let renewable = store::tokens(db, home, "claude", &id)?
            .is_some_and(|t| t["refreshToken"].as_str().is_some_and(|r| !r.is_empty()));
        if !renewable && a["expiresAt"].as_i64().is_some_and(|t| t < now) {
            a["status"] = json!("disabled");
        } else {
            a["status"] = json!("active");
            a["cooldownUntil"] = Value::Null;
        }
        store::update(db, "claude", &a)?;
    }
    Ok(())
}

/// Round-robin takes the first candidate after the account handed out last, in the full account
/// order (`order`, every id), else the first candidate: the last one may itself be excluded or out
/// of room by now, so its place among the candidates says nothing.
fn round_robin(order: &[Value], last: Option<&Value>, candidates: &[Value]) -> usize {
    let at = |id: &Value| order.iter().position(|o| o == id);
    let last = last.and_then(at);
    candidates.iter().position(|a| at(&a["id"]) > last).unwrap_or(0)
}

/// The range a priority may be set in; 0 is the default every account has.
pub(crate) const MIN_PRIORITY: i64 = -100;
pub(crate) const MAX_PRIORITY: i64 = 100;

/// An account's priority: higher is spent first. An account saved before priorities existed has none, which is 0; a
/// value outside the range (a hand-edited backup) counts as the nearest end of it.
pub(crate) fn priority_of(a: &Value) -> i64 {
    a["priority"].as_i64().map_or(0, |n| n.clamp(MIN_PRIORITY, MAX_PRIORITY))
}

/// The accounts of the highest priority among `with_room` and `unread` (accounts whose usage PPM has not read, which
/// only lowest-usage sets aside): those with room first, then the unread ones as the last resort inside that priority.
fn top_priority_group(with_room: Vec<Value>, unread: Vec<Value>) -> Vec<Value> {
    let top = with_room.iter().chain(&unread).map(priority_of).max().unwrap_or(0);
    let mut rows = with_room;
    rows.retain(|a| priority_of(a) == top);
    rows.extend(unread.into_iter().filter(|a| priority_of(a) == top));
    rows
}

/// The accounts a pick may look at: switched on, or cooling down with the cooldown over (or cooldown parking off).
fn eligible(mut rows: Vec<Value>, cooldown: bool, now: i64) -> Vec<Value> {
    rows.retain(|a| a["status"]=="active" || (a["status"]=="cooldown" && (!cooldown || a["cooldownUntil"].as_i64().unwrap_or(0)<=now)));
    rows
}

/// Splits the accounts a pick could hand out into those it can rank (with whether each has room) and those with no
/// usage reading yet (`unknown`). Nothing here writes: `choose` and `has_room` share it, so they cannot disagree.
fn candidates(db: &rusqlite::Connection, home: &std::path::Path, rows: Vec<Value>, strategy: &str, now: i64, fable: bool) -> Result<(Vec<(Value, bool, f64)>, Vec<Value>), api::Failure> {
    let mut ranked=Vec::new();
    let mut unknown=Vec::new();
    for a in rows{
            let id=a["id"].as_str().unwrap_or_default();
            if settings_store::get(db,&format!("claude_limit_until/{id}"))?.and_then(|v|v.as_i64()).unwrap_or(0)>now{continue}
            if a["reauthRequired"]==true{continue}
            if a["expiresAt"].as_i64().is_some_and(|t|t<now) && store::tokens(db,home,"claude",id)?.is_some_and(|v|v["refreshToken"].as_str().is_none_or(str::is_empty)){continue}
            // An account at its own usage cap is never handed out, not even as the fallback when nothing has room.
            if super::usage_caps::block_for(db,"claude",&a,now*1000,fable).is_some(){continue}
            let u=super::claude_usage::latest(db,id)?;
            let oauth=store::tokens(db,home,"claude",id)?.is_some_and(|t| t["accessToken"].as_str().is_some_and(|t| t.starts_with("sk-ant-oat")));
            if strategy=="lowest-usage" && oauth && !usage_known(&u) { unknown.push(a); continue }
            let short=u["session"]["utilization"].as_f64().unwrap_or(if strategy=="lowest-usage" && oauth {1.} else {0.});
            let long=u["weekly"]["utilization"].as_f64().unwrap_or(if strategy=="lowest-usage" && oauth {1.} else {0.});
            let hours=u["weekly"]["resetsAt"].as_str().and_then(|t|chrono::DateTime::parse_from_rfc3339(t).ok()).map_or(168.,|t|(t.timestamp()-now) as f64/3600.);
            // A window that has reset since the reading is empty until it is read again, as the cap check takes it.
            let reset=|w:&str|u[w]["resetsAt"].as_str().and_then(|t|chrono::DateTime::parse_from_rfc3339(t).ok()).is_some_and(|t|t.timestamp()<=now);
            ranked.push((a, (short<0.95 || reset("session")) && (long<1. || reset("weekly")), 0.35*(1.-short)+0.325*((1.-long)/(hours/168.).max(0.05)).min(2.)));
        }
    Ok((ranked,unknown))
}

/// Whether a Claude account could take a request now: one with room in its 5-hour and weekly windows, or one whose
/// usage PPM has not read yet. It changes nothing (no cooldown is cleared, the round-robin cursor stays where it is),
/// so a caller may ask it before deciding, as a pick that consumes the rotation may not. An unreadable store counts as
/// room: a failed look must not refuse work.
pub(crate) async fn has_room(s: Server, fable: bool) -> bool {
    look_for_room(s, fable).await.unwrap_or(true)
}
async fn look_for_room(s: Server, fable: bool) -> Result<bool, api::Failure> {
    let home = s.home.clone();
    api::db(s, move |db| {
        let now=chrono::Utc::now().timestamp();
        let cooldown=settings_store::get(db,"account_cooldown_enabled")?==Some(json!(true));
        let rows=eligible(store::all(db,"claude")?,cooldown,now);
        let strategy=settings_store::get(db,"account_strategy")?.unwrap_or(json!("round-robin"));
        let (ranked,unknown)=candidates(db,&home,rows,strategy.as_str().unwrap_or("round-robin"),now,fable)?;
        Ok(ranked.iter().any(|(_,room,_)|*room) || !unknown.is_empty())
    })
    .await
}

/// `fable`: the turn runs on a Fable model, so each account's Fable cap counts too.
async fn choose(s: Server, consume: bool, exclude: Vec<String>, fable: bool) -> api::Reply {
    let home = s.home.clone();
    let counts = s.account_retries.clone();
    api::db(s,move |db| {
        if consume { clear_expired_cooldowns(db, &home, &counts)?; }
        let now=chrono::Utc::now().timestamp();
        let cooldown=settings_store::get(db,"account_cooldown_enabled")?==Some(json!(true));
        let all=store::all(db,"claude")?;
        let order:Vec<Value>=all.iter().map(|a|a["id"].clone()).collect();
        let mut rows=eligible(all,cooldown,now);
        rows.retain(|a| !exclude.iter().any(|id| a["id"]==id.as_str()));
        let strategy=settings_store::get(db,"account_strategy")?.unwrap_or(json!("round-robin"));
        let (mut ranked,unknown)=candidates(db,&home,rows,strategy.as_str().unwrap_or("round-robin"),now,fable)?;
        let room=ranked.iter().any(|(_,room,_)|*room);
        if room {ranked.retain(|(_,room,_)|*room)}
        let cursor=settings_store::get(db,"account_round_robin_last")?;
        if strategy=="lowest-usage"{ranked.sort_by(|a,b|b.2.total_cmp(&a.2));}
        let rows:Vec<_>=ranked.into_iter().map(|(a,_,_)|a).collect();
        // With room somewhere, only the highest priority among the accounts that can take the turn takes part and the
        // strategy ranks inside it; a priority with no room is not among them, so the pick falls through to the next.
        // With no room anywhere priority steps aside: the strategy picks the account that is back soonest.
        let rows=if room {top_priority_group(rows,unknown)} else {unknown.into_iter().chain(rows).collect()};
        let index=if strategy=="round-robin" {round_robin(&order,cursor.as_ref(),&rows)} else {0};
        let Some(a)=rows.get(index) else{return Ok(api::ok(Value::Null))};
        if consume {
            if strategy=="round-robin"{settings_store::put(db,"account_round_robin_last",&a["id"])?;}
            return Ok(api::ok(json!({"id":a["id"],"label":a.get("label").filter(|v|!v.is_null()).unwrap_or(&a["email"])})))
        }
        Ok(api::ok(a.clone()))
    }).await
}
pub(super) async fn active(State(s): State<Server>) -> api::Reply {
    choose(s, false, Vec::new(), false).await
}
pub(super) async fn pick(State(s): State<Server>) -> api::Reply {
    choose(s, true, Vec::new(), false).await
}
/// `pick` for a turn, which may run on a Fable model: null when no account is left under its caps.
pub(super) async fn pick_for(s: Server, fable: bool) -> Result<Value, api::Failure> {
    Ok(choose(s, true, Vec::new(), fable).await?.0["data"].clone())
}
/// Whether an account with room could take a turn now, asked without consuming the rotation. An account at its own cap
/// has none, so asked while a chat's account is capped this says whether another can take its turn (ppm/481). `pick_for`
/// may still hand out a drained account when none has room; a turn is not moved for that (ppm/89). Unlike `has_room`, an
/// unreadable store is a no: the turn stops, and the user's next message goes on.
pub(super) async fn can_pick(s: Server, fable: bool) -> bool {
    look_for_room(s, fable).await.unwrap_or(false)
}
/// The strategy's pick among the accounts not in `exclude`, consumed like `pick`: null when none is left. `fable`: the
/// turn runs on a Fable model, so each account's Fable cap counts too.
pub(super) async fn pick_excluding(s: Server, exclude: Vec<String>, fable: bool) -> Result<Value, api::Failure> {
    Ok(choose(s, true, exclude, fable).await?.0["data"].clone())
}

async fn verify(token: &str) -> Value {
    verify_at("https://api.anthropic.com", token).await
}

/// `verify` against `base` (tests point it at a local fake).
pub(super) async fn verify_at(base: &str, token: &str) -> Value {
    if token.starts_with("sk-ant-oat") {
        let bearer = format!("Bearer {token}");
        let headers = [
            ("Authorization", bearer.as_str()),
            ("anthropic-beta", "oauth-2025-04-20"),
            ("Accept", "application/json"),
            ("User-Agent", "ppm/1.0"),
        ];
        if let Ok(r) = http::send(
            "GET",
            &format!("{base}/api/oauth/profile"),
            &headers,
            None,
            10,
            false,
        )
        .await
        {
            if r.status == 429 {
                return json!({"valid":true,"authMethod":"oauth_token"});
            }
            // TS `verifyToken`: a `claude setup-token` token (valid a year, scope `user:inference` only) has no profile
            // to read but runs chats, which a free `count_tokens` call proves.
            if super::claude_usage::is_missing_scope(r.status, &r.body) {
                return if super::claude_usage::inference_at(base, token).await {
                    json!({"valid":true,"authMethod":"oauth_token","inferenceOnly":true})
                } else {
                    json!({"valid":false})
                };
            }
            if r.status == 200 {
                if let Ok(p) = serde_json::from_slice::<Value>(&r.body) {
                    let mut result =
                        json!({"valid":true,"authMethod":"oauth_token","profileData":p});
                    for (k, field) in [
                        ("email", "/account/email"),
                        ("orgName", "/organization/name"),
                        ("subscriptionType", "/organization/organization_type"),
                    ] {
                        if let Some(v) = p.pointer(field) {
                            result[k] = v.clone()
                        }
                    }
                    return result;
                }
            }
        }
    } else if let Ok(out) = tokio::process::Command::new("claude")
        .args(["auth", "status"])
        .env("ANTHROPIC_API_KEY", token)
        .env("CLAUDE_CODE_OAUTH_TOKEN", "")
        .kill_on_drop(true)
        .output()
        .await
    {
        if let Ok(info) = serde_json::from_slice::<Value>(&out.stdout) {
            if info["loggedIn"] == true {
                let mut result = json!({"valid":true,"authMethod":info["authMethod"].as_str().unwrap_or("api_key")});
                for k in ["email", "orgName", "subscriptionType"] {
                    if let Some(v) = info.get(k) {
                        result[k] = v.clone()
                    }
                }
                return result;
            }
        }
    }
    json!({"valid":false})
}

pub(super) async fn verify_saved(State(s): State<Server>, Path(id): Path<String>) -> api::Reply {
    let home = s.home.clone();
    let lookup = id.clone();
    let tokens = api::db(s.clone(), move |db| {
        store::tokens(db, &home, "claude", &lookup)
    })
    .await?
    .ok_or_else(|| api::Failure(StatusCode::NOT_FOUND, "Account not found".into()))?;
    let info = verify(tokens["accessToken"].as_str().unwrap_or_default()).await;
    api::db(s, move |db| {
        if let (Some(p), Some(mut a)) =
            (info.get("profileData"), store::account(db, "claude", &id)?)
        {
            a["profileData"] = p.clone();
            if let Some(email) = info.get("email") {
                a["email"] = email.clone()
            }
            store::update(db, "claude", &a)?;
        }
        Ok(api::ok(info))
    })
    .await
}

pub(super) async fn add(
    State(s): State<Server>,
    crate::body::Body(body, _): crate::body::Body<Value, crate::body::Uncaught500>,
) -> Result<(StatusCode, Json<Value>), api::Failure> {
    let key = body["apiKey"]
        .as_str()
        .filter(|v| !v.is_empty())
        .ok_or_else(|| api::bad("apiKey is required"))?
        .trim()
        .to_owned();
    let info = verify(&key).await;
    if info["valid"] != true {
        return Err(api::bad("Invalid token — could not authenticate"));
    }
    let home = s.home.clone();
    let response=api::db(s.clone(),move |db| {
        let rows=store::all(db,"claude")?;
        let email=&info["email"];
        let profile=&info["profileData"];
        let duplicate=rows.iter().find(|a| (email.is_string() && a["email"]==*email) || profile.pointer("/account/uuid").is_some_and(|uuid|a.pointer("/profileData/account/uuid")==Some(uuid)));
        let mut a=duplicate.cloned().unwrap_or_else(|| {
            let name=profile.pointer("/account/display_name").or_else(||profile.pointer("/account/full_name")).and_then(Value::as_str);
            let label=body["label"].as_str().map(str::trim).filter(|v|!v.is_empty()).map(String::from)
                .or_else(||name.map(|v|profile.pointer("/organization/name").and_then(Value::as_str).map_or_else(||v.into(),|o|format!("{v} ({o})"))))
                .or_else(||info["orgName"].as_str().map(|o|info["subscriptionType"].as_str().map_or_else(||o.into(),|v|format!("{o} ({v})"))))
                .unwrap_or_else(||if info["authMethod"]=="api_key" {"API Key".into()} else if info["authMethod"]=="oauth_token" {"Claude Pro/Max".into()} else {format!("Account {}",rows.len()+1)});
            json!({"id":uuid::Uuid::new_v4().to_string(),"label":label,"email":email,"expiresAt":null,"status":"active","cooldownUntil":null,"priority":0,"totalRequests":0,"lastUsedAt":null,"profileData":profile,"createdAt":chrono::Utc::now().timestamp(),"grantedAt":null,"refreshExpiresAt":null,"reauthRequired":false,"dailyGuardEnabled":false})
        });
        if !email.is_null(){a["email"]=email.clone()}
        if !profile.is_null(){a["profileData"]=profile.clone()}
        if a["status"]!="disabled" {a["status"]=json!("active")}
        a["cooldownUntil"]=Value::Null;
        let mut tokens=store::tokens(db,&home,"claude",a["id"].as_str().unwrap_or_default())?.unwrap_or(json!({"refreshToken":""}));
        tokens["accessToken"]=json!(key);
        store::save(db,&home,"claude",&a,&tokens)?;
        Ok((StatusCode::OK,api::ok(a)))
    }).await?;
    if let Some(id) = response.1 .0["data"]["id"].as_str() {
        let _ = super::claude_usage::sample(s, id.into()).await;
    }
    Ok(response)
}

pub(super) async fn delete(State(s): State<Server>, Path(id): Path<String>) -> api::Reply {
    api::db(s, move |db| {
        // The account, its chats' bindings and its stored readings go together or not at all (ppm/184).
        let tx = db.unchecked_transaction()?;
        tx.execute(
            "DELETE FROM managed_accounts WHERE provider='claude' AND id=?",
            [&id],
        )?;
        super::orphans::forget_account(&tx, "claude", &id)?;
        tx.commit()?;
        Ok(api::ok(json!({"deleted":true})))
    })
    .await
}
/// The `priority` of a PATCH: a whole number inside the range.
fn parse_priority(v: &Value) -> Result<i64, api::Failure> {
    v.as_i64()
        .filter(|n| (MIN_PRIORITY..=MAX_PRIORITY).contains(n))
        .ok_or_else(|| api::bad(format!("priority must be a whole number from {MIN_PRIORITY} to {MAX_PRIORITY}")))
}

/// The `label` of a PATCH: a non-empty name of at most 80 characters, trimmed.
fn parse_label(v: &Value) -> Result<String, api::Failure> {
    let name = v.as_str().ok_or_else(|| api::bad("label must be a string"))?.trim();
    if name.is_empty() {
        return Err(api::bad("Name cannot be empty"));
    }
    if name.encode_utf16().count() > 80 {
        return Err(api::bad("Name is too long (at most 80 characters)"));
    }
    Ok(name.to_owned())
}

/// Every field `PATCH /api/accounts/:id` reads. The Assistant's catalog must have a row for each
/// (`every_accounts_patch_field_has_a_catalog_row` in `assistant/settings_accounts.rs`).
pub(crate) const PATCH_FIELDS: [&str; 5] = ["label", "status", "usageCaps", "dailyGuardEnabled", "priority"];

pub(super) async fn patch(
    State(s): State<Server>,
    Path(id): Path<String>,
    crate::body::Body(body, _): crate::body::Body<Value, crate::body::Uncaught500>,
) -> api::Reply {
    api::db(s, move |db| {
        let mut record = store::account(db, "claude", &id)?;
        if PATCH_FIELDS.iter().all(|k| body.get(k).is_none()) {
            return Err(api::bad("label, status, dailyGuardEnabled, usageCaps or priority required"));
        }
        // Every field is checked before anything changes and the record is saved once, so a refused field never leaves
        // another one of the same call saved.
        let daily_guard = body.get("dailyGuardEnabled")
            .map(|v| v.as_bool().ok_or_else(|| api::bad("dailyGuardEnabled must be true or false")))
            .transpose()?;
        let priority = body.get("priority").map(parse_priority).transpose()?;
        let label = body.get("label").map(parse_label).transpose()?;
        if let Some(status) = body.get("status") {
            if !matches!(status.as_str(), Some("active" | "disabled")) {
                return Err(api::bad("status must be active or disabled"));
            }
        }
        let mut changed = false;
        if let Some(on) = daily_guard {
            let a = record.as_mut().ok_or_else(|| api::bad("Account not found"))?;
            a["dailyGuardEnabled"] = json!(on);
            changed = true;
        }
        if let Some(patch) = body.get("usageCaps") {
            let a = record.as_mut().ok_or_else(|| api::bad("Account not found"))?;
            super::usage_caps::apply_patch(a, patch, true).map_err(api::bad)?;
            changed = true;
        }
        if let Some(n) = priority {
            let a = record.as_mut().ok_or_else(|| api::bad("Account not found"))?;
            a["priority"] = json!(n);
            changed = true;
        }
        if let Some(name) = label {
            let a = record.as_mut().ok_or_else(|| api::bad("Account not found"))?;
            a["label"] = json!(name);
            changed = true;
        }
        if let (Some(status), Some(a)) = (body.get("status"), record.as_mut()) {
            a["status"] = status.clone();
            changed = true;
        }
        if let (true, Some(a)) = (changed, record.as_ref()) {
            store::update(db, "claude", a)?;
        }
        let mut record = record.unwrap_or_default();
        if record.get("id").is_some() {
            record["capState"] = super::usage_caps::state_for(db, "claude", &record, chrono::Utc::now().timestamp_millis());
            record["dailyGuardEnabled"] = json!(super::daily_guard::enabled("claude", &record));
        }
        Ok(api::ok(record))
    })
    .await
}

#[cfg(test)]
mod tests {
    use super::round_robin;
    use serde_json::{json, Value};

    fn rows(ids: &[&str]) -> Vec<Value> {
        ids.iter().map(|id| json!({ "id": id })).collect()
    }

    #[tokio::test]
    async fn usage_unknown_is_last_resort_but_selected_when_known_accounts_are_capped() {
        let home=tempfile::tempdir().unwrap(); let s=crate::test_server(home.path().to_path_buf());
        {
            let db=s._db_anchor.lock().unwrap();
            super::settings_store::put(&db,"account_strategy",&json!("lowest-usage")).unwrap();
            for id in ["unknown","known"] {
                super::store::save(&db,&s.home,"claude",&json!({"id":id,"label":"Alex","status":"active","usageCaps":{"weekly":95}}),&json!({"accessToken":"sk-ant-oat-test-only"})).unwrap();
            }
            db.execute("INSERT INTO managed_usage(account_id,usage) VALUES('known',?)",[json!({"session":{"utilization":0.2},"weekly":{"utilization":0.94}}).to_string()]).unwrap();
        }
        assert_eq!(super::pick_for(s.clone(),false).await.unwrap()["id"],"known");
        {
            let db=s._db_anchor.lock().unwrap();
            db.execute("INSERT INTO managed_usage(account_id,usage) VALUES('known',?)",[json!({"session":{"utilization":0.2},"weekly":{"utilization":0.95}}).to_string()]).unwrap();
        }
        assert_eq!(super::pick_for(s.clone(),false).await.unwrap()["id"],"unknown");
    }

    #[tokio::test]
    async fn usage_lowest_prefers_unknown_over_nearly_full_and_round_robin_keeps_api_keys() {
        let home=tempfile::tempdir().unwrap();let s=crate::test_server(home.path().to_path_buf());
        {
            let db=s._db_anchor.lock().unwrap();
            super::settings_store::put(&db,"account_strategy",&json!("lowest-usage")).unwrap();
            for id in ["known-full","unknown"] {
                super::store::save(&db,&s.home,"claude",&json!({"id":id,"label":id,"status":"active"}),&json!({"accessToken":"sk-ant-oat-test-only"})).unwrap();
            }
            db.execute("INSERT INTO managed_usage(account_id,usage) VALUES('known-full',?)",[json!({"session":{"utilization":0.97},"weekly":{"utilization":0.5}}).to_string()]).unwrap();
        }
        assert_eq!(super::pick_for(s.clone(),false).await.unwrap()["id"],"unknown");
        {
            let db=s._db_anchor.lock().unwrap();
            super::settings_store::put(&db,"account_strategy",&json!("round-robin")).unwrap();
            db.execute("INSERT INTO managed_usage(account_id,usage) VALUES('known-full',?)",[json!({"session":{"utilization":0.2},"weekly":{"utilization":0.5}}).to_string()]).unwrap();
            super::store::save(&db,&s.home,"claude",&json!({"id":"api-key","label":"API key","status":"active"}),&json!({"accessToken":"sk-ant-api-test-only"})).unwrap();
        }
        let mut picked=std::collections::HashSet::new();
        for _ in 0..3 {picked.insert(super::pick_for(s.clone(),false).await.unwrap()["id"].as_str().unwrap().to_owned());}
        assert_eq!(picked.len(),3);
        assert!(picked.contains("unknown") && picked.contains("api-key"));
    }

    /// ppm/232: the Daily guard keeps a Claude account out of every pick (chat, one-shot) while its day's share is spent,
    /// and the list answers the switch for every account, off when it was never set.
    #[tokio::test]
    async fn a_guarded_claude_account_is_not_picked_and_the_list_carries_the_switch() {
        let home=tempfile::tempdir().unwrap();let s=crate::test_server(home.path().to_path_buf());
        let resets=chrono::DateTime::from_timestamp_millis(chrono::Utc::now().timestamp_millis()+6*86_400_000).unwrap().to_rfc3339_opts(chrono::SecondsFormat::Secs,true);
        {
            let db=s._db_anchor.lock().unwrap();
            super::settings_store::put(&db,"account_strategy",&json!("round-robin")).unwrap();
            super::store::save(&db,&s.home,"claude",&json!({"id":"paced","label":"paced","status":"active","dailyGuardEnabled":true}),&json!({"accessToken":"sk-ant-oat-test-only"})).unwrap();
            super::store::save(&db,&s.home,"claude",&json!({"id":"free","label":"free","status":"active"}),&json!({"accessToken":"sk-ant-oat-test-only"})).unwrap();
            for id in ["paced","free"] {
                db.execute("INSERT INTO managed_usage(account_id,usage) VALUES(?,?)",rusqlite::params![id,json!({"session":{"utilization":0.1},"weekly":{"utilization":0.5,"resetsAt":resets}}).to_string()]).unwrap();
            }
        }
        for _ in 0..3 {assert_eq!(super::pick_for(s.clone(),false).await.unwrap()["id"],"free");}
        let listed=super::list(axum::extract::State(s.clone())).await.unwrap().0["data"].clone();
        let flag=|id:&str|listed.as_array().unwrap().iter().find(|a|a["id"]==id).unwrap()["dailyGuardEnabled"].clone();
        assert_eq!((flag("paced"),flag("free")),(json!(true),json!(false)));
        assert!(listed.as_array().unwrap().iter().all(|a|a["capState"]["blocked"].is_null()),"the guard is not a cap: no Cap reached chip");
        // The usage listing carries the verdict for the account that has it on, and for the one that has it off.
        let usages=super::super::claude_usage::all(axum::extract::State(s.clone()),axum::extract::Query(Default::default())).await.unwrap().0["data"].clone();
        let guard=|id:&str|usages.as_array().unwrap().iter().find(|r|r["accountId"]==id).unwrap()["usage"]["dailyGuard"].clone();
        assert_eq!((guard("paced")["enabled"].clone(),guard("paced")["blocked"].clone()),(json!(true),json!(true)));
        assert_eq!(guard("free")["enabled"],false);
        // A reading without a weekly window has no guard to show.
        {
            let db=s._db_anchor.lock().unwrap();
            db.execute("INSERT INTO managed_usage(account_id,usage) VALUES('paced',?)",[json!({"session":{"utilization":0.1}}).to_string()]).unwrap();
        }
        let usages=super::super::claude_usage::all(axum::extract::State(s.clone()),axum::extract::Query(Default::default())).await.unwrap().0["data"].clone();
        assert!(usages.as_array().unwrap().iter().find(|r|r["accountId"]=="paced").unwrap()["usage"].get("dailyGuard").is_none());
        // Every account guarded: the one-shot pick is refused in the guard's words.
        let one_shot=super::super::claude_one_shot_login_for(s.clone(),None).await;
        assert!(one_shot.is_ok(),"free still serves");
    }

    /// Saves an OAuth account whose usage PPM has not read yet.
    fn seed_unread(s: &crate::Server, id: &str, priority: i64) {
        let db = s._db_anchor.lock().unwrap();
        super::store::save(&db, &s.home, "claude", &json!({"id":id,"label":id,"status":"active","priority":priority}), &json!({"accessToken":"sk-ant-oat-test-only"})).unwrap();
    }

    /// Saves OAuth accounts in the order given: `(id, priority, session use, weekly use)`, each with a usage reading.
    /// `strategy` is stored as the rotation strategy.
    fn seed(s: &crate::Server, strategy: &str, rows: &[(&str, i64, f64, f64)]) {
        let db = s._db_anchor.lock().unwrap();
        super::settings_store::put(&db, "account_strategy", &json!(strategy)).unwrap();
        for (id, priority, session, weekly) in rows {
            super::store::save(&db, &s.home, "claude", &json!({"id":id,"label":id,"status":"active","priority":priority}), &json!({"accessToken":"sk-ant-oat-test-only"})).unwrap();
            db.execute("INSERT INTO managed_usage(account_id,usage) VALUES(?,?)", rusqlite::params![id, json!({"session":{"utilization":session},"weekly":{"utilization":weekly}}).to_string()]).unwrap();
        }
    }

    async fn picks(s: &crate::Server, times: usize) -> Vec<String> {
        let mut out = Vec::new();
        for _ in 0..times { out.push(super::pick_for(s.clone(), false).await.unwrap()["id"].as_str().unwrap().to_owned()); }
        out
    }

    /// A shared account with a priority is spent first even when a personal one has far more room, under every strategy.
    #[tokio::test]
    async fn a_priority_account_with_room_is_chosen_before_a_roomier_one() {
        for strategy in ["lowest-usage", "fill-first", "round-robin"] {
            let home = tempfile::tempdir().unwrap();
            let s = crate::test_server(home.path().to_path_buf());
            // The personal account is added first and is nearly empty; the shared one is 86% through its week.
            seed(&s, strategy, &[("personal", 0, 0.05, 0.05), ("shared", 10, 0.3, 0.86)]);
            assert_eq!(picks(&s, 4).await, vec!["shared"; 4], "{strategy}");
        }
    }

    /// A priority account with no room left is skipped like any other, so the pick falls through to the next priority
    /// instead of sticking on it.
    #[tokio::test]
    async fn a_full_priority_account_falls_through_to_the_next() {
        for strategy in ["lowest-usage", "fill-first", "round-robin"] {
            for (session, weekly) in [(0.95, 0.4), (0.2, 1.0)] {
                let home = tempfile::tempdir().unwrap();
                let s = crate::test_server(home.path().to_path_buf());
                seed(&s, strategy, &[("personal", 0, 0.05, 0.05), ("shared", 10, session, weekly)]);
                assert_eq!(picks(&s, 3).await, vec!["personal"; 3], "{strategy} {session}/{weekly}");
            }
        }
    }

    /// Inside one priority the strategy still decides; a lower priority is not looked at while a higher one has room.
    #[tokio::test]
    async fn the_strategy_applies_inside_each_priority() {
        let home = tempfile::tempdir().unwrap();
        let s = crate::test_server(home.path().to_path_buf());
        seed(&s, "lowest-usage", &[("low", 0, 0.0, 0.0), ("busy", 10, 0.6, 0.6), ("quiet", 10, 0.1, 0.1)]);
        assert_eq!(picks(&s, 2).await, vec!["quiet"; 2]);

        let home = tempfile::tempdir().unwrap();
        let s = crate::test_server(home.path().to_path_buf());
        seed(&s, "round-robin", &[("low", 0, 0.0, 0.0), ("first", 10, 0.1, 0.1), ("second", 10, 0.1, 0.1)]);
        assert_eq!(picks(&s, 4).await, vec!["first", "second", "first", "second"]);

        let home = tempfile::tempdir().unwrap();
        let s = crate::test_server(home.path().to_path_buf());
        seed(&s, "fill-first", &[("low", 0, 0.0, 0.0), ("first", 10, 0.1, 0.1), ("second", 10, 0.1, 0.1)]);
        assert_eq!(picks(&s, 2).await, vec!["first"; 2]);
    }

    /// Accounts saved before priorities existed have none stored or 0: nothing changes for them.
    #[tokio::test]
    async fn without_priorities_the_strategy_alone_decides() {
        let home = tempfile::tempdir().unwrap();
        let s = crate::test_server(home.path().to_path_buf());
        seed(&s, "lowest-usage", &[("busy", 0, 0.6, 0.6), ("quiet", 0, 0.1, 0.1)]);
        // An account with no `priority` stored is a 0: as busy as it is, it must not jump ahead of the others...
        save_without_priority(&s, "old-busy", 0.9, 0.9);
        assert_eq!(picks(&s, 2).await, vec!["quiet"; 2]);

        // ...and as idle as it is, it must not fall behind them either.
        let home = tempfile::tempdir().unwrap();
        let s = crate::test_server(home.path().to_path_buf());
        seed(&s, "lowest-usage", &[("busy", 0, 0.6, 0.6), ("quiet", 0, 0.1, 0.1)]);
        save_without_priority(&s, "old-idle", 0.0, 0.0);
        assert_eq!(picks(&s, 2).await, vec!["old-idle"; 2]);
    }

    fn save_without_priority(s: &crate::Server, id: &str, session: f64, weekly: f64) {
        let db = s._db_anchor.lock().unwrap();
        super::store::save(&db, &s.home, "claude", &json!({"id":id,"label":id,"status":"active"}), &json!({"accessToken":"sk-ant-oat-test-only"})).unwrap();
        db.execute("INSERT INTO managed_usage(account_id,usage) VALUES(?,?)", rusqlite::params![id, json!({"session":{"utilization":session},"weekly":{"utilization":weekly}}).to_string()]).unwrap();
    }

    /// With no account left that has room, priority steps aside: the strategy picks as it always did, so a priority
    /// account that is out for days does not take a failed turn before one that is back in minutes.
    #[tokio::test]
    async fn when_no_account_has_room_the_strategy_decides_not_the_priority() {
        // Shared: weekly window full. Personal: 5-hour window full, weekly nearly empty.
        let home = tempfile::tempdir().unwrap();
        let s = crate::test_server(home.path().to_path_buf());
        seed(&s, "lowest-usage", &[("personal", 0, 0.96, 0.3), ("shared", 10, 0.9, 1.0)]);
        assert_eq!(picks(&s, 2).await, vec!["personal"; 2], "lowest-usage ranks by score, not priority");

        let home = tempfile::tempdir().unwrap();
        let s = crate::test_server(home.path().to_path_buf());
        seed(&s, "fill-first", &[("personal", 0, 0.96, 0.3), ("shared", 10, 0.9, 1.0)]);
        assert_eq!(picks(&s, 2).await, vec!["personal"; 2], "fill-first keeps the order the accounts were added in");
        // Still never null while an account is under its caps.
        assert!(!super::pick_for(s.clone(), false).await.unwrap().is_null());
    }

    /// `can_pick` promises a turn that can run: an account with room, or one not read yet, under every strategy. It is not
    /// the fallback a pick hands out when nothing has room.
    #[tokio::test]
    async fn can_pick_needs_an_account_with_room() {
        for strategy in ["lowest-usage", "fill-first", "round-robin"] {
            let home = tempfile::tempdir().unwrap();
            let s = crate::test_server(home.path().to_path_buf());
            seed(&s, strategy, &[("five-hour-out", 0, 0.96, 0.3), ("week-out", 10, 0.1, 1.0)]);
            assert!(!super::pick_for(s.clone(), false).await.unwrap().is_null(), "{strategy}: a pick still falls back to one");
            assert!(!super::can_pick(s.clone(), false).await, "{strategy}: every account is drained");
            assert!(!super::has_room(s.clone(), false).await, "{strategy}");

            seed(&s, strategy, &[("roomy", 0, 0.94, 0.99)]);
            assert!(super::can_pick(s.clone(), false).await, "{strategy}: one has room");

            let home = tempfile::tempdir().unwrap();
            let s = crate::test_server(home.path().to_path_buf());
            seed(&s, strategy, &[("week-out", 0, 0.1, 1.0)]);
            seed_unread(&s, "unread", 0);
            assert!(super::can_pick(s.clone(), false).await, "{strategy}: an unread account counts as room, as for any new turn");
        }
    }

    /// A window read as full that has reset since is empty until it is read again, as the cap check takes it; a full one
    /// still running, or with no reset time, is full.
    #[tokio::test]
    async fn a_full_window_that_has_reset_has_room_again() {
        let at = |ms: i64| json!(chrono::DateTime::from_timestamp_millis(chrono::Utc::now().timestamp_millis() + ms).unwrap().to_rfc3339());
        for (window, other) in [("session", "weekly"), ("weekly", "session")] {
            for (resets, room) in [(at(-60_000), true), (at(3_600_000), false), (serde_json::Value::Null, false)] {
                let home = tempfile::tempdir().unwrap();
                let s = crate::test_server(home.path().to_path_buf());
                seed(&s, "round-robin", &[("busy", 0, 0.96, 0.2)]);
                seed_unread(&s, "reset", 0);
                {
                    let db = s._db_anchor.lock().unwrap();
                    let usage = json!({window: {"utilization": 1.0, "resetsAt": resets}, other: {"utilization": 0.1}});
                    db.execute("INSERT INTO managed_usage(account_id,usage) VALUES('reset',?)", [usage.to_string()]).unwrap();
                }
                assert_eq!(super::can_pick(s.clone(), false).await, room, "{window} resets at {resets}");
                if room {
                    assert_eq!(picks(&s, 2).await, vec!["reset"; 2], "the pick agrees: {window}");
                }
            }
        }
    }

    /// An account at a cap its owner set is no room, however empty it is; a Fable cap holds back only a Fable turn. A store
    /// that cannot be read is no promise either, while `has_room` keeps answering yes so a failed look refuses no work.
    #[tokio::test]
    async fn can_pick_leaves_out_capped_accounts_and_an_unreadable_store() {
        let home = tempfile::tempdir().unwrap();
        let s = crate::test_server(home.path().to_path_buf());
        seed(&s, "round-robin", &[("only", 0, 0.1, 0.5)]);
        let caps = |caps: serde_json::Value| {
            let db = s._db_anchor.lock().unwrap();
            let mut a = super::store::account(&db, "claude", "only").unwrap().unwrap();
            a["usageCaps"] = caps;
            super::store::update(&db, "claude", &a).unwrap();
        };
        caps(json!({"weekly": 40}));
        assert!(!super::can_pick(s.clone(), false).await, "at its weekly cap");
        caps(json!({"fable": 40}));
        {
            let db = s._db_anchor.lock().unwrap();
            let usage = json!({"session":{"utilization":0.1},"weekly":{"utilization":0.5},"weeklyScoped":[{"label":"Fable","utilization":0.6}]});
            db.execute("INSERT INTO managed_usage(account_id,usage) VALUES('only',?)", [usage.to_string()]).unwrap();
        }
        assert!(super::can_pick(s.clone(), false).await, "the Fable cap is not this turn's");
        assert!(!super::can_pick(s.clone(), true).await, "at its Fable cap");
        s._db_anchor.lock().unwrap().execute_batch("DROP TABLE managed_usage").unwrap();
        assert!(!super::can_pick(s.clone(), false).await, "no turn is moved on a guess");
        assert!(super::has_room(s.clone(), false).await, "a failed look refuses no work");
    }

    /// Under lowest-usage an account PPM has not read usage for is a last resort, but inside the highest priority it
    /// still goes first when that priority has nothing else: a new shared account is not passed over for a personal one.
    #[tokio::test]
    async fn an_unread_priority_account_is_not_passed_over_for_a_lower_priority_one() {
        let home = tempfile::tempdir().unwrap();
        let s = crate::test_server(home.path().to_path_buf());
        seed(&s, "lowest-usage", &[("personal", 0, 0.05, 0.05)]);
        seed_unread(&s, "shared", 10);
        assert_eq!(picks(&s, 3).await, vec!["shared"; 3]);

        // Beside a read account of the same priority, the read one still goes first.
        seed(&s, "lowest-usage", &[("shared-read", 10, 0.4, 0.4)]);
        assert_eq!(picks(&s, 2).await, vec!["shared-read"; 2]);

        // A lower priority that is unread does not beat a higher one that has room.
        let home = tempfile::tempdir().unwrap();
        let s = crate::test_server(home.path().to_path_buf());
        seed(&s, "lowest-usage", &[("shared", 10, 0.4, 0.4)]);
        seed_unread(&s, "fresh-personal", 0);
        assert_eq!(picks(&s, 2).await, vec!["shared"; 2]);
    }

    /// A priority outside the range (a hand-edited backup) counts as the nearest end of it, here and everywhere else.
    #[tokio::test]
    async fn a_priority_outside_the_range_is_clamped() {
        assert_eq!(super::priority_of(&json!({"priority": 500})), super::MAX_PRIORITY);
        assert_eq!(super::priority_of(&json!({"priority": -500})), super::MIN_PRIORITY);
        assert_eq!(super::priority_of(&json!({"priority": 1.5})), 0);
        assert_eq!(super::priority_of(&json!({})), 0);
        // 500 and 100 are the same priority, so the roomier account wins between them.
        let home = tempfile::tempdir().unwrap();
        let s = crate::test_server(home.path().to_path_buf());
        seed(&s, "lowest-usage", &[("edited", 500, 0.8, 0.8), ("normal", 100, 0.1, 0.1)]);
        assert_eq!(picks(&s, 2).await, vec!["normal"; 2]);
    }

    /// `PATCH /api/accounts/:id` sets the priority; a value that is not a whole number in range is refused.
    #[tokio::test]
    async fn patch_sets_the_priority_and_refuses_a_bad_value() {
        let home = tempfile::tempdir().unwrap();
        let s = crate::test_server(home.path().to_path_buf());
        seed(&s, "fill-first", &[("shared", 0, 0.1, 0.1)]);
        let call = |body: Value| super::patch(axum::extract::State(s.clone()), axum::extract::Path("shared".to_owned()), crate::body::Body(body, std::marker::PhantomData));
        assert_eq!(call(json!({"priority": 10})).await.unwrap().0["data"]["priority"], 10);
        let stored = || super::store::account(&s._db_anchor.lock().unwrap(), "claude", "shared").unwrap().unwrap()["priority"].clone();
        assert_eq!(stored(), 10);
        assert_eq!(call(json!({"priority": -5})).await.unwrap().0["data"]["priority"], -5);
        for bad in [json!(1.5), json!("10"), json!(101), json!(-101), json!(null)] {
            assert!(call(json!({"priority": bad.clone()})).await.is_err(), "{bad}");
        }
        assert_eq!(stored(), -5, "a refused value changes nothing");
        // One bad field refuses the whole call: the priority beside it is not saved.
        for body in [json!({"priority": 20, "label": ""}), json!({"priority": 20, "status": "x"}), json!({"priority": 20, "usageCaps": {"weekly": 0}}), json!({"priority": 20, "dailyGuardEnabled": "yes"}), json!({"dailyGuardEnabled": true, "priority": 500})] {
            assert!(call(body.clone()).await.is_err(), "{body}");
            assert_eq!(stored(), -5, "{body}");
        }
        let stored_guard = || super::store::account(&s._db_anchor.lock().unwrap(), "claude", "shared").unwrap().unwrap()["dailyGuardEnabled"].clone();
        assert_ne!(stored_guard(), json!(true), "a refused call did not switch the guard on either");
        let both = call(json!({"priority": 20, "label": "Alden", "dailyGuardEnabled": true})).await.unwrap().0["data"].clone();
        assert_eq!((both["priority"].clone(), both["label"].clone(), both["dailyGuardEnabled"].clone()), (json!(20), json!("Alden"), json!(true)));
        assert_eq!(stored_guard(), json!(true));
        let gone = super::patch(axum::extract::State(s.clone()), axum::extract::Path("nobody".to_owned()), crate::body::Body(json!({"priority": 1}), std::marker::PhantomData));
        assert!(gone.await.is_err(), "an unknown account is refused");
    }

    #[test]
    fn round_robin_follows_the_full_account_order() {
        let order: Vec<Value> = ["a", "b", "c"].iter().map(|id| json!(id)).collect();
        // The usual turn: the account after the last one.
        assert_eq!(round_robin(&order, Some(&json!("a")), &rows(&["a", "b", "c"])), 1);
        // Wraps to the first after the last account.
        assert_eq!(round_robin(&order, Some(&json!("c")), &rows(&["a", "b", "c"])), 0);
        // The last one was refused and excluded: the next after it in full order, not the first.
        assert_eq!(round_robin(&order, Some(&json!("b")), &rows(&["a", "c"])), 1);
        // A deleted or unset cursor starts from the first candidate.
        assert_eq!(round_robin(&order, Some(&json!("gone")), &rows(&["b", "c"])), 0);
        assert_eq!(round_robin(&order, None, &rows(&["c"])), 0);
    }
}

/// Unknown is a last resort, never an invented zero-percent reading.
fn usage_known(u: &Value) -> bool {
    u["session"]["utilization"].as_f64().is_some() || u["weekly"]["utilization"].as_f64().is_some()
}

/// Explain a failed pick without claiming that a usage-read cooldown blocks chat.
pub(super) fn unavailable_reason(db: &rusqlite::Connection) -> Result<String, api::Failure> {
    let now = chrono::Utc::now().timestamp();
    let rows: Vec<_> = store::all(db, "claude")?.into_iter()
        .filter(|a| a["status"] != "disabled" && a["reauthRequired"] != true).collect();
    let cooldown_enabled = settings_store::get(db, "account_cooldown_enabled")? == Some(json!(true));
    let mut earliest: Option<i64> = None;
    for a in &rows {
        let id = a["id"].as_str().unwrap_or("");
        let limit = settings_store::get(db, &format!("claude_limit_until/{id}"))?.and_then(|v| v.as_i64()).unwrap_or(0);
        let cooldown = if cooldown_enabled && a["status"] == "cooldown" { a["cooldownUntil"].as_i64().unwrap_or(0) } else { 0 };
        let until = limit.max(cooldown);
        if until <= now { return Ok("No account is available; check account status and sign-in in Settings.".into()); }
        earliest = Some(earliest.map_or(until, |old| old.min(until)));
    }
    Ok(match earliest.and_then(|t| chrono::DateTime::from_timestamp(t, 0)) {
        Some(at) => format!("All available accounts are held until {}", at.format("%Y-%m-%d %H:%M UTC")),
        None => "No account is available; enable an account and check sign-in in Settings.".into(),
    })
}

#[cfg(test)]
#[test]
fn account_status_wait_reason_names_earliest_real_hold() {
    let dir = tempfile::tempdir().unwrap();
    let s = crate::test_server(dir.path());
    let db = s._db_anchor.lock().unwrap();
    let now = chrono::Utc::now().timestamp();
    for (id, delay) in [("held-a", 3600), ("held-b", 7200)] {
        store::save(&db, &s.home, "claude", &json!({"id":id,"status":"active"}), &json!({})).unwrap();
        settings_store::put(&db, &format!("claude_limit_until/{id}"), &json!(now+delay)).unwrap();
    }
    let at = chrono::DateTime::from_timestamp(now+3600,0).unwrap().format("%Y-%m-%d %H:%M UTC").to_string();
    assert_eq!(unavailable_reason(&db).unwrap(), format!("All available accounts are held until {at}"));
    settings_store::put(&db, "claude_limit_until/held-a", &json!(now-1)).unwrap();
    assert!(!unavailable_reason(&db).unwrap().contains("held until"));
}
