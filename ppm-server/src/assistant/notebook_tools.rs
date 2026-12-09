//! The Assistant's notebook tools (`notebook_add`, `notebook_edit`, `notebook_delete`) on
//! `/api/assistant-mcp`, matching TS `src/services/assistant-mcp/assistant-notebook-tools.ts` and
//! `src/services/assistant-notes/assistant-notes.service.ts`.
//!
//! Writer restrictions:
//! - The Assistant can add lines (capped at `NOTEBOOK_CAP_CHARS - NOTEBOOK_USER_RESERVE_CHARS = 3000`
//!   UTF-16 code units so 1000 chars stay reserved for the user's own lines) and edit/delete its own.
//! - Lines written by the user (`source = 'user'`) are locked: `notebook_edit` and `notebook_delete`
//!   refuse them with `NOTE_LOCKED`.
//! - Writes during an unattended turn (`TurnOrigin::Watch`) or a turn that read outside text
//!   (`assistant_provenance.is_untrusted`) are stored with `unverified = true`, and an Assistant edit
//!   never clears `unverified` (only the user verifies).
//! - Any text containing a held locked-tier vault secret (`vault.scrubber.find`) is refused before write.
use super::full_mode::TurnOrigin;
use crate::{api, Server};
use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};
use serde_json::{json, Value};

pub(crate) const NOTEBOOK_CAP_CHARS: usize = 4000;
pub(crate) const NOTE_MAX_CHARS: usize = 300;
pub(crate) const NOTEBOOK_USER_RESERVE_CHARS: usize = 1000;
pub(crate) const NOTE_LOCKED: &str = "The user wrote this line; propose the change to them instead.";
const UNVERIFIED_NOTE: &str = "Stored as unverified: written in a turn the user did not start, or one that read text the user did not write. The user sees it labelled so.";

pub(crate) const TOOLS: &[&str] = &["notebook_add", "notebook_edit", "notebook_delete"];

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct NoteRow {
    pub id: i64,
    pub text: String,
    pub source: String,
    pub unverified: bool,
}

fn normalize_note_text(raw: &str) -> String {
    raw.split(|c: char| {
        matches!(
            c,
            '\u{0009}'..='\u{000D}'
                | '\u{0020}'
                | '\u{00A0}'
                | '\u{1680}'
                | '\u{2000}'..='\u{200A}'
                | '\u{2028}'
                | '\u{2029}'
                | '\u{202F}'
                | '\u{205F}'
                | '\u{3000}'
                | '\u{FEFF}'
        )
    })
    .filter(|s| !s.is_empty())
    .collect::<Vec<_>>()
    .join(" ")
}

fn js_len(s: &str) -> usize {
    s.encode_utf16().count()
}

fn used_note_chars(db: &Connection, exclude_id: i64) -> Result<usize, String> {
    let mut stmt = db
        .prepare("SELECT text FROM assistant_notes WHERE id != ?1")
        .map_err(|e| e.to_string())?;
    let mut used = 0usize;
    let rows = stmt
        .query_map([exclude_id], |r| r.get::<_, String>(0))
        .map_err(|e| e.to_string())?;
    for row in rows {
        used += js_len(&row.map_err(|e| e.to_string())?);
    }
    Ok(used)
}

fn check_assistant_text(db: &Connection, text: &str, exclude_id: i64) -> Result<(), String> {
    let len = js_len(text);
    if len == 0 {
        return Err("A note needs some text.".into());
    }
    if len > NOTE_MAX_CHARS {
        return Err(format!(
            "A note is at most {NOTE_MAX_CHARS} characters; this one has {len}. Shorten it."
        ));
    }
    let used = used_note_chars(db, exclude_id)?;
    let cap = NOTEBOOK_CAP_CHARS - NOTEBOOK_USER_RESERVE_CHARS;
    if used + len > cap {
        return Err(format!(
            "The notebook holds at most {cap} characters of these lines (the rest is kept for the user's own lines); {used} are used by other lines and this line has {len}. Delete or shorten old lines first."
        ));
    }
    Ok(())
}

fn get_note(db: &Connection, id: i64) -> Result<Option<NoteRow>, String> {
    db.query_row(
        "SELECT id, text, source, unverified FROM assistant_notes WHERE id = ?1",
        [id],
        |r| {
            Ok(NoteRow {
                id: r.get(0)?,
                text: r.get(1)?,
                source: r.get(2)?,
                unverified: r.get::<_, i64>(3)? != 0,
            })
        },
    )
    .optional()
    .map_err(|e| e.to_string())
}

