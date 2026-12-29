//! Proposals: kept, saved into memory, taken back, and shown on one card a day.

use super::{clean, collect::Turn, review, state::State, Deps, Report, TURN_TRIES};
use crate::assistant::card_store::{self, NewCardRow};
use crate::assistant::telegram::ports::BoxFut;
use crate::memory::store;
use crate::Server;
use serde_json::{json, Value};
use std::path::Path;

/// Whether memory already holds this.
pub(crate) trait Checker: Send + Sync {
    fn duplicate(&self, project_path: String, entry: review::Entry) -> BoxFut<Result<bool, String>>;
}

pub(crate) struct Index {
    pub server: Server,
    pub ai: Value,
}

impl Checker for Index {
    fn duplicate(&self, project_path: String, entry: review::Entry) -> BoxFut<Result<bool, String>> {
        let (s, ai) = (self.server.clone(), self.ai.clone());
        Box::pin(async move {
            let asked = json!({"projectPath": project_path, "scope": "project", "name": entry.name, "description": entry.description, "body": entry.body});
            Ok(s.memory_host.similar(&s, &ai, asked).await?.as_array().is_some_and(|a| !a.is_empty()))
        })
    }
}

/// Keeps the entries of one turn and marks the turn read, together.
pub(crate) async fn propose(s: &Server, state: &State, deps: &Deps, turn: &Turn, input: &review::Input, entries: Vec<review::Entry>) -> Result<Vec<i64>, String> {
    let mut ready = Vec::new();
    for mut entry in entries {
        // The model's words are cleaned again before they are kept.
        for field in [&mut entry.name, &mut entry.description, &mut entry.body] {
            *field = clean::clean(s, &turn.session, field);
        }
        let quote = input.confirmed(entry.quote.as_deref());
        let project = turn.project_path.clone();
        let evidence = match entry.evidence.clone() {
            Some(cited) => tokio::task::spawn_blocking(move || crate::memory::provenance::found(Path::new(&project), &cited).then_some(cited))
                .await
                .map_err(|e| e.to_string())?,
            None => None,
        };
        let lesson = crate::learn::reflect::Lesson {
            cue: format!("{}. {}", entry.name, entry.description),
            lesson: entry.body.clone(),
            evidence: quote.clone().unwrap_or_default(),
            confidence: String::new(),
            target: crate::learn::reflect::Target::Memory,
        };
        let hits = crate::learn::lint::lint(&lesson, &[]);
        let blocked = hits.iter().any(|h| h.code == "secret" || h.code == "hard_limit");
        // A reason can quote the text it refused, so a blocked entry keeps the codes only.
        let mut warnings: Vec<String> = hits.into_iter().map(|h| if blocked { h.code.to_owned() } else { h.reason }).collect();
        // A blocked entry goes nowhere, the duplicate check's embedding call included.
        if !blocked {
            match deps.checker.duplicate(turn.project_path.clone(), entry.clone()).await {
                Ok(true) => continue,
                Ok(false) => {}
                Err(e) => {
                    log_warn!("memory-job", "duplicate check: {e}");
                    warnings.insert(0, "Not checked against what memory already holds.".to_owned());
                }
            }
        }
        ready.push((entry, quote, evidence, warnings, blocked));
    }
    let db = state.db();
    let tx = db.unchecked_transaction().map_err(|e| e.to_string())?;
    let mut ids = Vec::new();
    for (entry, quote, evidence, warnings, blocked) in ready {
        // A blocked entry's text is not kept.
        let kept = |text: String| if blocked { String::new() } else { text };
        let (name, description, body) = (kept(entry.name), kept(entry.description), kept(entry.body));
        let n = tx
            .execute(
                "INSERT OR IGNORE INTO proposals(session,turn,project,project_path,name,description,ty,body,quote,evidence,warnings,status,created,day,decided)
                 VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15)",
                rusqlite::params![
                    turn.session,
                    turn.turn,
                    turn.project,
                    turn.project_path,
                    name,
                    description,
                    entry.ty,
                    body,
                    quote.filter(|_| !blocked),
                    evidence.filter(|_| !blocked),
                    serde_json::to_string(&warnings).unwrap_or_default(),
                    if blocked { "blocked" } else { "proposed" },
                    deps.now,
                    deps.day,
                    blocked.then_some(deps.now),
                ],
            )
            .map_err(|e| e.to_string())?;
        if n == 1 && !blocked {
            ids.push(tx.last_insert_rowid());
        }
    }
    tx.execute("INSERT OR IGNORE INTO done(session,turn,outcome,at) VALUES(?1,?2,'read',?3)", rusqlite::params![turn.session, turn.turn, deps.now])
        .map_err(|e| e.to_string())?;
    tx.commit().map_err(|e| e.to_string())?;
    Ok(ids)
}

