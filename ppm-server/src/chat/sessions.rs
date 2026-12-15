use crate::{api, Server};
use axum::{
    extract::{Path, Query, State},
    routing::get,
    Json, Router,
};
use rusqlite::OptionalExtension;
use serde_json::{json, Value};
use std::collections::HashMap;

pub fn routes() -> Router<Server> {
    Router::new().route("/api/project/{name}/chat/sessions", get(list).post(create))
        .route("/api/project/{name}/chat/sessions/{id}/design", get(design))
        .route("/api/project/{name}/specs/by-session/{id}", get(spec))
}
async fn spec(State(server): State<Server>, Path((name, id)): Path<(String, String)>) -> api::Reply {
    api::db(server, move |db| {
        api::project_path(db, &name)?;
        Ok(api::ok(json!(spec_binding(db, &name, &id)?)))
    }).await
}
/// The spec a chat of `name` drives, by any id the chat has had, and the chat's provider (`row_provider`): a spec names its chats by id only, and a tab opened without the provider would
/// show the chat as Claude's.
fn spec_binding(db: &rusqlite::Connection, name: &str, id: &str) -> rusqlite::Result<Option<Value>> {
    db.query_row(
        "SELECT b.slug,b.task_id,
                coalesce(c.id,a.id,u.id,s.id)
         FROM spec_session_bindings b
         LEFT JOIN chat_sessions s ON s.id=b.session_id
         LEFT JOIN codex_sessions c ON c.id=b.session_id OR c.thread_id=b.session_id
         LEFT JOIN antigravity_sessions a ON a.id=b.session_id OR a.acp_id=b.session_id
         LEFT JOIN cursor_sessions u ON u.id=b.session_id OR u.cli_id=b.session_id
         WHERE b.project=?1 AND (b.session_id=?2 OR c.thread_id=?2 OR c.id=?2 OR a.acp_id=?2 OR a.id=?2 OR u.cli_id=?2 OR u.id=?2)",
        [name, id], |row| Ok(json!({
            "slug": row.get::<_, String>(0)?,
            "taskId": row.get::<_, Option<String>>(1)?,
            // The chat's row, if PPM has one: its provider as PPM recorded it (`recorded_provider`).
            "providerId": row.get::<_, Option<String>>(2)?.map(|chat| crate::basic::sessions::recorded_provider(db, &chat)).transpose()?,
        })),
    ).optional()
}
async fn design(State(server): State<Server>, Path((name, id)): Path<(String, String)>) -> api::Reply {
    let home = server.home.clone();
    api::db(server, move |db| {
        api::chat_project_path(db, &home, &name)?;
        let slug: Option<String> = db.query_row(
            "SELECT design_slug FROM session_designs WHERE session_id=?",
            [id], |row| row.get(0),
        ).optional()?;
        Ok(api::ok(json!({"designSlug": slug})))
    }).await
}
async fn create(
    State(s): State<Server>,
    Path(name): Path<String>,
    crate::body::Body(body, _): crate::body::Body<Value, crate::body::Caught400>,
) -> Result<(axum::http::StatusCode, Json<Value>), api::Failure> {
    let provider = body["providerId"].as_str().filter(|p|!p.is_empty()).unwrap_or("claude");
    let codex=provider=="codex";
    let mock=provider=="mock";
    let cursor=provider=="cursor" && crate::cursor::is_available();
    let antigravity=provider=="antigravity" && crate::antigravity::connection::is_available(Some(&s.home));
    let assistant=name==crate::assistant::sessions::PROJECT;
    if body.get("assistant").is_some_and(|v|v.as_bool()!=Some(assistant)) {
        return Err(api::bad(if assistant {"Every session in the PPM Assistant project is an Assistant session"} else {"Assistant sessions can only be created in the PPM Assistant project"}));
    }
    if assistant && !body["designSlug"].is_null(){return Err(api::bad("An Assistant session cannot be a design session"));}
    let design=body.get("designSlug").filter(|v|!v.is_null()).map(|v|v.as_str().filter(|slug|crate::design_preview::slug_ok(slug)).map(str::to_owned).ok_or_else(||api::bad("Invalid designSlug"))).transpose()?;
    if !codex && !mock && !cursor && !antigravity && provider != "claude" {
        return Err(api::bad(format!("Provider \"{provider}\" not found")));
    }
    if (mock || cursor || antigravity) && design.is_some(){return Err(api::bad(format!("Provider \"{provider}\" does not support design sessions")));}
    if (mock || cursor || antigravity) && assistant{return Err(api::bad(format!("Provider \"{provider}\" does not support PPM Assistant sessions")));}
    if assistant {
        return crate::assistant::sessions::create(s,body["title"].as_str().unwrap_or("New Chat").into(),provider.into()).await;
    }
    let spec = &body["spec"];
    let start_spec = design.is_none() && matches!(spec["kind"].as_str(),Some("quick"|"feature"|"bugfix"));
    let spec_title = spec["title"].as_str().map(str::trim).filter(|s|!s.is_empty())
        .or_else(||body["title"].as_str().filter(|s|!s.is_empty())).unwrap_or("Spec")
        .chars().take(120).collect::<String>();
    let spec_options = json!({"kind":spec["kind"],"checks":spec["checks"],"workflow":spec["workflow"]});
    let title = body["title"].as_str().unwrap_or("New Chat").to_owned();
    let claude = provider=="claude";
    api::db(s.clone(),move|db|{
        let path=api::project_path(db,&name)?;
        let tx=db.transaction()?;
        // A new Claude chat (not a design one) takes the CLI prewarmed for its project, if one waits (`adoptWarmSpare`).
        let warm=(claude && design.is_none()).then(||crate::chat::claude_spare::spares().claim(&path)).flatten();
        let (id, created)=insert_session_as(&tx,&name,&title,codex,warm.unwrap_or_else(||uuid::Uuid::new_v4().to_string()))?;
        if let Some(slug)=design{tx.execute("INSERT INTO session_designs(session_id,design_slug) VALUES(?,?)",rusqlite::params![id,slug])?;}
        let provider=if codex{"codex"}else if mock{"mock"}else if cursor{"cursor"}else if antigravity{"antigravity"}else{"claude"};
        if mock || cursor || antigravity {tx.execute("INSERT INTO other_chat_providers(id,provider) VALUES(?,?)",rusqlite::params![id,provider])?;}
        if cursor {tx.execute("INSERT INTO cursor_sessions(id) VALUES(?)",[&id])?;}
        if antigravity {tx.execute("INSERT INTO antigravity_sessions(id) VALUES(?)",[&id])?;}
        if let Some(account)=body["accountId"].as_str(){let _=crate::accounts::bind(&tx,&id,provider,account);}
        tx.commit()?;
        let mut created_session=json!({"id":id,"providerId":provider,"title":title,"projectName":name,"projectPath":path,"createdAt":created});
        if mock {created_session.as_object_mut().unwrap().remove("projectPath");}
        if start_spec {
            let mut options=spec_options;
            options["sessionId"]=json!(id);
            if let Ok(view)=crate::specs::create_in_project(db,&s,&name,&path,&options,&spec_title) {
                created_session["spec"]=json!({"slug":view["slug"]});
            }
        }
        Ok((axum::http::StatusCode::CREATED,api::ok(created_session)))
    }).await
}
/// ECMAScript `WhiteSpace` + `LineTerminator` code points trimmed by JS `String.prototype.trim` /
/// `trimStart`. Differs from Rust's `char::is_whitespace`: includes U+FEFF (BOM) and excludes U+0085 (NEL).
pub(crate) fn is_ecmascript_whitespace(c: char) -> bool {
    matches!(
        c,
        '\u{0009}'..='\u{000D}'
            | '\u{0020}'
            | '\u{00A0}'
            | '\u{1680}'
            | '\u{2000}'..='\u{200A}'
            | '\u{2028}'
            | '\u{2029}'
            | '\u{202F}'
            | '\u{205F}'
            | '\u{3000}'
            | '\u{FEFF}'
    )
}

