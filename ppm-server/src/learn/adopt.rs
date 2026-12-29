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

/// Where a Save writes: a project memory, a held rules line, or (phase D) a project skill's own files.
enum Place {
    Memory { project_path: String },
    Rules { kind: &'static str, layer: String },
    /// `old`: the exact sentence a patch replaces in SKILL.md; none for a lesson added to `references/ppm-lessons.md`.
    Skill { project_path: String, md: String, old: Option<String> },
}

impl Place {
    fn is_rules(&self) -> bool {
        matches!(self, Place::Rules { .. })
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
    save_replacing(s, id, target, edited, None, channel).await
}

/// Save, and when the place is full retire `retire` to make room (phase C consolidation): a lesson in force in the same
/// place, not locked. A rules line is taken out before the new one is held (the layer never holds 13); a memory is
/// written first and the old one archived after, so a failed write loses nothing. Either way the old lesson is retired
/// with reason `consolidated`, and Restore brings it back.
pub(crate) async fn save_replacing(
    s: &Server, id: &str, target: &str, edited: Option<String>, retire_id: Option<String>, channel: &str,
) -> Result<Value, api::Failure> {
    let target = reflect::Target::parse(target).ok_or_else(|| api::bad("target must be skill, memory, agent_rules or project_rules"))?;
    let id_owned = id.to_owned();
    let prepared = api::db(s.clone(), move |db| {
        let it = item(db, &id_owned)?;
        // A claim (`saving:`) is judged by `claim` below, which takes one left behind by a stopped process.
        if it["status"] != "proposed" || it["baseRevision"].as_str().is_some_and(|r| !r.starts_with("saving:")) {
            return Err(refuse(StatusCode::CONFLICT, "This lesson was already decided"));
        }
        let session = it["sourceSession"].as_str().unwrap_or("");
        if !cards::item_targets(db, &it).contains(&target.as_str()) {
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
        let max = if matches!(target, reflect::Target::Memory | reflect::Target::Skill) { reflect::MAX_MEMORY_LESSON } else { reflect::MAX_RULE_LESSON };
        if lesson.lesson.chars().count() > max {
            return Err(api::bad(format!("A lesson kept there is at most {max} characters")));
        }
        let hosts = api::project_path(db, it["project"].as_str().unwrap_or("")).map(|p| super::runner::remote_hosts(std::path::Path::new(&p))).unwrap_or_default();
        if let Some(hit) = lint::lint(&lesson, &hosts).into_iter().next() {
            return Err(api::bad(format!("Not saved: {}", hit.reason)));
        }
        // A fix (phase D) goes where the lesson it corrects is, and takes its place: it never needs room.
        let fix = match it["replaces"].as_str().map(|r| items::get(db, r)).transpose()?.flatten() {
            Some(o) if o["status"] == "adopted" => {
                if o["target"] != target.as_str() {
                    return Err(api::bad("A fix is kept where the lesson it corrects is"));
                }
                if o["locked"] == true {
                    return Err(refuse(StatusCode::CONFLICT, "The lesson this corrects is locked. Unlock it first."));
                }
                Some((o["id"].as_str().unwrap_or("").to_owned(), o["lesson"].as_str().unwrap_or("").to_owned()))
            }
            // Gone meanwhile: the fix is a new lesson like any other.
            _ => None,
        };
        let scope_id = if target == reflect::Target::AgentRules { session.to_owned() } else { it["project"].as_str().unwrap_or("").to_owned() };
        let skill_md = it["skillPath"].as_str().unwrap_or("").to_owned();
        let patch = it["patchOld"].as_str().map(str::to_owned);
        let (cap, what) = match target {
            reflect::Target::Memory => (items::CAP_MEMORIES, "memories"),
            reflect::Target::Skill => (items::CAP_SKILL_LESSONS, "lessons in this skill"),
            _ => (items::CAP_RULE_LINES, "rule lines"),
        };
        let held = match target {
            // A patch changes the skill's own text and adds nothing to count.
            reflect::Target::Skill if patch.is_some() => 0,
            reflect::Target::Skill => items::adopted_in_skill(db, &skill_md)?,
            _ => items::adopted_count(db, it["project"].as_str().unwrap_or(""), target, &scope_id)?,
        };
        let full = fix.is_none() && held >= cap;
        let old = match (full, retire_id) {
            (false, _) => None,
            (true, None) => {
                return Err(refuse(StatusCode::CONFLICT, format!("PPM already keeps {cap} learned {what} here. Pick one to remove (in Learning) so this one fits.")));
            }
            (true, Some(old_id)) => {
                let fits = super::effects::room(db, &it, target)?["inForce"]
                    .as_array()
                    .is_some_and(|l| l.iter().any(|i| i["id"] == old_id.as_str() && i["locked"] != true));
                if !fits {
                    return Err(api::bad("The lesson to remove must be one in force in the same place, and not locked"));
                }
                Some(old_id)
            }
        };
        let place = match target {
            reflect::Target::Memory => Place::Memory { project_path: api::project_path(db, it["project"].as_str().unwrap_or(""))? },
            reflect::Target::Skill => {
                if skill_md.is_empty() {
                    return Err(api::bad("This lesson names no skill"));
                }
                Place::Skill { project_path: api::project_path(db, it["project"].as_str().unwrap_or(""))?, md: skill_md, old: patch }
            }
            _ => {
                let (kind, layer) = layer_of(db, target.as_str(), &it)?;
                Place::Rules { kind, layer }
            }
        };
        // Claimed before anything is written: a second Save (PPM and Telegram at once) finds it taken.
        if !claim(db, &id_owned, now_ms())? {
            return Err(refuse(StatusCode::CONFLICT, "This lesson was already decided"));
        }
        Ok((it, lesson, place, old, fix))
    })
    .await?;
    let (it, lesson, place, old, fix) = prepared;
    if let (Some(old), true) = (&old, place.is_rules()) {
        if let Err(e) = retire_consolidated(s, old, channel).await {
            let id2 = id.to_owned();
            let _ = api::db(s.clone(), move |db| Ok(release(db, &id2)?)).await;
            return Err(e);
        }
    }
    // PPM's own auto-save lane (phase D4) presses Save as `auto`; anything else is a person's press.
    let by = if channel == "auto" { "auto" } else { "person" };
    let written = write_saved(s, id, &lesson, target, &place, fix.as_ref().map(|f| f.1.as_str()), by).await;
    if written.is_err() {
        let id2 = id.to_owned();
        let _ = api::db(s.clone(), move |db| Ok(release(db, &id2)?)).await;
    }
    let note = written?;
    if let (Some(old), false) = (&old, place.is_rules()) {
        if let Err(e) = retire_consolidated(s, old, channel).await {
            log_warn!("learn", "lesson {id} saved, but {old} was not retired: {}", e.1);
        }
    }
    // A memory fix: the corrected memory is written, then the wrong one archived. A rules fix swaps the lines in its
    // held change and the old lesson is retired when that change is approved (`reconcile`).
    if let (Some((fixed, _)), false) = (&fix, place.is_rules()) {
        match retire(s, fixed, "replaced").await {
            Ok(_) => super::effects::close_retire_cards(s, fixed, "Replaced by a fix", channel).await,
            Err(e) => log_warn!("learn", "lesson {id} saved, but the lesson it fixes ({fixed}) was not retired: {}", e.1),
        }
    }
    let card = it["cardId"].as_str().map(str::to_owned);
    close_card(s, card, note, channel).await;
    super::announce(s, it["project"].as_str().unwrap_or(""));
    let id2 = id.to_owned();
    api::db(s.clone(), move |db| item(db, &id2)).await
}

async fn retire_consolidated(s: &Server, old: &str, channel: &str) -> Result<Value, api::Failure> {
    let out = retire(s, old, "consolidated").await?;
    super::effects::close_retire_cards(s, old, "Removed to make room", channel).await;
    Ok(out)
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

/// The write a Save makes, after its claim: the memory, the held rules line, or the skill's files. Answers the card's
/// note.
async fn write_saved(
    s: &Server, id: &str, lesson: &reflect::Lesson, target: reflect::Target, place: &Place, replacing: Option<&str>, by: &str,
) -> Result<&'static str, api::Failure> {
    let by = by.to_owned();
    let id = id.to_owned();
    let note = match place {
        Place::Memory { project_path } => {
            let place = project_path.clone();
            let root = s.home.join("memory");
            let body = format!(
                "{}\n\n**Why:** {}\n\n**When:** {}\n\nLearned by PPM from a rough run (lesson {id}).",
                lesson.lesson, lesson.evidence, lesson.cue
            );
            let name: String = lesson.cue.chars().take(60).collect();
            let description = format!("Lesson PPM learned: when {}", lesson.cue.chars().take(140).collect::<String>());
            let (path, root2) = (place.clone(), root.clone());
            let by_person = by == "person";
            let record = tokio::task::spawn_blocking(move || {
                crate::memory::store::write_tool(
                    &root2,
                    &crate::memory::store::Input { id: None, scope: "project", project_path: Some(&path), name: &name, description: &description, ty: "feedback", body: &body, chat: None, by_person, evidence: None },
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
                let project = project_of(db, &id2)?;
                items::note_answer(db, &project, true)?;
                super::ledger::record(db, &id2, &project, "memory", &by, "saved", Value::Null, json!({"memory": rid, "text": text}))?;
                Ok(())
            })
            .await?;
            memory_written(s, &place).await;
            "Saved to memory"
        }
        Place::Skill { project_path, md, old } => {
            let (project, file, old, line) = (project_path.clone(), md.clone(), old.clone(), lesson.lesson.clone());
            let (before, after) = match &old {
                Some(o) => (json!({"file": md, "text": o}), json!({"file": md, "text": line})),
                None => {
                    let lessons = super::skills::lessons_path(std::path::Path::new(md.as_str()));
                    (Value::Null, json!({"file": lessons.to_string_lossy(), "line": line}))
                }
            };
            let edits = tokio::task::spawn_blocking(move || {
                super::skills::save(std::path::Path::new(&project), std::path::Path::new(&file), old.as_deref(), &line)
            })
            .await
            .map_err(|e| refuse(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
            .map_err(|m| refuse(StatusCode::CONFLICT, m))?;
            let mut after = after;
            after["edits"] = super::skills::edits_json(&edits);
            let (text, id2, md) = (lesson.lesson.clone(), id.clone(), md.clone());
            api::db(s.clone(), move |db| {
                items::transition(db, &id2, &["proposed"], "adopted", now_ms(), &[
                    ("target", json!("skill")), ("target_ref", json!(md)), ("adopted_ref", json!(md)), ("base_revision", Value::Null), ("lesson", json!(text)),
                ])?;
                let project = project_of(db, &id2)?;
                items::note_answer(db, &project, true)?;
                super::ledger::record(db, &id2, &project, "skill", &by, "saved", before, after)?;
                Ok(())
            })
            .await?;
            "Saved to the skill"
        }
        // PPM's auto-save (phase D4) writes an agent's own layer at once: only that agent reads it. Every other rules
        // line, the auto-save's too, is held for its card.
        Place::Rules { kind: "self", layer } if by == "auto" => {
            learned::add_own_line(s, layer, &lesson.lesson).await.map_err(|m| refuse(StatusCode::CONFLICT, m))?;
            let (text, id2, layer) = (lesson.lesson.clone(), id.clone(), layer.clone());
            api::db(s.clone(), move |db| {
                items::transition(db, &id2, &["proposed"], "adopted", now_ms(), &[
                    ("target", json!("agent_rules")), ("target_ref", json!(format!("self:{layer}"))), ("base_revision", Value::Null), ("lesson", json!(text)),
                ])?;
                let project = project_of(db, &id2)?;
                items::note_answer(db, &project, true)?;
                super::ledger::record(db, &id2, &project, "agent_rules", &by, "saved", Value::Null, json!({"layer": format!("self:{layer}"), "line": text}))?;
                Ok(())
            })
            .await?;
            "Saved to this agent's rules"
        }
        Place::Rules { kind, layer } => {
            let (kind, place) = (*kind, layer.clone());
            let hash = learned::hold_line_replacing(s, kind, &place, &lesson.lesson, replacing).await.map_err(|m| refuse(StatusCode::CONFLICT, m))?;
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
    retire_by(s, id, reason, "person").await
}

/// [`retire`], recorded in the ledger as `by` (`person`, or `auto` for the auto-archive). A lesson that went for being
/// unused (`reason` `unused`) is recorded as `archived`, anything else as `removed`.
pub(crate) async fn retire_by(s: &Server, id: &str, reason: &str, by: &str) -> Result<Value, api::Failure> {
    let (id2, reason2) = (id.to_owned(), reason.to_owned());
    let (it, place) = api::db(s.clone(), move |db| {
        let it = item(db, &id2)?;
        if it["status"] != "adopted" {
            return Err(refuse(StatusCode::CONFLICT, "Only a lesson in force can be removed"));
        }
        if it["locked"] == true {
            return Err(refuse(StatusCode::CONFLICT, "This lesson is locked. Unlock it first."));
        }
        let place = match it["target"].as_str() {
            Some("memory" | "skill") => api::project_path(db, it["project"].as_str().unwrap_or(""))?,
            Some(t) => layer_of(db, t, &it)?.1,
            None => String::new(),
        };
        // Retired before anything is taken out, in one statement that also checks the lock, so a Lock pressed
        // meanwhile either lands first (and this refuses) or finds the lesson no longer in force.
        let now = now_ms();
        let claimed = db.execute(
            "UPDATE learn_items SET status='retired', retired_at=?2, retire_reason=?3 WHERE id=?1 AND status='adopted' AND locked=0",
            rusqlite::params![id2, now, reason2],
        )?;
        if claimed != 1 {
            return Err(refuse(StatusCode::CONFLICT, "This lesson changed meanwhile"));
        }
        Ok((it, place))
    })
    .await?;
    let removed = take_out(s, &it, &place).await;
    if removed.is_err() {
        let id2 = id.to_owned();
        let _ = api::db(s.clone(), move |db| {
            Ok(db.execute("UPDATE learn_items SET status='adopted', retired_at=NULL, retire_reason=NULL WHERE id=?1 AND status='retired'", [&id2])?)
        })
        .await;
    }
    removed?;
    let (id2, it2, by, action) = (id.to_owned(), it.clone(), by.to_owned(), if reason == "unused" { "archived" } else { "removed" });
    let out = api::db(s.clone(), move |db| {
        let place = it2["target"].as_str().unwrap_or("");
        super::ledger::record(db, &id2, it2["project"].as_str().unwrap_or(""), place, &by, action, super::ledger::snapshot(&it2), Value::Null)?;
        item(db, &id2)
    })
    .await?;
    super::announce(s, it["project"].as_str().unwrap_or(""));
    Ok(out)
}

/// Undo of a removal (phase D5): a lesson that left force comes back as it was. A memory is taken out of the archive
/// and a skill's line or sentence written again (read before write), and the lesson is in force again with its old
/// adoption date, so its effect line keeps counting from then. A rules line comes back only as a proposal with a
/// card ([`restore`]): a rules line is never added without one.
pub(crate) async fn bring_back(s: &Server, id: &str) -> Result<Value, api::Failure> {
    let id2 = id.to_owned();
    let (it, project_path) = api::db(s.clone(), move |db| {
        let it = item(db, &id2)?;
        if it["status"] != "retired" {
            return Err(refuse(StatusCode::CONFLICT, "Only a removed lesson can be brought back"));
        }
        let path = api::project_path(db, it["project"].as_str().unwrap_or(""))?;
        Ok((it, path))
    })
    .await?;
    let mut edits_made: Option<Value> = None;
    match it["target"].as_str() {
        Some("memory") => {
            let (root, rid, path) = (s.home.join("memory"), it["adoptedRef"].as_str().unwrap_or("").to_owned(), project_path.clone());
            tokio::task::spawn_blocking(move || crate::memory::store::unarchive_tool(&root, &rid, "project", Some(&path)))
                .await
                .map_err(|e| refuse(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
                .map_err(|e| refuse(StatusCode::CONFLICT, e.message().to_owned()))?;
            memory_written(s, &project_path).await;
        }
        Some("skill") => {
            let (project, md, line, old) = (
                project_path.clone(),
                it["skillPath"].as_str().unwrap_or("").to_owned(),
                it["lesson"].as_str().unwrap_or("").to_owned(),
                it["patchOld"].as_str().map(str::to_owned),
            );
            let edits = tokio::task::spawn_blocking(move || {
                super::skills::save(std::path::Path::new(&project), std::path::Path::new(&md), old.as_deref(), &line)
            })
            .await
            .map_err(|e| refuse(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
            .map_err(|m| refuse(StatusCode::CONFLICT, m))?;
            edits_made = Some(super::skills::edits_json(&edits));
        }
        _ => return restore(s, id).await,
    }
    let (id2, it2) = (id.to_owned(), it.clone());
    let out = api::db(s.clone(), move |db| {
        let n = db.execute("UPDATE learn_items SET status='adopted', retired_at=NULL, retire_reason=NULL WHERE id=?1 AND status='retired'", [&id2])?;
        if n != 1 {
            return Err(refuse(StatusCode::CONFLICT, "This lesson changed meanwhile"));
        }
        let place = it2["target"].as_str().unwrap_or("");
        let mut after = super::ledger::snapshot(&it2);
        if let Some(edits) = edits_made {
            after["edits"] = edits;
        }
        super::ledger::record(db, &id2, it2["project"].as_str().unwrap_or(""), place, "person", "restored", Value::Null, after)?;
        item(db, &id2)
    })
    .await?;
    super::announce(s, it["project"].as_str().unwrap_or(""));
    Ok(out)
}

/// Takes a retired lesson out of where it was kept: the memory archived, the rules line removed.
async fn take_out(s: &Server, it: &Value, place: &str) -> Result<(), api::Failure> {
    match it["target"].as_str() {
        Some("memory") => {
            let (root, rid, path) = (s.home.join("memory"), it["adoptedRef"].as_str().unwrap_or("").to_owned(), place.to_owned());
            let gone = tokio::task::spawn_blocking(move || crate::memory::store::archive_tool(&root, &rid, "project", Some(&path))).await;
            match gone {
                Ok(Ok(_)) | Ok(Err(crate::memory::store::Error::NotFound(_))) => {}
                Ok(Err(e)) => return Err(refuse(StatusCode::CONFLICT, e.message().to_owned())),
                Err(e) => return Err(refuse(StatusCode::INTERNAL_SERVER_ERROR, e.to_string())),
            }
            memory_written(s, place).await;
        }
        // A lesson added to a skill leaves its lessons file; a patch puts the sentence it replaced back.
        Some("skill") => {
            let (project, md, line, old) = (
                place.to_owned(),
                it["skillPath"].as_str().unwrap_or("").to_owned(),
                it["lesson"].as_str().unwrap_or("").to_owned(),
                it["patchOld"].as_str().map(str::to_owned),
            );
            let item_id = it["id"].as_str().unwrap_or("").to_owned();
            let saved = api::db(s.clone(), move |db| Ok(super::ledger::saved_edits(db, &item_id)?)).await?;
            tokio::task::spawn_blocking(move || {
                let saved = super::skills::edits_from(&saved);
                super::skills::unsave(std::path::Path::new(&project), std::path::Path::new(&md), old.as_deref(), &line, &saved)
            })
            .await
            .map_err(|e| refuse(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
            .map_err(|m| refuse(StatusCode::CONFLICT, m))?;
        }
        Some(t) => {
            let kind = if t == "agent_rules" { "self" } else { "project" };
            learned::remove_line(s, kind, place, it["lesson"].as_str().unwrap_or("")).await.map_err(|m| refuse(StatusCode::CONFLICT, m))?;
        }
        None => {}
    }
    Ok(())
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
            if to == "adopted" {
                let it = item(db, &id)?;
                let before = it["replacesLesson"].as_str().map_or(Value::Null, |l| json!({"layer": target_ref, "line": l}));
                let place = it["target"].as_str().unwrap_or("project_rules").to_owned();
                super::ledger::record(db, &id, &project, &place, "person", "saved", before, json!({"layer": target_ref, "line": lesson}))?;
            }
            // An approved fix took the old line's place: the lesson it corrected is no longer in force.
            if to == "adopted" {
                db.execute(
                    "UPDATE learn_items SET status='retired', retired_at=?2, retire_reason='replaced'
                     WHERE id=(SELECT replaces_item FROM learn_items WHERE id=?1) AND status='adopted'",
                    rusqlite::params![id, now_ms()],
                )?;
            }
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

    #[tokio::test]
    async fn a_full_place_saves_only_by_retiring_a_lesson_in_force_there() {
        let (_tmp, s, db, _) = seed();
        let mut olds = Vec::new();
        for n in 0..items::CAP_MEMORIES {
            let lesson = reflect::Lesson { cue: format!("old cue {n}"), lesson: format!("Old lesson {n}."), evidence: "e".into(), confidence: "high".into(), target: reflect::Target::Memory };
            let id = items::insert(&db, &items::NewItem {
                project: "alpha", scope_kind: "project", scope_id: "alpha", lesson: &lesson, status: "adopted", lint: &[],
                source_session: "chat-0", source_turns: &[], cost_usd: None, now: 1,
            })
            .unwrap();
            // Kept where a real Save keeps it; the memory itself need not exist (Remove tolerates one already gone).
            db.execute("UPDATE learn_items SET adopted_ref=?2 WHERE id=?1", rusqlite::params![id, format!("m-{n:08x}")]).unwrap();
            olds.push(id);
        }
        items::set_locked(&db, &olds[0], true).unwrap();
        let id = proposed(&db, reflect::Target::Memory);
        let full = save(&s, &id, "memory", None, "ppm").await.unwrap_err();
        assert_eq!(full.0, StatusCode::CONFLICT);
        assert!(full.1.contains("Pick one to remove"), "{}", full.1);
        let locked = save_replacing(&s, &id, "memory", None, Some(olds[0].clone()), "ppm").await.unwrap_err();
        assert_eq!(locked.0, StatusCode::BAD_REQUEST, "a locked lesson is never the one removed");
        assert!(save_replacing(&s, &id, "memory", None, Some("li-nope".into()), "ppm").await.is_err());
        assert_eq!(items::get(&db, &id).unwrap().unwrap()["baseRevision"], Value::Null, "a refused Save claims nothing");
        let saved = save_replacing(&s, &id, "memory", None, Some(olds[5].clone()), "ppm").await.unwrap();
        assert_eq!(saved["status"], "adopted");
        let old = items::get(&db, &olds[5]).unwrap().unwrap();
        assert_eq!((old["status"].as_str(), old["retireReason"].as_str()), (Some("retired"), Some("consolidated")));
        assert_eq!(items::adopted_count(&db, "alpha", reflect::Target::Memory, "alpha").unwrap(), items::CAP_MEMORIES);
        // A lesson removed to make room comes back through Restore, like any other.
        assert_eq!(restore(&s, &olds[5]).await.unwrap()["status"], "proposed");
    }

    /// Fix in place (phase D): a memory fix archives the memory it corrects once written; a rules fix swaps the line
    /// in its held change, and the old lesson leaves force only when that change is approved.
    #[tokio::test]
    async fn a_fix_takes_the_place_of_the_lesson_it_corrects() {
        let (_tmp, s, db, project) = seed();
        let old = proposed(&db, reflect::Target::Memory);
        save(&s, &old, "memory", None, "ppm").await.unwrap();
        let fix = proposed(&db, reflect::Target::Memory);
        items::set_replaces(&db, &fix, &old).unwrap();
        assert_eq!(save(&s, &fix, "project_rules", None, "ppm").await.unwrap_err().0, StatusCode::BAD_REQUEST, "kept where the old one is");
        items::set_locked(&db, &old, true).unwrap();
        assert_eq!(save(&s, &fix, "memory", None, "ppm").await.unwrap_err().0, StatusCode::CONFLICT, "a locked lesson is never replaced");
        items::set_locked(&db, &old, false).unwrap();
        assert_eq!(save(&s, &fix, "memory", Some("Take the 12G lock first.".into()), "ppm").await.unwrap()["status"], "adopted");
        let gone = items::get(&db, &old).unwrap().unwrap();
        assert_eq!((gone["status"].as_str(), gone["retireReason"].as_str()), (Some("retired"), Some("replaced")));

        crate::basic::settings_store::put(&db, "agent_org", &json!({"enabled": true})).unwrap();
        let key = project.to_string_lossy().to_string();
        db.execute("INSERT INTO org_rules(scope_kind,scope_id,approved,accepted,updated_at) VALUES('project',?1,'- Be brief\n- Take the lock first.\n','- Be brief\n- Take the lock first.\n',1)", [&key]).unwrap();
        let line = proposed(&db, reflect::Target::ProjectRules);
        items::transition(&db, &line, &["proposed"], "adopted", 2, &[("target", json!("project_rules"))]).unwrap();
        let rules_fix = proposed(&db, reflect::Target::ProjectRules);
        items::set_replaces(&db, &rules_fix, &line).unwrap();
        save(&s, &rules_fix, "project_rules", Some("Take the 12G lock first.".into()), "ppm").await.unwrap();
        let held: String = db.query_row("SELECT proposed FROM org_rules WHERE scope_kind='project'", [], |r| r.get(0)).unwrap();
        assert_eq!(held, "- Be brief\n- Take the 12G lock first.\n");
        assert_eq!(items::get(&db, &line).unwrap().unwrap()["status"], "adopted", "in force until the card is approved");
        db.execute("UPDATE org_rules SET approved=proposed, accepted=proposed, proposed=NULL, pending_hash=NULL WHERE scope_kind='project'", []).unwrap();
        reconcile(&db).unwrap();
        assert_eq!(items::get(&db, &rules_fix).unwrap().unwrap()["status"], "adopted");
        let replaced = items::get(&db, &line).unwrap().unwrap();
        assert_eq!((replaced["status"].as_str(), replaced["retireReason"].as_str()), (Some("retired"), Some("replaced")));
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
    /// Phase D: a lesson for a project skill is added to its lessons file (SKILL.md pointed at it once), a patch
    /// replaces its one sentence in SKILL.md, refused when that sentence is no longer there exactly once; Remove
    /// undoes each, and a patch goes nowhere else.
    #[tokio::test]
    async fn a_skill_lesson_is_added_or_patched_in_place_and_removed_again() {
        let (_tmp, s, db, project) = seed();
        std::fs::create_dir_all(project.join(".git")).unwrap();
        let dir = project.join(".claude/skills/deploy");
        std::fs::create_dir_all(&dir).unwrap();
        let original = "---\nname: deploy\ndescription: Ship\n---\n# Deploy\nRun make ship.\n";
        std::fs::write(dir.join("SKILL.md"), original).unwrap();
        let md = dir.join("SKILL.md").canonicalize().unwrap().to_string_lossy().to_string();

        let add = proposed(&db, reflect::Target::Skill);
        items::set_skill(&db, &add, "deploy", &md, None).unwrap();
        assert_eq!(cards::item_targets(&db, &items::get(&db, &add).unwrap().unwrap()), vec!["skill", "memory"]);
        assert_eq!(save(&s, &add, "skill", None, "ppm").await.unwrap()["status"], "adopted");
        let lessons = std::fs::read_to_string(dir.join("references/ppm-lessons.md")).unwrap();
        assert!(lessons.ends_with("- Take the lock first.\n"), "{lessons}");
        let pointed = std::fs::read_to_string(&md).unwrap();
        assert!(pointed.starts_with(original.trim_end()) && pointed.contains(super::super::skills::LESSONS_FILE), "{pointed}");

        let patch = proposed(&db, reflect::Target::Skill);
        db.execute("UPDATE learn_items SET lesson='Run make ship from the repo root.' WHERE id=?1", [&patch]).unwrap();
        items::set_skill(&db, &patch, "deploy", &md, Some("Run make ship.")).unwrap();
        assert_eq!(cards::item_targets(&db, &items::get(&db, &patch).unwrap().unwrap()), vec!["skill"], "a patch goes to its skill only");
        assert_eq!(save(&s, &patch, "memory", None, "ppm").await.unwrap_err().0, StatusCode::BAD_REQUEST);
        // Someone edits the sentence meanwhile: read before write refuses, and the claim is let go.
        std::fs::write(&md, pointed.replace("Run make ship.", "Run make ship now.")).unwrap();
        assert_eq!(save(&s, &patch, "skill", None, "ppm").await.unwrap_err().0, StatusCode::CONFLICT);
        assert_eq!(items::get(&db, &patch).unwrap().unwrap()["status"], "proposed");
        std::fs::write(&md, &pointed).unwrap();
        assert_eq!(save(&s, &patch, "skill", None, "ppm").await.unwrap()["status"], "adopted");
        assert!(std::fs::read_to_string(&md).unwrap().contains("Run make ship from the repo root.\n"));

        retire(&s, &patch, "user").await.unwrap();
        assert_eq!(std::fs::read_to_string(&md).unwrap(), pointed, "the patched sentence is back");
        retire(&s, &add, "user").await.unwrap();
        // Its last lesson gone: the skill is back to what the save found, byte for byte (no lessons file, no pointer).
        assert!(!dir.join("references").exists());
        assert_eq!(std::fs::read_to_string(&md).unwrap(), original);
        assert_eq!(restore(&s, &add).await.unwrap()["status"], "proposed", "Restore offers it again");
    }
    /// Phase D5: every Save and Remove is in the ledger with its before and after, and each newest change has an Undo:
    /// undoing the Save takes the memory out, undoing that removal brings the same memory back.
    #[tokio::test]
    async fn the_ledger_records_each_change_and_undoes_the_newest() {
        let (tmp, s, db, _) = seed();
        let id = proposed(&db, reflect::Target::Memory);
        let saved = save(&s, &id, "memory", None, "ppm").await.unwrap();
        let rid = saved["adoptedRef"].as_str().unwrap().to_owned();
        let rows = super::super::ledger::list(&db, Some("alpha"), None, 10).unwrap();
        assert_eq!((rows[0]["action"].as_str(), rows[0]["by"].as_str(), rows[0]["place"].as_str()), (Some("saved"), Some("person"), Some("memory")));
        assert_eq!(rows[0]["after"]["memory"], rid.as_str());
        let undo_save = rows[0]["id"].as_i64().unwrap();
        super::super::ledger::undo(&s, undo_save).await.unwrap();
        assert_eq!(items::get(&db, &id).unwrap().unwrap()["status"], "retired");
        let archived = |root: &std::path::Path| walk(root).iter().any(|f| std::fs::read_to_string(f).is_ok_and(|t| t.contains("archived: true")));
        assert!(archived(&tmp.path().join("memory")), "undoing the Save archived the memory");
        assert!(super::super::ledger::undo(&s, undo_save).await.is_err(), "undone once");
        let rows = super::super::ledger::list(&db, Some("alpha"), None, 10).unwrap();
        assert_eq!((rows[0]["action"].as_str(), rows[0]["before"]["lesson"].as_str()), (Some("removed"), Some("Take the lock first.")));
        super::super::ledger::undo(&s, rows[0]["id"].as_i64().unwrap()).await.unwrap();
        let back = items::get(&db, &id).unwrap().unwrap();
        assert_eq!((back["status"].as_str(), back["adoptedRef"].as_str()), (Some("adopted"), Some(rid.as_str())));
        assert!(!archived(&tmp.path().join("memory")), "the same memory, out of the archive");
        assert_eq!(super::super::ledger::list(&db, Some("alpha"), None, 10).unwrap()[0]["action"], "restored");
    }
}
