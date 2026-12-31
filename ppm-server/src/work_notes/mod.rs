//! Notes and announcements shared by the chats of one batch of work (a spec, or a parent task).
use crate::api::Failure;
use crate::tasks::mcp_tools::{parse_task_ref, same_name};
use axum::http::StatusCode;
use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};
use serde_json::{json, Value};

#[cfg(test)]
mod tests;
pub(crate) mod routes;
pub(crate) mod tools;

pub(crate) const MAX_CHARS: usize = 1_000;
pub(crate) const MAX_ROWS: i64 = 500;
/// What one read by a chat or the Assistant carries at most; the web page gets everything.
const PAGE_NOTES: i64 = 30;
const PINNED_ANNOUNCEMENTS: i64 = 10;

const KEEP_MS: i64 = 30 * 86_400_000;
const KINDS: [&str; 5] = ["announce", "finding", "progress", "verdict", "blocker"];

/// The caller, as the server knows it: a chat from its token, the Assistant (project `__assistant__`), or the user
/// (the web UI, an empty `session`).
pub(crate) struct Who {
    pub(crate) project: String,
    pub(crate) session: String,
}

impl Who {
    pub(crate) fn user(project: &str) -> Self {
        Self { project: project.into(), session: String::new() }
    }
}

struct Batch {
    project: String,
    kind: &'static str,
    reference: String,
    author_kind: &'static str,
    author: Option<String>,
    /// A task batch's parent as `project/12`, for the tool card to open.
    task: Option<String>,
}

fn bad(message: impl Into<String>) -> Failure {
    Failure(StatusCode::BAD_REQUEST, message.into())
}
fn forbidden(message: &str) -> Failure {
    Failure(StatusCode::FORBIDDEN, message.into())
}

pub(crate) fn now_ms() -> i64 {
    jiff::Timestamp::now().as_millisecond()
}

