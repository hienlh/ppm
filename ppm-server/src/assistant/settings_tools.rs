//! The settings tools' logic, for the Assistant's MCP endpoint (`settings_get`, `settings_set`, `settings_history`,
//! `settings_undo`). The endpoint owns the card: it calls `plan_*`, asks with the plan's `summary` and
//! `always_ask`, and only after an Allow calls `apply_*`. Nothing here asks, and nothing here writes before `apply_*`.
//!
//! An `Err(text)` is the tool's error answer, worded for the agent. A secret is never read: its answer is whether
//! one is stored, and the link to its field.
use super::settings_apply::{self as apply, UndoOpts};
use super::settings_catalog::{change_tier, check_value, enum_values, format_value, offer_user, same_value, settings_field, settings_field_link, settings_link_path, Entry, Lookup, Refused, Spec, Tier};
use super::settings_entries::{all_settings, lookup};
use super::settings_log::{self as log, NewChange};
use super::settings_refused::{REFUSED_SETTINGS, UNCOVERED_CATEGORIES};
use super::settings_route::CallRoute;
use crate::api::{self, Failure};
use crate::Server;
use rusqlite::Connection;
use serde_json::{json, Value};

const MAX_CHANGES: usize = 10;
const MAX_KEYS: usize = 40;

/// Who the turn is for: where it was typed and which chat it is.
#[derive(Clone, Debug)]
pub struct ToolContext {
    pub session_id: Option<String>,
    /// `telegram` when the turn the user started was typed on Telegram, else `ppm`.
    pub origin: &'static str,
}

/// Whether "Let the Assistant change settings" is on. The endpoint hides the tools while it is off; a call that
/// arrives anyway (a session started before they were turned off) is refused with `OFF`.
pub fn tools_on(db: &Connection) -> bool {
    super::settings::settings_tools_on(db).unwrap_or(false)
}
pub const OFF: &str = "The settings tools are off: the user turns them on in Settings → PPM Assistant → Changes. Open that pane for them instead.";

fn allowed(entry: &Entry) -> Value {
    match &entry.spec {
        Spec::Enum { labels, .. } => {
            let mut o = json!({"oneOf": enum_values(&entry.spec)});
            if !labels.is_empty() {
                o["labels"] = Value::Object(labels.iter().map(|(k, l)| ((*k).to_owned(), json!(l))).collect());
            }
            o
        }
        Spec::Int { min, max, unit } => {
            let mut w = json!({"min":min,"max":max});
            if let Some(u) = unit {
                w["unit"] = json!(u);
            }
            json!({"wholeNumber": w})
        }
        Spec::Decimal { min, max, unit, unset } => {
            let mut w = json!({"min":min,"max":max,"decimals":2});
            if let Some(u) = unit {
                w["unit"] = json!(u);
            }
            let mut o = json!({"number": w});
            if let Some(u) = unset {
                o["orNull"] = json!(u);
            }
            o
        }
        Spec::OptionalInt { min, max, unit, unset } => {
            let mut w = json!({"min":min,"max":max});
            if let Some(u) = unit {
                w["unit"] = json!(u);
            }
            json!({"wholeNumber": w, "orNull": unset})
        }
        Spec::Text { max_length, multiline } => json!({"text":{"maxLength":max_length,"multiline":multiline}}),
        Spec::StringList { max_items, .. } => json!({"listOfStrings":{"maxItems":max_items}}),
        Spec::IdList { max_items } => json!({"listOfIds":{"maxItems":max_items}}),
        Spec::PlaceMap { max_items, places } => json!({"mapOfPlaces":{"maxItems":max_items,"places":places}}),
        Spec::Boolean => json!("boolean"),
        Spec::Time => json!("time"),
    }
}

fn describe(db: &Connection, entry: &Entry) -> Value {
    let value = (entry.read)(db);
    let changes = if entry.tier == Tier::Card {
        format!("always with a card ({})", entry.card_reason.unwrap_or(""))
    } else if entry.card_when.is_some() {
        format!("without a card in Full mode, except {} ({}); with one in Ask mode", entry.card_when_text.unwrap_or(""), entry.card_reason.unwrap_or(""))
    } else {
        "without a card in Full mode, with one in Ask mode".into()
    };
    let mut out = json!({"key":entry.key,"label":entry.label,"value":value,"shown":format_value(entry, &value),"allowed":allowed(entry),"changes":changes});
    if let Some(note) = entry.note {
        out["note"] = json!(note);
    }
    out
}