fn saved_body(p: &super::state::Proposal) -> String {
    match &p.quote {
        Some(q) => format!("{}\n\nConfirmed by the user: \"{q}\"", p.body),
        None => p.body.clone(),
    }
}

async fn written(s: &Server, project_path: &str) {
    let ai = crate::api::db(s.clone(), |db| Ok(crate::chat::prepare::config(db)?)).await.unwrap_or_else(|_| json!({}));
    if let Err(e) = s.memory_host.written(s, &ai, "project", Some(project_path)).await {
        log_warn!("memory-job", "after a memory write: {e}");
    }
}

/// Saves a waiting proposal as a project memory. By the job when the person's words confirm it, else by the person.
pub(crate) async fn keep(s: &Server, state: &State, id: i64, now: i64) -> Result<(), String> {
    let p = state.proposal(id)?.ok_or("No such proposal.")?;
    // Said before the write, so a stop between the two is found and settled at the next run.
    if !state.step(id, "proposed", "saving", now)? {
        return Err("This proposal was already decided.".into());
    }
    let root = s.home.join("memory");
    let (project_path, name, description, ty, body, chat, evidence) =
        (p.project_path.clone(), p.name.clone(), p.description.clone(), p.ty.clone(), saved_body(&p), p.session.clone(), p.evidence.clone());
    let done = tokio::task::spawn_blocking(move || {
        let input = store::Input {
            id: None,
            scope: "project",
            project_path: Some(&project_path),
            name: &name,
            description: &description,
            ty: &ty,
            body: &body,
            chat: Some(&chat),
            by_person: true,
            evidence: evidence.as_deref(),
        };
        store::write_tool(&root, &input, None).map(|r| r.0).map_err(|e| e.message().to_owned())
    })
    .await
    .map_err(|e| e.to_string())?;
    match done {
        Ok(record) => {
            state.saved_as(id, &record.id, &record.revision, now)?;
            written(s, &p.project_path).await;
            Ok(())
        }
        Err(e) => {
            state.step(id, "saving", "proposed", now)?;
            Err(e)
        }
    }
}

/// Settles a save that was cut off: the entry is there or it is not.
pub(crate) async fn reconcile(s: &Server, state: &State) -> Result<(), String> {
    for p in state.proposals(Some("saving"), 100)? {
        let dir = store::dir(&s.home.join("memory"), "project", Some(&p.project_path)).map_err(|e| e.message().to_owned())?;
        let body = crate::memory::redact::clean(&saved_body(&p)).0;
        let entry = std::fs::read_dir(dir).into_iter().flatten().flatten().find_map(|f| {
            let path = f.path();
            let id = path.file_stem()?.to_str()?.to_owned();
            let record = store::parse(&std::fs::read_to_string(&path).ok()?, &id, "project");
            (record.chat.as_deref() == Some(p.session.as_str()) && record.body.trim() == body.trim()).then_some(record)
        });
        match entry {
            Some(r) => state.saved_as(p.id, &r.id, &r.revision, p.created)?,
            None => drop(state.step(p.id, "saving", "proposed", p.created)?),
        }
    }
    Ok(())
}

