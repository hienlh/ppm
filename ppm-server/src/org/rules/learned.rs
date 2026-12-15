//! A lesson PPM learned, kept as a rules line (ppm/154 phase B): never in force when saved. The line is appended to
//! the layer as a held change with a `rules_change` card (reason `approval_required`), exactly as an agent's starting
//! rules wait when approval is required (`own_rules.rs`), and it takes effect only when the person approves that card.
//! Whether it did is read back from the layer itself, so every way of deciding (PPM, Telegram, the manager rules
//! dialog, an edit) is seen without hooks in each.
use super::*;
use crate::assistant::card_store;

/// Where a held line stands.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Held {
    /// Still waiting on its card.
    Waiting,
    /// Approved: the line is in the layer's rules.
    InForce,
    /// Declined, or the rules were changed some other way: the line is not in force.
    Gone,
}

pub(crate) const LEARNED_NOTE: &str = "A lesson PPM learned from a rough run, saved by the user from its card.";

/// Holds `line` for `kind` (`self` or `project`) `id`. Answers the change's hash; an `Err` is the reason it was not
/// held, for the person (another change already waits on this layer, the layer would grow past its limit).
pub(crate) async fn hold_line(s: &Server, kind: &'static str, id: &str, line: &str) -> Result<String, String> {
    hold_line_replacing(s, kind, id, line, None).await
}

/// [`hold_line`], or with `replacing` (a lesson's fix, ppm/154 phase D) the held change puts `line` where that line
/// stands, so approving it swaps one for the other and declining it leaves the old line in force. Appended when the
/// old line is no longer there.
pub(crate) async fn hold_line_replacing(s: &Server, kind: &'static str, id: &str, line: &str, replacing: Option<&str>) -> Result<String, String> {
    let (id, line) = (id.to_owned(), line.trim().to_owned());
    let old = replacing.map(|l| format!("- {}", l.trim()));
    let _guard = if kind == "project" { Some(s.rules_guard.lock(&id).await) } else { None };
    let stored = api::db(s.clone(), move |db| {
        let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let cur = propose::read_stored(&tx, kind, &id)?.unwrap_or_default();
        if cur.pending_hash.is_some() {
            return Ok(Err("Another change to these rules is waiting for approval. Decide that one first.".to_owned()));
        }
        let base = cur.accepted.clone().or_else(|| cur.approved.clone()).unwrap_or_default();
        // A line the rules already hold is the person's own: holding it again would later read as this lesson
        // adopted, and Remove would take the person's line out.
        if base.lines().any(|l| l.trim() == format!("- {line}")) {
            return Ok(Err("These rules already say this.".to_owned()));
        }
        let lines: Vec<&str> = base.lines().collect();
        let at = old.as_ref().and_then(|o| lines.iter().rposition(|l| l.trim() == o.as_str()));
        let next = match at {
            Some(at) => lines.iter().enumerate().map(|(i, l)| if i == at { format!("- {line}\n") } else { format!("{l}\n") }).collect(),
            None if base.trim().is_empty() => format!("- {line}\n"),
            None => format!("{}\n- {line}\n", base.trim_end()),
        };
        if let Err(Failure(status, message)) = write::check_limits(&tx, kind, &id, &next, &base) {
            if status.is_client_error() {
                return Ok(Err(message));
            }
            return Err(Failure(status, message));
        }
        let now = jiff::Timestamp::now().as_millisecond();
        let hash = propose::proposal_hash(kind, &id, &base, &next);
        let held = guard::StoredRules { proposed: Some(next.clone()), pending_hash: Some(hash.clone()), ..cur };
        propose::write_layer_tx(&tx, kind, &id, &held, "ai_proposed", "ppm", &next, now)?;
        let project_key: Option<String> = match kind {
            "project" => Some(id.clone()),
            _ => tx.query_row("SELECT project_key FROM org_members WHERE session_id=?", [&id], |r| r.get(0)).optional()?,
        };
        let project_name = match &project_key {
            Some(key) => Some(crate::org::project_name_for_key(&tx, key)?),
            None => None,
        };
        let label = layer::label(&tx, kind, &id)?;
        let diff_lines = diff::held_change_lines(&base, &next);
        let mut payload = guard::held_change_payload(diff_lines.as_deref());
        if let Some(obj) = payload.as_object_mut() {
            obj.insert("rulesHash".into(), json!(hash));
            obj.insert("rulesReason".into(), json!("approval_required"));
            obj.insert("rulesScope".into(), json!({"kind": kind, "id": id}));
            if let Some(name) = &project_name {
                obj.insert("projectName".into(), json!(name));
            }
        }
        let title = format!("PPM learned a rule for {}", guard::clean_card_body(&label, 80));
        let body = format!("Approve to add it to these rules; until then it is not in force. {LEARNED_NOTE}");
        let card = guard::insert_card_in(&tx, "rules_change", "open", project_key.as_deref(), None, &title, &body, &payload, now)?;
        tx.commit()?;
        Ok(Ok((hash, card)))
    })
    .await
    .map_err(|e| e.1)??;
    let (hash, card) = stored;
    if let Some(card) = card {
        card_store::announce(s, &card, true, "created").await;
    }
    Ok(hash)
}

