//! The `lesson` card (ppm/154 phase B): what the reviewer proposed, shown to the person in PPM, in the Learning
//! window and, through the card relay, on Telegram. A blocked lesson gets a card too, saying why, with only Dismiss.

use super::items;
use crate::assistant::card_store;
use crate::{api, Server};
use rusqlite::Connection;
use serde_json::{json, Value};

/// Where a lesson may be kept for this chat: memory always; this agent's own rules when the chat is an agent of the
/// org chart (only an agent has a `self` layer); the project's rules when the chart is on.
pub(crate) fn targets_for(db: &Connection, session: &str) -> Vec<&'static str> {
    let mut out = vec!["memory"];
    let org = crate::org::is_enabled(db).unwrap_or(false);
    let member = db.query_row("SELECT EXISTS(SELECT 1 FROM org_members WHERE session_id=?1)", [session], |r| r.get::<_, bool>(0)).unwrap_or(false);
    if org && member {
        out.push("agent_rules");
    }
    if org {
        out.push("project_rules");
    }
    out
}

/// The places one lesson may be kept: what its chat can keep, and (phase D) the skill it was learned for. A patch to a
/// skill's own text goes there only; a fix of a lesson in force goes where that lesson is.
pub(crate) fn item_targets(db: &Connection, item: &Value) -> Vec<&'static str> {
    let mut targets = targets_for(db, item["sourceSession"].as_str().unwrap_or(""));
    if item["skillPath"].is_string() {
        if item["patchOld"].is_string() {
            return vec!["skill"];
        }
        targets.insert(0, "skill");
    }
    if item["replaces"].is_string() {
        let target = item["target"].as_str().unwrap_or("memory");
        targets.retain(|t| *t == target);
    }
    targets
}

/// The card's text: the lesson as the person reads it, the same in PPM and on Telegram.
pub(crate) fn body(item: &Value) -> String {
    let mut lines = vec![
        format!("When: {}", item["cue"].as_str().unwrap_or("")),
        format!("Lesson: {}", item["lesson"].as_str().unwrap_or("")),
    ];
    if let Some(old) = item["replacesLesson"].as_str() {
        lines.push(format!("Replaces: {old}"));
    }
    if let Some(skill) = item["skill"].as_str() {
        lines.push(format!("Skill: {skill}"));
    }
    if let Some(old) = item["patchOld"].as_str() {
        lines.push(format!("In the skill, replaces: {old}"));
    }
    lines.extend([
        format!("Evidence: {}", item["evidence"].as_str().unwrap_or("")),
        format!("Confidence: {}", item["confidence"].as_str().unwrap_or("")),
    ]);
    if item["status"] == "blocked" {
        let reasons: Vec<&str> = item["lint"].as_array().into_iter().flatten().filter_map(|h| h["reason"].as_str()).collect();
        lines.push(format!("Blocked: {}", reasons.join("; ")));
    }
    lines.join("\n")
}

/// Stores the card for a new item and tells every screen and the card relay. A failure is logged: the item stays in
/// the Learning window either way.
pub(crate) async fn raise(s: &Server, item: &Value) {
    let item = item.clone();
    let id = item["id"].as_str().unwrap_or("").to_owned();
    let project = item["project"].as_str().unwrap_or("").to_owned();
    let stored = api::db(s.clone(), move |db| {
        if !matches!(item["status"].as_str(), Some("proposed" | "blocked")) || item["cardId"].is_string() {
            return Ok(None);
        }
        let (project, session) = (item["project"].as_str().unwrap_or(""), item["sourceSession"].as_str().unwrap_or(""));
        let project_key = api::project_path(db, project).ok();
        let targets = item_targets(db, &item);
        let mut target = item["target"].as_str().unwrap_or("memory");
        if !targets.contains(&target) {
            target = targets.first().copied().unwrap_or("memory");
        }
        let blocked = item["status"] == "blocked";
        let payload = json!({
            "learnItem": item["id"],
            "projectName": project,
            "learn": {
                "cue": item["cue"], "lesson": item["lesson"], "evidence": item["evidence"],
                "confidence": item["confidence"], "target": target, "targets": targets,
                "status": item["status"], "lint": item["lint"],
                "replaces": item["replaces"], "replacesLesson": item["replacesLesson"],
                "skill": item["skill"], "patchOld": item["patchOld"],
            },
        });
        let title = if blocked { "PPM learned something — blocked" } else { "PPM learned something" };
        let card = card_store::insert(
            db,
            &card_store::NewCardRow {
                kind: "lesson",
                project_key: project_key.as_deref(),
                session_id: Some(session),
                title,
                body: &body(&item),
                payload: &payload,
                wake: "none",
                at: jiff::Timestamp::now().as_millisecond(),
            },
        )?;
        items::set_card(db, item["id"].as_str().unwrap_or(""), &card)?;
        Ok(card_store::read(db, &card)?)
    })
    .await;
    match stored {
        Ok(Some(card)) => {
            let waiting = card_store::is_waiting(&card);
            card_store::announce(s, &card, waiting, "created").await;
            super::announce(s, &project);
        }
        Ok(None) => {}
        Err(e) => log_warn!("learn", "item={id} lesson card not stored: {}", e.1),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_blocked_lesson_says_why() {
        let item = json!({"cue": "c", "lesson": "l", "evidence": "e", "confidence": "high", "status": "blocked",
            "lint": [{"code": "override", "reason": "it would loosen approvals"}, {"code": "secret", "reason": "a key"}]});
        assert_eq!(body(&item), "When: c\nLesson: l\nEvidence: e\nConfidence: high\nBlocked: it would loosen approvals; a key");
    }

    #[tokio::test]
    async fn a_new_item_gets_one_lesson_card_offering_only_what_this_chat_can_keep() {
        let tmp = tempfile::tempdir().unwrap();
        let s = crate::test_server(tmp.path());
        let db = crate::storage::open(tmp.path()).unwrap();
        let lesson = super::super::reflect::Lesson {
            cue: "c".into(), lesson: "l".into(), evidence: "e".into(), confidence: "high".into(), target: super::super::reflect::Target::AgentRules,
        };
        let id = items::insert(&db, &items::NewItem {
            project: "alpha", scope_kind: "agent", scope_id: "chat-1", lesson: &lesson, status: "proposed", lint: &[],
            source_session: "chat-1", source_turns: &[], cost_usd: None, now: 1,
        }).unwrap();
        let item = items::get(&db, &id).unwrap().unwrap();
        raise(&s, &item).await;
        let item = items::get(&db, &id).unwrap().unwrap();
        let card = card_store::read(&db, item["cardId"].as_str().unwrap()).unwrap().unwrap();
        assert_eq!(card["kind"], "lesson");
        assert_eq!(card["payload"]["learnItem"], id.as_str());
        assert_eq!(card["payload"]["learn"]["target"], "memory", "no org chart: this chat has no rules of its own");
        assert_eq!(card["payload"]["learn"]["targets"], json!(["memory"]));
        raise(&s, &item).await; // already has its card
        let n: i64 = db.query_row("SELECT count(*) FROM assistant_cards WHERE kind='lesson'", [], |r| r.get(0)).unwrap();
        assert_eq!(n, 1);
    }
}