fn describe_refused(db: &Connection, r: &Refused) -> Value {
    let mut out = json!({"key":r.key,"label":r.label,"refused":r.reason});
    match r.key {
        "remote_desktop.passkeys" => out["protection"] = json!("owner-read-only"),
        "remote_desktop.passkey_remove" | "remote_desktop.admin_unlock" => out["protection"] = json!("always-card"),
        "remote_desktop.owner_binding" => out["protection"] = json!("administrator-only"),
        _ => {},
    }
    if let Some(is_set) = r.is_set {
        out["secret"] = json!(true);
        out["set"] = json!(is_set(db));
    }
    if let Some(tool) = r.use_instead {
        out["useInstead"] = json!(tool);
    }
    // The exact field, for the user to change themselves: a link (Telegram) or the same spot opened on their screen.
    out["openInPpm"] = json!(settings_field_link(r.category, r.key));
    out["openOnScreen"] = json!({"tool":"ui_open_tab","kind":"settings","target":{"section":r.category,"field":settings_field(r.key)}});
    out
}

/// `settings_get`: the areas, an area's settings, or named keys.
pub fn get(db: &Connection, args: &Value) -> Result<Value, String> {
    if args["area"] == "manager-rules" {
        return Ok(json!({"area":"manager-rules", "settings":[super::rules_propose_tool::global_setting(db).map_err(|e| e.1)?]}));
    }
    if let Some(keys) = args.get("keys").filter(|v| !v.is_null()) {
        let keys = keys.as_array().filter(|k| !k.is_empty() && k.len() <= MAX_KEYS && k.iter().all(Value::is_string));
        let Some(keys) = keys else { return Err(format!("`keys` must be a list of 1 to {MAX_KEYS} setting keys.")) };
        let settings: Vec<Value> = keys
            .iter()
            .map(|k| {
                let key = k.as_str().unwrap();
                if key == "manager_rules.global" {
                    return super::rules_propose_tool::global_setting(db)
                        .unwrap_or_else(|_| json!({"key":key,"error":"Rules could not be read"}));
                }
                match lookup(db, key) {
                    Lookup::Setting(entry) => describe(db, &entry),
                    Lookup::Refused(r) => describe_refused(db, r),
                    Lookup::Unknown => json!({"key":key,"unknown":"No such setting here. Call settings_get with no arguments for the areas, then with `area`."}),
                }
            })
            .collect();
        return Ok(json!({"settings":settings}));
    }
    if let Some(area) = args.get("area").filter(|v| !v.is_null()) {
        let Some(area) = area.as_str() else { return Err("`area` must be one of the area ids settings_get lists.".into()) };
        let entries: Vec<Entry> = all_settings(db).into_iter().filter(|e| e.category == area).collect();
        let refused: Vec<&Refused> = REFUSED_SETTINGS.iter().filter(|r| r.category == area).collect();
        let uncovered = UNCOVERED_CATEGORIES.iter().find(|u| u.category == area);
        if entries.is_empty() && refused.is_empty() && uncovered.is_none() {
            return Err(format!("Unknown area \"{}\".", area.chars().take(40).collect::<String>()));
        }
        let mut out = json!({"area":area,"openInPpm":settings_link_path(area),"settings":entries.iter().map(|e| describe(db, e)).collect::<Vec<_>>()});
        if !refused.is_empty() {
            out["notChangeableHere"] = json!(refused.iter().map(|r| describe_refused(db, r)).collect::<Vec<_>>());
        }
        if let Some(u) = uncovered {
            out["elsewhere"] = json!(u.reason);
        }
        if area == "accounts" {
            // Read-only: each Claude account's limits as last read, Fable's own weekly limit and what a Fable reset
            // gives back included, so the Assistant can say whether spending one is worth it.
            out["claudeUsage"] = crate::accounts::claude_fable::accounts_usage(db);
        }
        return Ok(out);
    }
    let mut areas: Vec<(String, i64, i64)> = vec![];
    let mut bump = |category: &str, changeable: i64, refused: i64| match areas.iter_mut().find(|a| a.0 == category) {
        Some(a) => {
            a.1 += changeable;
            a.2 += refused;
        }
        None => areas.push((category.to_owned(), changeable, refused)),
    };
    for e in all_settings(db) {
        bump(e.category, 1, 0);
    }
    for r in REFUSED_SETTINGS {
        bump(r.category, 0, 1);
    }
    bump("manager-rules", 0, 1);
    Ok(json!({
        "areas": areas.iter().map(|(id, changeable, refused)| json!({"id":id,"changeable":changeable,"refused":refused})).collect::<Vec<_>>(),
        "elsewhere": UNCOVERED_CATEGORIES.iter().map(|u| json!({"category":u.category,"reason":u.reason})).collect::<Vec<_>>(),
        "installs": super::settings_install_tools::INSTALL_COMPONENTS,
        "howTo": "Call settings_get with `area` to see an area's settings and values, then settings_set with their keys.",
    }))
}