/// Character-safe fallback title for an Antigravity session ID (`Antigravity <first 8 chars>`).
pub(crate) fn antigravity_default_title(id: &str) -> String {
    let prefix: String = id.chars().take(8).collect();
    format!("Antigravity {prefix}")
}

/// Strips a leading `<ppm-shared-context>...</ppm-shared-context>` wrapper from a session title,
/// mirroring TS `src/shared/provider-context.ts:sessionTitleWithoutContext`.
pub(crate) fn session_title_without_context(title: &str) -> String {
    const START: &str = "<ppm-shared-context>";
    const END: &str = "</ppm-shared-context>";
    let trimmed = title.trim_start_matches(is_ecmascript_whitespace);
    if !trimmed.starts_with(START) {
        return title.to_owned();
    }
    match trimmed.find(END) {
        None => String::new(),
        Some(end) => trimmed[end + END.len()..]
            .trim_matches(is_ecmascript_whitespace)
            .to_owned(),
    }
}

fn lookup_disk_meta(
    db: &rusqlite::Connection,
    sid: &str,
) -> rusqlite::Result<(Option<String>, bool, Value, Option<String>)> {
    let title: Option<String> = db
        .query_row(
            "SELECT title FROM session_titles WHERE session_id=?1",
            [sid],
            |r| r.get(0),
        )
        .optional()?;
    let pinned: bool = db.query_row(
        "SELECT EXISTS(SELECT 1 FROM session_pins WHERE session_id=?1)",
        [sid],
        |r| r.get(0),
    )?;
    let tag = db
        .query_row(
            "SELECT json_object('id',t.id,'name',t.name,'color',t.color)
             FROM session_tags stg JOIN project_tags t ON t.id=stg.tag_id
             WHERE stg.session_id=?1",
            [sid],
            |r| r.get::<_, String>(0),
        )
        .optional()?
        .and_then(|t| serde_json::from_str::<Value>(&t).ok())
        .unwrap_or(Value::Null);
    let archive: Option<String> = db
        .query_row(
            "SELECT state FROM session_archive WHERE session_id=?1",
            [sid],
            |r| r.get(0),
        )
        .optional()?;
    Ok((title, pinned, tag, archive))
}

struct DbSessionRow {
    live_id: String,
    st_title: Option<String>,
    base_title: String,
    created_at: String,
    pinned: bool,
    tag: Value,
    archive: Option<String>,
    provider: String,
    rowid: i64,
    backing_path: Option<String>,
    /// The id PPM gave the chat (`chat_sessions.id`): a Codex chat's trace is kept under it, not under its thread id.
    orig_id: String,
}

struct ListedRow {
    pinned: bool,
    created_at: String,
    rowid: i64,
    title: String,
    json: Value,
    /// When the chat was last active, in ms: its transcript's mtime (the reference's `updatedAt`), else its creation time.
    activity: Option<i64>,
}

/// Each listed chat's last turn end in the session trace, by its live id and by the id PPM gave it. Read only (a list
/// never creates the trace), and nothing when the trace cannot be read: the rows then fall back to the transcript.
fn trace_turn_ends(home: &std::path::Path, rows: &[DbSessionRow]) -> HashMap<String, i64> {
    let path = home.join("session-trace.db");
    if rows.is_empty() || !path.is_file() {
        return HashMap::new();
    }
    let flags = rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX;
    let Ok(db) = rusqlite::Connection::open_with_flags(&path, flags) else { return HashMap::new() };
    let _ = db.busy_timeout(std::time::Duration::from_millis(500));
    let mut ids: Vec<&str> = Vec::with_capacity(rows.len() * 2);
    for r in rows {
        ids.push(&r.live_id);
        if r.orig_id != r.live_id {
            ids.push(&r.orig_id);
        }
    }
    crate::session_trace::turn_ends_of(&db, &ids).unwrap_or_default()
}

/// A time in ms as the list writes its dates (`2026-12-15T06:54:35.770Z`).
fn iso_ms(ms: i64) -> Option<String> {
    chrono::DateTime::from_timestamp_millis(ms).map(|t| t.to_rfc3339_opts(chrono::SecondsFormat::Millis, true))
}

/// The reference's `updatedAt ?? createdAt` as a time: the transcript's modification time when there is one.
fn activity_ms(created_at: &str, transcript: Option<&std::path::Path>) -> Option<i64> {
    transcript
        .and_then(|p| std::fs::metadata(p).ok()?.modified().ok())
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .and_then(|d| i64::try_from(d.as_millis()).ok())
        .or_else(|| created_at.parse::<jiff::Timestamp>().ok().map(|t| t.as_millisecond()))
}

/// The reference's `sessionSpawnLinks`: every listed row gets `spawnedBy` (the chat whose AI opened it, by the id that
/// chat goes by) and `parentTitle` (its saved title, else its title on this page, else null), both null when nobody
/// opened it. The Chat History tree folds a chat under its creator by these two fields. `page_titles` is every listed
/// chat's title before edit trees collapse and search filters, as the reference's `pageTitles` is: a creator a search
/// hid is still named.
fn add_spawn_links(
    db: &rusqlite::Connection,
    name: &str,
    page_titles: &HashMap<String, String>,
    rows: &mut [Value],
) -> Result<(), api::Failure> {
    let mut query = db.prepare(
        "SELECT coalesce(c.thread_id,ag.acp_id,cur.cli_id,s.id),
            coalesce(pc.thread_id,pag.acp_id,pcur.cli_id,p.parent),
            (SELECT title FROM session_titles WHERE session_id=coalesce(pc.thread_id,pag.acp_id,pcur.cli_id,p.parent))
            FROM chat_spawns p
            JOIN chat_sessions s ON s.id=p.child
            LEFT JOIN codex_sessions c ON c.id=s.id
            LEFT JOIN antigravity_sessions ag ON ag.id=s.id
            LEFT JOIN cursor_sessions cur ON cur.id=s.id
            LEFT JOIN codex_sessions pc ON pc.id=p.parent
            LEFT JOIN antigravity_sessions pag ON pag.id=p.parent
            LEFT JOIN cursor_sessions pcur ON pcur.id=p.parent
            WHERE coalesce(s.project,CASE WHEN s.id IN (SELECT id FROM internal_chats) THEN '__internal__' ELSE '__assistant__' END)=?1",
    )?;
    let links: HashMap<String, (String, Option<String>)> = query
        .query_map([name], |r| Ok((r.get(0)?, (r.get(1)?, r.get(2)?))))?
        .collect::<Result<_, _>>()?;
    for row in rows.iter_mut() {
        let link = row["id"].as_str().and_then(|id| links.get(id));
        let (spawned_by, parent_title) = match link {
            Some((parent, saved)) => (
                json!(parent),
                saved
                    .as_ref()
                    .or_else(|| page_titles.get(parent))
                    .map_or(Value::Null, |t| json!(t)),
            ),
            None => (Value::Null, Value::Null),
        };
        row["spawnedBy"] = spawned_by;
        row["parentTitle"] = parent_title;
    }
    Ok(())
}