pub(crate) fn add_in_db(
    db: &mut Connection,
    raw: &str,
    unattended: bool,
    now_ms: i64,
) -> Result<NoteRow, String> {
    let text = normalize_note_text(raw);
    let tx = db
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|e| e.to_string())?;
    check_assistant_text(&tx, &text, -1)?;
    tx.execute(
        "INSERT INTO assistant_notes(text, source, unverified, created_at, updated_at) VALUES(?1, 'assistant', ?2, ?3, ?3)",
        params![text, i64::from(unattended), now_ms],
    )
    .map_err(|e| e.to_string())?;
    let id = tx.last_insert_rowid();
    let note = get_note(&tx, id)?.ok_or_else(|| format!("No note #{id}."))?;
    tx.commit().map_err(|e| e.to_string())?;
    Ok(note)
}

pub(crate) fn edit_in_db(
    db: &mut Connection,
    id: i64,
    raw: &str,
    unattended: bool,
    now_ms: i64,
) -> Result<NoteRow, String> {
    let text = normalize_note_text(raw);
    let tx = db
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|e| e.to_string())?;
    let note = get_note(&tx, id)?.ok_or_else(|| format!("No note #{id}."))?;
    if note.source == "user" {
        return Err(NOTE_LOCKED.into());
    }
    check_assistant_text(&tx, &text, id)?;
    let unverified = note.unverified || unattended;
    tx.execute(
        "UPDATE assistant_notes SET text = ?1, source = 'assistant', unverified = ?2, updated_at = ?3 WHERE id = ?4",
        params![text, i64::from(unverified), now_ms, id],
    )
    .map_err(|e| e.to_string())?;
    let updated = get_note(&tx, id)?.ok_or_else(|| format!("No note #{id}."))?;
    tx.commit().map_err(|e| e.to_string())?;
    Ok(updated)
}

pub(crate) fn delete_in_db(db: &mut Connection, id: i64) -> Result<NoteRow, String> {
    let tx = db
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|e| e.to_string())?;
    let note = get_note(&tx, id)?.ok_or_else(|| format!("No note #{id}."))?;
    if note.source == "user" {
        return Err(NOTE_LOCKED.into());
    }
    tx.execute("DELETE FROM assistant_notes WHERE id = ?1", [id])
        .map_err(|e| e.to_string())?;
    tx.commit().map_err(|e| e.to_string())?;
    Ok(note)
}

fn id_arg(value: Option<&Value>) -> Option<i64> {
    let v = value?;
    if let Some(n) = v.as_i64() {
        return (1..=9_007_199_254_740_991).contains(&n).then_some(n);
    }
    if let Some(f) = v.as_f64() {
        if f.is_finite() && f.fract() == 0.0 && (1.0..=9_007_199_254_740_991.0).contains(&f) {
            return Some(f as i64);
        }
    }
    None
}

fn is_unattended_or_untrusted(s: &Server, caller: &str) -> bool {
    let canon = s.chats.assistant_canonical(caller);
    s.chats.turn_origin(super::sessions::PROJECT, caller).is_some_and(TurnOrigin::is_unattended)
        || s.chats.turn_origin(super::sessions::PROJECT, &canon).is_some_and(TurnOrigin::is_unattended)
        || s.assistant_provenance.is_untrusted(&canon)
}

fn vault_refusal(s: &Server, text: &str) -> Option<String> {
    s.vault.scrubber.find(text, None).map(|name| {
        format!(
            "This text contains the vault item \"{name}\". Vault values never go into the notebook; write that the user keeps it in the vault instead."
        )
    })
}

fn answer(note: NoteRow, verb: &str) -> Value {
    let mut out = json!({
        verb: true,
        "id": note.id,
        "source": note.source,
        "unverified": note.unverified,
    });
    if note.unverified {
        out["note"] = json!(UNVERIFIED_NOTE);
    }
    out
}