/// `settings_history`: the changes the Assistant made, newest first, with what an undo would do.
pub fn history(db: &Connection, args: &Value) -> Result<Value, String> {
    let limit = match args.get("limit").filter(|v| !v.is_null()) {
        None => 20,
        Some(v) => match v.as_f64().filter(|f| f.fract() == 0.0 && (1.0..=50.0).contains(f)) {
            Some(f) => f as i64,
            None => return Err("`limit` must be a whole number from 1 to 50.".into()),
        },
    };
    let key = match args.get("key").filter(|v| !v.is_null()) {
        None => None,
        Some(v) => Some(v.as_str().ok_or("`key` must be a setting key.")?),
    };
    let rows = log::list(db, limit, key).map_err(|e| e.1)?;
    let changes: Vec<Value> = rows
        .iter()
        .map(|r| {
            let block = apply::undo_block_for(db, r);
            let mut c = json!({
                "changeId": r["id"], "at": iso(r["at"].as_i64().unwrap_or(0)), "kind": r["kind"], "key": r["key"], "label": r["label"],
                "before": r["beforeText"], "after": r["afterText"], "via": r["origin"], "allowed": r["approval"],
                "undo": block.map(|b| apply::undo_block_text(&b)).unwrap_or_else(|| "possible with settings_undo".into()),
            });
            if !r["note"].is_null() && r["note"] != "" {
                c["note"] = r["note"].clone();
            }
            if r["undoes"].as_i64().is_some_and(|n| n != 0) {
                c["undoes"] = r["undoes"].clone();
            }
            c
        })
        .collect();
    Ok(json!({"changes":changes}))
}

fn iso(ms: i64) -> String {
    jiff::Timestamp::from_millisecond(ms).map(|t| format!("{t:.3}")).unwrap_or_default()
}

/// One setting about to change: its key, the value it holds now and the value it is to hold.
#[derive(Clone, Debug, PartialEq)]
pub struct Planned {
    pub key: String,
    pub before: Value,
    pub after: Value,
}

/// What the user decides on, built from the catalog and the values PPM read — never from the agent's wording.
#[derive(Clone, Debug)]
pub struct Plan {
    pub planned: Vec<Planned>,
    /// The card: `{headline, facts: [{label, value, tone?}], body?, warning?}`.
    pub summary: Value,
    /// Why the whole call asks even in Full mode, or None when every change is `direct`.
    pub always_ask: Option<String>,
}

pub enum SetPlan {
    /// Every setting already has that value.
    Unchanged,
    Ready(Plan),
}

/// Text values longer than this are shown in the body rather than as a fact.
const INLINE_TEXT_MAX: usize = 160;

fn always_ask_reason(db: &Connection, planned: &[Planned]) -> Option<String> {
    let mut reasons: Vec<String> = vec![];
    for p in planned {
        let Lookup::Setting(entry) = lookup(db, &p.key) else { continue };
        if change_tier(&entry, &p.before, &p.after) == Tier::Card {
            let reason = entry.card_reason.unwrap_or("It changes a protected setting").to_owned();
            if !reasons.contains(&reason) {
                reasons.push(reason);
            }
        }
    }
    (!reasons.is_empty()).then(|| format!("{} — asks even in Full mode", reasons.join("; ")))
}

fn fact(label: &str, value: &str, tone: Option<&str>) -> Value {
    let mut f = json!({"label":label,"value":value});
    if let Some(t) = tone {
        f["tone"] = json!(t);
    }
    f
}

fn summary(db: &Connection, planned: &[Planned], undo: bool) -> Value {
    let mut facts: Vec<Value> = vec![];
    let mut bodies: Vec<String> = vec![];
    let mut warnings: Vec<String> = vec![];
    for p in planned {
        let Lookup::Setting(entry) = lookup(db, &p.key) else { continue };
        let tier = change_tier(&entry, &p.before, &p.after);
        let after_text = p.after.as_str().map(str::to_owned).unwrap_or_else(|| if p.after.is_null() { String::new() } else { p.after.to_string() });
        let long = matches!(entry.spec, Spec::Text { .. }) && (super::settings_read::len16(&after_text) > INLINE_TEXT_MAX || after_text.contains('\n'));
        if long {
            facts.push(fact(&entry.label, "new text below", None));
            bodies.push(if planned.len() > 1 { format!("{}:\n{after_text}", entry.label) } else { after_text });
        } else {
            facts.push(fact(&entry.label, &format!("{} → {}", format_value(&entry, &p.before), format_value(&entry, &p.after)), (tier == Tier::Card).then_some("warning")));
        }
        if let Some(note) = entry.note {
            facts.push(fact("Note", note, None));
        }
        // A setting that asks in one direction only warns in that direction (a raised limit deletes nothing).
        if entry.card_when.is_none() || tier == Tier::Card {
            if let Some(w) = entry.warn.and_then(|w| w(&p.after)) {
                warnings.push(w);
            }
        }
    }
    let reason = always_ask_reason(db, planned);
    if let Some(r) = &reason {
        facts.push(fact("Asks because", r, Some("warning")));
    }
    let count = if planned.len() == 1 { "a setting".to_owned() } else { format!("{} settings", planned.len()) };
    let first_label = planned.first().and_then(|p| match lookup(db, &p.key) {
        Lookup::Setting(e) => Some(e.label.clone()),
        _ => None,
    });
    let mut out = json!({
        "headline": if undo { format!("Undo a change to {}", first_label.unwrap_or_else(|| "a setting".into())) } else { format!("Change {count} in PPM's Settings") },
        "facts": facts,
    });
    if !bodies.is_empty() {
        out["body"] = json!({"label":"New text","text":bodies.join("\n\n"),"format":"text"});
    }
    if !warnings.is_empty() {
        out["warning"] = json!(warnings.join(" "));
    }
    out
}

