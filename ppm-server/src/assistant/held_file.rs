//! A project file whose words are the user's to approve: `.ppm/glossary.md` (the card glossary) and `.ppm/child.md`
//! (the rules every chat the manager opens gets). Anyone with the project open, an AI included, can edit the file; PPM
//! never reads the file as it is now but the copy the user approved, kept in PPM's database (one settings row per kind,
//! one entry per project key: `{approved, pendingHash}`).
//!
//! When the file differs from that copy, the difference is held on a `rules_change` card scoped `{kind: <scope>, id:
//! <project key>}` (the same Approve / Revert card as a manager's rules), once per edit. Approve puts the file's text in
//! force, but only while the file still holds the change the card showed; Revert writes the approved copy back.
use std::io::Read;
use std::path::Path;

/// The most changed lines one card lists.
const MAX_CHANGE_LINES: usize = 200;

/// One kind of held file.
pub struct HeldFile {
    /// Where it lives in a project.
    pub file: &'static str,
    /// The most of the file PPM reads; the rest is left out and said to be.
    pub max_bytes: usize,
    /// The settings row holding every project's approved copy.
    pub store_key: &'static str,
    /// The scope kind its cards carry.
    pub scope: &'static str,
    /// What it is called in notes: "glossary", "rules for child chats".
    pub noun: &'static str,
    pub title: &'static str,
    pub body: &'static str,
    /// The card's note once approved.
    pub approve_note: &'static str,
}

/// What to do about the file at a turn start.
#[derive(Debug, PartialEq)]
pub enum HeldCheck {
    /// The file is the approved copy (or asks for nothing new): nothing to do.
    Same,
    /// A change already waiting on a card.
    AlreadyAsked,
    /// A new change: hold it on a card (`hash` names it, `changes` lists it).
    Hold { hash: String, changes: Vec<serde_json::Value> },
}

fn sha256_hex(text: &str) -> String {
    use sha2::{Digest, Sha256};
    Sha256::digest(text.as_bytes()).iter().map(|b| format!("{b:02x}")).collect()
}

/// The lines taken out of `base` and the lines put into `next`, in their order, as a rules card lists them.
pub fn change_lines(base: &str, next: &str) -> Vec<serde_json::Value> {
    let lines = |t: &str| t.lines().map(str::trim_end).filter(|l| !l.trim().is_empty()).map(str::to_owned).collect::<Vec<_>>();
    let (old, new) = (lines(base), lines(next));
    let removed = old.iter().filter(|l| !new.contains(l)).map(|l| serde_json::json!({"op": "remove", "line": l}));
    let added = new.iter().filter(|l| !old.contains(l)).map(|l| serde_json::json!({"op": "add", "line": l}));
    removed.chain(added).take(MAX_CHANGE_LINES).collect()
}

/// Compares the file as read now (`None` for none) with the approved copy and the change already held.
pub fn compare(approved: Option<&str>, pending_hash: Option<&str>, file: Option<&str>) -> HeldCheck {
    let (approved, file) = (approved.unwrap_or("").trim(), file.unwrap_or("").trim());
    if approved == file {
        return HeldCheck::Same;
    }
    let hash = sha256_hex(file);
    if pending_hash == Some(hash.as_str()) {
        return HeldCheck::AlreadyAsked;
    }
    HeldCheck::Hold { hash, changes: change_lines(approved, file) }
}

impl HeldFile {
    /// The file's text, cut to `max_bytes` on a character boundary, or `None` when the project has none (or it is
    /// empty, not a regular file, or unreadable). Never follows a symlink out of the project: a link is not read.
    pub fn read(&self, project_path: &str) -> Option<String> {
        if project_path.is_empty() {
            return None;
        }
        let path = Path::new(project_path).join(self.file);
        let meta = std::fs::symlink_metadata(&path).ok()?;
        if !meta.file_type().is_file() {
            return None;
        }
        let mut bytes = Vec::new();
        std::fs::File::open(&path).ok()?.take(self.max_bytes as u64 + 4).read_to_end(&mut bytes).ok()?;
        let cut = bytes.len() > self.max_bytes;
        let mut text = String::from_utf8_lossy(&bytes[..bytes.len().min(self.max_bytes)]).into_owned();
        // A multi-byte character cut in half reads as U+FFFD at the end: drop it.
        while cut && text.ends_with('\u{fffd}') {
            text.pop();
        }
        let text = text.trim();
        if text.is_empty() {
            return None;
        }
        // Text from a file in the project: PPM's own blocks and tags are broken, as in every card and report.
        let mut out = crate::schedules::neutralize_ppm_tags(&super::report_tools::neutralize_block_markers(text));
        if cut {
            out.push_str(&format!("\n…(the rest of the {} is longer than PPM reads)", self.noun));
        }
        Some(out)
    }

