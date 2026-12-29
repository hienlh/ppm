//! The memory tools of the tab-tools server (`memory-tools.ts` of the pinned reference): `memory_search`, `memory_read`,
//! `memory_write` and `memory_forget`, on the session's project store and the global one; a chat with no project reaches the global
//! store only. Search answers compact rows, never bodies; a read is cut at `MEMORY_READ_CHARS` with the offset of the rest; a write
//! goes through the store's one write path (redaction, revision check, imported memories refused). Every failure is an MCP error
//! result, so nothing that failed reads like success.
use super::open::project_of;
use crate::{
    api::Failure,
    mcp_http::text_result,
    memory::{
        search,
        store::{self, Error, Record},
    },
    Server,
};
use serde_json::{json, Value};

const DEFAULT_SEARCH_LIMIT: i64 = 10;
const MAX_SEARCH_LIMIT: i64 = 25;
/// Characters of a memory's body one `memory_read` returns.
const READ_CHARS: usize = 8_000;
const MAX_QUERY_CHARS: usize = 500;
/// Past this many characters a saved body gets a hint to split it.
const LONG_BODY_CHARS: usize = 4_000;
/// How many results are listed at least, clear matches or not.
const WEAK_SHOWN: usize = 5;
const MAX_NAME_CHARS: usize = 200;
const MAX_DESCRIPTION_CHARS: usize = 1_000;
const NO_PROJECT: &str = "This chat has no project, so only the global memory store (scope \"global\") is available.";

pub(crate) const TOOLS: [&str; 4] = ["memory_search", "memory_read", "memory_write", "memory_forget"];

type Refusal = String;

/// JS `String.length`.
fn js_len(s: &str) -> usize {
    s.encode_utf16().count()
}

/// A whole number the way `Number.isInteger` sees a JSON value.
fn int(v: &Value) -> Option<i64> {
    let n = v.as_f64()?;
    (n.fract() == 0.0 && n.abs() < 9e15).then_some(n as i64)
}

fn one_line(s: &str) -> String {
    static BREAKS: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| regex::Regex::new(r"\s*[\r\n]+\s*").unwrap());
    BREAKS.replace_all(s, " ").trim().to_owned()
}

/// `Number.prototype.toFixed(2)`: a tie rounds up, where Rust's formatter rounds to even.
fn fixed2(x: f64) -> String {
    let scaled = x * 100.0;
    if (scaled - scaled.floor()) == 0.5 {
        return format!("{:.2}", (scaled.floor() + 1.0) / 100.0);
    }
    format!("{x:.2}")
}

fn scope_arg(args: &Value) -> Result<Option<&'static str>, Refusal> {
    match &args["scope"] {
        Value::Null => Ok(None),
        Value::String(s) if s == "project" => Ok(Some("project")),
        Value::String(s) if s == "global" => Ok(Some("global")),
        _ => Err("`scope` must be \"project\" or \"global\".".into()),
    }
}

fn id_arg(args: &Value, required: bool) -> Result<Option<String>, Refusal> {
    match &args["id"] {
        Value::Null => {
            if required {
                return Err("`id` is required: the memory's id, as memory_search gave it.".into());
            }
            Ok(None)
        }
        Value::String(s) if !s.trim().is_empty() => Ok(Some(s.trim().to_owned())),
        _ => Err("`id` must be a memory id.".into()),
    }
}

