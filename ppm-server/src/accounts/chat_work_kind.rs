//! What a chat's creator said its work is, kept so the Codex reserve can tell work only Codex can do from ordinary
//! work. A chat nobody declared anything for was opened by a person and is never held back by the reserve.
use super::codex_reserve::WorkClass;
use rusqlite::{Connection, OptionalExtension};

/// Kinds of work only Codex can do (or does clearly better): they may spend the reserve.
pub(crate) const RESERVED_KINDS: [&str; 3] = ["media", "script", "codex-only"];
/// Everything else the reserve does not cover.
pub(crate) const ORDINARY_KINDS: [&str; 4] = ["code", "test", "review", "ops"];
/// Who declared the kind.
pub(crate) const ORIGIN_AI: &str = "ai";
pub(crate) const ORIGIN_USER: &str = "user";

/// The canonical spelling of a kind a tool call named, or `None` for a word that is not one.
pub(crate) fn parse(kind: &str) -> Option<&'static str> {
    let kind = kind.trim().to_ascii_lowercase();
    RESERVED_KINDS.iter().chain(ORDINARY_KINDS.iter()).find(|k| **k == kind).copied()
}

/// A kind in words, for a card a person reads. A word that is not a kind is shown as it is.
pub(crate) fn label(kind: &str) -> &str {
    match kind {
        "media" => "Images, video or audio",
        "script" => "Script writing",
        "codex-only" => "Only Codex can do it",
        "code" => "Code",
        "test" => "Tests",
        "review" => "Review",
        "ops" => "Operations",
        other => other,
    }
}

pub(crate) fn is_reserved(kind: &str) -> bool {
    RESERVED_KINDS.contains(&kind)
}

/// The reserve's view of a declared kind: a person's own chat is never held back; an AI's `media`, `script` or
/// `codex-only` may spend the reserve; anything else is ordinary.
pub(crate) fn class_of(kind: &str, origin: &str) -> WorkClass {
    if origin == ORIGIN_USER {
        WorkClass::UserOwned
    } else if is_reserved(kind) {
        WorkClass::Reserved
    } else {
        WorkClass::Ordinary
    }
}

/// Keeps what the creator declared for a new chat. A second call for the same chat replaces the first.
pub(crate) fn record(db: &Connection, session: &str, kind: &str, origin: &str, reason: Option<&str>) -> rusqlite::Result<()> {
    db.execute(
        "INSERT OR REPLACE INTO chat_work_kinds(id,kind,origin,reason) VALUES(?1,?2,?3,?4)",
        rusqlite::params![session, kind, origin, reason],
    )?;
    Ok(())
}

/// A chat's declared kind and who declared it. A Codex chat is looked up by its thread id too, since it is renamed
/// to it during its first turn.
pub(crate) fn of_session(db: &Connection, session: &str) -> rusqlite::Result<Option<(String, String, Option<String>)>> {
    db.query_row(
        "SELECT kind,origin,reason FROM chat_work_kinds WHERE id=COALESCE((SELECT id FROM codex_sessions WHERE thread_id=?1),?1)",
        [session],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
    )
    .optional()
}

/// The class the reserve applies to this chat.
pub(crate) fn class_of_session(db: &Connection, session: &str) -> WorkClass {
    match of_session(db, session) {
        Ok(Some((kind, origin, _))) => class_of(&kind, &origin),
        _ => WorkClass::UserOwned,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch() -> Connection {
        let db = Connection::open_in_memory().unwrap();
        db.execute_batch(
            "CREATE TABLE chat_sessions(id TEXT PRIMARY KEY);
             CREATE TABLE codex_sessions(id TEXT PRIMARY KEY, thread_id TEXT UNIQUE);
             CREATE TABLE chat_work_kinds(id TEXT PRIMARY KEY REFERENCES chat_sessions(id) ON DELETE CASCADE,kind TEXT NOT NULL,origin TEXT NOT NULL,reason TEXT);",
        )
        .unwrap();
        db
    }

    #[test]
    fn kinds_are_parsed_by_name_and_everything_else_is_refused() {
        for k in ["media", "script", "codex-only", "code", "test", "review", "ops"] {
            assert_eq!(parse(k), Some(k));
            assert_ne!(label(k), k, "{k} is shown in words");
        }
        assert_eq!(parse(" Media "), Some("media"));
        assert_eq!(parse("research"), None);
        assert_eq!(parse(""), None);
    }

    #[test]
    fn only_media_script_and_codex_only_may_spend_the_reserve() {
        for k in RESERVED_KINDS {
            assert_eq!(class_of(k, ORIGIN_AI), WorkClass::Reserved, "{k}");
        }
        for k in ORDINARY_KINDS {
            assert_eq!(class_of(k, ORIGIN_AI), WorkClass::Ordinary, "{k}");
        }
        assert_eq!(class_of("code", ORIGIN_USER), WorkClass::UserOwned, "a person's own chat is never held back");
    }

    #[test]
    fn a_chat_is_found_by_its_id_or_its_codex_thread_id_and_no_row_is_a_persons_chat() {
        let db = scratch();
        db.execute_batch("INSERT INTO chat_sessions VALUES('s1'); INSERT INTO codex_sessions VALUES('s1','thread-1');").unwrap();
        assert_eq!(class_of_session(&db, "s1"), WorkClass::UserOwned, "no row");
        record(&db, "s1", "code", ORIGIN_AI, Some("why")).unwrap();
        assert_eq!(class_of_session(&db, "s1"), WorkClass::Ordinary);
        assert_eq!(class_of_session(&db, "thread-1"), WorkClass::Ordinary, "by thread id");
        assert_eq!(of_session(&db, "s1").unwrap().unwrap(), ("code".into(), "ai".into(), Some("why".into())));
        record(&db, "s1", "media", ORIGIN_AI, None).unwrap();
        assert_eq!(class_of_session(&db, "s1"), WorkClass::Reserved, "a second record replaces the first");
        assert_eq!(class_of_session(&db, "elsewhere"), WorkClass::UserOwned);
    }
}