pub(crate) fn list_sessions_inner(
    db: &rusqlite::Connection,
    home: &std::path::Path,
    name: &str,
    provider_filter: Option<&str>,
    search_q: &str,
    limit: usize,
    offset: usize,
    claude_base_override: Option<&std::path::Path>,
) -> Result<Value, api::Failure> {
    let path = api::chat_project_path(db, home, name)?;
    let mut query = db.prepare(
        "SELECT coalesce(c.thread_id,ag.acp_id,cur.cli_id,s.id),
            st.title,
            coalesce(a.title,s.title),
            s.created,
            EXISTS(SELECT 1 FROM session_pins p WHERE p.session_id=coalesce(c.thread_id,ag.acp_id,cur.cli_id,s.id)),
            (SELECT json_object('id',t.id,'name',t.name,'color',t.color) FROM session_tags stg JOIN project_tags t ON t.id=stg.tag_id WHERE stg.session_id=coalesce(c.thread_id,ag.acp_id,cur.cli_id,s.id)),
            (SELECT state FROM session_archive ar WHERE ar.session_id=coalesce(c.thread_id,ag.acp_id,cur.cli_id,s.id)),
            coalesce(a.provider,''),
            s.rowid,
            bp.path,
            s.id
            FROM chat_sessions s
            LEFT JOIN assistant_sessions a ON a.id=s.id
            LEFT JOIN codex_sessions c ON s.id=c.id
            LEFT JOIN antigravity_sessions ag ON s.id=ag.id
            LEFT JOIN cursor_sessions cur ON s.id=cur.id
            LEFT JOIN session_titles st ON st.session_id=coalesce(c.thread_id,ag.acp_id,cur.cli_id,s.id)
            LEFT JOIN chat_session_backing_paths bp ON bp.id=s.id
            WHERE coalesce(s.project,CASE WHEN s.id IN (SELECT id FROM internal_chats) THEN '__internal__' ELSE '__assistant__' END)=?1
            ORDER BY 5 DESC,s.created DESC,s.rowid DESC",
    )?;
    let db_rows: Vec<DbSessionRow> = query
        .query_map(rusqlite::params![name], |r| {
            let tag = r
                .get::<_, Option<String>>(5)?
                .and_then(|t| serde_json::from_str::<Value>(&t).ok())
                .unwrap_or(Value::Null);
            Ok(DbSessionRow {
                live_id: r.get(0)?,
                st_title: r.get(1)?,
                base_title: r.get::<_, Option<String>>(2)?.unwrap_or_default(),
                created_at: r.get(3)?,
                pinned: r.get(4)?,
                tag,
                archive: r.get(6)?,
                // An Assistant session says its provider itself; any other chat's is the one PPM recorded for it, as recorded.
                provider: match r.get::<_, String>(7)? {
                    own if !own.is_empty() => own,
                    _ => crate::basic::sessions::recorded_provider(db, &r.get::<_, String>(10)?)?,
                },
                rowid: r.get(8)?,
                backing_path: r.get::<_, Option<String>>(9)?.filter(|p| !p.is_empty()),
                orig_id: r.get(10)?,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?
        .into_iter()
        .filter(|r| provider_filter.is_none_or(|wanted| wanted == r.provider))
        .collect();

    // When each chat's last turn ended, from the session trace in one statement for the whole list.
    let turn_ends = trace_turn_ends(home, &db_rows);

    let has_claude = db_rows.iter().any(|r| r.provider == "claude");
    let has_codex = db_rows.iter().any(|r| r.provider == "codex");
    let list_claude_disk = matches!(provider_filter, None | Some("claude")); // provider-lint: allow(only Claude chats are listed from transcripts on disk)
    let claude_base: Option<std::path::PathBuf> = if has_claude || list_claude_disk {
        claude_base_override
            .map(std::path::Path::to_path_buf)
            .or_else(crate::platform::claude_config_dir)
    } else {
        None
    };
    let mut claude_dir_cache: HashMap<String, Option<std::path::PathBuf>> = HashMap::new();
    let resolve_claude_dir = |cache: &mut HashMap<String, Option<std::path::PathBuf>>,
                              p: &str|
     -> Option<std::path::PathBuf> {
        cache
            .entry(p.to_owned())
            .or_insert_with(|| {
                claude_base
                    .as_deref()
                    .map(|base| super::history::project_transcript_dir_in(base, p))
            })
            .clone()
    };

    let norm_primary_cwd = has_codex.then(|| super::rollout::normalize_cwd_for_match(&path));
    let codex_rollouts = if has_codex {
        let mut cwds: Vec<&str> = vec![path.as_str()];
        for row in &db_rows {
            if row.provider == "codex" {
                if let Some(ref bp) = row.backing_path {
                    if !cwds.contains(&bp.as_str()) {
                        cwds.push(bp.as_str());
                    }
                }
            }
        }
        Some(super::rollout::index_rollouts_for_cwds(home, &cwds))
    } else {
        None
    };

    let list_ag_disk = name != crate::assistant::sessions::PROJECT
        && matches!(provider_filter, None | Some("antigravity"));
    let (ag_disk, ag_excluded) = if list_ag_disk {
        crate::antigravity::history::list_disk_sessions_for_project(db, home, &path)
    } else {
        (Vec::new(), std::collections::HashSet::new())
    };
    let ag_disk_titles: HashMap<&str, &str> = ag_disk
        .iter()
        .map(|(sid, title, _, _)| (sid.as_str(), title.as_str()))
        .collect();
    let mut ag_brain_dirs: Option<Vec<std::path::PathBuf>> = None;

    let mut seen = std::collections::HashSet::<String>::new();
    let mut items = Vec::<ListedRow>::new();
    for row in db_rows {
        if seen.contains(&row.live_id) {
            continue;
        }
        let st_title = row
            .st_title
            .as_deref()
            .filter(|t| !t.trim_matches(is_ecmascript_whitespace).is_empty())
            .map(str::to_owned);
        let mut transcript_file: Option<std::path::PathBuf> = None;
        let raw_title = match row.provider.as_str() {
            "claude" => {
                if uuid::Uuid::parse_str(&row.live_id).is_err() {
                    continue;
                }
                let file_name = format!("{}.jsonl", row.live_id);
                let projects_root = claude_base.as_deref().map(|b| b.join("projects"));
                // With the SDK host on, a transcript is read by path as TS reads it (symlinks followed, no check).
                let exists = |p: &std::path::PathBuf| {
                    if super::sdk_host::enabled() {
                        p.is_file()
                    } else {
                        super::history::open_claude_transcript_safe(p, projects_root.as_deref()).is_some()
                    }
                };
                let mut found_dir = path.as_str();
                let mut found_jsonl =
                    resolve_claude_dir(&mut claude_dir_cache, &path).map(|d| d.join(&file_name)).filter(exists);
                if found_jsonl.is_none() {
                    if let Some(ref bp) = row.backing_path {
                        if bp != &path {
                            found_dir = bp.as_str();
                            found_jsonl =
                                resolve_claude_dir(&mut claude_dir_cache, bp).map(|d| d.join(&file_name)).filter(exists);
                        }
                    }
                }
                if found_jsonl.is_none() {
                    // A chat that ran in one of the project's worktrees keeps its transcript under the worktree's folder.
                    found_jsonl = resolve_claude_dir(&mut claude_dir_cache, &path)
                        .and_then(|d| super::session_worktree::transcript_in_worktrees(&d, &row.live_id))
                        .filter(exists);
                }
                let Some(jsonl) = found_jsonl else {
                    continue;
                };
                transcript_file = Some(jsonl.clone());
                st_title
                    .or_else(|| super::history::claude_transcript_title(Some(found_dir), &jsonl))
                    .or_else(|| {
                        let t = row.base_title.trim();
                        (!t.is_empty() && t != "New Chat").then(|| row.base_title.clone())
                    })
                    .unwrap_or_else(|| "Chat".into())
            }
            "codex" => {
                let rollouts = codex_rollouts.as_ref();
                let rollout_path = rollouts
                    .and_then(|m| {
                        norm_primary_cwd
                            .as_ref()
                            .and_then(|nc| m.get(&(nc.clone(), row.live_id.clone())))
                    })
                    .or_else(|| {
                        let bp = row.backing_path.as_deref()?;
                        let nc = super::rollout::normalize_cwd_for_match(bp);
                        rollouts.and_then(|m| m.get(&(nc, row.live_id.clone())))
                    });
                let Some(rollout_path) = rollout_path else {
                    continue;
                };
                transcript_file = Some(rollout_path.clone());
                st_title
                    .or_else(|| super::rollout::read_rollout_title(rollout_path))
                    .unwrap_or_else(|| "Codex session".into())
            }
            "antigravity" => {
                if !ag_disk_titles.contains_key(row.live_id.as_str())
                    && ag_excluded.contains(&row.live_id.to_ascii_lowercase())
                {
                    continue;
                }
                st_title
                    .or_else(|| ag_disk_titles.get(row.live_id.as_str()).map(|s| (*s).to_owned()))
                    .or_else(|| {
                        let dirs = ag_brain_dirs.get_or_insert_with(|| {
                            crate::antigravity::history::all_brain_dirs(db, home)
                        });
                        crate::antigravity::history::extract_session_title_from_dirs(
                            dirs,
                            &row.live_id,
                        )
                    })
                    .or_else(|| {
                        let t = row.base_title.trim();
                        (!t.is_empty() && t != "New Chat").then(|| row.base_title.clone())
                    })
                    .unwrap_or_else(|| antigravity_default_title(&row.live_id))
            }
            _ => st_title.unwrap_or_else(|| row.base_title.clone()),
        };
        seen.insert(row.live_id.clone());
        let title = session_title_without_context(&raw_title);
        let activity = activity_ms(&row.created_at, transcript_file.as_deref());
        let ended = [&row.live_id, &row.orig_id].iter().filter_map(|id| turn_ends.get(id.as_str())).max().copied();
        let json_row = json!({
            "id": row.live_id,
            "providerId": row.provider,
            "title": title,
            "projectName": name,
            "projectPath": path,
            "createdAt": row.created_at,
            "updatedAt": ended.or(activity).and_then(iso_ms),
            "pinned": row.pinned,
            "tag": row.tag,
            "archive": row.archive,
        });
        items.push(ListedRow {
            pinned: row.pinned,
            created_at: row.created_at,
            rowid: row.rowid,
            title,
            json: json_row,
            activity,
        });
    }

    if list_claude_disk {
        if let Some(cdir) = resolve_claude_dir(&mut claude_dir_cache, &path) {
            let disk = if super::sdk_host::enabled() {
                super::history::list_project_claude_sessions(&path, &cdir)
            } else {
                super::history::list_disk_claude_sessions(&cdir)
            };
            for (sid, disk_title, created_at) in disk {
                if !seen.insert(sid.clone()) {
                    continue;
                }
                let (st_title, pinned, tag, archive) = lookup_disk_meta(db, &sid)?;
                let raw_title = st_title
                    .filter(|t| !t.trim_matches(is_ecmascript_whitespace).is_empty())
                    .unwrap_or(disk_title);
                let title = session_title_without_context(&raw_title);
                let json_row = json!({
                    "id": sid,
                    "providerId": "claude",
                    "title": title,
                    "projectName": name,
                    "projectPath": path,
                    "createdAt": created_at,
                    "updatedAt": created_at,
                    "pinned": pinned,
                    "tag": tag,
                    "archive": archive,
                });
                let activity = activity_ms(&created_at, None);
                items.push(ListedRow {
                    pinned,
                    created_at,
                    rowid: 0,
                    title,
                    json: json_row,
                    activity,
                });
            }
        }
    }

    if list_ag_disk {
        for (sid, disk_title, created_at, updated_at) in ag_disk {
            if !seen.insert(sid.clone()) {
                continue;
            }
            let (st_title, pinned, tag, archive) = lookup_disk_meta(db, &sid)?;
            let raw_title = st_title
                .filter(|t| !t.trim_matches(is_ecmascript_whitespace).is_empty())
                .unwrap_or(disk_title);
            let title = session_title_without_context(&raw_title);
            let json_row = json!({
                "id": sid,
                "providerId": "antigravity",
                "title": title,
                "projectName": name,
                "projectPath": path,
                "createdAt": created_at,
                "updatedAt": updated_at,
                "pinned": pinned,
                "tag": tag,
                "archive": archive,
            });
            let activity = activity_ms(&created_at, None);
            items.push(ListedRow {
                pinned,
                created_at,
                rowid: 0,
                title,
                json: json_row,
                activity,
            });
        }
    }

    let list_cursor_disk = name != crate::assistant::sessions::PROJECT
        && (provider_filter == Some("cursor")
            || (provider_filter.is_none() && crate::cursor::is_available()));
    if list_cursor_disk {
        for (sid, disk_title, created_at) in crate::cursor::list_disk_sessions() {
            if !seen.insert(sid.clone()) {
                continue;
            }
            let (st_title, pinned, tag, archive) = lookup_disk_meta(db, &sid)?;
            let raw_title = st_title
                .filter(|t| !t.trim_matches(is_ecmascript_whitespace).is_empty())
                .unwrap_or(disk_title);
            let title = session_title_without_context(&raw_title);
            let json_row = json!({
                "id": sid,
                "providerId": "cursor",
                "title": title,
                "projectName": name,
                "projectPath": path,
                "createdAt": created_at,
                "pinned": pinned,
                "tag": tag,
                "archive": archive,
            });
            let activity = activity_ms(&created_at, None);
            items.push(ListedRow {
                pinned,
                created_at,
                rowid: 0,
                title,
                json: json_row,
                activity,
            });
        }
    }

    let page_titles: HashMap<String, String> = items
        .iter()
        .filter_map(|r| Some((r.json["id"].as_str()?.to_owned(), r.title.clone())))
        .collect();

    // Edit-message branch trees show one row each, their most recently active node. A pinned chat is never collapsed.
    let edits = super::branches::edit_parents(db)?;
    let items = super::branches::collapse_trees_to_heads(
        &edits,
        items,
        |r| r.json["id"].as_str().unwrap_or(""),
        |r| r.pinned,
        |r| r.activity,
    );
    let mut items = items;

    if !search_q.is_empty() {
        let q_lower = search_q.to_lowercase();
        items.retain(|r| r.title.to_lowercase().contains(&q_lower));
    }

    items.sort_by(|a, b| {
        b.pinned
            .cmp(&a.pinned)
            .then_with(|| b.created_at.cmp(&a.created_at))
            .then_with(|| b.rowid.cmp(&a.rowid))
    });

    let more = items.len() > offset.saturating_add(limit);
    let mut rows: Vec<Value> = items
        .into_iter()
        .skip(offset)
        .take(limit)
        .map(|r| r.json)
        .collect();
    add_spawn_links(db, name, &page_titles, &mut rows)?;
    // The git worktree a chat runs in, null for one that has none (TS `getSessionWorktrees`).
    let ids: Vec<String> = rows.iter().filter_map(|r| r["id"].as_str().map(str::to_owned)).collect();
    let mut worktrees = super::session_worktree::get_many(db, &ids)?;
    for row in &mut rows {
        row["worktree"] = row["id"].as_str().and_then(|id| worktrees.remove(id)).unwrap_or(Value::Null);
    }
    Ok(json!({"sessions": rows, "hasMore": more}))
}

async fn list(
    State(s): State<Server>,
    Path(name): Path<String>,
    Query(q): Query<HashMap<String, String>>,
) -> api::Reply {
    api::db(s.clone(), move |db| {
        let limit = q
            .get("limit")
            .and_then(|v| v.parse::<i64>().ok())
            .unwrap_or(50)
            .clamp(1, 200) as usize;
        let offset = q
            .get("offset")
            .and_then(|v| v.parse::<i64>().ok())
            .unwrap_or(0)
            .max(0) as usize;
        let provider_filter = q
            .get("providerId")
            .map(String::as_str)
            .filter(|v| !v.is_empty());
        let search_q = q.get("q").map(|v| v.trim()).unwrap_or("");
        let data = list_sessions_inner(
            db,
            &s.home,
            &name,
            provider_filter,
            search_q,
            limit,
            offset,
            None,
        )?;
        Ok(api::ok(data))
    })
    .await
}

pub(crate) fn insert_session(db:&rusqlite::Connection,name:&str,title:&str,codex:bool)->rusqlite::Result<(String,String)> {
    insert_session_as(db,name,title,codex,uuid::Uuid::new_v4().to_string())
}

/// A Claude chat the server opens on its own (a task's chat, a script's chat): it takes the CLI prewarmed for its
/// project, if one waits (`adoptWarmSpare` in TS `ppm-tasks` start-chat and the schedule-script chat bridge).
pub(crate) fn insert_claude_session(db:&rusqlite::Connection,name:&str,title:&str)->rusqlite::Result<(String,String)> {
    let path:Option<String>=db.query_row("SELECT path FROM projects WHERE name=?1",[name],|r|r.get(0)).optional()?;
    let warm=path.and_then(|p|crate::chat::claude_spare::spares().claim(&p));
    insert_session_as(db,name,title,false,warm.unwrap_or_else(||uuid::Uuid::new_v4().to_string()))
}

/// `insert_session` under a chosen id: a prewarmed Claude CLI's (`claude_spare::Spares::claim`).
pub(crate) fn insert_session_as(db:&rusqlite::Connection,name:&str,title:&str,codex:bool,id:String)->rusqlite::Result<(String,String)> {
    let created:String=db.query_row("SELECT strftime('%Y-%m-%dT%H:%M:%fZ','now')",[],|r|r.get(0))?;
    db.execute("INSERT INTO chat_sessions(id,project,title,created) VALUES (?,?,?,?)",rusqlite::params![id,name,title,created])?;
    if codex {db.execute("INSERT INTO codex_sessions(id) VALUES (?)",[&id])?;}
    Ok((id,created))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::import::{run_import, ImportOptions};
    use rusqlite::Connection;
    use std::fs;

    #[test]
    fn session_title_without_context_matches_ecmascript_whitespace() {
        assert_eq!(
            session_title_without_context(
                "<ppm-shared-context>\nproject rules\n</ppm-shared-context>\n\nReal Title"
            ),
            "Real Title"
        );
        assert_eq!(
            session_title_without_context(
                "  <ppm-shared-context>flattened</ppm-shared-context>   Trimmed  "
            ),
            "Trimmed"
        );
        // U+FEFF (BOM) IS ECMAScript whitespace: leading BOM must still strip the context block,
        // and BOM surrounding the remaining title must be trimmed.
        assert_eq!(
            session_title_without_context(
                "\u{FEFF}<ppm-shared-context>secret</ppm-shared-context>\u{FEFF}Visible Title\u{FEFF}"
            ),
            "Visible Title"
        );
        // U+0085 (NEL) is NOT ECMAScript whitespace: leading NEL prevents stripping, and NEL
        // around the remainder after stripping is preserved.
        let nel_leading = "\u{0085}<ppm-shared-context>secret</ppm-shared-context>\n\nTitle";
        assert_eq!(session_title_without_context(nel_leading), nel_leading);
        assert_eq!(
            session_title_without_context(
                "<ppm-shared-context>secret</ppm-shared-context>\u{0085}Keep NEL\u{0085}"
            ),
            "\u{0085}Keep NEL\u{0085}"
        );
        assert_eq!(
            session_title_without_context("<ppm-shared-context>\nunterminated context only"),
            ""
        );
        assert_eq!(
            session_title_without_context("  Plain title  "),
            "  Plain title  "
        );
        assert_eq!(
            session_title_without_context("Literal <ppm-shared-context> mid-string"),
            "Literal <ppm-shared-context> mid-string"
        );
    }

    #[test]
    fn antigravity_default_title_is_utf8_char_safe_and_list_does_not_panic() {
        assert_eq!(antigravity_default_title("1234567éx"), "Antigravity 1234567é");
        assert_eq!(antigravity_default_title("short"), "Antigravity short");

        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("ppm-home");
        let proj = tmp.path().join("demo");
        fs::create_dir_all(&home).unwrap();
        fs::create_dir_all(&proj).unwrap();
        let db = crate::storage::open(&home).unwrap();
        db.execute(
            "INSERT INTO projects(name,path,sort_order) VALUES('demo',?1,0)",
            [proj.to_string_lossy().as_ref()],
        )
        .unwrap();
        db.execute(
            "INSERT INTO chat_sessions(id,project,title,created) VALUES('1234567éx','demo','New Chat','2026-12-03T00:00:00.000Z')",
            [],
        )
        .unwrap();
        db.execute(
            "INSERT INTO other_chat_providers(id,provider) VALUES('1234567éx','antigravity')",
            [],
        )
        .unwrap();
        db.execute(
            "INSERT INTO antigravity_sessions(id,acp_id) VALUES('1234567éx','1234567éx')",
            [],
        )
        .unwrap();

        let res = list_sessions_inner(&db, &home, "demo", Some("antigravity"), "", 50, 0, None)
            .expect("list must not panic on multibyte Antigravity ID");
        let sessions = res["sessions"].as_array().unwrap();
        assert_eq!(sessions.len(), 1);
        assert_eq!(sessions[0]["id"], "1234567éx");
        assert_eq!(sessions[0]["title"], "Antigravity 1234567é");
    }

    #[test]
    fn spec_by_session_names_the_provider_of_agy_cursor_codex_and_claude_chats() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("ppm-home");
        let proj = tmp.path().join("demo");
        fs::create_dir_all(&home).unwrap();
        fs::create_dir_all(&proj).unwrap();
        let db = crate::storage::open(&home).unwrap();
        db.execute("INSERT INTO projects(name,path,sort_order) VALUES('demo',?1,0)", [proj.to_string_lossy().as_ref()]).unwrap();
        for id in ["row-claude", "row-codex", "row-agy", "row-cur", "row-gemini"] {
            db.execute("INSERT INTO chat_sessions(id,project,title,created) VALUES(?1,'demo','Chat','2026-12-08T00:00:00.000Z')", [id]).unwrap();
            db.execute("INSERT INTO spec_session_bindings(session_id,project,slug,task_id) VALUES(?1,'demo','spec-1',NULL)", [id]).unwrap();
        }
        db.execute("INSERT INTO codex_sessions(id,thread_id) VALUES('row-codex','thread-1')", []).unwrap();
        db.execute("INSERT INTO other_chat_providers(id,provider) VALUES('row-agy','antigravity'),('row-cur','cursor'),('row-gemini','gemini')", []).unwrap();
        db.execute("INSERT INTO antigravity_sessions(id,acp_id) VALUES('row-agy','acp-1')", []).unwrap();
        db.execute("INSERT INTO cursor_sessions(id,cli_id) VALUES('row-cur','cli-1')", []).unwrap();
        let provider = |id: &str| spec_binding(&db, "demo", id).unwrap().map(|b| b["providerId"].clone());
        assert_eq!(provider("row-claude"), Some(json!("claude")));
        assert_eq!(provider("row-codex"), Some(json!("codex")));
        assert_eq!(provider("thread-1"), Some(json!("codex")));
        assert_eq!(provider("row-agy"), Some(json!("antigravity")));
        assert_eq!(provider("row-cur"), Some(json!("cursor")));
        // A provider this build does not run keeps its own name (the TS import wrote it as found), never "claude".
        assert_eq!(provider("row-gemini"), Some(json!("gemini")));
        assert_eq!(provider("nobody"), None);
    }

    #[test]
    fn list_names_the_chat_that_opened_each_chat_by_the_id_it_goes_by() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("ppm-home");
        let proj = tmp.path().join("demo");
        fs::create_dir_all(&home).unwrap();
        fs::create_dir_all(&proj).unwrap();
        let db = crate::storage::open(&home).unwrap();
        db.execute("INSERT INTO projects(name,path,sort_order) VALUES('demo',?1,0)", [proj.to_string_lossy().as_ref()]).unwrap();
        // Rows are keyed by their own id; the list shows the provider's id (`acp_id`), so a link must be translated.
        for (n, id) in ["p1", "p2", "c1", "c2", "solo"].iter().enumerate() {
            db.execute(
                "INSERT INTO chat_sessions(id,project,title,created) VALUES(?1,'demo','New Chat',?2)",
                rusqlite::params![id, format!("2026-12-03T00:00:0{n}.000Z")],
            )
            .unwrap();
            db.execute("INSERT INTO other_chat_providers(id,provider) VALUES(?1,'antigravity')", [id]).unwrap();
            db.execute("INSERT INTO antigravity_sessions(id,acp_id) VALUES(?1,?2)", rusqlite::params![id, format!("acp-{id}")]).unwrap();
        }
        db.execute("INSERT INTO session_titles(session_id,title) VALUES('acp-p1','Saved parent title')", []).unwrap();
        db.execute("INSERT INTO chat_spawns(child,parent) VALUES('c1','p1'),('c2','p2')", []).unwrap();

        let res = list_sessions_inner(&db, &home, "demo", Some("antigravity"), "", 50, 0, None).unwrap();
        let rows = res["sessions"].as_array().unwrap();
        let by_id = |id: &str| rows.iter().find(|r| r["id"] == id).unwrap_or_else(|| panic!("{id} not listed"));
        assert_eq!(by_id("acp-c1")["spawnedBy"], "acp-p1");
        assert_eq!(by_id("acp-c1")["parentTitle"], "Saved parent title");
        // No saved title: the creator's title on this page, as the reference falls back to.
        assert_eq!(by_id("acp-c2")["spawnedBy"], "acp-p2");
        assert_eq!(by_id("acp-c2")["parentTitle"], by_id("acp-p2")["title"]);
        for id in ["acp-p1", "acp-p2", "acp-solo"] {
            assert!(by_id(id)["spawnedBy"].is_null() && by_id(id)["parentTitle"].is_null(), "{id}");
        }

        // A search that hides the creator still names it: the reference takes `pageTitles` before it filters.
        db.execute("UPDATE chat_sessions SET title='Unsaved lead' WHERE id='p2'", []).unwrap();
        db.execute("INSERT INTO session_titles(session_id,title) VALUES('acp-c2','Second child')", []).unwrap();
        let res = list_sessions_inner(&db, &home, "demo", Some("antigravity"), "second", 50, 0, None).unwrap();
        let rows = res["sessions"].as_array().unwrap();
        assert_eq!(rows.len(), 1, "{rows:?}");
        assert_eq!(rows[0]["id"], "acp-c2");
        assert_eq!(rows[0]["spawnedBy"], "acp-p2");
        assert_eq!(rows[0]["parentTitle"], "Unsaved lead");
    }

    #[test]
    fn list_names_a_codex_creator_and_child_by_their_thread_ids() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("ppm-home");
        let proj = tmp.path().join("demo");
        let rollouts = home.join("codex-accounts/acct1/sessions/2026/12/03");
        fs::create_dir_all(&rollouts).unwrap();
        fs::create_dir_all(&proj).unwrap();
        let db = crate::storage::open(&home).unwrap();
        db.execute("INSERT INTO projects(name,path,sort_order) VALUES('demo',?1,0)", [proj.to_string_lossy().as_ref()]).unwrap();
        // Rows keyed by PPM's own id, renamed to Codex's thread id once the thread started: the list and the link both
        // speak thread ids, while `chat_spawns` still holds the row ids.
        for (n, (id, thread)) in [("cx-lead", "th-lead"), ("cx-child", "th-child"), ("cx-solo", "th-solo")].iter().enumerate() {
            db.execute(
                "INSERT INTO chat_sessions(id,project,title,created) VALUES(?1,'demo','New Chat',?2)",
                rusqlite::params![id, format!("2026-12-03T00:00:0{n}.000Z")],
            )
            .unwrap();
            db.execute("INSERT INTO codex_sessions(id,thread_id) VALUES(?1,?2)", rusqlite::params![id, thread]).unwrap();
            fs::write(
                rollouts.join(format!("rollout-2026-12-03T00-00-0{n}-{thread}.jsonl")),
                format!("{}\n", json!({"type":"session_meta","payload":{"id":thread,"cwd":proj.to_string_lossy()}})),
            )
            .unwrap();
        }
        db.execute("INSERT INTO session_titles(session_id,title) VALUES('th-lead','Codex lead')", []).unwrap();
        db.execute("INSERT INTO chat_spawns(child,parent) VALUES('cx-child','cx-lead')", []).unwrap();

        let res = list_sessions_inner(&db, &home, "demo", Some("codex"), "", 50, 0, None).unwrap();
        let rows = res["sessions"].as_array().unwrap();
        let by_id = |id: &str| rows.iter().find(|r| r["id"] == id).unwrap_or_else(|| panic!("{id} not listed in {rows:?}"));
        assert_eq!(by_id("th-child")["spawnedBy"], "th-lead");
        assert_eq!(by_id("th-child")["parentTitle"], "Codex lead");
        for id in ["th-lead", "th-solo"] {
            assert!(by_id(id)["spawnedBy"].is_null() && by_id(id)["parentTitle"].is_null(), "{id}");
        }
        assert!(rows.iter().all(|r| !r["id"].as_str().unwrap().starts_with("cx-")), "row ids leak: {rows:?}");
    }

    #[test]
    fn imported_assistant_sessions_survive_different_source_and_dest_home_names_while_ghosts_stay_hidden() {
        let tmp = tempfile::tempdir().unwrap();
        let src_db = tmp.path().join("src.db");
        let src_home = tmp.path().join("source-alpha");
        let dest_home = tmp.path().join("dest-beta");
        let claude_base = tmp.path().join("claude-cfg");
        let src_asst_dir = crate::api::assistant_work_dir(&src_home);
        fs::create_dir_all(&src_asst_dir).unwrap();
        fs::create_dir_all(src_home.join("codex-accounts/acct1/sessions/2026/12/01")).unwrap();

        let cl_backed = "11111111-1111-4111-8111-111111111111";
        let cl_ghost = "22222222-2222-4222-8222-222222222222";
        let cx_backed_orig = "33333333-3333-4333-8333-333333333333";
        let cx_backed_live = "44444444-4444-4444-8444-444444444444";
        let cx_ghost_live = "55555555-5555-4555-8555-555555555555";

        // Backed Claude transcript lives in source-alpha's path-keyed Claude dir
        let claude_proj_dir =
            crate::chat::history::project_transcript_dir_in(&claude_base, &src_asst_dir.to_string_lossy());
        fs::create_dir_all(&claude_proj_dir).unwrap();
        fs::write(
            claude_proj_dir.join(format!("{cl_backed}.jsonl")),
            format!(
                "{}\n",
                json!({"type":"user","message":{"content":"\u{FEFF}<ppm-shared-context>hidden</ppm-shared-context>\u{FEFF}Imported Claude Assistant"}})
            ),
        )
        .unwrap();

        // Backed Codex rollout lives under codex-accounts (copied into dest-beta) with source-alpha cwd
        fs::write(
            src_home.join(format!(
                "codex-accounts/acct1/sessions/2026/12/01/rollout-2026-12-01T00-00-00-{cx_backed_live}.jsonl"
            )),
            format!(
                "{}\n{}\n",
                json!({"type":"session_meta","payload":{"id":cx_backed_live,"cwd":src_asst_dir.to_string_lossy()}}),
                json!({"type":"event_msg","payload":{"type":"user_message","message":"Imported Codex Assistant"}}),
            ),
        )
        .unwrap();

        let conn = Connection::open(&src_db).unwrap();
        conn.execute_batch(
            "CREATE TABLE projects(id INTEGER PRIMARY KEY, name TEXT UNIQUE NOT NULL, path TEXT NOT NULL, sort_order INTEGER DEFAULT 0);
             CREATE TABLE config(key TEXT PRIMARY KEY, value TEXT);
             CREATE TABLE session_metadata(session_id TEXT PRIMARY KEY, project_name TEXT, project_path TEXT, created_at TEXT, tag_id INTEGER, unread_count INTEGER, unread_type TEXT, last_known_title TEXT, provider_id TEXT, codex_account_id TEXT, account_id TEXT, migrated_to TEXT, design_slug TEXT, permission_mode TEXT, spawned_by TEXT, assistant INTEGER);
             CREATE TABLE session_titles(session_id TEXT PRIMARY KEY, title TEXT);",
        )
        .unwrap();
        // Assistant rows with NULL project_path (older TS schema) -> must fall back to source-alpha/assistant/ppm
        conn.execute(
            "INSERT INTO session_metadata VALUES(?1,'__assistant__',NULL,'2026-12-01 00:00:00',NULL,0,NULL,'Ignored','claude',NULL,NULL,NULL,NULL,NULL,NULL,1)",
            [cl_backed],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO session_metadata VALUES(?1,'__assistant__',NULL,'2026-12-01 00:01:00',NULL,0,NULL,'Ignored','claude',NULL,NULL,NULL,NULL,NULL,NULL,1)",
            [cl_ghost],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO session_metadata VALUES(?1,'__assistant__',?2,'2026-12-01 00:02:00',NULL,0,NULL,'Ignored','codex',NULL,NULL,?3,NULL,NULL,NULL,1)",
            rusqlite::params![cx_backed_orig, src_asst_dir.to_string_lossy().as_ref(), cx_backed_live],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO session_metadata VALUES(?1,'__assistant__',?2,'2026-12-01 00:02:05',NULL,0,NULL,'Ignored','codex',NULL,NULL,NULL,NULL,NULL,NULL,1)",
            rusqlite::params![cx_backed_live, src_asst_dir.to_string_lossy().as_ref()],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO session_metadata VALUES(?1,'__assistant__',?2,'2026-12-01 00:03:00',NULL,0,NULL,'Ignored','codex',NULL,NULL,NULL,NULL,NULL,NULL,1)",
            rusqlite::params![cx_ghost_live, src_asst_dir.to_string_lossy().as_ref()],
        )
        .unwrap();
        drop(conn);

        run_import(&ImportOptions {
            source_db: src_db,
            source_home: Some(src_home),
            dest_home: dest_home.clone(),
            json: false,
            include_large_dbs: false,
        })
        .unwrap();

        let db = crate::storage::open(&dest_home).unwrap();
        let res = list_sessions_inner(
            &db,
            &dest_home,
            crate::assistant::sessions::PROJECT,
            None,
            "",
            50,
            0,
            Some(&claude_base),
        )
        .unwrap();
        let sessions = res["sessions"].as_array().unwrap();
        let ids: Vec<&str> = sessions
            .iter()
            .filter_map(|s| s["id"].as_str())
            .collect();
        assert!(ids.contains(&cl_backed), "backed imported Assistant Claude missing: {sessions:?}");
        assert!(ids.contains(&cx_backed_live), "backed imported Assistant Codex missing: {sessions:?}");
        assert!(!ids.contains(&cl_ghost), "genuine Claude ghost must stay hidden: {sessions:?}");
        assert!(!ids.contains(&cx_ghost_live), "genuine Codex ghost must stay hidden: {sessions:?}");
        assert_eq!(sessions.len(), 2);

        // BOM-prefixed context block on cl_backed must be stripped and non-searchable via "hidden"
        let cl_row = sessions.iter().find(|s| s["id"] == cl_backed).unwrap();
        assert_eq!(cl_row["title"], "Imported Claude Assistant");
        let cx_row = sessions.iter().find(|s| s["id"] == cx_backed_live).unwrap();
        assert_eq!(cx_row["title"], "Imported Codex Assistant");

        let q_hidden = list_sessions_inner(
            &db,
            &dest_home,
            crate::assistant::sessions::PROJECT,
            None,
            "hidden",
            50,
            0,
            Some(&claude_base),
        )
        .unwrap();
        assert!(q_hidden["sessions"].as_array().unwrap().is_empty());
    }

    #[test]
    fn edit_branch_trees_show_their_most_recently_active_version_and_a_fork_stays_its_own_row() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("ppm-home");
        let proj = tmp.path().join("demo");
        let claude_base = tmp.path().join("claude-cfg");
        fs::create_dir_all(&home).unwrap();
        fs::create_dir_all(&proj).unwrap();
        let db = crate::storage::open(&home).unwrap();
        db.execute("INSERT INTO projects(name,path,sort_order) VALUES('demo',?1,0)", [proj.to_string_lossy().as_ref()]).unwrap();
        let cdir = crate::chat::history::project_transcript_dir_in(&claude_base, &proj.to_string_lossy());
        fs::create_dir_all(&cdir).unwrap();
        let (original, edit, edit_of_edit, fork, other) = (
            "aaaaaaaa-0000-4000-8000-000000000001",
            "aaaaaaaa-0000-4000-8000-000000000002",
            "aaaaaaaa-0000-4000-8000-000000000003",
            "aaaaaaaa-0000-4000-8000-000000000004",
            "aaaaaaaa-0000-4000-8000-000000000005",
        );
        // created order: original, edit, edit_of_edit, fork, other; modified order makes `edit` the newest of its group
        let modified = [(original, 10u64), (edit, 40), (edit_of_edit, 30), (fork, 20), (other, 5)];
        for (n, (id, at)) in modified.iter().enumerate() {
            db.execute("INSERT INTO chat_sessions(id,project,title,created) VALUES(?1,'demo',?2,?3)", rusqlite::params![id, format!("Chat {n}"), format!("2026-12-03T00:00:0{n}.000Z")]).unwrap();
            let file = cdir.join(format!("{id}.jsonl"));
            fs::write(&file, format!("{}\n", json!({"type":"user","message":{"content":format!("Chat {n}")}}))).unwrap();
            let f = fs::OpenOptions::new().write(true).open(&file).unwrap();
            f.set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_800_000_000 + at)).unwrap();
        }
        super::super::branches::record_branch(&db, edit, original, "m", 2, "edit").unwrap();
        super::super::branches::record_branch(&db, edit_of_edit, original, "m", 2, "edit").unwrap();
        super::super::branches::record_branch(&db, fork, original, "m", 2, "fork").unwrap();
        let list = |db: &rusqlite::Connection, q: &str| -> Vec<String> {
            let res = list_sessions_inner(db, &home, "demo", None, q, 50, 0, Some(&claude_base)).unwrap();
            res["sessions"].as_array().unwrap().iter().map(|s| s["id"].as_str().unwrap().to_owned()).collect()
        };
        // newest created first: other, fork, then the one head of the original's edit group (edit: modified last)
        assert_eq!(list(&db, ""), [other, fork, edit]);
        // the search runs over the heads, so a title only a collapsed node has finds nothing
        assert!(list(&db, "Chat 0").is_empty());
        assert_eq!(list(&db, "Chat 1"), [edit]);
        // a pinned node is never folded into its group
        db.execute("INSERT INTO session_pins(session_id,pinned_at) VALUES(?1,'2026-12-03')", [original]).unwrap();
        assert_eq!(list(&db, ""), [original, other, fork, edit]);
    }

    /// ppm/167: a chat PPM keeps a row for gets a date in the list: when its last turn ended (session trace), else its
    /// transcript's modification time. A warm CLI's idle close and a subagent's end are no turn's end.
    #[test]
    fn a_db_chat_is_dated_by_its_last_turn_end_then_by_its_transcript() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("ppm-home");
        let proj = tmp.path().join("demo");
        let claude_base = tmp.path().join("claude-cfg");
        fs::create_dir_all(&home).unwrap();
        fs::create_dir_all(&proj).unwrap();
        let db = crate::storage::open(&home).unwrap();
        db.execute("INSERT INTO projects(name,path,sort_order) VALUES('demo',?1,0)", [proj.to_string_lossy().as_ref()]).unwrap();
        let cdir = crate::chat::history::project_transcript_dir_in(&claude_base, &proj.to_string_lossy());
        fs::create_dir_all(&cdir).unwrap();
        let (traced, untraced) = ("bbbbbbbb-0000-4000-8000-000000000001", "bbbbbbbb-0000-4000-8000-000000000002");
        let mtime_s = 1_800_000_000u64; // 2027-01-15T08:00:00Z, later than the turn end: the trace still wins
        for id in [traced, untraced] {
            db.execute("INSERT INTO chat_sessions(id,project,title,created) VALUES(?1,'demo','NX',?2)", rusqlite::params![id, "2026-08-28T03:38:34.000Z"]).unwrap();
            let file = cdir.join(format!("{id}.jsonl"));
            fs::write(&file, "{}\n").unwrap();
            fs::OpenOptions::new().write(true).open(&file).unwrap().set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_secs(mtime_s)).unwrap();
        }
        let trace = crate::session_trace::open(&home).unwrap();
        let ended = 1_797_317_675_770i64; // 2026-12-15T06:54:35.770Z
        let rows: [(&str, i64, Value); 4] = [
            ("user_message", ended - 9_000, json!({"type":"user_message"})),
            ("done", ended, json!({"type":"done"})),
            ("done", ended + 1_000, json!({"type":"done","parentToolUseId":"t-1"})),
            ("turn_aborted", ended + 300_000, json!({"type":"turn_aborted","reason":"cache_expired"})),
        ];
        for (seq, (kind, ts, payload)) in rows.iter().enumerate() {
            trace.execute(
                "INSERT INTO session_events(trace_id,seq,turn_id,ts,source,origin,provider_id,ref_id,type,payload_json) VALUES(?1,?2,NULL,?3,'agent','ws','claude',NULL,?4,?5)",
                rusqlite::params![traced, seq as i64 + 1, ts, kind, payload.to_string()],
            ).unwrap();
        }
        drop(trace);
        let res = list_sessions_inner(&db, &home, "demo", None, "", 50, 0, Some(&claude_base)).unwrap();
        let dated: HashMap<&str, &str> = res["sessions"].as_array().unwrap().iter().map(|s| (s["id"].as_str().unwrap(), s["updatedAt"].as_str().unwrap_or("none"))).collect();
        assert_eq!(dated[traced], "2026-12-15T06:54:35.770Z", "{res}");
        assert_eq!(dated[untraced], "2027-01-15T08:00:00.000Z", "{res}");

        // A Stop ends the turn it stopped; ids with no ended turn are left out.
        let trace = crate::session_trace::open(&home).unwrap();
        trace.execute(
            "INSERT INTO session_events(trace_id,seq,turn_id,ts,source,origin,provider_id,ref_id,type,payload_json) VALUES(?1,5,NULL,?2,'agent','ws','claude',NULL,'turn_aborted',?3)",
            rusqlite::params![traced, ended + 400_000, json!({"type":"turn_aborted","reason":"ws_cancel"}).to_string()],
        ).unwrap();
        let ends = crate::session_trace::turn_ends_of(&trace, &[traced, untraced, "nothing"]).unwrap();
        assert_eq!(ends, HashMap::from([(traced.to_owned(), ended + 400_000)]));
    }

    #[test]
    fn disk_only_claude_and_antigravity_subagent_and_workspace_attribution() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("ppm-home");
        let proj_a = tmp.path().join("proj-a");
        let proj_b = tmp.path().join("proj-b");
        let claude_base = tmp.path().join("claude-cfg");
        fs::create_dir_all(&home).unwrap();
        fs::create_dir_all(&proj_a).unwrap();
        fs::create_dir_all(&proj_b).unwrap();

        let db = crate::storage::open(&home).unwrap();
        db.execute(
            "INSERT INTO projects(name,path,sort_order) VALUES('a',?1,0),('b',?2,1)",
            rusqlite::params![
                proj_a.to_string_lossy().as_ref(),
                proj_b.to_string_lossy().as_ref()
            ],
        )
        .unwrap();

        // 1. Disk-only Claude CLI session + non-UUID agent sidecar file (ignored)
        let cli_id = "aaaaaaaa-1111-4111-8111-111111111111";
        let agent_name = "agent-abc123";
        let cdir = crate::chat::history::project_transcript_dir_in(
            &claude_base,
            &proj_a.to_string_lossy(),
        );
        fs::create_dir_all(&cdir).unwrap();
        fs::write(
            cdir.join(format!("{cli_id}.jsonl")),
            format!(
                "{}\n",
                json!({"type":"user","message":{"content":"Disk CLI Session"}})
            ),
        )
        .unwrap();
        fs::write(
            cdir.join(format!("{agent_name}.jsonl")),
            format!(
                "{}\n",
                json!({"type":"user","isSidechain":true,"message":{"content":"Subagent File"}})
            ),
        )
        .unwrap();

        // 2. Antigravity parent + spawned subagent + workspace-mismatched DB row under isolated account
        let ag_acct = home.join("antigravity-accounts/acct1/.gemini/antigravity");
        let brain = ag_acct.join("brain");
        let ag_parent = "11111111-aaaa-4aaa-8aaa-111111111111";
        let ag_sub = "22222222-bbbb-4bbb-8bbb-222222222222";
        let ag_other = "33333333-cccc-4ccc-8ccc-333333333333";
        for (sid, content) in [
            (
                ag_parent,
                format!(
                    "{}\n{}\n{}\n",
                    json!({"step_index":0,"created_at":"2026-12-03T01:00:00.000Z","type":"USER_INPUT","content":format!("Command Working Directory: {}\n<USER_REQUEST>\nAG Parent\n</USER_REQUEST>", proj_a.display())}),
                    json!({"step_index":1,"type":"PLANNER_RESPONSE","tool_calls":[{"name":"invoke_subagent","id":"c1"}]}),
                    json!({"step_index":2,"type":"GENERIC","source":"MODEL","content":format!("conversationId: {ag_sub}")}),
                ),
            ),
            (
                ag_sub,
                format!(
                    "{}\n",
                    json!({"step_index":0,"created_at":"2026-12-03T01:00:05.000Z","type":"USER_INPUT","content":format!("Command Working Directory: {}\n<USER_REQUEST>\nAG Spawned Child\n</USER_REQUEST>", proj_a.display())}),
                ),
            ),
            (
                ag_other,
                format!(
                    "{}\n",
                    json!({"step_index":0,"created_at":"2026-12-03T01:01:00.000Z","type":"USER_INPUT","content":"<USER_REQUEST>\nAG Belongs To B\n</USER_REQUEST>"}),
                ),
            ),
        ] {
            let logs = brain.join(sid).join(".system_generated/logs");
            fs::create_dir_all(&logs).unwrap();
            fs::write(logs.join("transcript.jsonl"), content).unwrap();
        }
        // conversation_summaries.db assigns ag_other to proj_b, even though DB row says proj a
        let sdb = Connection::open(ag_acct.join("conversation_summaries.db")).unwrap();
        sdb.execute_batch(
            "CREATE TABLE conversation_summaries(conversation_id TEXT PRIMARY KEY, workspace_uris TEXT, parent_conversation_id TEXT, nesting_depth INTEGER);",
        )
        .unwrap();
        let proj_b_uri = url::Url::from_file_path(&proj_b).unwrap().to_string();
        sdb.execute(
            "INSERT INTO conversation_summaries VALUES(?1, ?2, '', 0)",
            rusqlite::params![ag_other, serde_json::to_string(&vec![proj_b_uri]).unwrap()],
        )
        .unwrap();
        drop(sdb);

        db.execute(
            "INSERT INTO chat_sessions(id,project,title,created) VALUES(?1,'a','Wrong Proj Row','2026-12-03T01:01:00.000Z')",
            [ag_other],
        )
        .unwrap();
        db.execute(
            "INSERT INTO other_chat_providers(id,provider) VALUES(?1,'antigravity')",
            [ag_other],
        )
        .unwrap();
        db.execute(
            "INSERT INTO antigravity_sessions(id,acp_id) VALUES(?1,?1)",
            [ag_other],
        )
        .unwrap();

        let res_a =
            list_sessions_inner(&db, &home, "a", None, "", 50, 0, Some(&claude_base)).unwrap();
        let ids_a: Vec<&str> = res_a["sessions"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|s| s["id"].as_str())
            .collect();
        assert!(ids_a.contains(&cli_id), "disk-only Claude missing: {ids_a:?}");
        assert!(!ids_a.contains(&agent_name), "non-UUID agent file leaked: {ids_a:?}");
        assert!(ids_a.contains(&ag_parent), "AG parent missing: {ids_a:?}");
        assert!(!ids_a.contains(&ag_sub), "AG spawned subagent leaked: {ids_a:?}");
        assert!(!ids_a.contains(&ag_other), "AG workspace-mismatched DB row leaked into proj a: {ids_a:?}");

        let res_b =
            list_sessions_inner(&db, &home, "b", Some("antigravity"), "", 50, 0, Some(&claude_base))
                .unwrap();
        let ids_b: Vec<&str> = res_b["sessions"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|s| s["id"].as_str())
            .collect();
        assert_eq!(ids_b, vec![ag_other]);
    }
}