/// `settings_set`, up to the card: every key found, checked and read. Nothing is written.
pub fn plan_set(db: &Connection, args: &Value) -> Result<SetPlan, String> {
    let Some(raw) = args.get("changes").and_then(Value::as_array).filter(|c| !c.is_empty() && c.len() <= MAX_CHANGES) else {
        return Err(format!("`changes` must be a list of 1 to {MAX_CHANGES} {{ key, value }}."));
    };
    let mut planned: Vec<Planned> = vec![];
    let mut seen: Vec<String> = vec![];
    for item in raw {
        let Some(key) = item.get("key").and_then(Value::as_str).filter(|_| item.is_object()) else { return Err("Each change is { key, value }.".into()) };
        if seen.iter().any(|k| k == key) {
            return Err(format!("\"{}\" is named twice.", key.chars().take(60).collect::<String>()));
        }
        seen.push(key.to_owned());
        let entry = match lookup(db, key) {
            Lookup::Refused(r) => {
                return Err(format!("\"{key}\" is not changed by the Assistant: {} {} Nothing was changed.", r.reason, offer_user(r.category, r.key)));
            }
            Lookup::Unknown => return Err(format!("\"{}\" is not a setting the Assistant changes. Call settings_get to see the keys. Nothing was changed.", key.chars().take(60).collect::<String>())),
            Lookup::Setting(entry) => entry,
        };
        let value = check_value(&entry, item.get("value").unwrap_or(&Value::Null)).map_err(|e| format!("{e}. Nothing was changed."))?;
        let parts: Vec<(String, Value)> = match entry.expand {
            Some(expand) => expand(&value),
            None => vec![(key.to_owned(), value)],
        };
        for (part_key, part_val) in parts {
            let target = if part_key == key {
                match lookup(db, key) {
                    Lookup::Setting(e) => e,
                    _ => return Err(format!("\"{key}\" cannot be changed right now. Nothing was changed.")),
                }
            } else {
                match lookup(db, &part_key) {
                    Lookup::Setting(e) => e,
                    _ => return Err(format!("\"{key}\" cannot be changed right now. Nothing was changed.")),
                }
            };
            if (part_key != key && seen.iter().any(|k| k == &part_key)) || planned.iter().any(|p| p.key == part_key) {
                return Err(format!("\"{key}\" and \"{part_key}\" change the same setting; name one of them. Nothing was changed."));
            }
            let before = (target.read)(db);
            if same_value(&before, &part_val) {
                continue;
            }
            if let Some(why) = target.never.and_then(|never| never(&part_val)) {
                return Err(format!("{}: {why} {} Nothing was changed.", target.label, target.after_never()));
            }
            if let Some(ref validate) = target.validate {
                if let Some(refused) = validate(db, &part_val, &before) {
                    return Err(format!("{}: {refused} Nothing was changed.", target.label));
                }
            }
            planned.push(Planned { key: part_key, before, after: part_val });
        }
    }
    if planned.is_empty() {
        return Ok(SetPlan::Unchanged);
    }
    let always_ask = always_ask_reason(db, &planned);
    Ok(SetPlan::Ready(Plan { summary: summary(db, &planned, false), always_ask, planned }))
}

/// What `settings_set`, `settings_undo` answer, as JSON: the chat card reads it, so fields are only ever added.
fn answer(outcome: &str, approval: Option<&str>, changes: Vec<Value>, note: Option<&str>) -> Value {
    let mut out = json!({"outcome":outcome});
    if let Some(a) = approval {
        out["approval"] = json!(a);
    }
    out["changes"] = json!(changes);
    if let Some(n) = note {
        out["note"] = json!(n);
    }
    out
}
pub fn unchanged_answer() -> Value {
    answer("unchanged", None, vec![], Some("Every setting already has that value."))
}

fn change_view(row: &Value) -> Value {
    json!({"changeId":row["id"],"key":row["key"],"label":row["label"],"before":row["beforeText"],"after":row["afterText"]})
}

