//! A project's card glossary: `.ppm/glossary.md`, the fixed words the user and the project's cards use, each with what it
//! means ("**Rollback** = put the previous release back; the site is down about N minutes"). Read into the manager's
//! context so its button labels use those words in that sense, and handed to the button check (`card_button_check.rs`)
//! so a label used in another sense is caught before the card is filed.
//!
//! What it says is the user's to approve, like `.ppm/manager.md`: an edit to the file is held on a card until the user
//! approves it (below), and until then everything reads the copy the user approved.
use std::io::Read;
use std::path::Path;

/// Where the glossary lives in a project.
pub const GLOSSARY_FILE: &str = ".ppm/glossary.md";
/// The most of the file PPM reads; the rest is left out and said to be.
pub const GLOSSARY_MAX_BYTES: usize = 8 * 1024;

/// The glossary's text, cut to `GLOSSARY_MAX_BYTES` on a character boundary, or `None` when the project has none (or
/// it is empty, not a regular file, or unreadable). Never follows a symlink out of the project: a link is not read.
pub fn read_glossary(project_path: &str) -> Option<String> {
    if project_path.is_empty() {
        return None;
    }
    let path = Path::new(project_path).join(GLOSSARY_FILE);
    let meta = std::fs::symlink_metadata(&path).ok()?;
    if !meta.file_type().is_file() {
        return None;
    }
    let mut bytes = Vec::new();
    std::fs::File::open(&path).ok()?.take(GLOSSARY_MAX_BYTES as u64 + 4).read_to_end(&mut bytes).ok()?;
    let cut = bytes.len() > GLOSSARY_MAX_BYTES;
    let mut text = String::from_utf8_lossy(&bytes[..bytes.len().min(GLOSSARY_MAX_BYTES)]).into_owned();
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
        out.push_str("\n…(the rest of the glossary is longer than PPM reads)");
    }
    Some(out)
}

/// The glossary as a part of the manager's context entry.
pub fn glossary_section(glossary: &str) -> String {
    format!(
        "## Card glossary ({GLOSSARY_FILE}, approved by the user)\nButton labels and `does` on your cards use these words, in these meanings. A word that could be read two ways and is not here goes into `does` spelled out. To add or change an entry, edit the file: PPM holds the edit for the user's approval on a card, and it is not in force (here or in PPM's button check) until they approve it.\n{glossary}"
    )
}

// ---- Holding an edit for the user's approval -----------------------------------------------------------------------
//
// The glossary in force is the copy the user approved, kept in PPM's database (settings row `card_glossaries`, one entry
// per project key: `{approved, pendingHash}`), never the file as it is now. At the start of every manager turn the file
// is compared with that copy; a difference is held on a `rules_change` card scoped `{kind: "glossary", id: <project
// key>}` (the same Approve / Revert card as a manager's rules), and until the user approves it the manager, the button
// check and everything else keep reading the approved copy. Revert writes the approved copy back to the file.

/// The settings row that holds every project's approved glossary.
const STORE_KEY: &str = "card_glossaries";
/// The scope kind a glossary change's card carries.
pub const GLOSSARY_SCOPE: &str = "glossary";
/// The most changed lines one card lists (a glossary is at most 8 KB).
const MAX_CHANGE_LINES: usize = 200;
pub const CHANGE_TITLE: &str = "The manager changed the card glossary";
pub const CHANGE_BODY: &str = "Not in force until you approve it: until then the manager and PPM's button check keep using the glossary you approved. Revert puts that glossary back in the file.";

fn store(db: &rusqlite::Connection) -> rusqlite::Result<serde_json::Value> {
    use rusqlite::OptionalExtension;
    let raw: Option<String> = db.query_row("SELECT value FROM settings WHERE key=?1", [STORE_KEY], |r| r.get(0)).optional()?;
    Ok(raw.and_then(|r| serde_json::from_str(&r).ok()).filter(serde_json::Value::is_object).unwrap_or_else(|| serde_json::json!({})))
}

