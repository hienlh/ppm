//! Settings history/undo for user-approved Assistant proposals. No writable settings entry exists.
use super::*;
use crate::assistant::{settings_apply::{UndoOpts, UndoOutcome}, settings_log::{self as log, NewChange}};

pub(crate) fn is_rules(row: &Value) -> bool {
    row["kind"] == "setting" && row["key"].as_str().is_some_and(|key|
        key == "manager_rules.global" || key.starts_with("manager_rules.project:"))
}

pub(crate) fn record_approval(db: &Connection, kind: &str, id: &str, hash: &str, base: &str, text: &str, now: i64) -> Result<(), Failure> {
    // Agent layers already have org_rules_history; they are not project settings.
    if !matches!(kind, "global" | "project") { return Ok(()); }
    let assistant: bool = db.query_row("SELECT EXISTS(SELECT 1 FROM assistant_cards WHERE kind='rules_change' AND status='open'
        AND json_extract(payload_json,'$.rulesHash')=?1 AND json_extract(payload_json,'$.rulesProposer')='assistant')",
        [hash], |r| r.get(0))?;
    if !assistant { return Ok(()); }
    log::record(db, &NewChange {
        session_id: None, origin: "ppm", approval: "user", kind: "setting",
        key: if kind == "global" { "manager_rules.global".into() } else { format!("manager_rules.project:{id}") },
        label: layer::label(db, kind, id)?,
        before: json!({"kind":kind,"id":id,"text":base}), after: json!({"kind":kind,"id":id,"text":text}),
        before_text: Some(base.into()), after_text: Some(text.into()), note: None, undoes: None,
    }, now)?;
    Ok(())
}

pub(crate) fn undo_block(db: &Connection, row: &Value) -> Option<Value> {
    let next = &row["after"];
    let kind = next["kind"].as_str().unwrap_or("");
    let id = next["id"].as_str().unwrap_or("");
    let invalid = || Some(json!({"reason":"not_undoable","detail":"This rules change is no longer restorable."}));
    if !matches!(kind, "global" | "project") || row["before"]["kind"] != next["kind"]
        || row["before"]["id"] != next["id"] || !row["before"]["text"].is_string() { return invalid(); }
    let Ok(Some(current)) = propose::read_stored(db, kind, id) else { return invalid(); };
    if current.pending_hash.is_some() || current.accepted.or(current.approved).as_deref() != next["text"].as_str() {
        return Some(json!({"reason":"moved","current":"rules changed or another proposal is waiting"}));
    }
    None
}

/// The caller is a user's Undo press or settings_undo after its mandatory approval card.
pub(crate) async fn undo(s: &Server, change_id: i64, opts: UndoOpts) -> Result<UndoOutcome, Failure> {
    let lock = api::db(s.clone(), move |db| Ok(log::get(db, change_id)?
        .and_then(|r| r["after"]["id"].as_str().map(str::to_owned)))).await?;
    let _guard = match &lock { Some(key) => Some(s.rules_guard.lock(key).await), None => None };
    // Asked before the transaction, under the same rules lock: git must not run while the write lock is held.
    let tracked = match lock.as_ref().filter(|key| std::path::Path::new(key.as_str()).is_dir()) {
        Some(key) => Some((key.clone(), managed_file::tracked_status(key).await)),
        None => None,
    };
    let result = api::db(s.clone(), move |db| {
        let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let row = log::get(&tx, change_id)?.ok_or_else(|| api::bad("No such change"))?;
        if let Some(block) = crate::assistant::settings_apply::undo_block_for(&tx, &row) {
            return Ok(UndoOutcome::Failed { error: crate::assistant::settings_apply::undo_block_text(&block), block: Some(block) });
        }
        let old = &row["before"];
        let kind = old["kind"].as_str().unwrap_or("");
        let id = checked_id(&tx, kind, old["id"].as_str().unwrap_or(""))?;
        let text = old["text"].as_str().unwrap_or("");
        write::check_limits(&tx, kind, &id, text, row["after"]["text"].as_str().unwrap_or(""))?;
        let now = jiff::Timestamp::now().as_millisecond();
        let managed = kind == "project" && tx.query_row("SELECT EXISTS(SELECT 1 FROM manager_chats WHERE project_key=?)", [&id], |r| r.get::<_, bool>(0))?;
        if managed {
            let known = tracked.as_ref().filter(|(key, _)| *key == id).map(|(_, status)| *status);
            managed_file::update(&id, text, "user_edit", known)?;
            let state = guard::StoredRules { approved: Some(text.into()), accepted: Some(text.into()), approved_at: Some(now), ..Default::default() };
            guard::write_project_rules_tx(&tx, &id, &state, "user_edit", "user", text, now)?;
        } else { write::write_user_layer_tx(&tx, kind, &id, text, "user_edit", now)?; }
        let undo = log::record(&tx, &NewChange {
            session_id: opts.session_id, origin: opts.origin, approval: opts.approval, kind: "setting",
            key: row["key"].as_str().unwrap_or("").into(), label: row["label"].as_str().unwrap_or("").into(),
            before: row["after"].clone(), after: old.clone(),
            before_text: row["afterText"].as_str().map(str::to_owned), after_text: row["beforeText"].as_str().map(str::to_owned),
            note: None, undoes: Some(change_id),
        }, now)?;
        log::mark_undone(&tx, change_id, undo["id"].as_i64().unwrap(), now)?;
        let mut undone = row;
        undone["undoneAt"] = json!(now);
        undone["undoneBy"] = undo["id"].clone();
        tx.commit()?;
        Ok(UndoOutcome::Done { row: undo, undone })
    }).await?;
    log::announce(s);
    Ok(result)
}