/// PPM's auto-save (ppm/154 phase D4): appends `line` to an agent's own `self` layer at once, with no card. Only that
/// layer, which no other chat reads, and only when no change waits on it, the line is new and the layer stays within
/// its limits. Recorded in the layer's history as `ai_added` by `ppm`; Undo in Learning takes it out again
/// ([`remove_line`]).
pub(crate) async fn add_own_line(s: &Server, id: &str, line: &str) -> Result<(), String> {
    let (id, line) = (id.to_owned(), line.trim().to_owned());
    api::db(s.clone(), move |db| {
        let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let cur = propose::read_stored(&tx, "self", &id)?.unwrap_or_default();
        if cur.pending_hash.is_some() {
            return Ok(Err("A change to these rules waits for approval.".to_owned()));
        }
        let base = cur.accepted.clone().or_else(|| cur.approved.clone()).unwrap_or_default();
        if base.lines().any(|l| l.trim() == format!("- {line}")) {
            return Ok(Err("These rules already say this.".to_owned()));
        }
        let next = if base.trim().is_empty() { format!("- {line}\n") } else { format!("{}\n- {line}\n", base.trim_end()) };
        if let Err(Failure(status, message)) = write::check_limits(&tx, "self", &id, &next, &base) {
            if status.is_client_error() {
                return Ok(Err(message));
            }
            return Err(Failure(status, message));
        }
        let now = jiff::Timestamp::now().as_millisecond();
        let written = guard::StoredRules { approved: Some(next.clone()), accepted: Some(next.clone()), approved_at: Some(now), ..cur };
        propose::write_layer_tx(&tx, "self", &id, &written, "ai_added", "ppm", &next, now)?;
        tx.commit()?;
        Ok(Ok(()))
    })
    .await
    .map_err(|e| e.1)?
}

/// Where the line held under `hash` stands now.
pub(crate) fn held_state(db: &Connection, kind: &str, id: &str, hash: &str, line: &str) -> Result<Held, Failure> {
    let cur = propose::read_stored(db, kind, id)?.unwrap_or_default();
    if cur.pending_hash.as_deref() == Some(hash) {
        return Ok(Held::Waiting);
    }
    let text = cur.accepted.or(cur.approved).unwrap_or_default();
    let wanted = format!("- {}", line.trim());
    Ok(if text.lines().any(|l| l.trim() == wanted) { Held::InForce } else { Held::Gone })
}