/// Takes a saved entry back, unless someone changed it since.
pub(crate) async fn undo(s: &Server, state: &State, id: i64, now: i64) -> Result<(), String> {
    let p = state.proposal(id)?.filter(|p| p.status == "saved").ok_or("Only a saved entry can be undone.")?;
    let memory_id = p.memory_id.clone().ok_or("Only a saved entry can be undone.")?;
    let root = s.home.join("memory");
    let record = store::read(&root, &memory_id, "project", Some(&p.project_path)).map_err(|e| e.message().to_owned())?;
    match record {
        Some(r) if Some(&r.revision) != p.revision.as_ref() => return Err("This memory was changed after the job saved it, so it was left as it is.".into()),
        Some(r) if !r.archived => {
            store::archive_tool(&root, &memory_id, "project", Some(&p.project_path)).map_err(|e| e.message().to_owned())?;
            written(s, &p.project_path).await;
        }
        _ => {}
    }
    state.step(id, "saved", "undone", now)?;
    Ok(())
}

/// One card for the day's new proposals.
pub(crate) async fn card(s: &Server, state: &State, day: &str, ids: &[i64], report: &Report, now: i64) -> Result<(), String> {
    if ids.is_empty() {
        return Ok(());
    }
    let mut names = Vec::new();
    let mut warned = 0;
    for id in ids {
        if let Some(p) = state.proposal(*id)? {
            warned += usize::from(p.status == "proposed" && !p.warnings.is_empty());
            names.push(format!("- {}{}", p.name, if p.status == "saved" { " (saved)" } else { "" }));
        }
    }
    let waiting = state.proposals(Some("proposed"), 1000)?.len();
    let mut body = format!("{}\n\n{waiting} waiting for you in Settings → Memory.", names.join("\n"));
    if warned > 0 {
        body.push_str(&format!("\n{warned} with warnings: read them there before saving."));
    }
    if report.skipped > 0 {
        body.push_str(&format!("\nTurns skipped after {TURN_TRIES} days of failing: {}.", report.skipped));
    }
    if report.left > 0 {
        body.push_str(&format!("\nFinished turns not read yet: {}.", report.left));
    }
    if let Some(ts) = state.get("lost_before")?.and_then(|t| t.parse::<i64>().ok()) {
        let date = chrono::DateTime::from_timestamp_millis(ts).map(|d| d.format("%Y-%m-%d").to_string()).unwrap_or_default();
        body.push_str(&format!("\nSome turns before {date} may have been missed."));
    }
    // Yesterday's card gives way to today's.
    close_card(s, state, now).await?;
    let title = format!("Memory: {} new from your chats", ids.len());
    let payload = json!({"memoryJob": {"day": day, "items": ids}});
    let card = crate::api::db(s.clone(), move |db| {
        let id = card_store::insert(db, &NewCardRow { kind: "lesson", project_key: None, session_id: None, title: &title, body: &body, payload: &payload, wake: "none", at: now })?;
        Ok(card_store::read(db, &id)?)
    })
    .await
    .map_err(|e| e.1)?;
    if let Some(card) = card {
        state.set("card", card["id"].as_str().unwrap_or(""))?;
        card_store::announce(s, &card, true, "created").await;
    }
    // A card whose entries were all saved asks for nothing.
    if waiting == 0 {
        close_card(s, state, now).await?;
    }
    Ok(())
}

/// Closes the day's card once nothing on it waits.
pub(crate) async fn settle_card(s: &Server, state: &State, now: i64) -> Result<(), String> {
    if !state.proposals(Some("proposed"), 1)?.is_empty() {
        return Ok(());
    }
    close_card(s, state, now).await
}

async fn close_card(s: &Server, state: &State, now: i64) -> Result<(), String> {
    let Some(card_id) = state.get("card")?.filter(|id| !id.is_empty()) else { return Ok(()) };
    let moved = crate::api::db(s.clone(), move |db| Ok(card_store::cas(db, &card_id, "open", "answered", None, now)?)).await.map_err(|e| e.1)?;
    if let (true, Some(card)) = (moved.ok, &moved.card) {
        card_store::announce(s, card, moved.waiting_moved, "changed").await;
    }
    state.set("card", "")
}
