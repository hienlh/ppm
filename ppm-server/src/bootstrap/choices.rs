use crate::{api, Server};
use axum::{
    body::Bytes,
    extract::{Path, State},
    http::HeaderMap,
    routing::{get, post},
    Router,
};
use rusqlite::OptionalExtension;
use serde_json::{json, Value};

pub fn read(db: &rusqlite::Connection, key: &str) -> Result<Value, api::Failure> {
    let raw: Option<String> = db
        .query_row("SELECT value FROM settings WHERE key=?", [key], |r| {
            r.get(0)
        })
        .optional()?;
    Ok(serde_json::from_str(raw.as_deref().unwrap_or("{}"))?)
}
fn save(db: &rusqlite::Connection, key: &str, value: &Value) -> Result<(), api::Failure> {
    db.execute("INSERT INTO settings(key,value) VALUES(?,?) ON CONFLICT(key) DO UPDATE SET value=excluded.value",rusqlite::params![key,value.to_string()])?;
    Ok(())
}
fn catalog() -> Vec<Value> {
    serde_json::from_str(include_str!("intros.json")).expect("valid feature list")
}
fn key(item: &Value) -> Option<(&str, &str)> {
    if let Some(pref) = item["uiPref"].as_str() {
        return Some(("ui_prefs", pref));
    }
    Some(match item["setting"].as_str()? {
        "voice_messages" => ("voice_message", "enabled"),
        "voice_self_learning" => ("voice_message", "self_learning"),
        "assistant_permission_mode" => ("assistant", "permission_mode"),
        "assistant_settings_tools" => ("assistant", "settings_tools"),
        "web_browser" => ("web_browser", "enabled"),
        "remembered_approvals" => ("remembered_approvals", "enabled"),
        "telegram_card_desk" => ("clawbot", "card_desk"),
        "agent_org" => ("agent_org", "enabled"),
        "smart_approvals" => ("smart_approvals", "enabled"),
        "learn_reflector" => ("learn", "reflector"),
        "learn_daily_card" => ("learn", "daily_card"),
        "learn_auto_save" => ("learn", "auto_save"),
        "learn_archive_offers" => ("learn", "archive_offers"),
        "next_step_fallback" => ("ai", NEXT_STEP_FALLBACK),
        "voice_replies" => ("voice_reply", "enabled"),
        _ => return None,
    })
}
/// The switches kept a level down: `ai.next_message_suggestions.enabled` (TS `answerFromSetting`/`writeSettingAnswer`) and
/// `ai.next_step_fallback.enabled` (ppm/155).
const NEXT_MESSAGE_SUGGESTIONS: &str = "next_message_suggestions";
const NEXT_STEP_FALLBACK: &str = "next_step_fallback";
fn nested(field: &str) -> bool {
    field == NEXT_MESSAGE_SUGGESTIONS || field == NEXT_STEP_FALLBACK
}
fn effective(db: &rusqlite::Connection, item: &Value) -> Result<Option<bool>, api::Failure> {
    if item["setting"] == NEXT_MESSAGE_SUGGESTIONS {
        // Only an explicit choice counts: the resolved default is "off" for every install.
        return Ok(read(db, "ai")?[NEXT_MESSAGE_SUGGESTIONS]["enabled"].as_bool());
    }
    if let Some((k, f)) = key(item) {
        let v = read(db, k)?;
        return Ok(if nested(f) {
            v[f]["enabled"].as_bool()
        } else if f == "permission_mode" {
            match v[f].as_str() {
                Some("full") => Some(true),
                Some("ask") => Some(false),
                _ => None,
            }
        } else {
            v[f].as_bool()
        });
    }
    let ai = read(db, "ai")?;
    let mut choices = item["tools"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|t| ai["ppm_tools"][t.as_str()?].as_bool());
    Ok(choices.next().map(|first| first || choices.any(|b| b)))
}
/// Writes the feature's switches; answers the chats Smart approvals' upgrade moved from Ask to Smart, for the caller to
/// put in force once the write is committed.
fn set(db: &rusqlite::Connection, item: &Value, on: bool) -> Result<Vec<String>, api::Failure> {
    if item["setting"] == "smart_approvals" && on {
        return crate::smart_approval::upgrade::apply_smart_approvals_upgrade(db);
    }
    if item["setting"] == NEXT_MESSAGE_SUGGESTIONS {
        let mut ai = read(db, "ai")?;
        if !ai[NEXT_MESSAGE_SUGGESTIONS].is_object() {
            ai[NEXT_MESSAGE_SUGGESTIONS] = json!({});
        }
        ai[NEXT_MESSAGE_SUGGESTIONS]["enabled"] = json!(on);
        save(db, "ai", &ai)?;
        return Ok(vec![]);
    }
    if let Some((k, f)) = key(item) {
        let mut value = read(db, k)?;
        if nested(f) {
            if !value[f].is_object() {
                value[f] = json!({});
            }
            value[f]["enabled"] = json!(on);
            save(db, k, &value)?;
            return Ok(vec![]);
        }
        value[f] = if f == "permission_mode" {
            json!(if on { "full" } else { "ask" })
        } else {
            json!(on)
        };
        save(db, k, &value)?;
        return Ok(vec![]);
    }
    let mut value = read(db, "ai")?;
    for t in item["tools"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
    {
        value["ppm_tools"][t] = json!(on);
    }
    save(db, "ai", &value)?;
    Ok(vec![])
}
/// Records "decided in Settings" inside a caller-owned `BEGIN IMMEDIATE` transaction so a settings write
/// and its feature-intro settlement commit or roll back atomically. True when anything was written.
pub(crate) fn settle_decided_in_tx(tx: &rusqlite::Transaction<'_>) -> Result<bool, api::Failure> {
    let mut states = read(tx, "feature_intros")?;
    let mut changed = false;
    for item in catalog() {
        let id = item["id"].as_str().unwrap();
        if !states[id]["answer"].is_null() {
            continue;
        }
        if let Some(on) = effective(tx, &item)? {
            let state = states.as_object_mut().unwrap().entry(id).or_insert_with(|| json!({"skips":0}));
            state["via"] = json!("settings");
            state["answeredAt"] = json!(format!("{:.3}", jiff::Timestamp::now()));
            state["answer"] = json!(if on { "on" } else { "off" });
            changed = true;
        }
    }
    if changed {
        save(tx, "feature_intros", &states)?;
    }
    Ok(changed)
}
/// Records "decided in Settings" for every unanswered feature whose switches are already set: the user chose
/// there, so the tour never asks. True when anything was written.
pub(crate) fn settle_decided_in_settings(db: &mut rusqlite::Connection) -> Result<bool, api::Failure> {
    let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    let changed = settle_decided_in_tx(&tx)?;
    tx.commit()?;
    Ok(changed)
}

const MAX_SKIPS: u64 = 3;

/// `parseState`: one stored entry in the shape every reader can trust, or `None` for anything malformed.
fn parse_state(raw: &Value) -> Option<Value> {
    let o = raw.as_object()?;
    let mut state = json!({
        "answer": match o.get("answer").and_then(Value::as_str) { Some(a @ ("on" | "off")) => json!(a), _ => Value::Null },
        "skips": o.get("skips").and_then(Value::as_u64).unwrap_or(0),
    });
    if let Some(at) = o.get("answeredAt").and_then(Value::as_str) {
        state["answeredAt"] = json!(at);
    }
    if let Some(via @ ("tour" | "skips" | "settings" | "install")) = o.get("via").and_then(Value::as_str) {
        state["via"] = json!(via);
    }
    if o.get("seenInSettings") == Some(&json!(true)) {
        state["seenInSettings"] = json!(true);
    }
    if let Some(at) = o.get("lastSkipAt").and_then(Value::as_str).filter(|at| at.parse::<jiff::Timestamp>().is_ok()) {
        state["lastSkipAt"] = json!(at);
    }
    Some(state)
}
/// `readFeatureIntroStates`: the stored record, unknown ids and malformed entries dropped.
fn parse_states(stored: &Value) -> serde_json::Map<String, Value> {
    catalog()
        .iter()
        .filter_map(|item| {
            let id = item["id"].as_str()?;
            Some((id.to_owned(), parse_state(stored.get(id)?)?))
        })
        .collect()
}
const SKIP_WINDOW_SECS: i64 = 12 * 60 * 60;
const VOICE_MESSAGES_INTRO: &str = "voice-messages-2026-11";

/// Not answered and skipped fewer than the allowed times.
fn still_open(state: &Value) -> bool {
    state["answer"].is_null() && state["skips"].as_u64().unwrap_or(0) < MAX_SKIPS
}
/// `introAskable`: self-learning and Auto-listen (`VOICE_DEPENDENT_SETTINGS`) mean nothing until voice messages are on
/// (or are asked on the same screen).
fn askable(tx: &rusqlite::Connection, item: &Value, states: &Value) -> Result<bool, api::Failure> {
    if !matches!(item["setting"].as_str(), Some("voice_self_learning" | "voice_replies")) {
        return Ok(true);
    }
    Ok(read(tx, "voice_message")?["enabled"] == true || still_open(&states[VOICE_MESSAGES_INTRO]))
}

/// `chatHistory` + `alreadyAskedAboutFeatures`: a new install has never had a chat and was never asked about, or set,
/// a feature. Any doubt answers "in use" or "unknown", and neither is settled.
#[derive(PartialEq)]
pub(crate) enum InstallUse {
    New,
    InUse,
    Unknown,
}
/// `chatHistory`: whether a chat was ever recorded (a chat row, or the `first_chat` milestone deleting chats leaves behind);
/// `None` when the database cannot say.
pub(crate) fn chat_history(db: &rusqlite::Connection) -> Option<bool> {
    match db.query_row(
        "SELECT EXISTS(SELECT 1 FROM chat_sessions) OR EXISTS(SELECT 1 FROM install_milestones WHERE name='first_chat')",
        [],
        |r| r.get::<_, bool>(0),
    ) {
        Ok(chatted) => Some(chatted),
        Err(e) => {
            log_warn!("feature-intros", "Could not read whether this install ever had a chat: {e}");
            None
        }
    }
}
pub(crate) fn install_use(db: &rusqlite::Connection) -> InstallUse {
    match chat_history(db) {
        None => return InstallUse::Unknown,
        Some(true) => return InstallUse::InUse,
        Some(false) => {}
    }
    let (Ok(record), Ok(ai)) = (read(db, "feature_intros"), read(db, "ai")) else { return InstallUse::Unknown };
    let asked = record.as_object().is_some_and(|o| !o.is_empty());
    let switched = ai["ppm_tools"].as_object().is_some_and(|o| !o.is_empty());
    if asked || switched { InstallUse::InUse } else { InstallUse::New }
}

/// `settleNewInstall`: every feature not yet decided takes its recommended answer, recorded `via: "install"`; a setting the new
/// config already holds (Smart and remembered approvals) keeps that value. Returns the ids whose value was written here.
/// `None` when the install is not new, or cannot be read.
pub(crate) fn settle_new_install_in_tx(tx: &rusqlite::Transaction<'_>) -> Result<Option<Vec<String>>, api::Failure> {
    let use_ = install_use(tx);
    if use_ != InstallUse::New {
        if use_ == InstallUse::Unknown {
            log_warn!("feature-intros", "Could not tell whether this install is new; its new features are left as they are");
        }
        return Ok(None);
    }
    let mut states = read(tx, "feature_intros")?;
    let mut written = vec![];
    let mut changed = false;
    for item in catalog() {
        let id = item["id"].as_str().unwrap().to_owned();
        if !states[&id]["answer"].is_null() {
            continue;
        }
        let recommended = item["recommended"].as_str() == Some("on");
        let already = effective(tx, &item)?;
        if already.is_none() {
            set(tx, &item, recommended)?;
            written.push(id.clone());
        }
        let state = states.as_object_mut().unwrap().entry(id).or_insert_with(|| json!({"skips":0}));
        state["answer"] = json!(if already.unwrap_or(recommended) { "on" } else { "off" });
        state["via"] = json!("install");
        state["answeredAt"] = json!(format!("{:.3}", jiff::Timestamp::now()));
        changed = true;
    }
    if changed {
        save(tx, "feature_intros", &states)?;
    }
    Ok(changed.then_some(written))
}

pub fn routes() -> Router<Server> {
    Router::new()
        .route("/api/feature-intros", get(view))
        .route("/api/feature-intros/answers", post(answers))
        .route("/api/feature-intros/skip", post(skip))
        .route("/api/feature-intros/{id}/{action}", post(change))
}

/// What a read settled, for the caller to announce once the transaction has committed.
#[derive(Default)]
pub(crate) struct Settled {
    pub new_install: bool,
    pub in_settings: bool,
    /// Features whose value a new install's settle wrote, and the Assistant's settings before and after it.
    pub written: Vec<String>,
    pub assistant: Option<(Value, Value)>,
}

async fn view(State(s): State<Server>) -> api::Reply {
    let (view, settled) = api::db(s.clone(), |db| view_settle(db)).await?;
    if settled.new_install {
        if let Some((before, after)) = &settled.assistant {
            s.assistant_saves.notify(before, after);
        }
        if settled.written.iter().any(|id| id == "telegram-card-desk-2026-11") {
            crate::assistant::telegram::bridge::refresh_card_desk(&s);
        }
        let _ = s.events.send(json!({"type":"feature-intros:changed","change":"install"}).to_string());
    }
    if settled.in_settings {
        let _ = s.events.send(json!({"type":"feature-intros:changed","change":"settings"}).to_string());
    }
    Ok(api::ok(view))
}
/// `featureIntrosView`.
#[cfg(test)]
pub(crate) fn view_in(db: &mut rusqlite::Connection) -> Result<Value, api::Failure> {
    Ok(view_settle(db)?.0)
}
/// The route's work: settle a new install first (so its values are not recorded as the user's own choice), then the features
/// decided in Settings, then list the questions still open.
pub(crate) fn view_settle(db: &mut rusqlite::Connection) -> Result<(Value, Settled), api::Failure> {
    let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    let mut settled = Settled::default();
    let before = crate::assistant::current_settings(&tx)?;
    if let Some(written) = settle_new_install_in_tx(&tx)? {
        settled.new_install = true;
        settled.assistant = Some((before, crate::assistant::current_settings(&tx)?));
        settled.written = written;
    }
    settled.in_settings = settle_decided_in_tx(&tx)?;
    let states = read(&tx, "feature_intros")?;
    let mut pending = vec![];
    let mut marked = vec![];
    let mut marked_answers = serde_json::Map::new();
    for item in catalog() {
        let id = item["id"].as_str().unwrap();
        let st = &states[id];
        // Decided without the user and not yet seen in Settings → Tools, which marks it NEW.
        if st["seenInSettings"] != true && !st["answer"].is_null() && (st["via"] == "install" || (st["via"] == "skips" && st["answer"] == "off")) {
            marked.push(id.to_owned());
            marked_answers.insert(id.to_owned(), st["answer"].clone());
        }
        if still_open(st) && askable(&tx, &item, &states)? {
            pending.push(item);
        }
    }
    tx.commit()?;
    // `isExistingUser`: a read that fails counts as new here, as in TS (it only decides whether the basic tour is offered).
    let existing = chat_history(db) == Some(true);
    Ok((
        json!({"pending":pending,"isExistingUser":existing,"newInSettings":marked,"newInSettingsAnswers":marked_answers}),
        settled,
    ))
}

struct Outcome {
    state: Value,
    saved: Option<(Value, Value)>,
    moved: Vec<String>,
}
/// One feature's answer, skip or Settings visit (`answerFeatureIntro`, `skipFeatureIntro`, `markFeatureIntroSeenInSettings`), written
/// into `states`; the caller saves them and commits.
fn apply_one(tx: &rusqlite::Transaction<'_>, states: &mut Value, item: &Value, action: &str, answer: Option<bool>) -> Result<Outcome, api::Failure> {
    let id = item["id"].as_str().unwrap().to_owned();
    let mut state = states.get(&id).cloned().unwrap_or(json!({"answer":null,"skips":0}));
    let now = jiff::Timestamp::now();
    let stamp = format!("{now:.3}");
    let mut saved = None::<(Value, Value)>;
    let mut moved = vec![];
    if action == "seen-in-settings" {
        state["seenInSettings"] = json!(true);
    } else if action != "skip" && action != "answer" {
        return Err(api::Failure(axum::http::StatusCode::NOT_FOUND, "Not found".into()));
    } else if state["answer"].is_null() {
        if let Some(on) = answer {
            let previously = effective(tx, item)?;
            let chosen = previously.unwrap_or(on);
            if previously.is_none() {
                let before = crate::assistant::current_settings(tx)?;
                moved = set(tx, item, on)?;
                saved = Some((before, crate::assistant::current_settings(tx)?));
            }
            state["answer"] = json!(if chosen { "on" } else { "off" });
            state["via"] = json!(if previously.is_some() { "settings" } else { "tour" });
            state["answeredAt"] = json!(stamp);
            state.as_object_mut().unwrap().remove("seenInSettings");
        } else if state["lastSkipAt"].as_str().and_then(|v| v.parse::<jiff::Timestamp>().ok()).is_none_or(|last| now.as_second() - last.as_second() >= SKIP_WINDOW_SECS) {
            let n = state["skips"].as_u64().unwrap_or(0) + 1;
            state["skips"] = json!(n);
            state["lastSkipAt"] = json!(stamp);
            if n >= MAX_SKIPS {
                state["answer"] = json!("off");
                state["via"] = json!("skips");
                state["answeredAt"] = json!(stamp);
            }
        }
    }
    states[&id] = state.clone();
    Ok(Outcome { state, saved, moved })
}

fn unknown(id: &str) -> api::Failure {
    api::Failure(axum::http::StatusCode::NOT_FOUND, format!("No feature introduction named \"{id}\""))
}
fn json_body(body: &Bytes) -> Option<serde_json::Map<String, Value>> {
    match serde_json::from_slice::<Value>(body).ok()? {
        Value::Object(o) => Some(o),
        _ => None,
    }
}

/// `POST /answers`: the one screen's Save, every switch at once, applied in registry order (voice messages before their self-learning).
async fn answers(State(s): State<Server>, headers: HeaderMap, body: Bytes) -> api::Reply {
    let answers = match json_body(&body).and_then(|mut o| o.remove("answers")) {
        Some(Value::Object(a)) => a,
        _ => return Err(api::bad("answers must be an object of feature ids")),
    };
    if answers.is_empty() {
        return Err(api::bad("answers is empty"));
    }
    if answers.values().any(|a| a != "on" && a != "off") {
        return Err(api::bad("every answer must be \"on\" or \"off\""));
    }
    let ids: Vec<String> = answers.keys().cloned().collect();
    batch(s, headers, "answer", ids, Some(answers)).await
}
/// `POST /skip`: the one screen's "Later", one skip per feature under the single skip's rules.
async fn skip(State(s): State<Server>, body: Bytes) -> api::Reply {
    let ids: Option<Vec<String>> = json_body(&body)
        .and_then(|mut o| o.remove("ids"))
        .and_then(|v| v.as_array().map(|a| a.iter().map(|i| i.as_str().map(str::to_owned)).collect::<Option<Vec<_>>>()))
        .flatten()
        .filter(|ids| !ids.is_empty());
    let Some(ids) = ids else { return Err(api::bad("ids must be a non-empty list of feature ids")) };
    batch(s, HeaderMap::new(), "skip", ids, None).await
}
/// What one Save or Later did, for the route to announce once the transaction has committed.
struct BatchOut {
    changed: Vec<String>,
    states: Value,
    saved: Option<(Value, Value)>,
    moved: Vec<String>,
    smart_on: bool,
    card_desk: bool,
}
/// `answerFeatureIntros` / `skipFeatureIntros` in one transaction.
fn batch_in(db: &mut rusqlite::Connection, kind: &str, ids: &[String], answers: Option<&serde_json::Map<String, Value>>) -> Result<BatchOut, api::Failure> {
    let items = catalog();
    // Nothing is written when any id is unknown.
    if let Some(bad) = ids.iter().find(|id| !items.iter().any(|i| i["id"] == **id)) {
        return Err(unknown(bad));
    }
    let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    // An answer first lets a switch already set in Settings decide, so a late answer cannot overwrite it
    // (`answerFeatureIntro`). A skip does not (`skipFeatureIntro`): the next read settles such a feature.
    if answers.is_some() {
        settle_decided_in_tx(&tx)?;
    }
    let mut states = Value::Object(parse_states(&read(&tx, "feature_intros")?));
    let before = crate::assistant::current_settings(&tx)?;
    let mut changed = vec![];
    let mut moved = vec![];
    let mut touched = false;
    let order: Vec<&Value> = match answers {
        Some(_) => items.iter().filter(|i| ids.iter().any(|id| i["id"] == *id)).collect(),
        None => ids.iter().filter_map(|id| items.iter().find(|i| i["id"] == *id)).collect(),
    };
    for item in order {
        let id = item["id"].as_str().unwrap();
        let answer = answers.map(|a| a[id] == "on");
        let was = states[id].clone();
        let out = apply_one(&tx, &mut states, item, kind, answer)?;
        if out.state != was {
            changed.push(id.to_owned());
        }
        touched |= out.saved.is_some();
        moved.extend(out.moved);
    }
    save(&tx, "feature_intros", &states)?;
    let after = crate::assistant::current_settings(&tx)?;
    tx.commit()?;
    let on = |id: &str| changed.iter().any(|c| c == id) && states[id]["answer"] == "on" && states[id]["via"] == "tour";
    let smart_on = on("smart-approvals-2026-11");
    let card_desk = touched && changed.iter().any(|c| c == "telegram-card-desk-2026-11");
    Ok(BatchOut { states: Value::Object(parse_states(&states)), saved: touched.then_some((before, after)), moved, smart_on, card_desk, changed })
}
async fn batch(s: Server, headers: HeaderMap, kind: &'static str, ids: Vec<String>, answers: Option<serde_json::Map<String, Value>>) -> api::Reply {
    let announce_ids = ids.clone();
    let BatchOut { changed, states, saved, moved, smart_on, card_desk } =
        api::db(s.clone(), move |db| batch_in(db, kind, &ids, answers.as_ref())).await?;
    if let Some((before, after)) = &saved {
        s.assistant_saves.notify(before, after);
        if card_desk {
            crate::assistant::telegram::bridge::refresh_card_desk(&s);
        }
        for id in &moved {
            let canonical = s.chats.canonical_of(id);
            s.chats.put_mode_in_force(&s, id, &canonical, "acceptEdits");
        }
        if smart_on {
            let _ = s.events.send(json!({"type":"approvals:rules_changed"}).to_string());
            crate::basic::settings_store::announce(&s, &headers, "ai");
        }
    }
    // Like a single skip, a skip is announced even when nothing was counted: it tells every other open device to close the question.
    if !changed.is_empty() || kind == "skip" {
        let _ = s.events.send(json!({"type":"feature-intros:changed","change":kind,"ids":announce_ids}).to_string());
    }
    Ok(api::ok(json!({"changed":changed,"states":states})))
}

async fn change(
    State(s): State<Server>,
    headers: HeaderMap,
    Path((id, action)): Path<(String, String)>,
    body: Bytes,
) -> api::Reply {
    let answer = if action == "answer" {
        let v: Value =
            serde_json::from_slice(&body).map_err(|_| api::bad("Expected a JSON body"))?;
        Some(match v["answer"].as_str() {
            Some("on") => true,
            Some("off") => false,
            _ => return Err(api::bad("answer must be \"on\" or \"off\"")),
        })
    } else {
        None
    };
    api::db(s.clone(),move|db|{
        let item=catalog().into_iter().find(|v|v["id"]==id).ok_or_else(||unknown(&id))?;
        let tx=db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let mut states=read(&tx,"feature_intros")?;
        let before=states.get(&id).cloned().unwrap_or(json!({"answer":null,"skips":0}));
        let Outcome{state,saved,moved}=apply_one(&tx,&mut states,&item,&action,answer)?;
        save(&tx,"feature_intros",&states)?;tx.commit()?;
        // The answer may have written the Assistant's settings: whoever depends on them hears it, as after a pane save.
        if let Some((before,after))=&saved{
            s.assistant_saves.notify(before,after);
            if item["setting"]=="telegram_card_desk"{
                crate::assistant::telegram::bridge::refresh_card_desk(&s);
            }
            // `applyChatPermissionMode` for every chat moved from Ask to Smart: its open tab is told, a live subprocess restarts.
            for id in &moved { let canonical=s.chats.canonical_of(id); s.chats.put_mode_in_force(&s, id, &canonical, "acceptEdits"); }
            if item["setting"]=="smart_approvals" && state["answer"]=="on" {
                let _ = s.events.send(json!({"type":"approvals:rules_changed"}).to_string());
                crate::basic::settings_store::announce(&s, &headers, "ai");
            }
        }
        if before!=state || action=="skip"{let _=s.events.send(json!({"type":"feature-intros:changed","id":id,"change":if action=="seen-in-settings"{"seen"}else{&action},"answer":state["answer"]}).to_string());}
        Ok(api::ok(state))
    }).await
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fresh() -> (tempfile::TempDir, crate::storage::Db) {
        let dir = tempfile::tempdir().unwrap();
        let db = crate::storage::open_known(dir.path(), None).unwrap();
        (dir, db)
    }
    fn ids(v: &Value) -> Vec<String> {
        v.as_array().unwrap().iter().map(|i| i["id"].as_str().unwrap().to_owned()).collect()
    }
    fn add_chat(db: &rusqlite::Connection) {
        db.execute("INSERT INTO chat_sessions(id,project,title,created) VALUES('c1',NULL,'t','2026-12-09')", []).unwrap();
    }

    #[test]
    fn every_catalog_entry_has_a_recommended_answer() {
        for item in catalog() {
            assert!(matches!(item["recommended"].as_str(), Some("on" | "off")), "{}", item["id"]);
        }
    }

    #[test]
    fn a_new_install_is_asked_nothing_and_every_feature_takes_its_recommended_answer() {
        let (_dir, mut db) = fresh();
        let (view, settled) = view_settle(&mut db).unwrap();
        assert!(settled.new_install);
        assert!(!settled.in_settings, "the values the settle wrote are not recorded as the user's own choice");
        assert_eq!(view["pending"], json!([]));
        assert_eq!(view["isExistingUser"], false);
        let new_ids: Vec<String> = view["newInSettings"].as_array().unwrap().iter().map(|v| v.as_str().unwrap().to_owned()).collect();
        assert_eq!(new_ids, catalog().iter().map(|i| i["id"].as_str().unwrap().to_owned()).collect::<Vec<_>>());
        let states = read(&db, "feature_intros").unwrap();
        for item in catalog() {
            let id = item["id"].as_str().unwrap();
            // A new config starts with Smart approvals on: that value is kept, and recorded as the install's answer.
            let expected = if id == "smart-approvals-2026-11" { json!("on") } else { item["recommended"].clone() };
            assert_eq!(states[id]["via"], "install", "{id}");
            assert_eq!(states[id]["answer"], expected, "{id}");
            assert_eq!(view["newInSettingsAnswers"][id], expected, "{id}");
        }
        // The answers sit where each feature lives.
        assert_eq!(read(&db, "ai").unwrap()["ppm_tools"]["send_to_session"], false);
        assert_eq!(read(&db, "assistant").unwrap()["settings_tools"], true);
        assert_eq!(read(&db, "assistant").unwrap()["permission_mode"], "ask");
        assert_eq!(read(&db, "voice_message").unwrap()["enabled"], false);
        assert_eq!(read(&db, "voice_message").unwrap()["self_learning"], true);
        assert_eq!(read(&db, "web_browser").unwrap()["enabled"], false);
        assert_eq!(read(&db, "clawbot").unwrap()["card_desk"], true);
        assert_eq!(read(&db, "agent_org").unwrap()["enabled"], true);
        // The new config's own Smart and remembered approvals are kept, and recorded as answered "on".
        assert_eq!(read(&db, "smart_approvals").unwrap()["enabled"], true);
        assert_eq!(states["smart-approvals-2026-11"]["answer"], "on");
        assert_eq!(read(&db, "ui_prefs").unwrap()["gutterChanges"], false);
        // ppm/154 phase D: the daily card and the archive offers on, auto-save off, each an explicit setting.
        let learn = read(&db, "learn").unwrap();
        assert_eq!((learn["daily_card"].as_bool(), learn["archive_offers"].as_bool(), learn["auto_save"].as_bool()), (Some(true), Some(true), Some(false)));
        // A second read is a no-op.
        let (_, again) = view_settle(&mut db).unwrap();
        assert!(!again.new_install && !again.in_settings);
    }

    #[test]
    fn an_install_with_a_chat_is_asked_everything_and_nothing_is_written() {
        let (_dir, mut db) = fresh();
        add_chat(&db);
        let (view, settled) = view_settle(&mut db).unwrap();
        // Only the new config's own Smart and remembered approvals count as already decided (in Settings).
        assert!(!settled.new_install && settled.in_settings);
        assert_eq!(view["isExistingUser"], true);
        assert_eq!(ids(&view["pending"]).len(), catalog().len() - 2);
        assert_eq!(view["newInSettings"], json!([]));
        assert_eq!(read(&db, "feature_intros").unwrap().as_object().unwrap().len(), 2);
        for item in catalog().iter().filter(|i| i["id"] != "smart-approvals-2026-11" && i["id"] != "remembered-approvals-2026-11") {
            assert_eq!(effective(&db, item).unwrap(), None, "{}", item["id"]);
        }
    }

    #[test]
    fn deleting_every_chat_does_not_make_the_install_new_again() {
        let (_dir, mut db) = fresh();
        add_chat(&db);
        db.execute("DELETE FROM chat_sessions", []).unwrap();
        let milestone: i64 = db.query_row("SELECT count(*) FROM install_milestones WHERE name='first_chat'", [], |r| r.get(0)).unwrap();
        assert_eq!(milestone, 1);
        let (view, settled) = view_settle(&mut db).unwrap();
        assert!(!settled.new_install);
        assert_eq!(view["isExistingUser"], true);
        assert_eq!(ids(&view["pending"]).len(), catalog().len() - 2);
    }

    #[test]
    fn an_install_that_was_asked_or_set_a_feature_is_not_new() {
        let (_dir, mut db) = fresh();
        let tx = db.transaction().unwrap();
        save(&tx, "ai", &json!({"ppm_tools": {"search_sessions": true}})).unwrap();
        tx.commit().unwrap();
        assert!(install_use(&db) == InstallUse::InUse);
        let (_dir2, db2) = fresh();
        save(&db2, "feature_intros", &json!({"x": {"answer": null, "skips": 1}})).unwrap();
        assert!(install_use(&db2) == InstallUse::InUse);
        let (_dir3, db3) = fresh();
        assert!(install_use(&db3) == InstallUse::New);
        db3.execute("DROP TABLE install_milestones", []).unwrap();
        assert!(install_use(&db3) == InstallUse::Unknown, "an unreadable database is never settled");
    }

    #[test]
    fn a_pre_v4_database_gains_the_milestone_table_and_keeps_its_chats_as_history() {
        let dir = tempfile::tempdir().unwrap();
        {
            let db = crate::storage::open_known(dir.path(), None).unwrap();
            add_chat(&db);
            db.execute_batch("DROP TRIGGER install_milestone_first_chat; DROP TABLE install_milestones; PRAGMA user_version = 3;").unwrap();
        }
        let mut db = crate::storage::open_known(dir.path(), None).unwrap();
        let version: i64 = db.query_row("PRAGMA user_version", [], |r| r.get(0)).unwrap();
        assert_eq!(version, crate::storage::SCHEMA_VERSION);
        let milestone: i64 = db.query_row("SELECT count(*) FROM install_milestones WHERE name='first_chat'", [], |r| r.get(0)).unwrap();
        assert_eq!(milestone, 1, "an install that already has a chat is backfilled");
        let chats: i64 = db.query_row("SELECT count(*) FROM chat_sessions", [], |r| r.get(0)).unwrap();
        assert_eq!(chats, 1);
        assert!(!view_settle(&mut db).unwrap().1.new_install);
    }

    #[test]
    fn self_learning_waits_for_voice_messages_unless_they_are_asked_on_the_same_screen() {
        let (_dir, mut db) = fresh();
        add_chat(&db);
        let learning = "voice-self-learning-2026-11";
        assert!(ids(&view_in(&mut db).unwrap()["pending"]).contains(&learning.to_owned()));
        // Voice messages decided off: self-learning is not asked.
        let tx = db.transaction().unwrap();
        let mut states = json!({});
        states["voice-messages-2026-11"] = json!({"answer": "off", "skips": 0, "via": "tour"});
        save(&tx, "feature_intros", &states).unwrap();
        tx.commit().unwrap();
        // Settings has no `voice_message.enabled` row, so the question is still hidden.
        assert!(!ids(&view_in(&mut db).unwrap()["pending"]).contains(&learning.to_owned()));
    }

    #[test]
    fn auto_listen_waits_for_voice_messages_and_its_switch_in_settings_answers_it() {
        let (_dir, mut db) = fresh();
        add_chat(&db);
        let replies = "voice-replies-2026-12".to_owned();
        assert!(ids(&view_in(&mut db).unwrap()["pending"]).contains(&replies), "asked beside voice messages");
        save(&db, "feature_intros", &json!({"voice-messages-2026-11": {"answer": "off", "skips": 0, "via": "tour"}})).unwrap();
        assert!(!ids(&view_in(&mut db).unwrap()["pending"]).contains(&replies), "nothing to read aloud without voice messages");
        save(&db, "voice_message", &json!({"enabled": true})).unwrap();
        assert!(ids(&view_in(&mut db).unwrap()["pending"]).contains(&replies));
        // The Settings → Voice switch (PUT /voice-reply-settings) is the answer.
        save(&db, "voice_reply", &json!({"enabled": true, "when": "voice"})).unwrap();
        assert!(settle_decided_in_settings(&mut db).unwrap());
        let states = read(&db, "feature_intros").unwrap();
        assert_eq!((states[&replies]["answer"].as_str(), states[&replies]["via"].as_str()), (Some("on"), Some("settings")));
        // Its own answer writes only the switch.
        set(&db, catalog().iter().find(|i| i["id"] == replies.as_str()).unwrap(), false).unwrap();
        assert_eq!(read(&db, "voice_reply").unwrap(), json!({"enabled": false, "when": "voice"}));
    }

    #[test]
    fn the_next_step_box_asks_its_tool_on_and_its_fallback_off_and_neither_runs_before_the_answer() {
        let (box_id, fallback_id) = ("next-step-box-2026-12", "next-step-fallback-2026-12");
        let item = |id: &str| catalog().into_iter().find(|i| i["id"] == id).unwrap();
        assert_eq!((item(box_id)["recommended"].as_str(), item(fallback_id)["recommended"].as_str()), (Some("on"), Some("off")));
        let (_dir, mut db) = fresh();
        add_chat(&db);
        let pending = ids(&view_in(&mut db).unwrap()["pending"]);
        assert!(pending.contains(&box_id.to_owned()) && pending.contains(&fallback_id.to_owned()), "{pending:?}");
        // Unanswered: the tool is off and the fallback does not run.
        let ai = read(&db, "ai").unwrap();
        assert!(!crate::tab_tools::tool_on(&ai, crate::next_step::TOOL));
        assert!(!crate::next_step::fallback_from_ai(&ai).enabled);
        // A cap saved in Settings is no answer; the fallback switch is.
        save(&db, "ai", &json!({"next_step_fallback": {"daily_budget_usd": 1}})).unwrap();
        assert!(!settle_decided_in_settings(&mut db).unwrap());
        // The answers land on the tool switch and on `ai.next_step_fallback.enabled`, keeping the cap.
        set(&db, &item(box_id), true).unwrap();
        set(&db, &item(fallback_id), true).unwrap();
        let ai = read(&db, "ai").unwrap();
        assert_eq!(ai["next_step_fallback"], json!({"daily_budget_usd": 1, "enabled": true}));
        assert!(crate::tab_tools::tool_on(&ai, crate::next_step::TOOL));
        assert!(crate::next_step::fallback_from_ai(&ai).enabled);
    }

    fn strs(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn an_unreadable_chat_history_settles_nothing_and_reads_as_not_existing_rather_than_failing() {
        let (_dir, mut db) = fresh();
        db.execute_batch("DROP TRIGGER install_milestone_first_chat; DROP TABLE install_milestones;").unwrap();
        let (view, settled) = view_settle(&mut db).expect("a failed chat read is not a 500");
        assert!(!settled.new_install, "not knowing is never a reason to turn a feature on");
        assert_eq!(view["isExistingUser"], false, "TS isExistingUser: chatHistory() === 'chatted'");
        assert_eq!(chat_history(&db), None);
        let states = read(&db, "feature_intros").unwrap();
        assert!(states.as_object().unwrap().values().all(|s| s["via"] != "install"));
    }

    #[test]
    fn later_counts_a_skip_even_for_a_feature_whose_switch_is_set_in_settings_as_ts_does() {
        let (_dir, mut db) = fresh();
        add_chat(&db);
        save(&db, "ai", &json!({"ppm_tools": {"send_to_session": true}})).unwrap();
        let out = batch_in(&mut db, "skip", &strs(&["session-tools-2026-11"]), None).unwrap();
        assert_eq!(out.changed, strs(&["session-tools-2026-11"]));
        assert_eq!(out.states["session-tools-2026-11"]["skips"], 1);
        assert!(out.states["session-tools-2026-11"]["answer"].is_null());
        // The next read settles it from the switch.
        let view = view_in(&mut db).unwrap();
        assert!(!ids(&view["pending"]).contains(&"session-tools-2026-11".to_owned()));
        assert_eq!(read(&db, "feature_intros").unwrap()["session-tools-2026-11"]["via"], "settings");
        // Save still lets a switch set in Settings decide first: no "changed" for it.
        let (_dir2, mut db2) = fresh();
        add_chat(&db2);
        save(&db2, "ai", &json!({"ppm_tools": {"send_to_session": true}})).unwrap();
        let answers = json!({"session-tools-2026-11": "off"});
        let out = batch_in(&mut db2, "answer", &strs(&["session-tools-2026-11"]), answers.as_object()).unwrap();
        assert!(out.changed.is_empty());
        assert_eq!(out.states["session-tools-2026-11"]["answer"], "on");
    }

    #[test]
    fn next_message_suggestions_are_answered_by_their_own_switch_and_only_an_explicit_one() {
        let id = "next-message-suggestions-2026-12";
        let (_dir, mut db) = fresh();
        add_chat(&db);
        // A saved budget is no answer: the question stays.
        save(&db, "ai", &json!({"next_message_suggestions": {"daily_budget_usd": 1}})).unwrap();
        assert!(ids(&view_in(&mut db).unwrap()["pending"]).contains(&id.to_owned()));
        let answers = json!({id: "on"});
        let out = batch_in(&mut db, "answer", &strs(&[id]), answers.as_object()).unwrap();
        assert_eq!(out.states[id]["answer"], "on");
        assert_eq!(read(&db, "ai").unwrap()["next_message_suggestions"], json!({"daily_budget_usd": 1, "enabled": true}));
        // Switched in Settings on another install: decided there, never asked.
        let (_dir2, mut db2) = fresh();
        add_chat(&db2);
        save(&db2, "ai", &json!({"next_message_suggestions": {"enabled": false}})).unwrap();
        assert!(!ids(&view_in(&mut db2).unwrap()["pending"]).contains(&id.to_owned()));
        assert_eq!(read(&db2, "feature_intros").unwrap()[id]["via"], "settings");
    }

    #[test]
    fn save_and_later_answer_with_parsed_states_dropping_malformed_and_unknown_entries() {
        let (_dir, mut db) = fresh();
        add_chat(&db);
        save(&db, "feature_intros", &json!({
            "session-tools-2026-11": {"answer": "maybe", "skips": -1, "via": "elsewhere", "seenInSettings": "yes", "lastSkipAt": "not a date", "extra": 1},
            "voice-messages-2026-11": "garbage",
            "nope-2026-11": {"answer": "on", "skips": 0},
            "agent-org-2026-11": {"answer": "on", "skips": 0, "via": "tour", "answeredAt": "2026-12-01T00:00:00.000Z"},
        })).unwrap();
        let out = batch_in(&mut db, "skip", &strs(&["session-schedules-2026-11"]), None).unwrap();
        let states = out.states.as_object().unwrap();
        assert_eq!(states["session-tools-2026-11"], json!({"answer": null, "skips": 0}));
        assert!(!states.contains_key("voice-messages-2026-11"));
        assert!(!states.contains_key("nope-2026-11"));
        assert_eq!(states["agent-org-2026-11"]["via"], "tour");
        assert_eq!(states["session-schedules-2026-11"]["skips"], 1);
        // A malformed answer is no answer: Save decides it.
        let answers = json!({"session-tools-2026-11": "on"});
        let out = batch_in(&mut db, "answer", &strs(&["session-tools-2026-11"]), answers.as_object()).unwrap();
        assert_eq!(out.changed, strs(&["session-tools-2026-11"]));
        assert_eq!(out.states["session-tools-2026-11"]["via"], "tour");
    }

    async fn post_intro_and_collect_ai_changed(path: &str, body: &str, headers: &[(&str, &str)]) -> Value {
        use axum::{body::Body, http::{Request, StatusCode}};
        use tower::ServiceExt;

        let tmp = tempfile::tempdir().unwrap();
        let server = crate::test_server(tmp.path());
        // A brand-new DB seeds `smart_approvals = {"enabled": true}`; clear it so answering "on"
        // runs the upgrade and broadcasts `settings:changed` for section `ai`.
        api::db(server.clone(), |db| {
            db.execute("DELETE FROM settings WHERE key='smart_approvals'", [])?;
            Ok(())
        })
        .await
        .unwrap();

        let app = routes().with_state(server.clone());
        let mut rx = server.events.subscribe();

        let mut req = Request::post(path);
        for (k, v) in headers {
            req = req.header(*k, *v);
        }
        let resp = app
            .oneshot(req.body(Body::from(body.to_owned())).unwrap())
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);

        let mut ai_events = vec![];
        while let Ok(raw) = rx.try_recv() {
            let v: Value = serde_json::from_str(&raw).unwrap();
            if v["type"] == "settings:changed" && v["section"] == "ai" {
                ai_events.push(v);
            }
        }
        assert_eq!(ai_events.len(), 1, "expected exactly one settings:changed ai event");
        ai_events.pop().unwrap()
    }

    #[tokio::test]
    async fn answers_smart_approvals_broadcasts_client_id_from_header() {
        let path = "/api/feature-intros/answers";
        let body = r#"{"answers":{"smart-approvals-2026-11":"on"}}"#;
        let client_id = "550e8400-e29b-41d4-a716-446655440000";

        let ev = post_intro_and_collect_ai_changed(path, body, &[("x-ppm-settings-client", client_id)]).await;
        assert_eq!(ev, json!({"type": "settings:changed", "section": "ai", "clientId": client_id}));

        let ev = post_intro_and_collect_ai_changed(path, body, &[]).await;
        assert_eq!(ev, json!({"type": "settings:changed", "section": "ai"}));

        let ev = post_intro_and_collect_ai_changed(path, body, &[("x-ppm-settings-client", "bad_id!")]).await;
        assert_eq!(ev, json!({"type": "settings:changed", "section": "ai"}));

        let ev = post_intro_and_collect_ai_changed(
            path,
            body,
            &[("x-ppm-settings-client", "page-1234-abcd"), ("x-ppm-settings-client", "page-5678-efgh")],
        )
        .await;
        assert_eq!(ev, json!({"type": "settings:changed", "section": "ai"}));
    }

    #[tokio::test]
    async fn single_smart_approvals_answer_broadcasts_client_id_from_header() {
        let path = "/api/feature-intros/smart-approvals-2026-11/answer";
        let body = r#"{"answer":"on"}"#;
        let client_id = "550e8400-e29b-41d4-a716-446655440000";

        let ev = post_intro_and_collect_ai_changed(path, body, &[("x-ppm-settings-client", client_id)]).await;
        assert_eq!(ev, json!({"type": "settings:changed", "section": "ai", "clientId": client_id}));

        let ev = post_intro_and_collect_ai_changed(path, body, &[]).await;
        assert_eq!(ev, json!({"type": "settings:changed", "section": "ai"}));

        let ev = post_intro_and_collect_ai_changed(path, body, &[("x-ppm-settings-client", "bad_id!")]).await;
        assert_eq!(ev, json!({"type": "settings:changed", "section": "ai"}));

        let ev = post_intro_and_collect_ai_changed(
            path,
            body,
            &[("x-ppm-settings-client", "page-1234-abcd"), ("x-ppm-settings-client", "page-5678-efgh")],
        )
        .await;
        assert_eq!(ev, json!({"type": "settings:changed", "section": "ai"}));
    }
}