pub(crate) async fn call(s: &Server, caller: &str, name: &str, args: &Value) -> Result<Value, String> {
    let unattended = is_unattended_or_untrusted(s, caller);
    let now = jiff::Timestamp::now().as_millisecond();
    match name {
        "notebook_add" => {
            let Some(text) = args.get("text").and_then(Value::as_str) else {
                return Err("`text` is required: one short line.".into());
            };
            if let Some(refused) = vault_refusal(s, text) {
                return Err(refused);
            }
            let raw = text.to_owned();
            let note = api::db(s.clone(), move |db| {
                add_in_db(db, &raw, unattended, now).map_err(api::bad)
            })
            .await
            .map_err(|e| e.1)?;
            let _ = s.events.send(json!({"type": "assistant:notes_changed"}).to_string());
            Ok(answer(note, "added"))
        }
        "notebook_edit" => {
            let Some(id) = id_arg(args.get("id")) else {
                return Err("`id` is required: the number after # in your notebook.".into());
            };
            let Some(text) = args.get("text").and_then(Value::as_str) else {
                return Err("`text` is required: the line's new text.".into());
            };
            if let Some(refused) = vault_refusal(s, text) {
                return Err(refused);
            }
            let raw = text.to_owned();
            let note = api::db(s.clone(), move |db| {
                edit_in_db(db, id, &raw, unattended, now).map_err(api::bad)
            })
            .await
            .map_err(|e| e.1)?;
            let _ = s.events.send(json!({"type": "assistant:notes_changed"}).to_string());
            Ok(answer(note, "edited"))
        }
        "notebook_delete" => {
            let Some(id) = id_arg(args.get("id")) else {
                return Err("`id` is required: the number after # in your notebook.".into());
            };
            api::db(s.clone(), move |db| delete_in_db(db, id).map_err(api::bad))
                .await
                .map_err(|e| e.1)?;
            let _ = s.events.send(json!({"type": "assistant:notes_changed"}).to_string());
            Ok(json!({ "deleted": true, "id": id }))
        }
        _ => Err(format!("Unknown tool: {name}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mem_db() -> Connection {
        let db = Connection::open_in_memory().unwrap();
        db.execute_batch(include_str!("schema.sql")).unwrap();
        db
    }

    #[test]
    fn user_lines_are_locked_for_assistant_edit_and_delete() {
        let mut db = mem_db();
        db.execute(
            "INSERT INTO assistant_notes(text, source, unverified, created_at, updated_at) VALUES('User rule', 'user', 0, 1, 1)",
            [],
        )
        .unwrap();
        let uid = db.last_insert_rowid();
        assert_eq!(edit_in_db(&mut db, uid, "Changed", false, 2).unwrap_err(), NOTE_LOCKED);
        assert_eq!(delete_in_db(&mut db, uid).unwrap_err(), NOTE_LOCKED);
    }

    #[test]
    fn unattended_writes_are_marked_unverified_and_assistant_edit_never_clears_it() {
        let mut db = mem_db();
        let clean = add_in_db(&mut db, "  clean\nline  ", false, 10).unwrap();
        assert_eq!(clean.text, "clean line");
        assert_eq!(clean.source, "assistant");
        assert!(!clean.unverified);

        let untrusted = add_in_db(&mut db, "from news", true, 20).unwrap();
        assert!(untrusted.unverified);

        // Editing an unverified line in a clean turn MUST keep unverified=true.
        let edited = edit_in_db(&mut db, untrusted.id, "polished", false, 30).unwrap();
        assert!(edited.unverified);

        // Editing a clean line in an unattended turn flips it to unverified=true.
        let tainted = edit_in_db(&mut db, clean.id, "now tainted", true, 40).unwrap();
        assert!(tainted.unverified);

        // Assistant can delete its own line.
        delete_in_db(&mut db, clean.id).unwrap();
        assert!(edit_in_db(&mut db, clean.id, "gone", false, 50).unwrap_err().contains(&format!("No note #{}", clean.id)));
    }

    #[test]
    fn assistant_respects_user_reserve_and_300_char_line_cap() {
        let mut db = mem_db();
        assert!(add_in_db(&mut db, "   ", false, 1).unwrap_err().contains("needs some text"));
        assert!(add_in_db(&mut db, &"a".repeat(301), false, 1).unwrap_err().contains("at most 300"));
        for i in 0..10 {
            add_in_db(&mut db, &"b".repeat(300), false, 10 + i).unwrap();
        }
        // 3000 chars used -> Assistant cannot eat into the 1000-char user reserve.
        let err = add_in_db(&mut db, "x", false, 99).unwrap_err();
        assert!(err.contains("at most 3000 characters") && err.contains("kept for the user's own lines"), "{err}");
    }
}