fn stores_for(scope: Option<&'static str>, project: Option<&str>) -> Result<Vec<&'static str>, Refusal> {
    if scope == Some("project") && project.is_none() {
        return Err(NO_PROJECT.into());
    }
    Ok(match scope {
        Some(s) => vec![s],
        None if project.is_some() => vec!["project", "global"],
        None => vec!["global"],
    })
}

fn where_(scope: Option<&str>, project: Option<&str>) -> String {
    match (scope, project) {
        (Some(s), _) => format!("the {s} store"),
        (None, Some(_)) => "this project's store or the global one".into(),
        (None, None) => "the global store".into(),
    }
}

fn store_refusal(tool: &str, e: Error) -> Refusal {
    match e {
        Error::Revision(m, current) => format!("{m} Current revision: {current}."),
        Error::Io(m) => format!("{tool} failed: {m}"),
        other => other.message().to_owned(),
    }
}

fn find(root: &std::path::Path, id: &str, scope: Option<&'static str>, project: Option<&str>) -> Result<Option<Record>, Error> {
    for s in stores_for(scope, project).map_err(Error::Invalid)? {
        if let Some(record) = store::read(root, id, s, project)? {
            return Ok(Some(record));
        }
    }
    Ok(None)
}

fn parse_search_args(
    project: Option<&str>,
    args: &Value,
) -> Result<(String, &'static str, usize), Refusal> {
    let query = args["query"].as_str().map(str::trim).unwrap_or("");
    if query.is_empty() || js_len(query) > MAX_QUERY_CHARS {
        return Err(format!("`query` must be 1 to {MAX_QUERY_CHARS} characters."));
    }
    let mut limit = DEFAULT_SEARCH_LIMIT;
    if !args["limit"].is_null() {
        limit = int(&args["limit"])
            .filter(|n| (1..=MAX_SEARCH_LIMIT).contains(n))
            .ok_or_else(|| format!("`limit` must be a whole number from 1 to {MAX_SEARCH_LIMIT}."))?;
    }
    let mut scope = "all";
    if !args["scope"].is_null() {
        scope = match args["scope"].as_str() {
            Some("project") => "project",
            Some("global") => "global",
            Some("all") => "all",
            _ => return Err("`scope` must be \"project\", \"global\" or \"all\".".into()),
        };
    }
    if project.is_none() {
        if scope == "project" {
            return Err(NO_PROJECT.into());
        }
        scope = "global";
    }
    Ok((query.to_owned(), scope, limit as usize))
}

/// `history`: whether `search_sessions` is on, so a search with no clear match can point there.
fn format_search_response(query: &str, response: &search::SearchResponse, history: bool) -> Value {
    let header = match response.mode {
        search::SearchMode::Hybrid => "Search mode: keywords and meaning.".to_owned(),
        search::SearchMode::Text => match response.reason.as_deref().filter(|r| !r.is_empty()) {
            Some(reason) => format!("Search mode: keywords only ({reason})."),
            None => "Search mode: keywords only.".to_owned(),
        },
    };
    let mut lines = vec![header];
    let shown_query: String = one_line(query).chars().take(80).collect();
    if response.results.is_empty() {
        lines.push(format!("No memory matches \"{shown_query}\"."));
        return text_result(&lines.join("\n"), false);
    }
    let row = |h: &search::Hit| {
        let mut line = format!(
            "- {} · {} · {} · {} · {} — {}",
            h.id,
            h.scope,
            h.source,
            fixed2(h.score),
            one_line(&h.name),
            one_line(&h.description)
        );
        if let Some(part) = &h.passage {
            line += &format!("\n  matching part at offset {}: {}", part.offset, one_line(&part.text));
        }
        line
    };
    // Only results that hold the query's words or stand out by meaning are answers; the rest are whatever ranked next.
    let strong: Vec<_> = response.results.iter().filter(|h| h.strong).collect();
    if !strong.is_empty() {
        lines.push("Memories (id · scope · source · score · name — description):".into());
        let room = WEAK_SHOWN.saturating_sub(strong.len());
        lines.extend(strong.into_iter().map(row));
        let mut others = response.results.iter().filter(|h| !h.strong).take(room).peekable();
        if others.peek().is_some() {
            lines.push("Less clear, but close (they may or may not answer it):".into());
            lines.extend(others.map(row));
        }
    } else {
        lines.push(format!("No memory clearly matches \"{shown_query}\". The closest ones, which may or may not answer it; read one if its name fits (id · scope · source · score · name — description):"));
        lines.extend(response.results.iter().take(WEAK_SHOWN).map(row));
        if history {
            lines.push("If none of these answers it, try search_sessions for what an earlier chat said.".into());
        }
    }
    lines.push("Read one with memory_read(id, scope).".into());
    text_result(&lines.join("\n"), false)
}

fn parse_host_search_response(v: &Value) -> Result<search::SearchResponse, Refusal> {
    let mode = if v["mode"].as_str() == Some("hybrid") {
        search::SearchMode::Hybrid
    } else {
        search::SearchMode::Text
    };
    let reason = v["reason"].as_str().map(str::to_owned);
    let results = v["results"]
        .as_array()
        .ok_or_else(|| "memory_search failed: malformed response from memory host".to_owned())?
        .iter()
        .map(|h| search::Hit {
            id: h["id"].as_str().unwrap_or("").to_owned(),
            scope: h["scope"].as_str().unwrap_or("").to_owned(),
            name: h["name"].as_str().unwrap_or("").to_owned(),
            description: h["description"].as_str().unwrap_or("").to_owned(),
            source: h["source"].as_str().unwrap_or("").to_owned(),
            score: h["score"].as_f64().unwrap_or(0.0),
            strong: h["strong"].as_bool().unwrap_or(false),
            coverage: h["coverage"].as_f64().unwrap_or(0.0),
            z: h["z"].as_f64(),
            passage: h["offset"].as_u64().zip(h["passage"].as_str()).map(|(at, text)| search::Passage { offset: at as usize, text: text.to_owned() }),
        })
        .collect();
    Ok(search::SearchResponse {
        mode,
        reason,
        results,
    })
}

#[cfg(test)]
fn search_tool(root: &std::path::Path, _ai: &Value, project: Option<&str>, args: &Value) -> Result<Value, Refusal> {
    let (query, scope, limit) = parse_search_args(project, args)?;
    let resp = search::find_hybrid(
        root,
        project,
        &query,
        scope,
        limit,
        Err("no embedding source is configured".to_owned()),
    )
    .map_err(|e| format!("memory_search failed: {e}"))?;
    Ok(format_search_response(&query, &resp, super::tool_on(_ai, "search_sessions")))
}

fn read_tool(root: &std::path::Path, project: Option<&str>, args: &Value) -> Result<Value, Refusal> {
    let id = id_arg(args, true)?.unwrap();
    let scope = scope_arg(args)?;
    let mut offset = 0usize;
    if !args["offset"].is_null() {
        offset = int(&args["offset"]).filter(|n| *n >= 0).ok_or("`offset` must be a whole number from 0.")? as usize;
    }
    stores_for(scope, project)?;
    let Some(record) = find(root, &id, scope, project).map_err(|e| store_refusal("memory_read", e))? else {
        return Ok(text_result(&format!("No memory \"{id}\" in {}.", where_(scope, project)), true));
    };
    let body: Vec<u16> = record.body.encode_utf16().collect();
    let total = body.len();
    if offset > 0 && offset >= total {
        return Ok(text_result(&format!("`offset` {offset} is past the end: the body has {total} characters."), true));
    }
    let end = total.min(offset + READ_CHARS);
    let mut head = vec![
        format!("id: {}", record.id),
        format!("scope: {}", record.scope),
        format!("revision: {}", record.revision),
        format!("name: {}", record.name),
        format!("description: {}", record.description),
        format!("type: {}", record.ty),
        format!("source: {}", record.source),
        format!("created: {}", record.created),
        format!("updated: {}", record.updated),
    ];
    if record.archived {
        head.push("archived: true".into());
    }
    if let Some(origin) = record.origin.as_deref().filter(|o| !o.is_empty()) {
        head.push(format!("origin: {origin}"));
    }
    if let Some(trust) = &record.trust {
        let meaning = match trust.as_str() {
            store::TRUST_PERSON => "saved in a turn the user sent; the wording may be the AI's".to_owned(),
            store::TRUST_CHECKED => "cites evidence PPM found".to_owned(),
            _ => "the AI's own statement: check it before relying on it".to_owned(),
        };
        head.push(format!("trust: {trust} ({meaning})"));
    }
    if let Some(evidence) = &record.evidence {
        head.push(format!("evidence: {evidence}"));
    }
    if let Some(chat) = &record.chat {
        head.push(format!("chat: {chat}"));
    }
    let mut parts = vec!["---".to_owned()];
    parts.extend(head);
    parts.push("---".into());
    parts.push(String::from_utf16_lossy(&body[offset..end]));
    if offset > 0 || end < total {
        parts.push(String::new());
        parts.push(format!("[Characters {offset}–{end} of {total}.]"));
    }
    if end < total {
        parts.push(format!("[The body goes on: call memory_read with offset {end} to read the rest.]"));
    }
    Ok(text_result(&parts.join("\n"), false))
}

/// What the server knows about who is writing; no tool argument can say it.
#[derive(Default)]
struct Writer {
    chat: Option<String>,
    /// The chat's running turn was sent by the user, from the web or Telegram.
    by_person: bool,
}

/// The citation, once found in the project; a refusal when it is not there.
fn evidence(project: Option<&str>, args: &Value) -> Result<Option<String>, Refusal> {
    let Some(cited) = args["evidence"].as_str().map(str::trim).filter(|c| !c.is_empty()) else { return Ok(None) };
    if project.is_some_and(|p| crate::memory::provenance::found(std::path::Path::new(p), cited)) {
        return Ok(Some(cited.to_owned()));
    }
    Err(format!("`evidence` \"{cited}\" was not found in this project. Give commit:<hash>, tag:<name> or file:<relative path> that exists, or leave it out."))
}

fn write_tool(root: &std::path::Path, project: Option<&str>, args: &Value, writer: &Writer) -> Result<(Value, Option<&'static str>), Refusal> {
    let id = id_arg(args, false)?;
    let asked = scope_arg(args)?;
    let name = args["name"].as_str().map(str::trim).unwrap_or("");
    if name.is_empty() || js_len(name) > MAX_NAME_CHARS {
        return Err(format!("`name` must be 1 to {MAX_NAME_CHARS} characters."));
    }
    let Some(description) = args["description"].as_str().filter(|d| js_len(d) <= MAX_DESCRIPTION_CHARS) else {
        return Err(format!("`description` must be a line of at most {MAX_DESCRIPTION_CHARS} characters."));
    };
    let Some(ty) = args["type"].as_str().filter(|t| store::TYPES.contains(t)) else {
        return Err(format!("`type` must be one of {}.", store::TYPES.join(", ")));
    };
    let Some(body) = args["body"].as_str().filter(|b| !b.trim().is_empty()) else {
        return Err("`body` must not be empty.".into());
    };
    if !args["revision"].is_null() && !args["revision"].is_string() {
        return Err("`revision` must be the revision memory_read answered.".into());
    }
    let scope: &'static str = match &id {
        None => {
            if asked == Some("project") && project.is_none() {
                return Err(NO_PROJECT.into());
            }
            asked.unwrap_or(if project.is_some() { "project" } else { "global" })
        }
        Some(id) => match find(root, id, asked, project).map_err(|e| store_refusal("memory_write", e))? {
            Some(existing) => existing.scope,
            None => return Ok((text_result(&format!("No memory \"{id}\" in {}. Omit the id to create one.", where_(asked, project)), true), None)),
        },
    };
    let cited = evidence(project, args)?;
    let input = store::Input {
        id: id.as_deref(),
        scope,
        project_path: project,
        name,
        description: &one_line(description),
        ty,
        body,
        chat: writer.chat.as_deref(),
        by_person: writer.by_person,
        evidence: cited.as_deref(),
    };
    let (record, redacted, created) = store::write_tool(root, &input, args["revision"].as_str()).map_err(|e| store_refusal("memory_write", e))?;
    Ok((
        text_result(
            &format!(
                "{} memory {} ({scope}) at revision {}; {redacted} secret{} redacted.{}",
                if created { "Created" } else { "Updated" },
                record.id,
                record.revision,
                if redacted == 1 { "" } else { "s" },
                if js_len(body) > LONG_BODY_CHARS {
                    " The body is long and rarely read whole: split it into one fact per memory, and keep the main points in the description."
                } else {
                    ""
                }
            ),
            false,
        ),
        Some(scope),
    ))
}

