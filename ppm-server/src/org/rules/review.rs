//! Live review of a held `rules_change` card (`rules-change-review.ts`,
//! `rules-change-review-live.ts`) and stale `rules_change` card sweep (`rules-card-sweep.ts`).
use super::*;
use crate::assistant::card_store;
use crate::assistant::telegram::card_format::escape_hidden_characters;

pub(crate) const STALE_RULES_CARD_NOTE: &str =
    "No longer waiting: the change was decided, replaced or edited";

/// The rules columns of `table`: `manager_chats`, or `manager_project_settings` for a project without a manager.
pub(super) fn read_manager_columns(
    db: &Connection,
    table: &str,
    project_key: &str,
) -> rusqlite::Result<Option<guard::StoredRules>> {
    db.query_row(
        &format!("SELECT rules_approved,rules_accepted,rules_proposed,rules_pending_hash,rules_approved_at
           FROM {table} WHERE project_key=?"),
        [project_key],
        |r| {
            Ok(guard::StoredRules {
                approved: r.get(0)?,
                accepted: r.get(1)?,
                proposed: r.get(2)?,
                pending_hash: r.get(3)?,
                approved_at: r.get(4)?,
            })
        },
    )
    .optional()
}

/// Exact mirror of TS `org-rules-store.ts:readProjectRules`.
pub(super) fn read_project_rules_any(
    db: &Connection,
    project_key: &str,
) -> Result<Option<guard::StoredRules>, Failure> {
    let columns = read_manager_columns(db, "manager_chats", project_key)?;
    if !enabled(db)? {
        return Ok(columns);
    }
    if let Some(row) = propose::read_org_rules_row(db, "project", project_key)? {
        return Ok(Some(row));
    }
    Ok(columns)
}

/// Whether a held `b:` proposal's base has moved since it was proposed (`heldBaseChanged`).
pub(super) fn held_base_changed_values(
    kind: &str,
    id: &str,
    approved: Option<&str>,
    accepted: Option<&str>,
    proposed: Option<&str>,
    pending_hash: Option<&str>,
) -> bool {
    let (Some(hash), Some(prop)) = (pending_hash, proposed) else {
        return false;
    };
    if !hash.starts_with("b:") {
        return false;
    }
    let base = accepted.or(approved).unwrap_or("");
    hash != propose::proposal_hash(kind, id, base, prop)
}

pub(super) fn held_base_changed(kind: &str, id: &str, stored: &guard::StoredRules) -> bool {
    held_base_changed_values(
        kind,
        id,
        stored.approved.as_deref(),
        stored.accepted.as_deref(),
        stored.proposed.as_deref(),
        stored.pending_hash.as_deref(),
    )
}

fn nothing(waiting: bool, base_changed: bool) -> Value {
    json!({
        "waiting": waiting,
        "changes": Value::Null,
        "proposed": Value::Null,
        "hiddenCharacters": false,
        "baseChanged": base_changed,
    })
}

/// Live review of a `rules_change` card's held diff against its layer (`GET /api/assistant/cards/:id/rules-change`).
pub(crate) fn review_rules_change(db: &Connection, card: &Value) -> Result<Value, Failure> {
    let hash = card["payload"]["rulesHash"]
        .as_str()
        .filter(|s| !s.is_empty());
    let scope = card["payload"]
        .get("rulesScope")
        .filter(|v| v.is_object());
    let project_name = card["projectName"].as_str().filter(|s| !s.is_empty());
    let project_key = card["projectKey"].as_str().filter(|s| !s.is_empty());

    let Some(hash) = hash else {
        return Ok(nothing(false, false));
    };
    // A held project file's edit (card glossary, child rules): the card itself lists the whole change; it waits while
    // it is still the edit held.
    if let Some(held) = scope.and_then(|s| s["kind"].as_str()).and_then(crate::assistant::held_file::by_scope) {
        let key = scope.and_then(|s| s["id"].as_str()).unwrap_or("");
        let waiting = held.pending_hash(db, key)?.as_deref() == Some(hash);
        return Ok(json!({
            "waiting": waiting,
            "changes": card["payload"]["changes"].clone(),
            "proposed": Value::Null,
            "hiddenCharacters": false,
            "baseChanged": false,
        }));
    }
    if scope.is_none() && project_name.is_none() {
        return Ok(nothing(false, false));
    }

    let (base, proposed, held_hash, base_changed) = if let Some(scope) = scope {
        require(db)?;
        let kind = scope["kind"].as_str().unwrap_or("");
        let id = checked_id(db, kind, scope["id"].as_str().unwrap_or(""))?;
        let view = layer::view(db, kind, &id)?;
        let stored = if kind == "project" {
            read_project_rules_any(db, &id)?
        } else {
            propose::read_org_rules_row(db, kind, &id)?
        };
        let base = view["accepted"].as_str().unwrap_or("").to_owned();
        let proposed = view["held"]["proposed"].as_str().map(str::to_owned);
        let held_hash = view["held"]["hash"].as_str().map(str::to_owned);
        let base_changed = stored
            .as_ref()
            .is_some_and(|st| held_base_changed(kind, &id, st));
        (base, proposed, held_hash, base_changed)
    } else {
        let pname = project_name.unwrap();
        let key = crate::assistant::managers::current_or_retired_project(db, pname)?;
        let rules = manager_rules_view(db, &key)?;
        let base = rules["accepted"]
            .as_str()
            .or_else(|| rules["approved"].as_str())
            .unwrap_or("")
            .to_owned();
        let proposed = rules["proposed"].as_str().map(str::to_owned);
        let held_hash = rules["pendingHash"].as_str().map(str::to_owned);
        let base_changed = project_key.is_some_and(|pk| {
            held_base_changed_values(
                "project",
                pk,
                rules["approved"].as_str(),
                rules["accepted"].as_str(),
                rules["proposed"].as_str(),
                rules["pendingHash"].as_str(),
            )
        });
        (base, proposed, held_hash, base_changed)
    };

    if held_hash.as_deref() != Some(hash) || proposed.is_none() {
        return Ok(nothing(false, false));
    }
    if base_changed {
        return Ok(nothing(true, true));
    }
    let proposed = proposed.unwrap();
    if !diff::has_rule_lines(&proposed) {
        return Ok(nothing(true, false));
    }
    let Some(diff_lines) = diff::held_change_lines(&base, &proposed) else {
        let normalized = proposed.replace("\r\n", "\n").replace('\r', "\n");
        let escaped = escape_hidden_characters(&normalized);
        let hidden = escaped != normalized;
        return Ok(json!({
            "waiting": true,
            "changes": Value::Null,
            "proposed": escaped,
            "hiddenCharacters": hidden,
            "baseChanged": false,
        }));
    };
    let mut hidden = false;
    let changes: Vec<Value> = diff_lines
        .into_iter()
        .map(|(op, raw_line)| {
            let line = escape_hidden_characters(&raw_line);
            if line != raw_line {
                hidden = true;
            }
            json!({"op": op, "line": line})
        })
        .collect();
    Ok(json!({
        "waiting": true,
        "changes": changes,
        "proposed": Value::Null,
        "hiddenCharacters": hidden,
        "baseChanged": false,
    }))
}

/// Returns:
/// - `Ok(None)` when the card names no layer PPM can look up (`undefined` in TS; leave alone),
/// - `Ok(Some(None))` when the layer holds no change (`null` in TS; close the card),
/// - `Ok(Some(Some(h)))` when the layer holds pending hash `h`.
fn held_hash_for(db: &Connection, card: &Value) -> Result<Option<Option<String>>, Failure> {
    if let Some(scope) = card["payload"].get("rulesScope").filter(|v| v.is_object()) {
        let (Some(kind), Some(id)) = (scope["kind"].as_str(), scope["id"].as_str()) else {
            return Ok(Some(None));
        };
        if let Some(held) = crate::assistant::held_file::by_scope(kind) {
            return Ok(Some(held.pending_hash(db, id)?));
        }
        let stored = if kind == "project" {
            read_project_rules_any(db, id)?
        } else {
            propose::read_org_rules_row(db, kind, id)?
        };
        return Ok(Some(stored.and_then(|s| s.pending_hash)));
    }
    let Some(pkey) = card["projectKey"].as_str().filter(|s| !s.is_empty()) else {
        return Ok(None);
    };
    let has_manager: bool = db.query_row(
        "SELECT EXISTS(SELECT 1 FROM manager_chats WHERE project_key=?)",
        [pkey],
        |r| r.get(0),
    )?;
    if !has_manager {
        return Ok(Some(None));
    }
    let stored = read_project_rules_any(db, pkey)?;
    Ok(Some(stored.and_then(|s| s.pending_hash)))
}

/// Closes every open `rules_change` card whose layer no longer holds its `rulesHash`
/// (`rules-card-sweep.ts:sweepStaleRulesCards`).
pub(crate) fn sweep_stale_rules_cards_in_db(
    db: &mut Connection,
    now: i64,
) -> rusqlite::Result<Vec<(Value, bool)>> {
    let cards: Vec<Value> = {
        let mut stmt = db.prepare(
            &crate::chat::remembered_approvals::key_join("SELECT c.*, p.name AS project_name
               FROM assistant_cards c
               LEFT JOIN projects p ON p.path = c.project_key
              WHERE c.status = 'open' AND c.kind = 'rules_change'
              ORDER BY c.created_at, c.rowid"),
        )?;
        let rows = stmt
            .query_map([], crate::assistant::cards::render)?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        rows
    };
    let answer = json!({
        "by": "ppm",
        "channel": "ppm",
        "at": now,
        "note": STALE_RULES_CARD_NOTE,
    });
    let mut swept = Vec::new();
    for card in cards {
        let Some(hash) = card["payload"]["rulesHash"].as_str().filter(|s| !s.is_empty()) else {
            continue;
        };
        let held = match held_hash_for(db, &card) {
            Ok(Some(h)) => h,
            // Layer cannot be looked up or read failed: leave alone, never close by guess.
            Ok(None) | Err(_) => continue,
        };
        if held.as_deref() == Some(hash) {
            continue;
        }
        let Some(id) = card["id"].as_str() else {
            continue;
        };
        let moved = card_store::cas(db, id, "open", "resolved", Some(&answer), now)?;
        if let Some(updated) = moved.card.filter(|_| moved.ok) {
            log_info!(
                "assistant-cards",
                "rules card {id} closed: the change it shows is no longer the one held ({})",
                if held.is_some() { "another change is held" } else { "nothing is held" }
            );
            swept.push((updated, moved.waiting_moved));
        }
    }
    Ok(swept)
}

/// Sweeps stale `rules_change` cards and announces each closed card to PPM screens and Telegram.
pub(crate) async fn sweep_stale_rules_cards(s: &Server) {
    let now = jiff::Timestamp::now().as_millisecond();
    let swept = api::db(s.clone(), move |db| Ok(sweep_stale_rules_cards_in_db(db, now)?)).await;
    if let Ok(closed) = swept {
        for (card, waiting_moved) in closed {
            card_store::announce(s, &card, waiting_moved, "changed").await;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch() -> (tempfile::TempDir, Connection) {
        let dir = tempfile::tempdir().unwrap();
        let db = crate::storage::open(dir.path()).unwrap().detach();
        (dir, db)
    }

    #[test]
    fn review_reads_whole_diff_hidden_chars_base_changed_and_not_waiting() {
        let (_dir, db) = scratch();
        db.execute("INSERT INTO projects(name,path,sort_order) VALUES('alpha','/p/alpha',0)", []).unwrap();
        let hash = "a".repeat(64);
        db.execute(
            "INSERT INTO manager_chats(project_key,project_path,session_id,provider_id,assigned_by,assigned_at,rules_approved,rules_accepted,rules_proposed,rules_pending_hash)
             VALUES('/p/alpha','/p/alpha','s1','claude','user',1,'- Keep\n','- Keep\n',?1,?2)",
            params!["- Keep\n- Hidden\u{200b} line\n", &hash],
        )
        .unwrap();
        let card = json!({
            "projectName": "alpha",
            "projectKey": "/p/alpha",
            "payload": {"rulesHash": hash},
        });
        let review = review_rules_change(&db, &card).unwrap();
        assert_eq!(review["waiting"], true);
        assert_eq!(review["hiddenCharacters"], true);
        assert_eq!(review["baseChanged"], false);
        assert_eq!(review["changes"], json!([{"op": "add", "line": "- Hidden⟨U+200B⟩ line"}]));

        // Stale hash -> waiting: false
        let stale = json!({
            "projectName": "alpha",
            "projectKey": "/p/alpha",
            "payload": {"rulesHash": "b".repeat(64)},
        });
        assert_eq!(review_rules_change(&db, &stale).unwrap()["waiting"], false);

        // Blank proposed -> waiting: true, changes: null, proposed: null
        db.execute(
            "UPDATE manager_chats SET rules_proposed='  \n\t\n' WHERE project_key='/p/alpha'",
            [],
        )
        .unwrap();
        let blank = review_rules_change(&db, &card).unwrap();
        assert_eq!(blank, json!({"waiting": true, "changes": null, "proposed": null, "hiddenCharacters": false, "baseChanged": false}));

        // b: hash whose base moved -> waiting: true, baseChanged: true
        let bhash = propose::proposal_hash("project", "/p/alpha", "- Old\n", "- Old\n- New\n");
        db.execute(
            "UPDATE manager_chats SET rules_accepted='- Changed\n', rules_proposed='- Old\n- New\n', rules_pending_hash=?1 WHERE project_key='/p/alpha'",
            [&bhash],
        )
        .unwrap();
        let moved = json!({
            "projectName": "alpha",
            "projectKey": "/p/alpha",
            "payload": {"rulesHash": bhash},
        });
        assert_eq!(
            review_rules_change(&db, &moved).unwrap(),
            json!({"waiting": true, "changes": null, "proposed": null, "hiddenCharacters": false, "baseChanged": true})
        );
    }

    /// TS splits on `/\r?\n/`: a CR goes only where an LF follows, so a bare CR ending the proposal
    /// is part of the line and shows as a hidden character; CRLF endings are plain line endings.
    #[test]
    fn review_keeps_a_bare_cr_ending_the_proposal_and_drops_crlf_endings() {
        let (_dir, db) = scratch();
        db.execute("INSERT INTO projects(name,path,sort_order) VALUES('alpha','/p/alpha',0)", []).unwrap();
        let hash = "c".repeat(64);
        db.execute(
            "INSERT INTO manager_chats(project_key,project_path,session_id,provider_id,assigned_by,assigned_at,rules_approved,rules_accepted,rules_proposed,rules_pending_hash)
             VALUES('/p/alpha','/p/alpha','s1','claude','user',1,'Keep','Keep',?1,?2)",
            params!["Keep\nAdded\r", &hash],
        )
        .unwrap();
        let card = json!({"projectName": "alpha", "projectKey": "/p/alpha", "payload": {"rulesHash": hash}});
        let bare = review_rules_change(&db, &card).unwrap();
        assert_eq!(bare["changes"], json!([{"op": "add", "line": "Added⟨U+000D⟩"}]));
        assert_eq!(bare["hiddenCharacters"], true);

        db.execute("UPDATE manager_chats SET rules_proposed='Keep\r\nAdded\r\n' WHERE project_key='/p/alpha'", []).unwrap();
        let crlf = review_rules_change(&db, &card).unwrap();
        assert_eq!(crlf["changes"], json!([{"op": "add", "line": "Added"}]));
        assert_eq!(crlf["hiddenCharacters"], false);
    }

    #[test]
    fn sweep_closes_only_cards_whose_layer_no_longer_holds_their_hash() {
        let (_dir, mut db) = scratch();
        db.execute("INSERT INTO projects(name,path,sort_order) VALUES('alpha','/p/alpha',0)", []).unwrap();
        let live_hash = "1".repeat(64);
        let stale_hash = "2".repeat(64);
        db.execute(
            "INSERT INTO manager_chats(project_key,project_path,session_id,provider_id,assigned_by,assigned_at,rules_approved,rules_accepted,rules_proposed,rules_pending_hash)
             VALUES('/p/alpha','/p/alpha','s1','claude','user',1,'- A\n','- A\n','- A\n- B\n',?1)",
            [&live_hash],
        )
        .unwrap();
        let insert = |db: &Connection, id: &str, pkey: Option<&str>, payload: Value| {
            db.execute(
                "INSERT INTO assistant_cards(id,kind,project_key,session_id,title,body,payload_json,status,created_at,updated_at)
                 VALUES(?1,'rules_change',?2,'s1','Rules','','' || ?3,'open',1,1)",
                params![id, pkey, payload.to_string()],
            )
            .unwrap();
        };
        insert(&db, "00000000-0000-0000-0000-000000000001", Some("/p/alpha"), json!({"rulesHash": live_hash}));
        insert(&db, "00000000-0000-0000-0000-000000000002", Some("/p/alpha"), json!({"rulesHash": stale_hash}));
        // Card with no projectKey and no rulesScope -> left alone (undefined in TS)
        insert(&db, "00000000-0000-0000-0000-000000000003", None, json!({"rulesHash": stale_hash}));
        // Org layer card whose row holds no pending hash -> closed
        insert(&db, "00000000-0000-0000-0000-000000000004", None, json!({"rulesHash": stale_hash, "rulesScope": {"kind": "dept", "id": "d1"}}));

        let swept = sweep_stale_rules_cards_in_db(&mut db, 5000).unwrap();
        let swept_ids: Vec<&str> = swept.iter().filter_map(|(c, _)| c["id"].as_str()).collect();
        assert_eq!(
            swept_ids,
            vec!["00000000-0000-0000-0000-000000000002", "00000000-0000-0000-0000-000000000004"]
        );
        assert_eq!(swept[0].0["status"], "resolved");
        assert_eq!(swept[0].0["answer"]["note"], STALE_RULES_CARD_NOTE);
        assert_eq!(card_store::read(&db, "00000000-0000-0000-0000-000000000001").unwrap().unwrap()["status"], "open");
        assert_eq!(card_store::read(&db, "00000000-0000-0000-0000-000000000003").unwrap().unwrap()["status"], "open");
    }
}
