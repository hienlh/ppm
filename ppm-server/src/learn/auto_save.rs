//! The auto-save lane (ppm/154 phase D4), off until the person turns `auto_save` on in Settings → Learning. A lesson
//! the reviewer proposed on its own is saved without a card only when all of these hold; any other lesson goes to the
//! daily card as before.
//!
//! - It only adds: not a fix of a lesson in force, not a patch of a skill's text (edits, merges and removals always
//!   go through a card).
//! - Its lint was clean (a blocked lesson never gets here), and the reviewer's confidence is `high`.
//! - The run gave a clear signal: the person corrected it, or a spec check judged it.
//! - It goes to a project memory (which reaches every chat of the project), the agent's own `self` layer (written at
//!   once, read by that agent alone), or a skill's `references/ppm-lessons.md` when SKILL.md already points there (a
//!   file in the user's repository, usually tracked by git). Never the project's rules.
//! - Its place is not full (a full place needs a person to pick what goes).
//!
//! Every auto-save is in the ledger as `by: auto` with its Undo, and on the day's card.

use super::{cards, settings, skills};
use crate::{api, Server};
use serde_json::Value;

/// Where this lesson would be auto-saved, or None when it must wait for a person. `skill_points`: whether the
/// lesson's SKILL.md already points at its lessons file (read by the caller, off the database thread).
pub(crate) fn place(item: &Value, run: &Value, targets: &[&str], skill_points: bool) -> Option<&'static str> {
    if item["status"] != "proposed" || item["confidence"] != "high" {
        return None;
    }
    if item["replaces"].is_string() || item["patchOld"].is_string() || item["lint"].as_array().is_some_and(|l| !l.is_empty()) {
        return None;
    }
    if !(run["corrected"] == true || run["spec"].is_object()) {
        return None;
    }
    let target = match item["target"].as_str()? {
        "memory" => "memory",
        "agent_rules" => "agent_rules",
        "skill" if skill_points => "skill",
        _ => return None,
    };
    targets.contains(&target).then_some(target)
}

/// Saves `item` on its own when it qualifies; answers whether it did. A refusal (a full place, a change waiting on
/// the layer, the file changed) leaves it for the daily card.
pub(crate) async fn try_save(s: &Server, item: &Value, run: &Value) -> bool {
    let item2 = item.clone();
    let Ok((on, targets)) = api::db(s.clone(), move |db| Ok((settings::read(db).auto_save, cards::item_targets(db, &item2)))).await else {
        return false;
    };
    if !on {
        return false;
    }
    let skill_points = match item["skillPath"].as_str() {
        Some(md) => {
            let md = std::path::PathBuf::from(md);
            tokio::task::spawn_blocking(move || std::fs::read_to_string(&md).is_ok_and(|t| skills::points_at_lessons(&t))).await.unwrap_or(false)
        }
        None => false,
    };
    let Some(target) = place(item, run, &targets, skill_points) else { return false };
    let id = item["id"].as_str().unwrap_or("");
    match super::adopt::save(s, id, target, None, "auto").await {
        Ok(saved) if saved["status"] == "adopted" => {
            log_info!("learn", "auto-saved {id} to {target} (Undo in Learning → Changes)");
            true
        }
        Ok(_) => false,
        Err(e) => {
            log_info!("learn", "auto-save of {id} declined, left for the daily card: {}", e.1);
            false
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn item(over: Value) -> Value {
        let mut base = json!({"id": "li-1", "status": "proposed", "confidence": "high", "target": "memory", "lint": null});
        for (k, v) in over.as_object().unwrap() {
            base[k] = v.clone();
        }
        base
    }

    #[test]
    fn only_a_sure_addition_after_a_clear_signal_to_a_private_place_qualifies() {
        let corrected = json!({"corrected": true});
        let all = ["memory", "agent_rules", "project_rules", "skill"];
        assert_eq!(place(&item(json!({})), &corrected, &all, false), Some("memory"));
        assert_eq!(place(&item(json!({})), &json!({"corrected": false, "spec": {"verdict": "red:fail"}}), &all, false), Some("memory"), "a spec verdict");
        assert_eq!(place(&item(json!({})), &json!({"corrected": false}), &all, false), None, "no clear signal");
        assert_eq!(place(&item(json!({"confidence": "medium"})), &corrected, &all, false), None);
        assert_eq!(place(&item(json!({"replaces": "li-0"})), &corrected, &all, false), None, "a fix edits: card");
        assert_eq!(place(&item(json!({"target": "skill", "patchOld": "x"})), &corrected, &all, true), None, "a patch edits: card");
        assert_eq!(place(&item(json!({"status": "blocked"})), &corrected, &all, false), None);
        assert_eq!(place(&item(json!({"target": "project_rules"})), &corrected, &all, false), None, "other chats read it");
        assert_eq!(place(&item(json!({"target": "agent_rules"})), &corrected, &all, false), Some("agent_rules"));
        assert_eq!(place(&item(json!({"target": "agent_rules"})), &corrected, &["memory"], false), None, "not an org agent");
        assert_eq!(place(&item(json!({"target": "skill"})), &corrected, &all, false), None, "SKILL.md does not point at its lessons yet");
        assert_eq!(place(&item(json!({"target": "skill"})), &corrected, &all, true), Some("skill"));
    }

    #[tokio::test]
    async fn auto_save_is_off_until_turned_on_and_then_saves_with_undo_in_the_ledger() {
        let tmp = tempfile::tempdir().unwrap();
        let s = crate::test_server(tmp.path());
        let db = crate::storage::open(tmp.path()).unwrap();
        let project = tmp.path().join("alpha");
        std::fs::create_dir_all(&project).unwrap();
        db.execute("INSERT INTO projects(name,path,sort_order) VALUES('alpha',?1,0)", [project.to_string_lossy()]).unwrap();
        let lesson = super::super::reflect::Lesson {
            cue: "running cargo".into(), lesson: "Take the lock first.".into(), evidence: "t1: OOM".into(), confidence: "high".into(),
            target: super::super::reflect::Target::Memory,
        };
        let id = super::super::items::insert(&db, &super::super::items::NewItem {
            project: "alpha", scope_kind: "project", scope_id: "alpha", lesson: &lesson, status: "proposed", lint: &[],
            source_session: "chat-1", source_turns: &[], cost_usd: None, now: 1,
        })
        .unwrap();
        let it = super::super::items::get(&db, &id).unwrap().unwrap();
        let run = json!({"corrected": true});
        assert!(!try_save(&s, &it, &run).await, "off by default");
        crate::basic::settings_store::put(&db, "learn", &json!({"auto_save": true})).unwrap();
        assert!(try_save(&s, &it, &run).await);
        let rows = super::super::ledger::list(&db, Some("alpha"), None, 5).unwrap();
        assert_eq!((rows[0]["by"].as_str(), rows[0]["action"].as_str(), rows[0]["canUndo"].as_bool()), (Some("auto"), Some("saved"), Some(true)));
        assert_eq!(super::super::daily::for_session(&db, &["chat-1"]).unwrap()["learned"][0]["lesson"], "Take the lock first.");
        super::super::ledger::undo(&s, rows[0]["id"].as_i64().unwrap()).await.unwrap();
        assert_eq!(super::super::items::get(&db, &id).unwrap().unwrap()["status"], "retired", "Undo takes it out");
    }
}