fn forget_tool(root: &std::path::Path, project: Option<&str>, args: &Value) -> Result<(Value, Option<&'static str>), Refusal> {
    let id = id_arg(args, true)?.unwrap();
    let asked = scope_arg(args)?;
    let Some(existing) = find(root, &id, asked, project).map_err(|e| store_refusal("memory_forget", e))? else {
        return Ok((text_result(&format!("No memory \"{id}\" in {}.", where_(asked, project)), true), None));
    };
    let record = store::archive_tool(root, &id, existing.scope, project).map_err(|e| store_refusal("memory_forget", e))?;
    Ok((
        text_result(&format!("Archived memory {} ({}): it no longer appears in lists or searches, and its file is kept.", record.id, existing.scope), false),
        Some(existing.scope),
    ))
}

/// Why a new memory is not saved yet: one like it exists. A check that cannot run never blocks the save.
async fn repeats(s: &Server, ai: &Value, project: Option<&str>, args: &Value) -> Option<String> {
    if !args["id"].is_null() || args["new_anyway"] == true || !args["name"].is_string() || !args["body"].is_string() {
        return None;
    }
    let scope = args["scope"].as_str().unwrap_or(if project.is_some() { "project" } else { "global" });
    let asked = json!({"projectPath": project, "scope": scope, "name": args["name"], "description": args["description"], "body": args["body"]});
    match s.memory_host.similar(s, ai, asked).await {
        Ok(found) => repeat_message(&found),
        Err(e) => {
            log_warn!("memory-tools", "duplicate check: {e}");
            None
        }
    }
}