    fn store(&self, db: &rusqlite::Connection) -> rusqlite::Result<serde_json::Value> {
        use rusqlite::OptionalExtension;
        let raw: Option<String> = db.query_row("SELECT value FROM settings WHERE key=?1", [self.store_key], |r| r.get(0)).optional()?;
        Ok(raw.and_then(|r| serde_json::from_str(&r).ok()).filter(serde_json::Value::is_object).unwrap_or_else(|| serde_json::json!({})))
    }

    fn save_store(&self, db: &rusqlite::Connection, value: &serde_json::Value) -> rusqlite::Result<()> {
        db.execute(
            "INSERT INTO settings(key,value) VALUES(?1,?2) ON CONFLICT(key) DO UPDATE SET value=excluded.value",
            rusqlite::params![self.store_key, value.to_string()],
        )?;
        Ok(())
    }

    /// The copy the user approved for this project, or `None` when there is none (or it is empty).
    pub fn approved(&self, db: &rusqlite::Connection, project_key: &str) -> rusqlite::Result<Option<String>> {
        Ok(self.store(db)?[project_key]["approved"].as_str().map(str::trim).filter(|t| !t.is_empty()).map(str::to_owned))
    }

    /// The hash of the edit waiting for the user's approval in this project, if any.
    pub fn pending_hash(&self, db: &rusqlite::Connection, project_key: &str) -> rusqlite::Result<Option<String>> {
        Ok(self.store(db)?[project_key]["pendingHash"].as_str().map(str::to_owned))
    }

    /// Holds an edit the user has not approved on a card, once per edit; a card for an earlier edit of the same project
    /// that still waits is closed (the newest edit is the one to decide). `card_session` is the chat the card belongs to
    /// (the project's manager).
    pub async fn check(&'static self, s: &crate::Server, project_key: &str, project_path: &str, project_name: &str, card_session: &str) {
        let path = project_path.to_owned();
        let me: &'static HeldFile = self;
        let file = tokio::task::spawn_blocking(move || me.read(&path)).await.ok().flatten();
        let (key, name, sid) = (project_key.to_owned(), project_name.to_owned(), card_session.to_owned());
        let made = crate::api::db(s.clone(), move |db| {
            let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
            let mut all = me.store(&tx)?;
            let entry = all[&key].clone();
            let (hash, changes) = match compare(entry["approved"].as_str(), entry["pendingHash"].as_str(), file.as_deref()) {
                HeldCheck::Hold { hash, changes } => (hash, changes),
                HeldCheck::Same => {
                    if entry["pendingHash"].is_string() {
                        all[&key]["pendingHash"] = serde_json::Value::Null;
                        me.save_store(&tx, &all)?;
                    }
                    let closed = me.close_open_cards(&tx, &key, &format!("The file is the approved {} again.", me.noun))?;
                    tx.commit()?;
                    return Ok(closed);
                }
                HeldCheck::AlreadyAsked => return Ok(Vec::new()),
            };
            let mut closed = me.close_open_cards(&tx, &key, &format!("A newer change to the {} replaced this one.", me.noun))?;
            if !all[&key].is_object() {
                all[&key] = serde_json::json!({});
            }
            all[&key]["pendingHash"] = serde_json::json!(hash);
            me.save_store(&tx, &all)?;
            let payload = serde_json::json!({
                "changes": changes,
                "rulesComplete": true,
                "rulesHash": hash,
                "rulesScope": {"kind": me.scope, "id": key},
                "projectName": name,
            });
            let now = jiff::Timestamp::now().as_millisecond();
            let card_id = uuid::Uuid::new_v4().to_string();
            tx.execute(
                "INSERT INTO assistant_cards(id,kind,project_key,session_id,title,body,payload_json,status,created_at,updated_at) VALUES(?1,'rules_change',?2,?3,?4,?5,?6,'open',?7,?7)",
                rusqlite::params![card_id, key, sid, me.title, me.body, payload.to_string(), now],
            )?;
            let card = super::card_store::read(&tx, &card_id)?;
            tx.commit()?;
            closed.extend(card.map(|c| (c, true, "created")));
            Ok(closed)
        })
        .await;
        if let Ok(cards) = made {
            for (card, moved, change) in cards {
                super::card_store::announce(s, &card, moved, change).await;
            }
        }
    }

