//! The live half of the "Cards the user answered" entry: reads the answers noted for an Assistant session since its last
//! started turn, writes the entry from the cards as stored now, and marks the turn as having read a manager's words when it quotes
//! any (its messages to manager chats then say so) (`card-answer-notes-entry.ts`).
use super::text::{card_answers_entry, NotesDeps};
use super::{peek_card_answer_notes, CardAnswerNote};
use crate::assistant::provenance::UntrustedReason;
use crate::assistant::telegram::{binding, card_relay};
use crate::{api, Server};
use rusqlite::{Connection, OptionalExtension};

/// The user's time zone from the Assistant's settings; `None` when it cannot be read.
pub(crate) fn assistant_zone(db: &Connection) -> Option<String> {
    assistant_zones(db).0
}

/// The user's time zone and the optional second zone the `Now:` line shows beside it (`timezone_secondary`).
pub(crate) fn assistant_zones(db: &Connection) -> (Option<String>, Option<String>) {
    let stored: Option<String> = db.query_row("SELECT value FROM settings WHERE key='assistant'", [], |r| r.get(0)).optional().ok().flatten();
    let Some(value) = stored.and_then(|s| serde_json::from_str::<serde_json::Value>(&s).ok()) else { return (None, None) };
    let zone = |key: &str| value[key].as_str().filter(|t| !t.is_empty()).map(str::to_owned);
    (zone("timezone"), zone("timezone_secondary"))
}

/// Whether what this Assistant session answers can reach the phone: the turn came from Telegram (or PPM started it), or a
/// Telegram chat is linked to the session; the bridge mirrors every turn of a linked session to Telegram, those typed in
/// PPM included. Unknown counts as yes. The one rule the answered-cards entry and `card_lookup` both keep a title-only
/// project's details out by.
pub(crate) fn answers_reach_phone(db: &Connection, session_id: &str, turn_from_phone: bool) -> bool {
    if turn_from_phone {
        return true;
    }
    match binding::chats_bound_to(db, session_id) {
        Ok(chats) => !chats.is_empty(),
        Err(_) => true,
    }
}

/// The entry for this session's turn and the notes it tells; `None` when the user answered nothing since its last turn.
/// Nothing is taken here: the notes stay queued until the turn that carries them has started
/// (`super::acknowledge_card_answer_notes`, from the chat's `turn_started`), so a turn that fails before the model reads
/// its prompt loses no answer and the next turn tells them again.
/// `turn_from_phone`: the turn came from Telegram, or PPM started it.
pub(crate) async fn card_answers_entry_for_turn(s: &Server, session_id: &str, turn_from_phone: bool) -> Option<(String, Vec<CardAnswerNote>)> {
    let noted = peek_card_answer_notes(session_id);
    if noted.is_empty() {
        return None;
    }
    let scrubber = s.vault.scrubber.clone();
    let sid = session_id.to_owned();
    let delivered = noted.clone();
    let built = api::db(s.clone(), move |db| {
        let on_phone = answers_reach_phone(db, &sid, turn_from_phone);
        let zone = assistant_zone(db);
        let card = |id: &str| crate::assistant::card_store::read(db, id).ok().flatten();
        let detail = |c: &serde_json::Value| card_relay::detail_in(db, c);
        let scrub = |t: &str| scrubber.scrub(t, Some(&sid));
        Ok(card_answers_entry(&noted, &NotesDeps { card: &card, detail: &detail, zone: zone.as_deref(), on_phone, scrub: &scrub }))
    })
    .await;
    match built {
        Ok(Some((text, quotes_managers))) => {
            if quotes_managers {
                s.assistant_provenance.mark_untrusted(session_id, UntrustedReason::Cards);
            }
            Some((text, delivered))
        }
        Ok(None) => None,
        Err(e) => {
            log_warn!("assistant-cards", "could not write the answered cards for {session_id}: {}", e.1);
            None
        }
    }
}