/// `settings_set`, after the user allowed the card (`auto`: Full mode allowed it, no card). Every value is read again; if
/// one moved while the card waited nothing is written (`stale`). An `Err` is the tool's error answer; changes made
/// before the failing one stay made and are named.
pub async fn apply_set(s: &Server, route: &CallRoute, ctx: &ToolContext, plan: &Plan, auto: bool) -> Result<Value, String> {
    apply_set_as(s, route, ctx, plan, if auto { "full" } else { "card" }, None).await
}

/// `apply_set`, recorded in the settings history with `approval` (`full` or `card`) and `note` (say, which card the
/// user pressed).
pub async fn apply_set_as(s: &Server, route: &CallRoute, ctx: &ToolContext, plan: &Plan, approval: &'static str, note: Option<String>) -> Result<Value, String> {
    apply_set_tracked(s, route, ctx, plan, approval, note).await.map_err(|failed| failed.error)
}

/// Why `apply_set_tracked` stopped, and the history ids of the changes made before it did (they stay made, each with its
/// row and its Undo).
pub struct SetFailed {
    pub error: String,
    pub change_ids: Vec<i64>,
}

/// The history row of one planned change, built from the catalog.
fn change_row(entry: &Entry, p: &Planned, ctx: &ToolContext, approval: &'static str, note: Option<String>) -> NewChange {
    NewChange {
        session_id: ctx.session_id.clone(), origin: ctx.origin, approval, kind: "setting", key: p.key.clone(), label: entry.label.clone(),
        before_text: Some(format_value(entry, &p.before)), after_text: Some(format_value(entry, &p.after)), before: p.before.clone(), after: p.after.clone(),
        note, undoes: None,
    }
}

/// `apply_set_as`, telling the caller which changes landed when it stops part way. A change is never left without its
/// history row: every row is tried (and rolled back) before the first value is written, and a row that still fails after
/// its write puts the old value back.
pub async fn apply_set_tracked(s: &Server, route: &CallRoute, ctx: &ToolContext, plan: &Plan, approval: &'static str, note: Option<String>) -> Result<Value, SetFailed> {
    let fail = |error: String, done: &[Value]| SetFailed { error, change_ids: done.iter().filter_map(|d| d["changeId"].as_i64()).collect() };
    let (planned, check_ctx, check_note) = (plan.planned.clone(), ctx.clone(), note.clone());
    let stale = api::db(s.clone(), move |db| {
        let now = crate::notifications::now_ms();
        for p in &planned {
            let Lookup::Setting(entry) = lookup(db, &p.key) else { return Ok(Some(format!("{} can no longer be changed from here, so nothing was changed.", p.key))) };
            let current = (entry.read)(db);
            if !same_value(&current, &p.before) {
                return Ok(Some(format!("{} changed while the card waited (now {}), so nothing was changed. Do not retry unless the user asks.", entry.label, format_value(&entry, &current))));
            }
            log::would_record(db, &change_row(&entry, p, &check_ctx, approval, check_note.clone()), now)?;
        }
        Ok::<_, Failure>(None)
    })
    .await
    .map_err(|e| fail(format!("Nothing was changed: {}", e.1), &[]))?;
    if let Some(note) = stale {
        return Ok(answer("stale", None, vec![], Some(&note)));
    }
    let mut done: Vec<Value> = vec![];
    for (at, p) in plan.planned.iter().enumerate() {
        let label = label_of(s, &p.key).await;
        let applied = |done: &[Value]| if done.is_empty() { String::new() } else { format!(" Already changed: {}.", done.iter().filter_map(|d| d["label"].as_str()).collect::<Vec<_>>().join(", ")) };
        let (key, after) = (p.key.clone(), p.after.clone());
        let write = api::db(s.clone(), move |db| apply::write_call(db, &key, &after)).await.map_err(|e| fail(format!("{label} was not changed: {}.{}", e.1, applied(&done)), &done))?;
        let result = apply::call(route, write).await;
        if !result.ok {
            return Err(fail(format!("{label} was not changed: {}.{}", result.error_text(), applied(&done)), &done));
        }
        // Overnight never lets a request make its nights do more: it keeps the settings and raises its own card
        // (`overnight::raise`), so nothing changed yet and there is nothing to record or undo.
        if let Some(card) = result.data.as_ref().and_then(|d| d["pending"]["cardId"].as_str()) {
            let rest = if at + 1 < plan.planned.len() { " The changes after it in this call were not sent." } else { "" };
            let note = format!("{label} is not changed yet: Overnight raised its own card ({card}) and applies it only when the user presses Allow there. Do not ask again.{}{rest}", applied(&done));
            return Ok(answer("pending", Some(approval), done, Some(&note)));
        }
        let (planned, row_ctx, row_note) = (p.clone(), ctx.clone(), note.clone());
        let events = s.clone();
        let recorded = api::db(s.clone(), move |db| {
            let Lookup::Setting(entry) = lookup(db, &planned.key) else { return Err(api::bad("The setting is gone")) };
            let row = log::record(db, &change_row(&entry, &planned, &row_ctx, approval, row_note), crate::notifications::now_ms())?;
            log::announce(&events);
            Ok(row)
        })
        .await;
        match recorded {
            Ok(row) => done.push(change_view(&row)),
            Err(e) => {
                // The value changed but its history did not: put the old value back, so nothing stays changed without Undo.
                let (key, before) = (p.key.clone(), p.before.clone());
                let undo = api::db(s.clone(), move |db| apply::write_call(db, &key, &before)).await;
                let restored = match undo {
                    Ok(write) => apply::call(route, write).await.ok,
                    Err(_) => false,
                };
                let what = if restored { "so it was put back" } else { "and putting it back failed too: it holds the new value with no history row" };
                return Err(fail(format!("{label}: its history could not be recorded ({}), {what}.{}", e.1, applied(&done)), &done));
            }
        }
    }
    Ok(answer("changed", Some(approval), done, Some("Each change can be undone with settings_undo and its changeId, or from the card's Undo.")))
}

