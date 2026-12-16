//! Version 9 repair: only recent, provably text-only decision answers with a live manager.
//! Called after backup_before_migrations. No approval/choice history is rewritten.
use rusqlite::{params, Connection};
use serde_json::Value;

pub fn repair_text_answers(db: &Connection, now: i64) -> rusqlite::Result<usize> {
    let tx = rusqlite::Transaction::new_unchecked(db, rusqlite::TransactionBehavior::Immediate)?;
    let candidates: Vec<(String, String, String, String)> = tx.prepare(
        "SELECT c.id,c.answer_json,c.project_key,s.project FROM assistant_cards c
         JOIN manager_chats m ON m.project_key=c.project_key AND m.session_id=c.session_id
         JOIN chat_sessions s ON s.id=m.session_id
         WHERE s.project IS NOT NULL AND c.status='answered' AND c.kind IN ('needs_decision','urgent')
         AND c.created_at BETWEEN ?1 AND ?2
         AND EXISTS(SELECT 1 FROM assistant_card_replies r WHERE r.card_id=c.id AND r.state!='closed')",
    )?.query_map(params![now-super::card_actions::STALE_REPLY_MS,now], |r| Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?)))?
        .collect::<rusqlite::Result<_>>()?;
    let mut repaired = 0;
    for (id, raw, project_key, session_project) in candidates {
        if super::card_live::project_for_key(&tx, &project_key)?
            .is_none_or(|(name, _)| name != session_project)
        {
            continue;
        }
        let Ok(answer) = serde_json::from_str::<Value>(&raw) else {
            continue;
        };
        let Some(fields) = answer.as_object() else {
            continue;
        };
        // Unknown answer fields are deliberately excluded: absence of known booleans alone is
        // insufficient evidence that an old/imported answer was merely a question.
        if answer["by"] != "user"
            || !matches!(
                answer["note"].as_str(),
                Some("You replied in PPM" | "You replied on Telegram")
            )
            || !fields.keys().all(|k| {
                matches!(
                    k.as_str(),
                    "by" | "channel"
                        | "at"
                        | "note"
                        | "delivery"
                        | "clientMessageId"
                        | "deliveredTo"
                        | "followUps"
                        | "followUp"
                )
            })
        {
            continue;
        }
        // Retain the user's words/result history; remove only the synthetic decision marker.
        let mut history = serde_json::Map::new();
        for key in ["followUps", "followUp"] {
            if let Some(value) = answer.get(key) {
                history.insert(key.into(), value.clone());
            }
        }
        repaired += tx.execute("UPDATE assistant_cards SET status='open',answer_json=?2,updated_at=?3 WHERE id=?1 AND status='answered' AND answer_json=?4",
            params![id, Value::Object(history).to_string(), now, raw])?;
    }
    tx.commit()?;
    Ok(repaired)
}

#[cfg(test)]
#[path = "card_reply_migration_tests.rs"]
mod tests;
