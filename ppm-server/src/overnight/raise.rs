//! Raising a project's Overnight settings past what a request alone may do (ppm/162, review H1 round 2): No limits, or
//! a dangerous category switched off. A request never makes that change itself, whoever sent it; it raises a card, and
//! the change is applied only once a person presses Allow on that card — in PPM or on Telegram, the same doors that
//! count as a person for remembered approvals. The settings the card would apply are on the card, with the settings
//! they replace: a press applies them only while those are still the project's settings, so an old card cannot undo a
//! later change.
//!
//! What this does not close: anything holding PPM's token can still call the card's choose route itself, and a process
//! that writes `ppm-rs.db` directly can change any setting. Both are older than Overnight and shared by every setting;
//! the design (§5.5) says so, and the sandbox estimate there is what would close them for a night's chats.

use super::settings::{Actor, Autonomy, Settings};
use super::store;
use crate::{api, Server};
use rusqlite::{params, Connection, OptionalExtension};
use serde_json::{json, Value};

pub(crate) const ALLOW: &str = "allow";
pub(crate) const KEEP: &str = "keep";

/// The settings without who last changed the level: two copies are the same settings when only that differs.
fn comparable(s: &Settings) -> Value {
    let mut v = serde_json::to_value(s).unwrap_or(Value::Null);
    if let Some(o) = v.as_object_mut() {
        o.remove("levelSet");
    }
    v
}

/// What the change does, one line per raise, for the card's body.
fn what(old: &Settings, new: &Settings) -> Vec<String> {
    let mut out = Vec::new();
    if new.autonomy == Autonomy::NoLimits && old.autonomy != Autonomy::NoLimits {
        out.push(format!(
            "- Level [{}] → [{}]: night chats may push, merge, deploy and do everything on the dangerous list without asking.",
            old.autonomy.badge(),
            new.autonomy.badge()
        ));
    }
    for c in new.dangerous.off.iter().filter(|c| !old.dangerous.off.contains(c)) {
        out.push(format!("- Night chats may do \"{}\" without asking.", c.label()));
    }
    out
}

/// Raises the card for `new`; answers its id. The settings stay as they are until a person allows it.
pub(crate) async fn ask(s: &Server, project: &str, old: &Settings, new: &Settings) -> Result<String, String> {
    let title = if new.autonomy == Autonomy::NoLimits && old.autonomy != Autonomy::NoLimits {
        format!("Overnight: allow No limits for {project}?")
    } else {
        format!("Overnight: let {project}'s night chats do more?")
    };
    let body = format!(
        "A change to {project}'s Overnight settings asks for more than a request may set on its own:\n\n{}\n\n\
         Nothing changes until you press Allow here. If you did not ask for this, press Keep: a chat may have sent it.",
        what(old, new).join("\n")
    );
    let payload = json!({
        "detected": true,
        "overnight": {"project": project},
        "options": [{"id": ALLOW, "label": "Allow"}, {"id": KEEP, "label": "Keep the current settings"}],
        "raise": {"project": project, "settings": new, "base": comparable(old)},
    });
    super::night::new_card(s, project, "needs_decision", title, body, payload).await
}

/// The open raise card of `project`, if any (the newest).
pub(crate) fn pending(db: &Connection, project: &str) -> rusqlite::Result<Option<String>> {
    db.query_row(
        "SELECT id FROM assistant_cards WHERE kind='needs_decision' AND status='open'
           AND json_extract(payload_json,'$.raise.project')=?1 ORDER BY created_at DESC LIMIT 1",
        [project],
        |r| r.get(0),
    )
    .optional()
}

/// Whether the stored answer is a person's press: made through a card's choose route in PPM or on Telegram, which
/// stamp `by: user` and their channel. Nothing else writes an answer on an Overnight card.
fn pressed_by_a_person(answer: &Value) -> bool {
    answer["by"] == "user" && matches!(answer["channel"].as_str(), Some("ppm" | "telegram"))
}

/// Applies every raise card a person has answered and PPM has not acted on yet; answers the projects whose settings
/// changed. Each card is acted on once: `answer.applied` records `yes`, `kept`, `stale` or `refused`.
pub(crate) fn apply_answered(db: &Connection, now: i64) -> rusqlite::Result<Vec<String>> {
    let rows: Vec<(String, String, String)> = {
        let mut st = db.prepare(
            "SELECT id,payload_json,answer_json FROM assistant_cards WHERE kind='needs_decision' AND status='answered'
               AND json_extract(payload_json,'$.raise') IS NOT NULL AND json_extract(answer_json,'$.applied') IS NULL
             ORDER BY updated_at",
        )?;
        let rows = st.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?;
        rows.collect::<rusqlite::Result<_>>()?
    };
    let mut changed = Vec::new();
    for (id, payload, answer) in rows {
        let payload: Value = serde_json::from_str(&payload).unwrap_or(Value::Null);
        let answer: Value = serde_json::from_str(&answer).unwrap_or(Value::Null);
        let raise = &payload["raise"];
        let project = raise["project"].as_str().unwrap_or("").to_owned();
        let outcome = if answer["choice"]["id"] != ALLOW {
            "kept"
        } else if !pressed_by_a_person(&answer) {
            "refused"
        } else {
            match serde_json::from_value::<Settings>(raise["settings"].clone()) {
                Ok(new) if !project.is_empty() && comparable(&store::load_settings(db, &project)?) == raise["base"] => {
                    let via = answer["channel"].as_str();
                    match store::save_settings(db, &project, new, Actor::Person, true, "user", via, now)? {
                        Ok(_) => {
                            changed.push(project.clone());
                            "yes"
                        }
                        Err(_) => "refused",
                    }
                }
                Ok(_) => "stale",
                Err(_) => "refused",
            }
        };
        db.execute(
            "UPDATE assistant_cards SET answer_json=json_set(answer_json,'$.applied',?2) WHERE id=?1",
            params![id, outcome],
        )?;
    }
    Ok(changed)
}

/// `apply_answered` from the server's side: tells every screen about each project whose settings changed.
pub(crate) async fn apply_now(s: &Server) {
    match api::db(s.clone(), |db| Ok(apply_answered(db, super::now_ms())?)).await {
        Ok(projects) => projects.iter().for_each(|p| super::announce(s, p)),
        Err(e) => log_warn!("overnight", "applying answered raise cards: {}", e.1),
    }
}