pub async fn label_of(s: &Server, key: &str) -> String {
    let key = key.to_owned();
    api::db(s.clone(), move |db| Ok::<_, Failure>(match lookup(db, &key) {
        Lookup::Setting(e) => e.label.clone(),
        _ => key,
    }))
    .await
    .unwrap_or_default()
}

/// What `settings_undo` asks the user, once the change is known to be undoable.
pub struct UndoPlan {
    pub change_id: i64,
    pub key: String,
    /// The value the change replaced, which an undo puts back.
    pub value: Value,
    pub label: String,
    pub summary: Value,
    pub always_ask: Option<String>,
}

/// `settings_undo`, up to the card.
pub fn plan_undo(db: &Connection, args: &Value) -> Result<UndoPlan, String> {
    let id = args.get("changeId").and_then(Value::as_f64).filter(|f| f.fract() == 0.0 && *f >= 1.0).map(|f| f as i64);
    let Some(id) = id else { return Err("`changeId` must be the id settings_set or settings_history gave.".into()) };
    let Some(row) = log::get(db, id).map_err(|e| e.1)? else { return Err("There is no such change.".into()) };
    if let Some(block) = apply::undo_block_for(db, &row) {
        return Err(format!("{} Nothing was changed.", apply::undo_block_text(&block)));
    }
    let key = row["key"].as_str().unwrap_or("").to_owned();
    if crate::org::rules::assistant_log::is_rules(&row) {
        return Ok(UndoPlan {
            change_id: id, key, value: row["before"].clone(), label: row["label"].as_str().unwrap_or("Rules").into(),
            summary: json!({"headline":format!("Restore the previous {} rules", row["label"].as_str().unwrap_or("manager")), "body":{"label":"Rules to restore", "format":"code", "text":row["before"]["text"]}}),
            always_ask: Some(super::rules_change_tool::ALWAYS_ASK.into()),
        });
    }
    let Lookup::Setting(entry) = lookup(db, &key) else { return Err("This setting can no longer be changed from here.".into()) };
    let planned = [Planned { key: key.clone(), before: row["after"].clone(), after: row["before"].clone() }];
    Ok(UndoPlan {
        change_id: id, value: row["before"].clone(), label: entry.label.clone(), summary: summary(db, &planned, true), always_ask: always_ask_reason(db, &planned), key,
    })
}