/// Takes an adopted line out again (Learning → Remove): an edit by the user, recorded in the layer's history. Only
/// the last copy goes (the lesson was appended): a copy the person wrote above it stays.
pub(crate) async fn remove_line(s: &Server, kind: &'static str, id: &str, line: &str) -> Result<bool, String> {
    let (id, wanted) = (id.to_owned(), format!("- {}", line.trim()));
    let _guard = if kind == "project" { Some(s.rules_guard.lock(&id).await) } else { None };
    api::db(s.clone(), move |db| {
        let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let cur = propose::read_stored(&tx, kind, &id)?.unwrap_or_default();
        let text = cur.accepted.clone().or_else(|| cur.approved.clone()).unwrap_or_default();
        if !text.lines().any(|l| l.trim() == wanted) {
            return Ok(false);
        }
        let lines: Vec<&str> = text.lines().collect();
        let last = lines.iter().rposition(|l| l.trim() == wanted);
        let next: String = lines.iter().enumerate().filter(|(i, _)| Some(*i) != last).map(|(_, l)| format!("{l}\n")).collect();
        let now = jiff::Timestamp::now().as_millisecond();
        let written = guard::StoredRules { approved: Some(next.clone()), accepted: Some(next.clone()), approved_at: Some(now), ..cur };
        propose::write_layer_tx(&tx, kind, &id, &written, "user_edit", "user", &next, now)?;
        tx.commit()?;
        Ok(true)
    })
    .await
    .map_err(|e| e.1)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_held_line_is_out_of_force_until_approved_and_then_found_in_the_layer() {
        let tmp = tempfile::tempdir().unwrap();
        let s = crate::test_server(tmp.path());
        let db = crate::storage::open(tmp.path()).unwrap();
        db.execute("INSERT INTO org_rules(scope_kind,scope_id,approved,accepted,updated_at) VALUES('self','a1','- Be brief\n','- Be brief\n',1)", []).unwrap();
        let hash = hold_line(&s, "self", "a1", "Take the lock before cargo.").await.unwrap();
        assert_eq!(held_state(&db, "self", "a1", &hash, "Take the lock before cargo.").unwrap(), Held::Waiting);
        let accepted: String = db.query_row("SELECT accepted FROM org_rules WHERE scope_id='a1'", [], |r| r.get(0)).unwrap();
        assert_eq!(accepted, "- Be brief\n", "nothing in force while it waits");
        let card: String = db
            .query_row("SELECT json_extract(payload_json,'$.rulesReason') FROM assistant_cards WHERE kind='rules_change' AND json_extract(payload_json,'$.rulesHash')=?1", [&hash], |r| r.get(0))
            .unwrap();
        assert_eq!(card, "approval_required");
        assert!(hold_line(&s, "self", "a1", "Another.").await.unwrap_err().contains("waiting"), "one held change per layer");
        // Approved (as `write::apply` writes it): the line is in force; removed again by the person: gone.
        let proposed: String = db.query_row("SELECT proposed FROM org_rules WHERE scope_id='a1'", [], |r| r.get(0)).unwrap();
        assert_eq!(proposed, "- Be brief\n- Take the lock before cargo.\n");
        db.execute("UPDATE org_rules SET approved=proposed, accepted=proposed, proposed=NULL, pending_hash=NULL WHERE scope_id='a1'", []).unwrap();
        assert_eq!(held_state(&db, "self", "a1", &hash, "Take the lock before cargo.").unwrap(), Held::InForce);
        assert!(remove_line(&s, "self", "a1", "Take the lock before cargo.").await.unwrap());
        assert_eq!(held_state(&db, "self", "a1", &hash, "Take the lock before cargo.").unwrap(), Held::Gone);
        let accepted: String = db.query_row("SELECT accepted FROM org_rules WHERE scope_id='a1'", [], |r| r.get(0)).unwrap();
        assert_eq!(accepted, "- Be brief\n");
    }

    /// A fix is held in place of the line it corrects: approved, the new line stands where the old one stood.
    #[tokio::test]
    async fn a_fix_is_held_where_the_old_line_stands() {
        let tmp = tempfile::tempdir().unwrap();
        let s = crate::test_server(tmp.path());
        let db = crate::storage::open(tmp.path()).unwrap();
        let rules = "- Be brief\n- Take the lock.\n- Answer in English\n";
        db.execute("INSERT INTO org_rules(scope_kind,scope_id,approved,accepted,updated_at) VALUES('self','a1',?1,?1,1)", [rules]).unwrap();
        hold_line_replacing(&s, "self", "a1", "Take the 12G lock before cargo.", Some("Take the lock.")).await.unwrap();
        let proposed: String = db.query_row("SELECT proposed FROM org_rules WHERE scope_id='a1'", [], |r| r.get(0)).unwrap();
        assert_eq!(proposed, "- Be brief\n- Take the 12G lock before cargo.\n- Answer in English\n");
        let accepted: String = db.query_row("SELECT accepted FROM org_rules WHERE scope_id='a1'", [], |r| r.get(0)).unwrap();
        assert_eq!(accepted, rules, "the old line stays in force until the card is approved");
    }

    #[tokio::test]
    async fn a_line_the_rules_already_hold_is_not_held_and_remove_keeps_the_persons_copy() {
        let tmp = tempfile::tempdir().unwrap();
        let s = crate::test_server(tmp.path());
        let db = crate::storage::open(tmp.path()).unwrap();
        db.execute("INSERT INTO org_rules(scope_kind,scope_id,approved,accepted,updated_at) VALUES('self','a2','- Be brief\n','- Be brief\n',1)", []).unwrap();
        assert!(hold_line(&s, "self", "a2", "Be brief").await.unwrap_err().contains("already"));
        let pending: Option<String> = db.query_row("SELECT pending_hash FROM org_rules WHERE scope_id='a2'", [], |r| r.get(0)).unwrap();
        assert_eq!(pending, None, "nothing held");
        // The person wrote the same line twice (once before, once after the lesson): Remove takes one copy only.
        db.execute("UPDATE org_rules SET approved='- Use bun\n- Be brief\n- Use bun\n', accepted='- Use bun\n- Be brief\n- Use bun\n' WHERE scope_id='a2'", []).unwrap();
        assert!(remove_line(&s, "self", "a2", "Use bun").await.unwrap());
        let accepted: String = db.query_row("SELECT accepted FROM org_rules WHERE scope_id='a2'", [], |r| r.get(0)).unwrap();
        assert_eq!(accepted, "- Use bun\n- Be brief\n");
    }
    /// Phase D4: auto-save writes an agent's own layer at once, recorded as PPM's, and refuses while a change waits
    /// there or when the line is already in it.
    #[tokio::test]
    async fn an_own_line_is_added_at_once_and_only_when_nothing_waits() {
        let tmp = tempfile::tempdir().unwrap();
        let s = crate::test_server(tmp.path());
        let db = crate::storage::open(tmp.path()).unwrap();
        db.execute("INSERT INTO org_rules(scope_kind,scope_id,approved,accepted,updated_at) VALUES('self','a1','- Be brief\n','- Be brief\n',1)", []).unwrap();
        add_own_line(&s, "a1", "Take the lock before cargo.").await.unwrap();
        let accepted: String = db.query_row("SELECT accepted FROM org_rules WHERE scope_id='a1'", [], |r| r.get(0)).unwrap();
        assert_eq!(accepted, "- Be brief\n- Take the lock before cargo.\n");
        let (change, actor): (String, String) =
            db.query_row("SELECT change, actor FROM org_rules_history WHERE scope_id='a1' ORDER BY id DESC LIMIT 1", [], |r| Ok((r.get(0)?, r.get(1)?))).unwrap();
        assert_eq!((change.as_str(), actor.as_str()), ("ai_added", "ppm"));
        assert!(add_own_line(&s, "a1", "Take the lock before cargo.").await.is_err(), "already there");
        hold_line(&s, "self", "a1", "Push to the fork.").await.unwrap();
        assert!(add_own_line(&s, "a1", "Something else.").await.is_err(), "a change waits");
    }
}
