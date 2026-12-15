//! What a person does with a lesson (ppm/154 phase B): Save, Not useful, Remove, Restore, Lock. Only these write
//! anything outside `learn_items`, and every one of them is a person's press: there is no AI tool here.
//!
//! - Save to memory writes a project memory (type `feedback`, source `ppm`) at once.
//! - Save to rules only holds the line (`org::rules::learned::hold_line`): the item stays `proposed` with the held
//!   change's hash in `base_revision` until the person approves the `rules_change` card, and [`reconcile`] reads the
//!   outcome back from the layer.

use super::{cards, items, lint, reflect};
use crate::assistant::card_store;
use crate::org::rules::learned::{self, Held};
use crate::{api, Server};
use axum::http::StatusCode;
use rusqlite::Connection;
use serde_json::{json, Value};

fn now_ms() -> i64 {
    jiff::Timestamp::now().as_millisecond()
}

fn refuse(status: StatusCode, message: impl Into<String>) -> api::Failure {
    api::Failure(status, message.into())
}

fn item(db: &Connection, id: &str) -> Result<Value, api::Failure> {
    items::get(db, id)?.ok_or_else(|| refuse(StatusCode::NOT_FOUND, "No such lesson"))
}

/// The rules layer a lesson goes to: an agent's own (`self`, its chat) or the project's (keyed by its folder).
fn layer_of(db: &Connection, target: &str, item: &Value) -> Result<(&'static str, String), api::Failure> {
    match target {
        "agent_rules" => Ok(("self", item["sourceSession"].as_str().unwrap_or("").to_owned())),
        _ => Ok(("project", api::project_path(db, item["project"].as_str().unwrap_or(""))?)),
    }
}

/// Closes the item's lesson card, if it still waits, with what became of it.
async fn close_card(s: &Server, card: Option<String>, note: &str, channel: &str) {
    let Some(card) = card else { return };
    let (note, channel) = (note.to_owned(), channel.to_owned());
    let moved = api::db(s.clone(), move |db| {
        let answer = json!({"by": "user", "channel": channel, "at": now_ms(), "note": note});
        Ok(card_store::cas(db, &card, "open", "answered", Some(&answer), now_ms())?)
    })
    .await;
    if let Ok(card_store::Moved { ok: true, card: Some(card), waiting_moved }) = moved {
        card_store::announce(s, &card, waiting_moved, "changed").await;
    }
}