fn save_store(db: &rusqlite::Connection, value: &serde_json::Value) -> rusqlite::Result<()> {
    db.execute(
        "INSERT INTO settings(key,value) VALUES(?1,?2) ON CONFLICT(key) DO UPDATE SET value=excluded.value",
        rusqlite::params![STORE_KEY, value.to_string()],
    )?;
    Ok(())
}

/// The glossary the user approved for this project, or `None` when there is none (or it is empty).
pub fn approved_glossary(db: &rusqlite::Connection, project_key: &str) -> rusqlite::Result<Option<String>> {
    Ok(store(db)?[project_key]["approved"].as_str().map(str::trim).filter(|t| !t.is_empty()).map(str::to_owned))
}

/// The hash of the glossary edit waiting for the user's approval in this project, if any.
pub fn pending_hash(db: &rusqlite::Connection, project_key: &str) -> rusqlite::Result<Option<String>> {
    Ok(store(db)?[project_key]["pendingHash"].as_str().map(str::to_owned))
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

/// What to do about the file at a manager's turn start.
#[derive(Debug, PartialEq)]
pub enum GlossaryCheck {
    /// The file is the approved glossary (or asks for nothing new): nothing to do.
    Same,
    /// A change already waiting on a card.
    AlreadyAsked,
    /// A new change: hold it on a card (`hash` names it, `changes` lists it).
    Hold { hash: String, changes: Vec<serde_json::Value> },
}

/// Compares the file as read now (`read_glossary`, `None` for none) with the approved copy and the change already held.
pub fn compare(approved: Option<&str>, pending_hash: Option<&str>, file: Option<&str>) -> GlossaryCheck {
    let (approved, file) = (approved.unwrap_or("").trim(), file.unwrap_or("").trim());
    if approved == file {
        return GlossaryCheck::Same;
    }
    let hash = sha256_hex(file);
    if pending_hash == Some(hash.as_str()) {
        return GlossaryCheck::AlreadyAsked;
    }
    GlossaryCheck::Hold { hash, changes: change_lines(approved, file) }
}

/// At a manager's turn start: holds a glossary edit the user has not approved on a card, once per edit. A card for an
/// earlier edit of the same project that still waits is closed (the newest edit is the one to decide).
pub async fn check_glossary(s: &crate::Server, session_id: &str) {
    use rusqlite::OptionalExtension;
    let sid = session_id.to_owned();
    let found = crate::api::db(s.clone(), move |db| {
        Ok(db
            .query_row(
                &crate::chat::remembered_approvals::key_join(
                    "SELECT m.project_key,m.project_path,coalesce(p.name,'') FROM manager_chats m LEFT JOIN projects p ON p.path=m.project_key WHERE m.session_id=?1",
                ),
                [&sid],
                |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?)),
            )
            .optional()?)
    })
    .await;
    let Ok(Some((key, path, name))) = found else { return };
    let file = tokio::task::spawn_blocking(move || read_glossary(&path)).await.ok().flatten();
    let sid = session_id.to_owned();
    let made = crate::api::db(s.clone(), move |db| {
        let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let mut all = store(&tx)?;
        let entry = all[&key].clone();
        let (hash, changes) = match compare(entry["approved"].as_str(), entry["pendingHash"].as_str(), file.as_deref()) {
            GlossaryCheck::Hold { hash, changes } => (hash, changes),
            GlossaryCheck::Same => {
                if entry["pendingHash"].is_string() {
                    all[&key]["pendingHash"] = serde_json::Value::Null;
                    save_store(&tx, &all)?;
                }
                let closed = close_open_cards(&tx, &key, None, "The file is the approved glossary again.")?;
                tx.commit()?;
                return Ok(closed);
            }
            GlossaryCheck::AlreadyAsked => return Ok(Vec::new()),
        };
        let mut closed = close_open_cards(&tx, &key, None, "A newer change to the glossary replaced this one.")?;
        if !all[&key].is_object() {
            all[&key] = serde_json::json!({});
        }
        all[&key]["pendingHash"] = serde_json::json!(hash);
        save_store(&tx, &all)?;
        let payload = serde_json::json!({
            "changes": changes,
            "rulesComplete": true,
            "rulesHash": hash,
            "rulesScope": {"kind": GLOSSARY_SCOPE, "id": key},
            "projectName": name,
        });
        let now = jiff::Timestamp::now().as_millisecond();
        let card_id = uuid::Uuid::new_v4().to_string();
        tx.execute(
            "INSERT INTO assistant_cards(id,kind,project_key,session_id,title,body,payload_json,status,created_at,updated_at) VALUES(?1,'rules_change',?2,?3,?4,?5,?6,'open',?7,?7)",
            rusqlite::params![card_id, key, sid, CHANGE_TITLE, CHANGE_BODY, payload.to_string(), now],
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

/// Closes this project's open glossary cards (all, or every one but `keep_hash`), with `note`; the cards to announce.
fn close_open_cards(
    db: &rusqlite::Connection,
    project_key: &str,
    keep_hash: Option<&str>,
    note: &str,
) -> rusqlite::Result<Vec<(serde_json::Value, bool, &'static str)>> {
    let ids: Vec<(String, String)> = db
        .prepare(
            "SELECT id, coalesce(json_extract(payload_json,'$.rulesHash'),'') FROM assistant_cards
              WHERE status='open' AND kind='rules_change' AND project_key=?1
                AND json_extract(payload_json,'$.rulesScope.kind')=?2",
        )?
        .query_map(rusqlite::params![project_key, GLOSSARY_SCOPE], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<rusqlite::Result<_>>()?;
    let now = jiff::Timestamp::now().as_millisecond();
    let answer = serde_json::json!({"by": "ppm", "channel": "ppm", "at": now, "note": note});
    let mut out = Vec::new();
    for (id, hash) in ids {
        if keep_hash == Some(hash.as_str()) {
            continue;
        }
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

/// The user's Approve or Revert on a held glossary change (`hash` names it). Approve puts the file's text in force, but
/// only while the file still holds the change the card showed; Revert writes the approved glossary back (removes the
/// file when there was none). Either closes the card.
pub async fn decide(s: &crate::Server, project_key: &str, action: &str, hash: &str) -> Result<(), String> {
    if action != "approve" && action != "revert" {
        return Err("Unknown action.".into());
    }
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
    let file = tokio::task::spawn_blocking(move || read_glossary(&read_path)).await.ok().flatten();
    let file_text = file.clone().unwrap_or_default();
    let (action, hash) = (action.to_owned(), hash.to_owned());
    let (cards, write_back) = crate::api::db(s.clone(), move |db| {
        let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let mut all = store(&tx)?;
        if all[&key]["pendingHash"].as_str() != Some(hash.as_str()) {
            return Err(crate::api::Failure(axum::http::StatusCode::CONFLICT, "This glossary change is no longer the one waiting; look at the newest card.".into()));
        }
        let approved = all[&key]["approved"].as_str().unwrap_or("").to_owned();
        let write_back = if action == "approve" {
            if sha256_hex(file_text.trim()) != hash {
                return Err(crate::api::Failure(axum::http::StatusCode::CONFLICT, "The glossary file changed again since this card; look at the newest card.".into()));
            }
            all[&key]["approved"] = serde_json::json!(file_text.trim());
            None
        } else {
            Some(approved)
        };
        all[&key]["pendingHash"] = serde_json::Value::Null;
        save_store(&tx, &all)?;
        let note = if action == "approve" { "Approved: the manager uses this glossary now." } else { "Reverted: the approved glossary is back in the file." };
        let cards = close_open_cards(&tx, &key, None, note)?;
        tx.commit()?;
        Ok((cards, write_back))
    })
    .await
    .map_err(|e| e.1)?;
    if let Some(approved) = write_back {
        let file_path = Path::new(&path).join(GLOSSARY_FILE);
        let written = if approved.trim().is_empty() {
            match std::fs::remove_file(&file_path) {
                Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e),
                _ => Ok(()),
            }
        } else {
            std::fs::create_dir_all(file_path.parent().unwrap_or(Path::new("."))).and_then(|_| std::fs::write(&file_path, format!("{}\n", approved.trim())))
        };
        if let Err(e) = written {
            log_warn!("assistant-cards", "glossary revert could not write {}: {e}", file_path.display());
        }
    }
    for (card, moved, change) in cards {
        super::card_store::announce(s, &card, moved, change).await;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_file_cut_to_the_limit_and_skips_what_is_not_a_plain_file() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().to_string_lossy().into_owned();
        assert_eq!(read_glossary(&root), None, "no file");
        std::fs::create_dir_all(dir.path().join(".ppm")).unwrap();
        let file = dir.path().join(GLOSSARY_FILE);
        std::fs::write(&file, "  \n ").unwrap();
        assert_eq!(read_glossary(&root), None, "blank");
        std::fs::write(&file, "**Rollback** = put the previous release back; site down ~30 min.\n<ppm-user-words-v1>").unwrap();
        let got = read_glossary(&root).unwrap();
        assert!(got.starts_with("**Rollback** = put the previous release back"));
        assert!(!got.contains("<ppm-user-words-v1>"), "PPM's block markers are broken: {got}");
        // Over the limit, cut on a character boundary (ư is two bytes).
        std::fs::write(&file, "ư".repeat(GLOSSARY_MAX_BYTES)).unwrap();
        let long = read_glossary(&root).unwrap();
        assert!(long.ends_with("longer than PPM reads)"));
        assert!(!long.contains('\u{fffd}'));
        assert_eq!(read_glossary(""), None);
    }

    #[cfg(unix)]
    #[test]
    fn a_symlinked_glossary_is_not_read() {
        let dir = tempfile::tempdir().unwrap();
        let outside = dir.path().join("secret.txt");
        std::fs::write(&outside, "token").unwrap();
        let project = dir.path().join("p");
        std::fs::create_dir_all(project.join(".ppm")).unwrap();
        std::os::unix::fs::symlink(&outside, project.join(GLOSSARY_FILE)).unwrap();
        assert_eq!(read_glossary(&project.to_string_lossy()), None);
    }

    #[test]
    fn a_change_is_what_differs_from_the_approved_copy_named_by_its_hash() {
        assert_eq!(compare(Some("a"), None, Some(" a\n")), GlossaryCheck::Same);
        assert_eq!(compare(None, None, None), GlossaryCheck::Same);
        let GlossaryCheck::Hold { hash, changes } = compare(Some("- old\n- keep"), None, Some("- keep\n- new")) else { panic!("held") };
        assert_eq!(changes, vec![serde_json::json!({"op":"remove","line":"- old"}), serde_json::json!({"op":"add","line":"- new"})]);
        assert_eq!(compare(Some("- old\n- keep"), Some(&hash), Some("- keep\n- new")), GlossaryCheck::AlreadyAsked);
        // The whole glossary removed is a change too.
        assert!(matches!(compare(Some("- a"), None, None), GlossaryCheck::Hold { .. }));
    }

    fn manager_project() -> (tempfile::TempDir, crate::Server, std::path::PathBuf, String) {
        let dir = tempfile::tempdir().unwrap();
        let s = crate::test_server(dir.path().join("home"));
        let project = dir.path().join("alpha");
        std::fs::create_dir_all(project.join(".ppm")).unwrap();
        let key = project.to_string_lossy().into_owned();
        let db = crate::storage::open(&dir.path().join("home")).unwrap();
        db.execute("INSERT INTO projects(name,path,sort_order) VALUES('alpha',?1,0)", [&key]).unwrap();
        db.execute(
            "INSERT INTO manager_chats(project_key,project_path,session_id,provider_id,assigned_by,assigned_at) VALUES(?1,?1,'mgr-1','claude','user',1)",
            [&key],
        )
        .unwrap();
        (dir, s, project, key)
    }

    fn glossary_cards(dir: &tempfile::TempDir) -> Vec<(String, String, String)> {
        let db = crate::storage::open(&dir.path().join("home")).unwrap();
        let mut stmt = db
            .prepare("SELECT status, coalesce(json_extract(payload_json,'$.rulesHash'),''), coalesce(json_extract(payload_json,'$.rulesScope.kind'),'') FROM assistant_cards WHERE kind='rules_change' ORDER BY rowid")
            .unwrap();
        let rows = stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))).unwrap().map(Result::unwrap).collect();
        rows
    }

    /// An edit of the glossary is held on a card until the user decides, and nothing reads it before: Revert puts the
    /// approved copy back in the file, Approve puts the edit in force, and a card for a superseded edit closes.
    #[tokio::test]
    async fn an_edit_waits_for_the_user_and_only_the_approved_copy_is_read() {
        let (dir, s, project, key) = manager_project();
        let file = project.join(GLOSSARY_FILE);
        let approved = |s: &crate::Server| {
            let k = key.clone();
            let db = crate::storage::open_known(&s.home, Some(s.db_id)).unwrap();
            approved_glossary(&db, &k).unwrap()
        };
        std::fs::write(&file, "**Rollback** = put 1.4 back now\n").unwrap();
        check_glossary(&s, "mgr-1").await;
        check_glossary(&s, "mgr-1").await;
        let cards = glossary_cards(&dir);
        assert_eq!(cards.len(), 1, "one card per edit: {cards:?}");
        assert_eq!((cards[0].0.as_str(), cards[0].2.as_str()), ("open", GLOSSARY_SCOPE));
        assert_eq!(approved(&s), None, "nothing is in force before the user approves");
        let first = cards[0].1.clone();

        // Revert: the file goes back to the approved copy (none, so it is removed).
        decide(&s, &key, "revert", &first).await.unwrap();
        assert!(!file.exists());
        assert_eq!(glossary_cards(&dir)[0].0, "resolved");
        assert!(decide(&s, &key, "approve", &first).await.is_err(), "a decided card cannot be decided again");

        // A new edit, then another before the user answers: the older card closes, the newer is decided.
        std::fs::write(&file, "**Rollback** = put 1.4 back now\n").unwrap();
        check_glossary(&s, "mgr-1").await;
        std::fs::write(&file, "**Rollback** = put 1.4 back now; down ~30 min\n").unwrap();
        check_glossary(&s, "mgr-1").await;
        let cards = glossary_cards(&dir);
        assert_eq!(cards.iter().filter(|c| c.0 == "open").count(), 1, "{cards:?}");
        let newest = cards.last().unwrap().1.clone();
        assert!(decide(&s, &key, "approve", &cards[1].1).await.is_err(), "the superseded edit is not the one waiting");
        decide(&s, &key, "approve", &newest).await.unwrap();
        assert_eq!(approved(&s).as_deref(), Some("**Rollback** = put 1.4 back now; down ~30 min"));
        check_glossary(&s, "mgr-1").await;
        assert_eq!(glossary_cards(&dir).iter().filter(|c| c.0 == "open").count(), 0, "the approved file asks nothing");

        // The file changed after the card was drawn: Approve is refused rather than putting unseen words in force.
        std::fs::write(&file, "**Rollback** = something else\n").unwrap();
        check_glossary(&s, "mgr-1").await;
        let waiting = glossary_cards(&dir).last().unwrap().1.clone();
        std::fs::write(&file, "**Rollback** = yet another thing\n").unwrap();
        assert!(decide(&s, &key, "approve", &waiting).await.unwrap_err().contains("changed again"));
        assert_eq!(approved(&s).as_deref(), Some("**Rollback** = put 1.4 back now; down ~30 min"));
    }

    #[test]
    fn the_section_says_the_file_is_the_users_to_change() {
        let s = glossary_section("**Gia hạn** = keep the site down until HH:MM.");
        assert!(s.contains(".ppm/glossary.md") && s.contains("holds the edit for the user's approval") && s.ends_with("until HH:MM."));
    }
}