fn repeat_message(found: &Value) -> Option<String> {
    let lines: Vec<String> = found
        .as_array()?
        .iter()
        .map(|m| format!("- {} ({}) \"{}\"", m["id"].as_str().unwrap_or(""), m["scope"].as_str().unwrap_or(""), m["name"].as_str().unwrap_or("")))
        .collect();
    (!lines.is_empty()).then(|| {
        format!(
            "Not saved: a memory very like this one exists.\n{}\nRead it with memory_read and update it with its id and revision. If yours is a different fact, call memory_write again with new_anyway: true.",
            lines.join("\n")
        )
    })
}

/// One memory tool call. A refusal is an error result with the reference's wording.
pub(super) async fn call(s: &Server, session: &str, ai: &Value, tool: &str, args: &Value) -> Result<Value, Failure> {
    let project = project_of(s, session).await?.map(|p| p.path);
    if tool == "memory_search" {
        let (query, scope, limit) = match parse_search_args(project.as_deref(), args) {
            Ok(parsed) => parsed,
            Err(message) => return Ok(text_result(&message, true)),
        };
        let raw = match s
            .memory_host
            .search(s, ai, project.as_deref(), &query, scope, limit)
            .await
        {
            Ok(v) => v,
            Err(e) => return Ok(text_result(&format!("memory_search failed: {e}"), true)),
        };
        return Ok(match parse_host_search_response(&raw) {
            Ok(resp) => format_search_response(&query, &resp, super::tool_on(ai, "search_sessions")),
            Err(msg) => text_result(&msg, true),
        });
    }
    let root = s.home.join("memory");
    if tool == "memory_write" {
        if let Some(refusal) = repeats(s, ai, project.as_deref(), args).await {
            return Ok(text_result(&refusal, true));
        }
    }
    // A Codex, Antigravity or Cursor chat keeps the token of the id it started under.
    let started = session.to_owned();
    let chat = crate::api::db(s.clone(), move |db| Ok(super::turn_grants::canonical(db, &started))).await?;
    let writer = Writer {
        by_person: {
            use crate::assistant::full_mode::TurnOrigin;
            let origin = s.chats.any_turn_origin(&chat).or_else(|| s.chats.any_turn_origin(session));
            matches!(origin, Some(TurnOrigin::Ws | TurnOrigin::Telegram))
        },
        chat: Some(chat),
    };
    let (tool_name, args_owned, project_path) = (tool.to_owned(), args.clone(), project.clone());
    let done = tokio::task::spawn_blocking(move || -> Result<(Value, Option<&'static str>), Refusal> {
        let project = project_path.as_deref();
        match tool_name.as_str() {
            "memory_read" => read_tool(&root, project, &args_owned).map(|v| (v, None)),
            "memory_write" => write_tool(&root, project, &args_owned, &writer),
            "memory_forget" => forget_tool(&root, project, &args_owned),
            other => Ok((text_result(&format!("Unknown tool: {other}"), true), None)),
        }
    })
    .await
    .map_err(|e| Failure(axum::http::StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    Ok(match done {
        Err(message) => text_result(&message, true),
        Ok((result, changed)) => {
            // After a successful write or forget: reconcile index, queue embeddings, and notify browser.
            if let Some(scope) = changed {
                if let Err(e) = s
                    .memory_host
                    .written(s, ai, scope, project.as_deref())
                    .await
                {
                    log_warn!("memory-tools", "after a memory write: {e}");
                    let _ = s.events.send(
                        json!({"type": "memory:changed", "projectPath": project.as_deref().unwrap_or(""), "scopes": [scope]})
                            .to_string(),
                    );
                }
            }
            result
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn root() -> tempfile::TempDir {
        tempfile::tempdir().unwrap()
    }
    fn text(v: &Value) -> String {
        v["content"][0]["text"].as_str().unwrap().to_owned()
    }

    /// The real tool path: who sent the running turn decides the trust, and a memory like the new one stops the save.
    #[tokio::test]
    async fn a_call_takes_trust_from_the_turn_and_refuses_a_repeat() {
        use crate::assistant::full_mode::TurnOrigin;
        let home = root();
        let s = crate::test_server(home.path());
        let args = json!({"scope":"global","name":"N","description":"d","type":"user","body":"b"});
        let write = |session: &'static str, args: Value| {
            let s = s.clone();
            async move { text(&call(&s, session, &json!({}), "memory_write", &args).await.unwrap_or_else(|e| panic!("{}", e.1))) }
        };
        let files = || std::fs::read_dir(home.path().join("memory/global")).map_or(0, |d| d.filter(|e| e.as_ref().is_ok_and(|e| e.path().extension().is_some_and(|x| x == "md"))).count());
        let id_in = |said: &str| said.split_whitespace().find(|w| w.starts_with("m-")).unwrap().to_owned();
        *s.memory_host.similar_answer.lock().unwrap() = Some(json!([]));
        for (session, origin, trust) in [
            ("by-ws", Some(TurnOrigin::Ws), "person"),
            ("by-telegram", Some(TurnOrigin::Telegram), "person"),
            ("by-chat", Some(TurnOrigin::Session), "ai"),
            ("by-nobody", None, "ai"),
        ] {
            s.chats.set_test_origin("__assistant__", session, origin);
            let id = id_in(&write(session, args.clone()).await);
            let read = text(&call(&s, session, &json!({}), "memory_read", &json!({"id":id,"scope":"global"})).await.unwrap_or_else(|e| panic!("{}", e.1)));
            assert!(read.contains(&format!("\ntrust: {trust} (")) && read.contains(&format!("\nchat: {session}\n")), "{session}: {read}");
        }
        let before = files();
        *s.memory_host.similar_answer.lock().unwrap() = Some(json!([{"id":"m-0000abcd","scope":"global","name":"Old"}]));
        let refused = write("by-ws", args.clone()).await;
        assert!(refused.starts_with("Not saved") && refused.contains("m-0000abcd"), "{refused}");
        assert_eq!(files(), before, "a repeat writes no file");
        let mut again = args.clone();
        again["new_anyway"] = json!(true);
        let id = id_in(&write("by-ws", again).await);
        assert_eq!(files(), before + 1);
        let read = text(&call(&s, "by-ws", &json!({}), "memory_read", &json!({"id":id,"scope":"global"})).await.unwrap_or_else(|e| panic!("{}", e.1)));
        let revision = read.lines().find_map(|l| l.strip_prefix("revision: ")).unwrap();
        let mut update = args.clone();
        update["id"] = json!(id);
        update["revision"] = json!(revision);
        let updated = write("by-ws", update).await;
        assert!(!updated.starts_with("Not saved"), "an update is never stopped: {updated}");
        assert_eq!(files(), before + 1);

        // A Codex chat keeps the token of the id it started under; the memory names the chat by the id it has now.
        *s.memory_host.similar_answer.lock().unwrap() = Some(json!([]));
        crate::api::db(s.clone(), |db| Ok(db.execute_batch("INSERT INTO chat_sessions (id, title, created) VALUES ('old-id','t',0); INSERT INTO codex_sessions (id, thread_id) VALUES ('old-id','thread-id')")?))
            .await
            .unwrap_or_else(|e| panic!("{}", e.1));
        s.chats.set_test_origin("__assistant__", "thread-id", Some(TurnOrigin::Ws));
        let id = id_in(&write("old-id", args.clone()).await);
        let read = text(&call(&s, "old-id", &json!({}), "memory_read", &json!({"id":id,"scope":"global"})).await.unwrap_or_else(|e| panic!("{}", e.1)));
        assert!(read.contains("\nchat: thread-id\n") && read.contains("\ntrust: person ("), "{read}");
    }

    /// ppm/336: chats look before they assert, and say so when nothing is known.
    #[test]
    fn the_memory_guide_asks_to_look_up_before_asserting() {
        let guide = crate::chat::shared_context::provider::MEMORY_GUIDE;
        for part in [
            "Before you state anything about earlier work",
            "search_sessions",
            "say you do not know",
            "the user said or confirmed on a card, or that you checked in code, a log or a commit",
            "your own reading",
            "scope global",
        ] {
            assert!(guide.contains(part), "{part}");
        }
    }

    /// A very long body is rarely read whole, so the answer asks for a split.
    #[test]
    fn a_long_body_is_saved_with_a_hint_to_split_it() {
        let r = root();
        let write = |body: String| text(&write_tool(r.path(), None, &json!({"name":"N","description":"d","type":"user","body":body}), &Writer::default()).unwrap().0);
        assert!(!write("x".repeat(LONG_BODY_CHARS)).contains("split"));
        let long = write("x".repeat(LONG_BODY_CHARS + 1));
        assert!(long.contains("Created memory") && long.contains("split it into one fact per memory"), "{long}");
    }

    /// ppm/186: a memory call from an Antigravity chat names its ACP id; the chat's project store is the one it writes and
    /// reads. The store is a scratch folder: nothing here touches PPM's own memory.
    #[tokio::test]
    async fn an_antigravity_chat_named_by_its_acp_id_writes_and_reads_its_project_store() {
        let dir = tempfile::tempdir().unwrap();
        let s = crate::test_server(dir.path());
        {
            let db = crate::storage::open_known(&s.home, Some(s.db_id)).unwrap();
            db.execute("INSERT INTO projects(name,path,sort_order) VALUES('alpha','/work/alpha',0)", []).unwrap();
            db.execute("INSERT INTO chat_sessions(id,project,title,created) VALUES('ppm-id-1','alpha','Chat','2026-12-16T00:00:00.000Z')", []).unwrap();
            db.execute("INSERT INTO antigravity_sessions(id,acp_id) VALUES('ppm-id-1','acp-id-1')", []).unwrap();
        }
        let store = root();
        for (named, body) in [("acp-id-1", "written by the ACP id"), ("ppm-id-1", "written by the chat id")] {
            let project = project_of(&s, named).await.unwrap().map(|p| p.path);
            assert_eq!(project.as_deref(), Some("/work/alpha"), "{named}");
            let wrote = write_tool(
                store.path(),
                project.as_deref(),
                &json!({"name": named, "description": "d", "type": store::TYPES[0], "body": body, "scope": "project"}), &Writer::default())
            .unwrap();
            let said = text(&wrote.0);
            assert!(said.starts_with("Created memory") && said.contains("(project)"), "{named}: {said}");
            let id = said.split_whitespace().nth(2).unwrap().to_owned();
            let read = read_tool(store.path(), project.as_deref(), &json!({"id": id, "scope": "project"})).unwrap();
            assert!(text(&read).contains(body), "{named}: {}", text(&read));
        }
        // The same record is a project record of that project only: a chat with no project does not see it.
        let nobody = project_of(&s, "acp-id-2").await.unwrap();
        assert!(nobody.is_none());
        let refused = read_tool(store.path(), None, &json!({"id": "m-0000000000000000", "scope": "project"})).unwrap_err();
        assert!(refused.contains("has no project"), "{refused}");
    }

    /// ppm/336: the server's facts and the citation decide trust; no argument can claim it.
    #[test]
    fn a_saved_memory_says_how_far_to_believe_it() {
        let r = root();
        let project = root();
        std::fs::write(project.path().join("a.txt"), "x").unwrap();
        let path = project.path().to_str().unwrap();
        let save = |args: Value, writer: &Writer| {
            let said = text(&write_tool(r.path(), Some(path), &args, writer)?.0);
            let id = said.split_whitespace().nth(2).unwrap().to_owned();
            Ok::<_, String>(text(&read_tool(r.path(), Some(path), &json!({"id": id})).unwrap()))
        };
        let args = |name: &str| json!({"name": name, "description": "d", "type": "project", "body": "b"});
        let mut claimed = args("claimed");
        claimed["trust"] = json!("person");
        claimed["chat"] = json!("another");
        let read = save(claimed, &Writer { chat: Some("s-1".into()), by_person: false }).unwrap();
        assert!(read.contains("trust: ai (") && read.contains("chat: s-1"), "{read}");
        let read = save(args("typed"), &Writer { chat: Some("s-2".into()), by_person: true }).unwrap();
        assert!(read.contains("trust: person ("), "{read}");
        let mut cited = args("cited");
        cited["evidence"] = json!("file:a.txt");
        let read = save(cited, &Writer::default()).unwrap();
        assert!(read.contains("trust: checked (cites evidence PPM found") && read.contains("evidence: file:a.txt"), "{read}");
        let mut both = args("cited by a person");
        both["evidence"] = json!("file:a.txt");
        let read = save(both, &Writer { chat: None, by_person: true }).unwrap();
        assert!(read.contains("trust: person (") && read.contains("evidence: file:a.txt"), "{read}");
        let mut missing = args("missing");
        missing["evidence"] = json!("file:gone.txt");
        assert!(save(missing, &Writer::default()).unwrap_err().contains("was not found"));
    }

    #[test]
    fn a_repeated_memory_is_answered_with_the_one_to_update() {
        assert_eq!(repeat_message(&json!([])), None);
        let said = repeat_message(&json!([{"id": "m-1", "scope": "project", "name": "Deploy"}])).unwrap();
        assert!(said.starts_with("Not saved") && said.contains("m-1 (project) \"Deploy\"") && said.contains("new_anyway"), "{said}");
    }

    #[test]
    fn tofixed_rounds_a_tie_up_like_javascript() {
        assert_eq!((fixed2(0.125), fixed2(1.0), fixed2(0.5), fixed2(0.3333)), ("0.13".into(), "1.00".into(), "0.50".into(), "0.33".into()));
    }

    #[test]
    fn a_chat_without_a_project_reaches_only_the_global_store() {
        let r = root();
        let w = write_tool(r.path(), None, &json!({"name":"Pref","description":"d","type":"user","body":"b"}), &Writer::default()).unwrap();
        assert!(text(&w.0).contains("(global)") && w.1 == Some("global"));
        assert_eq!(write_tool(r.path(), None, &json!({"scope":"project","name":"x","description":"d","type":"user","body":"b"}), &Writer::default()).unwrap_err(), NO_PROJECT);
        assert_eq!(search_tool(r.path(), &json!({}), None, &json!({"query":"x","scope":"project"})).unwrap_err(), NO_PROJECT);
        assert_eq!(read_tool(r.path(), None, &json!({"id":"m-x","scope":"project"})).unwrap_err(), NO_PROJECT);
    }

    #[test]
    fn a_read_is_cut_at_the_limit_with_the_offset_of_the_rest_and_an_update_needs_the_revision() {
        let r = root();
        let body = "é".repeat(READ_CHARS + 5);
        let created = write_tool(r.path(), Some("/work/app"), &json!({"name":"Long","description":"a\nb","type":"project","body":body}), &Writer::default()).unwrap().0;
        let id = text(&created).split_whitespace().nth(2).unwrap().to_owned();
        let first = text(&read_tool(r.path(), Some("/work/app"), &json!({"id":id})).unwrap());
        assert!(first.contains("description: a b") && first.contains(&format!("[Characters 0–{READ_CHARS} of {}.]", READ_CHARS + 5)), "{first}");
        assert!(first.contains(&format!("call memory_read with offset {READ_CHARS}")));
        let rest = text(&read_tool(r.path(), Some("/work/app"), &json!({"id":id,"offset":READ_CHARS})).unwrap());
        assert!(rest.contains("é\n\n[Characters") || rest.contains("ééééé"), "{rest}");
        assert_eq!(text(&read_tool(r.path(), Some("/work/app"), &json!({"id":id,"offset":READ_CHARS + 9})).unwrap()), format!("`offset` {} is past the end: the body has {} characters.", READ_CHARS + 9, READ_CHARS + 5));
        let stale = write_tool(r.path(), Some("/work/app"), &json!({"id":id,"revision":"aaaaaaaaaaaa","name":"L","description":"d","type":"project","body":"new"}), &Writer::default()).unwrap_err();
        assert!(stale.contains("not aaaaaaaaaaaa") && stale.contains("Current revision: "), "{stale}");
    }

    #[test]
    fn a_forgotten_memory_is_archived_and_a_missing_one_says_where_it_looked() {
        let r = root();
        let created = write_tool(r.path(), None, &json!({"name":"N","description":"d","type":"user","body":"b"}), &Writer::default()).unwrap().0;
        let id = text(&created).split_whitespace().nth(2).unwrap().to_owned();
        let gone = forget_tool(r.path(), None, &json!({"id":id})).unwrap();
        assert!(text(&gone.0).starts_with(&format!("Archived memory {id} (global)")) && gone.1 == Some("global"));
        let missing = forget_tool(r.path(), Some("/p"), &json!({"id":"m-nope"})).unwrap();
        assert_eq!((text(&missing.0).as_str(), missing.0["isError"].as_bool(), missing.1), ("No memory \"m-nope\" in this project's store or the global one.", Some(true), None));
    }

    #[test]
    fn hybrid_search_header_matches_ts_exact_wording() {
        let hybrid = format_search_response(
            "ocean",
            &search::SearchResponse {
                mode: search::SearchMode::Hybrid,
                reason: None,
                results: vec![search::Hit {
                    id: "m-1".into(),
                    scope: "global".into(),
                    name: "Voyage".into(),
                    description: "crossing".into(),
                    source: "ppm".into(),
                    score: 1.0,
                    strong: true,
                    coverage: 0.0,
                    z: None,
                    passage: None,
                }],
            },
            true,
        );
        assert!(text(&hybrid).starts_with("Search mode: keywords and meaning.\n"));
        let fallback = format_search_response(
            "ocean",
            &search::SearchResponse {
                mode: search::SearchMode::Text,
                reason: Some("embedding the query timed out after 3 s".into()),
                results: vec![],
            },
            true,
        );
        assert!(
            text(&fallback)
                .starts_with("Search mode: keywords only (embedding the query timed out after 3 s).\n")
        );
    }

    /// One clear match does not hide the closest others: the list is filled to five and says which is which.
    #[test]
    fn a_clear_match_is_followed_by_the_closest_others_up_to_five() {
        let hit = |n: usize, strong: bool| search::Hit {
            id: format!("m-{n}"),
            scope: "global".into(),
            name: "Voyage".into(),
            description: "crossing".into(),
            source: "ppm".into(),
            score: 1.0,
            strong,
            coverage: 0.0,
            z: None,
            passage: None,
        };
        let list = |strong: usize| {
            let results = (1..=8).map(|n| hit(n, n <= strong)).collect();
            text(&format_search_response("ocean", &search::SearchResponse { mode: search::SearchMode::Hybrid, reason: None, results }, true))
        };
        let one = list(1);
        assert!(one.find("m-1 ").unwrap() < one.find("Less clear").unwrap(), "{one}");
        assert!(one.find("Less clear").unwrap() < one.find("m-2 ").unwrap(), "{one}");
        assert!(one.contains("m-5 ") && !one.contains("m-6 "), "{one}");
        let many = list(6);
        assert!(many.contains("m-6 ") && !many.contains("m-7 ") && !many.contains("Less clear"), "{many}");
    }

    /// A question without an answer says so, keeps the closest five and points at the chat history.
    #[test]
    fn no_clear_match_points_to_the_chat_history() {
        let weak = |n: usize| search::Hit {
            id: format!("m-{n}"),
            scope: "global".into(),
            name: "Voyage".into(),
            description: "crossing".into(),
            source: "ppm".into(),
            score: 1.0,
            strong: false,
            coverage: 0.0,
            z: None,
            passage: None,
        };
        let response = search::SearchResponse { mode: search::SearchMode::Hybrid, reason: None, results: (1..=8).map(weak).collect() };
        let out = text(&format_search_response("ocean", &response, true));
        assert!(out.contains("No memory clearly matches"), "{out}");
        assert!(out.contains("The closest ones, which may or may not answer it; read one if its name fits"), "{out}");
        assert!(!out.contains("probably unrelated"), "{out}");
        assert!(out.contains("m-5") && !out.contains("m-6"), "{out}");
        assert!(out.contains("search_sessions"), "{out}");
        let off = text(&format_search_response("ocean", &response, false));
        assert!(!off.contains("search_sessions"), "{off}");
    }
}