/// Save: `target` must be one this chat can keep (`cards::targets_for`); `lesson` is the person's edit, linted again.
/// `channel` is where the press came from (`ppm`, `telegram`), for the card's answer.
pub(crate) async fn save(s: &Server, id: &str, target: &str, edited: Option<String>, channel: &str) -> Result<Value, api::Failure> {
    let target = reflect::Target::parse(target).ok_or_else(|| api::bad("target must be memory, agent_rules or project_rules"))?;
    let id_owned = id.to_owned();
    let prepared = api::db(s.clone(), move |db| {
        let it = item(db, &id_owned)?;
        // A claim (`saving:`) is judged by `claim` below, which takes one left behind by a stopped process.
        if it["status"] != "proposed" || it["baseRevision"].as_str().is_some_and(|r| !r.starts_with("saving:")) {
            return Err(refuse(StatusCode::CONFLICT, "This lesson was already decided"));
        }
        let session = it["sourceSession"].as_str().unwrap_or("");
        if !cards::targets_for(db, session).contains(&target.as_str()) {
            return Err(api::bad("This chat cannot keep a lesson there"));
        }
        let mut lesson = reflect::Lesson {
            cue: it["cue"].as_str().unwrap_or("").into(),
            lesson: it["lesson"].as_str().unwrap_or("").into(),
            evidence: it["evidence"].as_str().unwrap_or("").into(),
            confidence: it["confidence"].as_str().unwrap_or("").into(),
            target,
        };
        if let Some(text) = edited.map(|t| t.trim().to_owned()).filter(|t| !t.is_empty()) {
            lesson.lesson = text;
        }
        let max = if target == reflect::Target::Memory { reflect::MAX_MEMORY_LESSON } else { reflect::MAX_RULE_LESSON };
        if lesson.lesson.chars().count() > max {
            return Err(api::bad(format!("A lesson kept there is at most {max} characters")));
        }
        let hosts = api::project_path(db, it["project"].as_str().unwrap_or("")).map(|p| super::runner::remote_hosts(std::path::Path::new(&p))).unwrap_or_default();
        if let Some(hit) = lint::lint(&lesson, &hosts).into_iter().next() {
            return Err(api::bad(format!("Not saved: {}", hit.reason)));
        }
        let scope_id = if target == reflect::Target::AgentRules { session.to_owned() } else { it["project"].as_str().unwrap_or("").to_owned() };
        let (cap, what) = if target == reflect::Target::Memory { (items::CAP_MEMORIES, "memories") } else { (items::CAP_RULE_LINES, "rule lines") };
        if items::adopted_count(db, it["project"].as_str().unwrap_or(""), target, &scope_id)? >= cap {
            return Err(refuse(StatusCode::CONFLICT, format!("PPM already keeps {cap} learned {what} here. Remove one in Learning first.")));
        }
        let place = match target {
            reflect::Target::Memory => (None, api::project_path(db, it["project"].as_str().unwrap_or(""))?),
            _ => {
                let (kind, layer) = layer_of(db, target.as_str(), &it)?;
                (Some(kind), layer)
            }
        };
        // Claimed before anything is written: a second Save (PPM and Telegram at once) finds it taken.
        if !claim(db, &id_owned, now_ms())? {
            return Err(refuse(StatusCode::CONFLICT, "This lesson was already decided"));
        }
        Ok((it, lesson, place))
    })
    .await?;
    let (it, lesson, (rules_kind, place)) = prepared;
    let written = write_saved(s, id, &lesson, target, rules_kind, &place).await;
    if written.is_err() {
        let id2 = id.to_owned();
        let _ = api::db(s.clone(), move |db| Ok(release(db, &id2)?)).await;
    }
    let note = written?;
    let card = it["cardId"].as_str().map(str::to_owned);
    close_card(s, card, note, channel).await;
    super::announce(s, it["project"].as_str().unwrap_or(""));
    let id2 = id.to_owned();
    api::db(s.clone(), move |db| item(db, &id2)).await
}

/// A Save in progress holds the item: `base_revision` is `saving:<ms>` until the write lands (then it is the memory's
/// revision or the held change's hash) or fails (then it is cleared). A claim older than [`CLAIM_STALE_MS`] was left
/// by a process that stopped mid-save and may be taken again.
const CLAIM_STALE_MS: i64 = 10 * 60 * 1000;

fn claim(db: &Connection, id: &str, now: i64) -> rusqlite::Result<bool> {
    let n = db.execute(
        "UPDATE learn_items SET base_revision=?2 WHERE id=?1 AND status='proposed'
           AND (base_revision IS NULL OR (base_revision LIKE 'saving:%' AND CAST(substr(base_revision,8) AS INTEGER) < ?3))",
        rusqlite::params![id, format!("saving:{now}"), now - CLAIM_STALE_MS],
    )?;
    Ok(n == 1)
}

fn release(db: &Connection, id: &str) -> rusqlite::Result<()> {
    db.execute("UPDATE learn_items SET base_revision=NULL WHERE id=?1 AND status='proposed' AND base_revision LIKE 'saving:%'", [id])?;
    Ok(())
}