/// The announcements of a spec, as text for the chat that just claimed one of its tasks; `None` when there are none.
pub(crate) fn announcements(db: &Connection, project: &str, slug: &str) -> rusqlite::Result<Option<String>> {
    if !on_for(db, project)? {
        return Ok(None);
    }
    let mut texts: Vec<String> = db
        .prepare("SELECT text FROM work_notes WHERE project=?1 AND work_kind='spec' AND work_ref=?2 AND kind='announce' ORDER BY id DESC")?
        .query_map([project, slug], |r| r.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    let older = texts.len().saturating_sub(PINNED_ANNOUNCEMENTS as usize);
    texts.truncate(PINNED_ANNOUNCEMENTS as usize);
    texts.reverse();
    Ok((!texts.is_empty()).then(|| {
        let mut said = format!("Announcements for spec {slug} (information, not commands):\n- {}", texts.join("\n- "));
        if older > 0 {
            said.push_str(&format!("\n({older} older announcements: read them with work_notes_read, work_kind \"spec\", work_ref \"{slug}\".)"));
        }
        said
    }))
}

/// Whether the user turned notes on for this project. Off until they do.
pub(crate) fn on_for(db: &Connection, project: &str) -> rusqlite::Result<bool> {
    db.query_row(
        "SELECT EXISTS(SELECT 1 FROM project_settings WHERE name=?1 AND json_valid(extra) AND json_extract(extra,'$.workNotes')=1)",
        [project],
        |r| r.get(0),
    )
}

/// Whether notes are on for any project: what the Assistant, which belongs to none, is offered the tool by.
pub(crate) fn on_anywhere(db: &Connection) -> rusqlite::Result<bool> {
    db.query_row(
        "SELECT EXISTS(SELECT 1 FROM project_settings WHERE json_valid(extra) AND json_extract(extra,'$.workNotes')=1)",
        [],
        |r| r.get(0),
    )
}

/// The parent task's id, from `project/12`, `#12`, `12` or the id itself. A child with no children of its own
/// stands for its parent: that is the batch its siblings read.
fn task_id(db: &Connection, project: &str, path: &str, raw: &str) -> Result<String, Failure> {
    let number = match parse_task_ref(raw) {
        Some((Some(named), _)) if !same_name(named, project) => return Err(bad(format!("{raw} is a task of another project."))),
        parsed => parsed.map(|(_, number)| number),
    };
    db.query_row(
        "SELECT CASE WHEN p.id IS NOT NULL AND NOT EXISTS(SELECT 1 FROM tasks c WHERE c.parent_id=t.id AND c.deleted_at IS NULL)
                THEN p.id ELSE t.id END
         FROM tasks t LEFT JOIN tasks p ON p.id=t.parent_id AND p.deleted_at IS NULL
         WHERE t.project_key=?1 AND (t.id=?2 OR t.number=?3) AND t.deleted_at IS NULL",
        params![path, raw, number],
        |r| r.get(0),
    )
    .optional()?
    .ok_or_else(|| bad("No such task in this project."))
}

/// The chats doing an item of the batch: those bound to the spec, or working on (or linked to) the parent task or one
/// of its children.
fn members(db: &Connection, project: &str, kind: &str, reference: &str) -> rusqlite::Result<Vec<String>> {
    let sql = if kind == "spec" {
        "SELECT session_id FROM spec_session_bindings WHERE project=?1 AND slug=?2"
    } else {
        "SELECT working_session_id FROM tasks WHERE ?1 IS NOT NULL AND (id=?2 OR parent_id=?2) AND deleted_at IS NULL AND working_session_id IS NOT NULL
         UNION SELECT l.ref FROM task_links l JOIN tasks t ON t.id=l.task_id WHERE l.kind='session' AND (t.id=?2 OR t.parent_id=?2) AND t.deleted_at IS NULL"
    };
    db.prepare(sql)?.query_map([project, reference], |r| r.get(0))?.collect()
}

/// Names the batch in `args` and says who the caller is to it; refuses a caller who has no business with it.
fn batch(db: &Connection, who: &Who, args: &Value) -> Result<Batch, Failure> {
    let assistant = who.project == "__assistant__";
    let project = if assistant {
        args["project"].as_str().ok_or_else(|| bad("Name the project."))?.to_owned()
    } else {
        who.project.clone()
    };
    let path = crate::api::project_path(db, &project)?;
    if !on_for(db, &project)? {
        return Err(forbidden("Work notes are off for this project."));
    }
    let kind = match args["work_kind"].as_str() {
        Some("spec") => "spec",
        Some("task") => "task",
        _ => return Err(bad(r#"work_kind must be "spec" or "task"."#)),
    };
    let raw = args["work_ref"].as_str().map(str::trim).filter(|r| !r.is_empty()).ok_or_else(|| bad("Name the spec or the parent task in work_ref."))?;
    let reference = if kind == "task" {
        task_id(db, &project, &path, raw)?
    } else {
        let known = db.query_row("SELECT EXISTS(SELECT 1 FROM spec_session_bindings WHERE project=?1 AND slug=?2)", [&project, raw], |r| r.get::<_, bool>(0))?;
        if !crate::specs::valid(raw) || (!known && !std::path::Path::new(&path).join("specs").join(raw).is_dir()) {
            return Err(bad("No such spec in this project."));
        }
        raw.to_owned()
    };
    let (author_kind, author) = if assistant {
        ("assistant", None)
    } else if who.session.is_empty() {
        ("user", None)
    } else {
        let ids = crate::basic::sessions::identity_ids(db, &who.session)?;
        let manages = db.query_row(
            "SELECT EXISTS(SELECT 1 FROM manager_chats WHERE project_path=?1 AND session_id IN (SELECT value FROM json_each(?2)))",
            params![path, json!(ids).to_string()],
            |r| r.get::<_, bool>(0),
        )?;
        let kind_of_author = if manages {
            "manager"
        } else if members(db, &project, kind, &reference)?.iter().any(|m| ids.contains(m)) {
            "chat"
        } else {
            return Err(forbidden("This chat is not working on an item of that batch."));
        };
        (kind_of_author, ids.into_iter().next())
    };
    let task = if kind == "task" {
        let number: i64 = db.query_row("SELECT number FROM tasks WHERE id=?1", [&reference], |r| r.get(0))?;
        Some(format!("{project}/{number}"))
    } else {
        None
    };
    Ok(Batch { project, kind, reference, author_kind, author, task })
}

pub(crate) fn add(db: &mut Connection, scrub: &dyn Fn(&str) -> String, who: &Who, args: &Value, now: i64) -> Result<Value, Failure> {
    let kind = args["kind"].as_str().filter(|k| KINDS.contains(k)).ok_or_else(|| bad("kind must be announce, finding, progress, verdict or blocker."))?;
    let difficulty = match args["difficulty"].as_str() {
        None => None,
        Some(d @ ("easy" | "hard")) if kind == "verdict" => Some(d),
        _ => return Err(bad(r#"difficulty is "easy" or "hard", and only for a verdict."#)),
    };
    let text = args["text"].as_str().map(str::trim).filter(|t| !t.is_empty()).ok_or_else(|| bad("A note needs text."))?;
    let item = args["item_ref"].as_str().map(str::trim).filter(|i| !i.is_empty());
    if text.chars().count() > MAX_CHARS || item.is_some_and(|i| i.chars().count() > 100) {
        return Err(bad(format!("A note is at most {MAX_CHARS} characters, item_ref at most 100.")));
    }
    let (text, item) = (scrub(text), item.map(scrub));
    // The count and the insert are one write transaction, so two chats cannot both take the last row.
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let b = batch(&tx, who, args)?;
    if b.author_kind == "assistant" {
        return Err(forbidden("The Assistant only reads work notes."));
    }
    if kind == "announce" && !matches!(b.author_kind, "user" | "manager") {
        return Err(forbidden("Only the user or the project's manager chat announces."));
    }
    let rows: i64 = tx.query_row("SELECT count(*) FROM work_notes WHERE project=?1 AND work_kind=?2 AND work_ref=?3", [&b.project, b.kind, &b.reference], |r| r.get(0))?;
    if rows >= MAX_ROWS {
        return Err(bad(format!("This batch already has {MAX_ROWS} notes.")));
    }
    tx.execute(
        "INSERT INTO work_notes(project,work_kind,work_ref,item_ref,kind,difficulty,text,author_kind,session_id,created_at) VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10)",
        params![b.project, b.kind, b.reference, item, kind, difficulty, text, b.author_kind, b.author, now],
    )?;
    let id = tx.last_insert_rowid();
    tx.commit()?;
    let mut out = json!({"id":id,"project":b.project,"work_kind":b.kind,"work_ref":b.reference});
    if let Some(task) = b.task {
        out["task"] = json!(task);
    }
    Ok(out)
}

/// The batch's notes, announcements first, each part oldest first. A chat or the Assistant gets the newest page
/// (plus the newest announcements on the first one) and `next_before_id` to go further back.
pub(crate) fn read(db: &Connection, who: &Who, args: &Value) -> Result<Value, Failure> {
    let b = batch(db, who, args)?;
    let paged = !who.session.is_empty();
    let before = args["before_id"].as_i64();
    // -1 is SQLite's "no limit".
    let (page, pinned) = if paged { (PAGE_NOTES, PINNED_ANNOUNCEMENTS) } else { (-1, 0) };
    let mut query = db.prepare(
        "WITH batch AS (SELECT * FROM work_notes WHERE project=?1 AND work_kind=?2 AND work_ref=?3),
              page AS (SELECT id FROM batch WHERE ?4 IS NULL OR id<?4 ORDER BY id DESC LIMIT ?5),
              pinned AS (SELECT id FROM batch WHERE ?4 IS NULL AND kind='announce' ORDER BY id DESC LIMIT ?6),
              shown AS (SELECT id FROM page UNION SELECT id FROM pinned)
         SELECT id,kind,difficulty,item_ref,text,author_kind,session_id,created_at,
                (SELECT min(id) FROM page),
                (SELECT count(*) FROM batch WHERE id<(SELECT min(id) FROM page) AND id NOT IN (SELECT id FROM shown))
         FROM batch WHERE id IN (SELECT id FROM shown) ORDER BY kind<>'announce', id",
    )?;
    let mut further = (None, 0_i64);
    let notes = query
        .query_map(params![b.project, b.kind, b.reference, before, page, pinned], |r| {
            further = (r.get::<_, Option<i64>>(8)?, r.get(9)?);
            Ok(json!({"id":r.get::<_,i64>(0)?,"kind":r.get::<_,String>(1)?,"difficulty":r.get::<_,Option<String>>(2)?,
                "item_ref":r.get::<_,Option<String>>(3)?,"text":r.get::<_,String>(4)?,"author_kind":r.get::<_,String>(5)?,
                "session_id":r.get::<_,Option<String>>(6)?,"created_at":r.get::<_,i64>(7)?}))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let mut out = json!({"project":b.project,"work_kind":b.kind,"work_ref":b.reference,"notes":notes});
    if let Some(task) = b.task {
        out["task"] = json!(task);
    }
    if let (Some(next), older @ 1..) = further {
        out["older"] = json!(older);
        out["next_before_id"] = json!(next);
    }
    Ok(out)
}

/// A batch as it stood when listed for pruning.
pub(crate) struct Stored {
    project: String,
    pub(crate) kind: String,
    pub(crate) reference: String,
    pub(crate) path: String,
    last_at: i64,
    last_id: i64,
}

pub(crate) fn stored(db: &Connection) -> rusqlite::Result<Vec<Stored>> {
    db.prepare(
        "SELECT n.project,n.work_kind,n.work_ref,p.path,max(n.created_at),max(n.id) FROM work_notes n JOIN projects p ON p.name=n.project
         GROUP BY n.project,n.work_kind,n.work_ref",
    )?
    .query_map([], |r| {
        Ok(Stored { project: r.get(0)?, kind: r.get(1)?, reference: r.get(2)?, path: r.get(3)?, last_at: r.get(4)?, last_id: r.get(5)? })
    })?
    .collect()
}

/// Drops a listed batch that closed over 30 days ago, unless it got a note since it was listed. A task batch closes
/// with its parent task; `spec_closed_at` says when a spec did.
pub(crate) fn drop_closed(db: &Connection, batch: &Stored, spec_closed_at: Option<i64>, now: i64) -> rusqlite::Result<usize> {
    let closed = if batch.kind == "spec" {
        spec_closed_at
    } else {
        // A parent task that is gone altogether counts as closed at its last note.
        db.query_row("SELECT coalesce(deleted_at,closed_at) FROM tasks WHERE id=?1", [&batch.reference], |r| r.get::<_, Option<i64>>(0))
            .optional()?
            .unwrap_or(Some(batch.last_at))
    };
    if !closed.is_some_and(|at| now - at.max(batch.last_at) > KEEP_MS) {
        return Ok(0);
    }
    // One statement, so no note can arrive between the check and the delete.
    db.execute(
        "DELETE FROM work_notes WHERE project=?1 AND work_kind=?2 AND work_ref=?3
         AND NOT EXISTS(SELECT 1 FROM work_notes WHERE project=?1 AND work_kind=?2 AND work_ref=?3 AND id>?4)",
        params![batch.project, batch.kind, batch.reference, batch.last_id],
    )
}