    /// Closes this project's open cards of this kind, with `note`; the cards to announce.
    fn close_open_cards(&self, db: &rusqlite::Connection, project_key: &str, note: &str) -> rusqlite::Result<Vec<(serde_json::Value, bool, &'static str)>> {
        let ids: Vec<String> = db
            .prepare(
                "SELECT id FROM assistant_cards
                  WHERE status='open' AND kind='rules_change' AND project_key=?1
                    AND json_extract(payload_json,'$.rulesScope.kind')=?2",
            )?
            .query_map(rusqlite::params![project_key, self.scope], |r| r.get(0))?
            .collect::<rusqlite::Result<_>>()?;
        let now = jiff::Timestamp::now().as_millisecond();
        let answer = serde_json::json!({"by": "ppm", "channel": "ppm", "at": now, "note": note});
        let mut out = Vec::new();
        for id in ids {
            db.execute(
                "UPDATE assistant_cards SET status='resolved', answer_json=?1, updated_at=?2 WHERE id=?3 AND status='open'",
                rusqlite::params![answer.to_string(), now, id],
            )?;
            if let Some(card) = super::card_store::read(db, &id)? {
                out.push((card, true, "changed"));
            }
        }
        Ok(out)
    }

    /// The user's Approve or Revert on a held change (`hash` names it). Either closes the card.
    pub async fn decide(&'static self, s: &crate::Server, project_key: &str, action: &str, hash: &str) -> Result<(), String> {
        if action != "approve" && action != "revert" {
            return Err("Unknown action.".into());
        }
        let me: &'static HeldFile = self;
        let key = project_key.to_owned();
        let path = crate::api::db(s.clone(), {
            let key = key.clone();
            move |db| {
                use rusqlite::OptionalExtension;
                Ok(db.query_row("SELECT project_path FROM manager_chats WHERE project_key=?1", [&key], |r| r.get::<_, String>(0)).optional()?)
            }
        })
        .await
        .map_err(|e| e.1)?
        .ok_or("This project has no manager chat any more.")?;
        let read_path = path.clone();
        let file = tokio::task::spawn_blocking(move || me.read(&read_path)).await.ok().flatten();
        let file_text = file.unwrap_or_default();
        let (action, hash) = (action.to_owned(), hash.to_owned());
        let (cards, write_back) = crate::api::db(s.clone(), move |db| {
            let conflict = |m: String| crate::api::Failure(axum::http::StatusCode::CONFLICT, m);
            let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
            let mut all = me.store(&tx)?;
            if all[&key]["pendingHash"].as_str() != Some(hash.as_str()) {
                return Err(conflict(format!("This change to the {} is no longer the one waiting; look at the newest card.", me.noun)));
            }
            let approved = all[&key]["approved"].as_str().unwrap_or("").to_owned();
            let write_back = if action == "approve" {
                if sha256_hex(file_text.trim()) != hash {
                    return Err(conflict(format!("The {} file changed again since this card; look at the newest card.", me.noun)));
                }
                all[&key]["approved"] = serde_json::json!(file_text.trim());
                None
            } else {
                Some(approved)
            };
            all[&key]["pendingHash"] = serde_json::Value::Null;
            me.save_store(&tx, &all)?;
            let note = if action == "approve" { me.approve_note.to_owned() } else { format!("Reverted: the approved {} is back in the file.", me.noun) };
            let cards = me.close_open_cards(&tx, &key, &note)?;
            tx.commit()?;
            Ok((cards, write_back))
        })
        .await
        .map_err(|e| e.1)?;
        if let Some(approved) = write_back {
            let file_path = Path::new(&path).join(me.file);
            let written = if approved.trim().is_empty() {
                match std::fs::remove_file(&file_path) {
                    Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e),
                    _ => Ok(()),
                }
            } else {
                std::fs::create_dir_all(file_path.parent().unwrap_or(Path::new("."))).and_then(|_| std::fs::write(&file_path, format!("{}\n", approved.trim())))
            };
            if let Err(e) = written {
                log_warn!("assistant-cards", "{} revert could not write {}: {e}", me.noun, file_path.display());
            }
        }
        for (card, moved, change) in cards {
            super::card_store::announce(s, &card, moved, change).await;
        }
        Ok(())
    }
}

/// Every kind of held file, so a card's scope finds its file.
pub static HELD_FILES: &[&HeldFile] = &[&super::card_glossary::GLOSSARY, &super::child_rules::CHILD_RULES];

/// The held file whose cards carry this scope kind.
pub fn by_scope(scope: &str) -> Option<&'static HeldFile> {
    HELD_FILES.iter().copied().find(|h| h.scope == scope)
}