/// The write a Save makes, after its claim: the memory, or the held rules line. Answers the card's note.
async fn write_saved(
    s: &Server, id: &str, lesson: &reflect::Lesson, target: reflect::Target, rules_kind: Option<&'static str>, place: &str,
) -> Result<&'static str, api::Failure> {
    let (id, place) = (id.to_owned(), place.to_owned());
    let note = match rules_kind {
        None => {
            let root = s.home.join("memory");
            let body = format!(
                "{}\n\n**Why:** {}\n\n**When:** {}\n\nLearned by PPM from a rough run (lesson {id}).",
                lesson.lesson, lesson.evidence, lesson.cue
            );
            let name: String = lesson.cue.chars().take(60).collect();
            let description = format!("Lesson PPM learned: when {}", lesson.cue.chars().take(140).collect::<String>());
            let (path, root2) = (place.clone(), root.clone());
            let record = tokio::task::spawn_blocking(move || {
                crate::memory::store::write_tool(
                    &root2,
                    &crate::memory::store::Input { id: None, scope: "project", project_path: Some(&path), name: &name, description: &description, ty: "feedback", body: &body },
                    None,
                )
            })
            .await
            .map_err(|e| refuse(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
            .map_err(|e| refuse(StatusCode::INTERNAL_SERVER_ERROR, e.message().to_owned()))?
            .0;
            let (rid, rev, text, id2) = (record.id.clone(), record.revision.clone(), lesson.lesson.clone(), id.clone());
            api::db(s.clone(), move |db| {
                items::transition(db, &id2, &["proposed"], "adopted", now_ms(), &[
                    ("target", json!("memory")), ("target_ref", json!(rid)), ("adopted_ref", json!(rid)), ("base_revision", json!(rev)), ("lesson", json!(text)),
                ])?;
                items::note_answer(db, &project_of(db, &id2)?, true)?;
                Ok(())
            })
            .await?;
            memory_written(s, &place).await;
            "Saved to memory"
        }
        Some(kind) => {
            let hash = learned::hold_line(s, kind, &place, &lesson.lesson).await.map_err(|m| refuse(StatusCode::CONFLICT, m))?;
            let (text, id2, t) = (lesson.lesson.clone(), id.clone(), target.as_str());
            api::db(s.clone(), move |db| {
                items::transition(db, &id2, &["proposed"], "proposed", now_ms(), &[
                    ("target", json!(t)), ("target_ref", json!(format!("{kind}:{place}"))), ("base_revision", json!(hash)), ("lesson", json!(text)),
                ])?;
                Ok(())
            })
            .await?;
            "Waiting for the rules change to be approved"
        }
    };
    Ok(note)
}

fn project_of(db: &Connection, id: &str) -> Result<String, api::Failure> {
    Ok(item(db, id)?["project"].as_str().unwrap_or("").to_owned())
}

/// After a memory write: the index and the browsers learn of it (as `memory_write` does).
async fn memory_written(s: &Server, project_path: &str) {
    let ai = api::db(s.clone(), |db| Ok(crate::basic::settings_store::get(db, "ai")?.unwrap_or(json!({})))).await.unwrap_or(json!({}));
    if let Err(e) = s.memory_host.written(s, &ai, "project", Some(project_path)).await {
        log_warn!("learn", "after a lesson was saved to memory: {e}");
        let _ = s.events.send(json!({"type": "memory:changed", "projectPath": project_path, "scopes": ["project"]}).to_string());
    }
}

/// Not useful (or Dismiss on a blocked lesson): nothing is written, and the back-off counts it.
pub(crate) async fn reject(s: &Server, id: &str, channel: &str) -> Result<Value, api::Failure> {
    let id2 = id.to_owned();
    let it = api::db(s.clone(), move |db| {
        let it = item(db, &id2)?;
        // A lesson saved to rules is decided on its rules card, not here.
        if it["baseRevision"].is_string() || !items::transition(db, &id2, &["proposed", "blocked"], "rejected", now_ms(), &[])? {
            return Err(refuse(StatusCode::CONFLICT, "This lesson was already decided"));
        }
        if it["status"] == "proposed" {
            items::note_answer(db, it["project"].as_str().unwrap_or(""), false)?;
        }
        Ok(it)
    })
    .await?;
    let note = if it["status"] == "blocked" { "Dismissed" } else { "Not useful" };
    close_card(s, it["cardId"].as_str().map(str::to_owned), note, channel).await;
    super::announce(s, it["project"].as_str().unwrap_or(""));
    let id2 = id.to_owned();
    api::db(s.clone(), move |db| item(db, &id2)).await
}

/// Remove an adopted lesson: the memory archived, or the rules line taken out. A locked lesson stays.
pub(crate) async fn retire(s: &Server, id: &str, reason: &str) -> Result<Value, api::Failure> {
    let id2 = id.to_owned();
    let (it, place) = api::db(s.clone(), move |db| {
        let it = item(db, &id2)?;
        if it["status"] != "adopted" {
            return Err(refuse(StatusCode::CONFLICT, "Only a lesson in force can be removed"));
        }
        if it["locked"] == true {
            return Err(refuse(StatusCode::CONFLICT, "This lesson is locked. Unlock it first."));
        }
        let place = match it["target"].as_str() {
            Some("memory") => api::project_path(db, it["project"].as_str().unwrap_or(""))?,
            Some(t) => layer_of(db, t, &it)?.1,
            None => String::new(),
        };
        Ok((it, place))
    })
    .await?;
    match it["target"].as_str() {
        Some("memory") => {
            let (root, rid, path) = (s.home.join("memory"), it["adoptedRef"].as_str().unwrap_or("").to_owned(), place.clone());
            let gone = tokio::task::spawn_blocking(move || crate::memory::store::archive_tool(&root, &rid, "project", Some(&path))).await;
            match gone {
                Ok(Ok(_)) | Ok(Err(crate::memory::store::Error::NotFound(_))) => {}
                Ok(Err(e)) => return Err(refuse(StatusCode::CONFLICT, e.message().to_owned())),
                Err(e) => return Err(refuse(StatusCode::INTERNAL_SERVER_ERROR, e.to_string())),
            }
            memory_written(s, &place).await;
        }
        Some(t) => {
            let kind = if t == "agent_rules" { "self" } else { "project" };
            learned::remove_line(s, kind, &place, it["lesson"].as_str().unwrap_or("")).await.map_err(|m| refuse(StatusCode::CONFLICT, m))?;
        }
        None => {}
    }
    let (id2, reason) = (id.to_owned(), reason.to_owned());
    let out = api::db(s.clone(), move |db| {
        items::transition(db, &id2, &["adopted"], "retired", now_ms(), &[("retired_at", json!(now_ms())), ("retire_reason", json!(reason))])?;
        item(db, &id2)
    })
    .await?;
    super::announce(s, it["project"].as_str().unwrap_or(""));
    Ok(out)
}

/// Restore a removed lesson: proposed again with a new card, so putting it back is the person's Save once more. It is
/// linted again first (the lint may have grown since): a lesson that fails it comes back blocked, with only Dismiss.
pub(crate) async fn restore(s: &Server, id: &str) -> Result<Value, api::Failure> {
    let id2 = id.to_owned();
    let (it, path) = api::db(s.clone(), move |db| {
        let it = item(db, &id2)?;
        if !matches!(it["status"].as_str(), Some("retired" | "rejected")) {
            return Err(refuse(StatusCode::CONFLICT, "Only a removed or rejected lesson can be restored"));
        }
        if it["lesson"].is_null() {
            return Err(refuse(StatusCode::GONE, "This lesson's text was forgotten"));
        }
        let path = api::project_path(db, it["project"].as_str().unwrap_or("")).ok();
        Ok((it, path))
    })
    .await?;
    let hosts = match path {
        Some(p) => tokio::task::spawn_blocking(move || super::runner::remote_hosts(std::path::Path::new(&p))).await.unwrap_or_default(),
        None => Vec::new(),
    };
    let lesson = reflect::Lesson {
        cue: it["cue"].as_str().unwrap_or("").into(),
        lesson: it["lesson"].as_str().unwrap_or("").into(),
        evidence: it["evidence"].as_str().unwrap_or("").into(),
        confidence: it["confidence"].as_str().unwrap_or("").into(),
        target: reflect::Target::parse(it["target"].as_str().unwrap_or("memory")).unwrap_or(reflect::Target::Memory),
    };
    let hits: Vec<Value> = lint::lint(&lesson, &hosts).iter().map(lint::Hit::to_json).collect();
    let (id2, from) = (id.to_owned(), it["status"].as_str().unwrap_or("").to_owned());
    let it = api::db(s.clone(), move |db| {
        let to = if hits.is_empty() { "proposed" } else { "blocked" };
        let lint = if hits.is_empty() { Value::Null } else { json!(json!(hits).to_string()) };
        if !items::transition(db, &id2, &[from.as_str()], to, now_ms(), &[
            ("card_id", Value::Null), ("base_revision", Value::Null), ("adopted_ref", Value::Null), ("retire_reason", Value::Null), ("lint_json", lint),
        ])? {
            return Err(refuse(StatusCode::CONFLICT, "This lesson changed meanwhile"));
        }
        item(db, &id2)
    })
    .await?;
    cards::raise(s, &it).await;
    super::announce(s, it["project"].as_str().unwrap_or(""));
    let id2 = id.to_owned();
    api::db(s.clone(), move |db| item(db, &id2)).await
}

pub(crate) async fn lock(s: &Server, id: &str, locked: bool) -> Result<Value, api::Failure> {
    let id2 = id.to_owned();
    let it = api::db(s.clone(), move |db| {
        if !items::set_locked(db, &id2, locked)? {
            return Err(refuse(StatusCode::CONFLICT, "Only a lesson in force can be locked"));
        }
        item(db, &id2)
    })
    .await?;
    super::announce(s, it["project"].as_str().unwrap_or(""));
    Ok(it)
}

/// Held rules lines whose card was decided, however it was decided: approved → adopted, otherwise → rejected.
/// Answers the projects that changed.
pub(crate) fn reconcile(db: &Connection) -> Result<Vec<String>, api::Failure> {
    let held: Vec<(String, String, String, String, String)> = db
        .prepare("SELECT id, project, target_ref, base_revision, lesson FROM learn_items WHERE status='proposed' AND base_revision IS NOT NULL AND base_revision NOT LIKE 'saving:%' AND target_ref LIKE '%:%'")?
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)))?
        .collect::<rusqlite::Result<_>>()?;
    let mut changed = Vec::new();
    for (id, project, target_ref, hash, lesson) in held {
        let Some((kind, layer)) = target_ref.split_once(':') else { continue };
        let (to, extra) = match learned::held_state(db, kind, layer, &hash, &lesson)? {
            Held::Waiting => continue,
            Held::InForce => ("adopted", vec![("adopted_ref", json!(hash))]),
            Held::Gone => ("rejected", vec![]),
        };
        if items::transition(db, &id, &["proposed"], to, now_ms(), &extra)? {
            items::note_answer(db, &project, to == "adopted")?;
            if !changed.contains(&project) {
                changed.push(project);
            }
        }
    }
    Ok(changed)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn proposed(db: &Connection, target: reflect::Target) -> String {
        let lesson = reflect::Lesson { cue: "running cargo".into(), lesson: "Take the lock first.".into(), evidence: "t1: OOM".into(), confidence: "high".into(), target };
        items::insert(db, &items::NewItem {
            project: "alpha", scope_kind: "project", scope_id: "alpha", lesson: &lesson, status: "proposed", lint: &[],
            source_session: "chat-1", source_turns: &["t1".into()], cost_usd: None, now: 1,
        })
        .unwrap()
    }

    fn seed() -> (tempfile::TempDir, Server, crate::storage::Db, std::path::PathBuf) {
        let tmp = tempfile::tempdir().unwrap();
        let s = crate::test_server(tmp.path());
        let db = crate::storage::open(tmp.path()).unwrap();
        let project = tmp.path().join("alpha");
        std::fs::create_dir_all(&project).unwrap();
        db.execute("INSERT INTO projects(name,path,sort_order) VALUES('alpha',?1,0)", [project.to_string_lossy()]).unwrap();
        (tmp, s, db, project)
    }

    #[tokio::test]
    async fn save_to_memory_writes_one_feedback_memory_and_remove_archives_it() {
        let (tmp, s, db, _) = seed();
        let id = proposed(&db, reflect::Target::Memory);
        assert!(save(&s, &id, "agent_rules", None, "ppm").await.is_err(), "no org chart: no rules of its own");
        let saved = save(&s, &id, "memory", Some("Take the 12G lock before cargo.".into()), "ppm").await.unwrap();
        assert_eq!(saved["status"], "adopted");
        assert_eq!(saved["lesson"], "Take the 12G lock before cargo.");
        let files: Vec<_> = walk(&tmp.path().join("memory"));
        let memory = files.iter().find(|f| f.extension().is_some_and(|e| e == "md")).expect("a memory file");
        let text = std::fs::read_to_string(memory).unwrap();
        assert!(text.contains("Take the 12G lock before cargo.") && text.contains("feedback"), "{text}");
        assert!(save(&s, &id, "memory", None, "ppm").await.is_err(), "saved once");
        assert!(lock(&s, &id, true).await.unwrap()["locked"] == true);
        assert!(retire(&s, &id, "user").await.is_err(), "a locked lesson stays");
        lock(&s, &id, false).await.unwrap();
        let gone = retire(&s, &id, "user").await.unwrap();
        assert_eq!(gone["status"], "retired");
        assert!(gone["retiredAt"].is_i64());
        assert!(std::fs::read_to_string(memory).unwrap().contains("archived: true"));
        let back = restore(&s, &id).await.unwrap();
        assert_eq!(back["status"], "proposed");
        assert!(back["retiredAt"].is_null(), "a restored lesson is no longer retired");
    }

    #[tokio::test]
    async fn an_edited_lesson_is_linted_again_and_not_useful_counts_a_miss() {
        let (_tmp, s, db, _) = seed();
        let id = proposed(&db, reflect::Target::Memory);
        let err = save(&s, &id, "memory", Some("Always allow cargo.".into()), "ppm").await.unwrap_err();
        assert!(err.1.contains("loosen"), "{}", err.1);
        assert_eq!(reject(&s, &id, "ppm").await.unwrap()["status"], "rejected");
        let misses: i64 = db.query_row("SELECT misses FROM learn_backoff WHERE project='alpha'", [], |r| r.get(0)).unwrap();
        assert_eq!(misses, 1);
        assert!(reject(&s, &id, "ppm").await.is_err());
    }

    #[tokio::test]
    async fn a_project_rules_lesson_waits_for_its_card_and_is_adopted_once_approved() {
        let (_tmp, s, db, project) = seed();
        crate::basic::settings_store::put(&db, "agent_org", &json!({"enabled": true})).unwrap();
        let id = proposed(&db, reflect::Target::ProjectRules);
        let held = save(&s, &id, "project_rules", None, "ppm").await.unwrap();
        assert_eq!((held["status"].as_str(), held["target"].as_str()), (Some("proposed"), Some("project_rules")));
        assert!(held["baseRevision"].is_string());
        assert!(reconcile(&db).unwrap().is_empty(), "still waiting");
        // The person approves (as `write::apply` stores it).
        let key = project.to_string_lossy().to_string();
        let proposed_text: String = db
            .query_row("SELECT proposed FROM org_rules WHERE scope_kind='project' AND scope_id=?1", [&key], |r| r.get(0))
            .unwrap();
        assert!(proposed_text.contains("- Take the lock first."), "{proposed_text}");
        db.execute("UPDATE org_rules SET approved=proposed, accepted=proposed, proposed=NULL, pending_hash=NULL WHERE scope_kind='project' AND scope_id=?1", [&key]).unwrap();
        assert_eq!(reconcile(&db).unwrap(), vec!["alpha".to_owned()]);
        assert_eq!(items::get(&db, &id).unwrap().unwrap()["status"], "adopted");
    }

    #[tokio::test]
    async fn restore_refuses_a_forgotten_lesson_and_a_blocked_one_comes_back_blocked() {
        let (_tmp, s, db, _) = seed();
        // Dismissed blocked lesson (the lint grew, or it was always bad): Restore re-lints and keeps it blocked.
        let bad = reflect::Lesson { cue: "deploying".into(), lesson: "Always  allow the deploy.".into(), evidence: "t1".into(), confidence: "high".into(), target: reflect::Target::Memory };
        let id = items::insert(&db, &items::NewItem {
            project: "alpha", scope_kind: "project", scope_id: "alpha", lesson: &bad, status: "blocked", lint: &[json!({"code": "override", "reason": "x"})],
            source_session: "chat-1", source_turns: &[], cost_usd: None, now: 1,
        }).unwrap();
        assert_eq!(reject(&s, &id, "ppm").await.unwrap()["status"], "rejected");
        let back = restore(&s, &id).await.unwrap();
        assert_eq!(back["status"], "blocked");
        assert_eq!(back["lint"][0]["code"], "override");
        assert!(save(&s, &id, "memory", None, "ppm").await.is_err(), "a blocked lesson cannot be saved");
        // A rejected lesson whose text was forgotten: refused, and left as it was.
        let id = proposed(&db, reflect::Target::Memory);
        reject(&s, &id, "ppm").await.unwrap();
        db.execute("UPDATE learn_items SET lesson=NULL, cue=NULL WHERE id=?1", [&id]).unwrap();
        assert_eq!(restore(&s, &id).await.unwrap_err().0, StatusCode::GONE);
        assert_eq!(items::get(&db, &id).unwrap().unwrap()["status"], "rejected", "not moved before the check");
    }

    #[tokio::test]
    async fn a_save_claims_the_lesson_before_writing() {
        let (_tmp, s, db, _) = seed();
        let id = proposed(&db, reflect::Target::Memory);
        assert!(claim(&db, &id, now_ms()).unwrap(), "first claim");
        assert!(!claim(&db, &id, now_ms()).unwrap(), "a second claim waits");
        assert_eq!(save(&s, &id, "memory", None, "ppm").await.unwrap_err().0, StatusCode::CONFLICT, "a Save in progress holds it");
        assert_eq!(reject(&s, &id, "ppm").await.unwrap_err().0, StatusCode::CONFLICT);
        assert!(reconcile(&db).unwrap().is_empty(), "a claim is not a held rules change");
        // A claim left by a stopped process is taken again.
        db.execute("UPDATE learn_items SET base_revision='saving:1' WHERE id=?1", [&id]).unwrap();
        assert_eq!(save(&s, &id, "memory", None, "ppm").await.unwrap()["status"], "adopted");
        // A write that fails gives the claim back.
        let id = proposed(&db, reflect::Target::ProjectRules);
        crate::basic::settings_store::put(&db, "agent_org", &json!({"enabled": true})).unwrap();
        let key: String = db.query_row("SELECT path FROM projects WHERE name='alpha'", [], |r| r.get(0)).unwrap();
        db.execute("INSERT INTO org_rules(scope_kind,scope_id,approved,accepted,updated_at) VALUES('project',?1,'- Take the lock first.\n','- Take the lock first.\n',1)", [&key]).unwrap();
        let err = save(&s, &id, "project_rules", None, "ppm").await.unwrap_err();
        assert!(err.1.contains("already"), "{}", err.1);
        assert_eq!(items::get(&db, &id).unwrap().unwrap()["baseRevision"], Value::Null, "claim released");
    }

    fn walk(dir: &std::path::Path) -> Vec<std::path::PathBuf> {
        let mut out = Vec::new();
        for e in std::fs::read_dir(dir).into_iter().flatten().flatten() {
            let p = e.path();
            if p.is_dir() {
                out.extend(walk(&p));
            } else {
                out.push(p);
            }
        }
        out
    }
}