/// `settings_undo`, after the card. `Err` is the tool's error answer; a change that moved meanwhile answers `stale`.
pub async fn apply_undo(s: &Server, route: &CallRoute, ctx: &ToolContext, plan: &UndoPlan, auto: bool) -> Result<Value, String> {
    let approval = if auto { "full" } else { "card" };
    let opts = UndoOpts { approval, origin: ctx.origin, session_id: ctx.session_id.clone() };
    match apply::undo_setting_change(s, route, plan.change_id, opts).await.map_err(|e| e.1)? {
        apply::UndoOutcome::Done { row, .. } => Ok(answer("undone", Some(approval), vec![change_view(&row)], None)),
        apply::UndoOutcome::Failed { error, block: Some(_) } => Ok(answer("stale", None, vec![], Some(&format!("{error} Nothing was changed.")))),
        apply::UndoOutcome::Failed { error, block: None } => Err(error),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::assistant::settings_log::tests::scratch;

    fn db() -> Connection {
        let db = scratch();
        db.execute_batch("CREATE TABLE settings(key TEXT PRIMARY KEY, value TEXT NOT NULL);").unwrap();
        db
    }
    fn row(db: &Connection, key: &str, value: Value) {
        db.execute("INSERT OR REPLACE INTO settings(key,value) VALUES(?1,?2)", rusqlite::params![key, value.to_string()]).unwrap();
    }

    #[test]
    fn get_lists_areas_then_an_area_then_keys_and_never_a_secret() {
        let db = db();
        row(&db, "auth", json!({"enabled":true,"token":"hunter2-secret-value"}));
        let areas = get(&db, &json!({})).unwrap();
        assert!(areas["areas"].as_array().unwrap().iter().any(|a| a["id"] == "notifications" && a["changeable"].as_i64().unwrap() > 5));
        assert!(areas["howTo"].as_str().unwrap().contains("settings_set"));

        let general = get(&db, &json!({"area":"general"})).unwrap();
        let text = general.to_string();
        assert!(general["settings"].as_array().unwrap().iter().any(|s| s["key"] == "log_level" && s["value"] == "info"));
        assert!(!text.contains("hunter2-secret-value"), "a secret value never appears");
        let token = general["notChangeableHere"].as_array().unwrap().iter().find(|s| s["key"] == "auth.token").unwrap();
        assert_eq!((token["secret"].clone(), token["set"].clone()), (json!(true), json!(true)));
        assert_eq!(token["openInPpm"], "/?openSettings=general&settingsField=auth.token");
        assert_eq!(token["openOnScreen"]["target"], json!({"section":"general","field":"auth.token"}));

        let keys = get(&db, &json!({"keys":["auth.enabled","port","tunnel.enabled","nope"]})).unwrap();
        let by: std::collections::HashMap<&str, &Value> = keys["settings"].as_array().unwrap().iter().map(|s| (s["key"].as_str().unwrap(), s)).collect();
        assert_eq!(by["auth.enabled"]["changes"], "always with a card (It changes who can reach PPM)");
        assert_eq!(by["port"]["refused"].as_str().is_some(), true);
        assert_eq!(by["tunnel.enabled"]["useInstead"], "public_link_set");
        assert!(by["nope"]["unknown"].is_string());
        assert!(get(&db, &json!({"area":"nothing"})).unwrap_err().starts_with("Unknown area"));
        assert!(get(&db, &json!({"keys":[]})).is_err());
        assert!(get(&db, &json!({"keys":[1]})).is_err());
    }

    #[test]
    fn plan_set_checks_everything_before_anything_is_asked() {
        let db = db();
        let plan = |changes: Value| plan_set(&db, &json!({"changes":changes}));
        assert!(plan(json!([])).is_err());
        let token = plan(json!([{"key":"auth.token","value":"x"}])).err().unwrap();
        assert!(token.starts_with("\"auth.token\" is not changed by the Assistant: It is a secret: the Assistant never reads or writes it."), "{token}");
        assert!(token.contains("do not try another way") && token.contains("/?openSettings=general&settingsField=auth.token"), "{token}");
        assert!(token.ends_with("Nothing was changed."));
        let key = plan(json!([{"key":"ai.providers.claude.api_key","value":"x"}])).err().unwrap();
        assert!(key.contains("/?openSettings=ai-provider&settingsField=ai.providers.api_key"), "a pattern key links its field: {key}");
        assert!(plan(json!([{"key":"tunnel.enabled","value":true}])).err().unwrap().contains("settingsField=tunnel.enabled"));
        assert!(plan(json!([{"key":"zzz","value":1}])).err().unwrap().contains("is not a setting the Assistant changes"));
        assert_eq!(plan(json!([{"key":"log_level","value":"loud"}])).err().unwrap(), "log_level must be one of: debug, info, warn, error, fatal. Nothing was changed.");
        assert_eq!(plan(json!([{"key":"log_level","value":"warn"},{"key":"log_level","value":"info"}])).err().unwrap(), "\"log_level\" is named twice.");
        assert!(plan(json!([{"key":"log_level"}])).err().is_some(), "a missing value is a type error, not a change");
        assert!(matches!(plan(json!([{"key":"log_level","value":"info"}])).unwrap(), SetPlan::Unchanged));

        let SetPlan::Ready(p) = plan(json!([{"key":"log_level","value":"warn"},{"key":"notifications.events.approval_request","value":false}])).unwrap() else { panic!("ready") };
        assert_eq!(p.planned.len(), 2);
        assert_eq!(p.always_ask.as_deref(), Some("It silences the alert that a card is waiting for you — asks even in Full mode"));
        assert_eq!(p.summary["headline"], "Change 2 settings in PPM's Settings");
        let facts = p.summary["facts"].as_array().unwrap();
        assert_eq!(facts[0], json!({"label":"General → Log level","value":"info → warn"}));
        assert_eq!(facts[1]["tone"], "warning");
        assert_eq!(facts.last().unwrap()["label"], "Asks because");

        // A direct change needs no card in Full mode, and a raised limit warns of nothing.
        let SetPlan::Ready(p) = plan(json!([{"key":"session_trace.retention_days","value":90}])).unwrap() else { panic!("ready") };
        assert!(p.always_ask.is_none() && p.summary.get("warning").is_none());
        let SetPlan::Ready(p) = plan(json!([{"key":"session_trace.retention_days","value":10}])).unwrap() else { panic!("ready") };
        assert!(p.always_ask.as_deref().unwrap().starts_with("It can delete older history for good"));
        assert!(p.summary["warning"].as_str().unwrap().starts_with("A lower limit deletes"));
    }

    /// The user's decision of 12/12/2026: the Assistant may switch PPM's login on, never off, set or undo alike.
    #[test]
    fn the_login_is_never_switched_off_by_a_set_or_an_undo() {
        let db = db();
        row(&db, "auth", json!({"enabled":true}));
        let refused = plan_set(&db, &json!({"changes":[{"key":"auth.enabled","value":false}]})).err().unwrap();
        assert!(refused.starts_with("General → Require login: Only the user switches PPM's login off"), "{refused}");
        assert!(refused.contains("/?openSettings=general&settingsField=auth.enabled") && refused.contains("ui_open_tab"), "{refused}");
        assert!(refused.ends_with("Nothing was changed."));

        row(&db, "auth", json!({"enabled":false}));
        let SetPlan::Ready(on) = plan_set(&db, &json!({"changes":[{"key":"auth.enabled","value":true}]})).unwrap() else { panic!("ready") };
        assert!(on.always_ask.is_some(), "switching it on still asks with a card");
        row(&db, "auth", json!({"enabled":true}));
        let made = log::record(
            &db,
            &NewChange {
                session_id: None, origin: "ppm", approval: "card", kind: "setting", key: "auth.enabled".into(), label: "General → Require login".into(),
                before: json!(false), after: json!(true), before_text: Some("Off".into()), after_text: Some("On".into()), note: None, undoes: None,
            },
            1_700_000_000_000,
        )
        .unwrap();
        let undo = plan_undo(&db, &json!({"changeId": made["id"]})).err().unwrap();
        assert!(undo.starts_with("Only the user switches PPM's login off"), "{undo}");
    }

    #[test]
    fn long_trusted_text_goes_into_the_body_whole() {
        let db = db();
        let text = "line one\nline two ".repeat(20);
        let SetPlan::Ready(p) = plan_set(&db, &json!({"changes":[{"key":"assistant.instructions","value":text}]})).unwrap() else { panic!("ready") };
        assert_eq!(p.summary["body"]["text"], text.as_str());
        assert_eq!(p.summary["facts"][0]["value"], "new text below");
        assert_eq!(p.always_ask.as_deref(), Some("It is text every Assistant session trusts as the user's own — asks even in Full mode"));
    }

    #[test]
    fn history_and_undo_plans_read_the_log() {
        let db = db();
        row(&db, "device_name", json!("New"));
        let made = log::record(
            &db,
            &NewChange {
                session_id: None, origin: "ppm", approval: "full", kind: "setting", key: "device_name".into(), label: "General → Device name".into(), before: json!("Old"),
                after: json!("New"), before_text: Some("Old".into()), after_text: Some("New".into()), note: None, undoes: None,
            },
            1_700_000_000_000,
        )
        .unwrap();
        let listed = history(&db, &json!({})).unwrap();
        assert_eq!(listed["changes"][0]["undo"], "possible with settings_undo");
        assert_eq!(listed["changes"][0]["via"], "ppm");
        assert!(listed["changes"][0]["at"].as_str().unwrap().starts_with("2023-11-14T"));
        assert!(history(&db, &json!({"limit":51})).is_err());
        assert!(history(&db, &json!({"key":3})).is_err());

        let id = made["id"].as_i64().unwrap();
        let plan = plan_undo(&db, &json!({"changeId":id})).unwrap();
        assert_eq!((plan.value.clone(), plan.key.as_str()), (json!("Old"), "device_name"));
        assert_eq!(plan.summary["headline"], "Undo a change to General → Device name");
        assert_eq!(plan.summary["facts"][0]["value"], "New → Old");
        assert!(plan.always_ask.is_none());
        assert_eq!(plan_undo(&db, &json!({"changeId":0})).err().unwrap(), "`changeId` must be the id settings_set or settings_history gave.");
        assert_eq!(plan_undo(&db, &json!({"changeId":99})).err().unwrap(), "There is no such change.");

        row(&db, "device_name", json!("Other"));
        assert_eq!(plan_undo(&db, &json!({"changeId":id})).err().unwrap(), "It was changed again since (now Other), so it is left as it is. Nothing was changed.");
        assert!(history(&db, &json!({})).unwrap()["changes"][0]["undo"].as_str().unwrap().contains("now Other"));
    }
}
