//! `open_file` and `open_preview` (`tab-tools-mcp-endpoint.ts`): a file the agent could already read, shown in a PPM tab on the device
//! the user is chatting from. The device answers with `tab_open_result` once the tab is open and, for an HTML page, once the page has
//! loaded and been checked; nothing a tab shows comes back except that check.
use crate::{
    api::{self, Failure},
    assistant::{
        device_broker::{tab_open_broker, Outcome},
        private_paths::Places,
        project_scope::Listed,
        tab_target::{resolve_target, FolderScope, Rules, Target},
    },
    mcp_http::text_result,
    Server,
};
use rusqlite::OptionalExtension;
use serde_json::{json, Value};
use std::time::Duration;

/// How long a device has to say the tab is open.
const OPEN_FILE_WAIT: Duration = Duration::from_millis(8_000);
/// How long a device has to open a page, let it load and check it.
const OPEN_PREVIEW_WAIT: Duration = Duration::from_millis(40_000);
const MAX_TAB_LINE: f64 = 10_000_000.0;
const MAX_TAB_OPEN_ERROR_CHARS: usize = 300;
const MAX_SHOWN_PROJECT_CHARS: usize = 200;

/// A device's answer, validated (`parseTabOpenResult`); the report is kept as sent and judged where it is used.
pub(crate) fn parse_tab_open_result(raw: &Value) -> Option<Value> {
    let r = raw.as_object()?;
    if r.get("type")? != "tab_open_result" {
        return None;
    }
    let id = r.get("requestId")?.as_str()?;
    // `/^[A-Za-z0-9_-]{8,64}$/`
    if !(8..=64).contains(&id.len()) || !id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-') {
        return None;
    }
    let opened = r.get("opened")?.as_bool()?;
    let mut out = json!({"type": "tab_open_result", "requestId": id, "opened": opened});
    let cut = |s: &str, n: usize| String::from_utf16_lossy(&s.encode_utf16().take(n).collect::<Vec<_>>());
    if let Some(e) = r.get("error").and_then(Value::as_str).filter(|e| !e.is_empty()) {
        out["error"] = json!(cut(e, MAX_TAB_OPEN_ERROR_CHARS));
    }
    if let Some(p) = r.get("shownProject").and_then(Value::as_str).filter(|p| !p.is_empty()) {
        out["shownProject"] = json!(cut(p, MAX_SHOWN_PROJECT_CHARS));
    }
    if let Some(report) = r.get("report") {
        out["report"] = report.clone();
    }
    Some(out)
}

/// What a device said went wrong; it may quote a page, which the page's scripts wrote.
pub(super) fn device_error(error: Option<&str>) -> String {
    match error.filter(|e| !e.is_empty()) {
        Some(e) => crate::design_mcp::neutralize_fences(&e.chars().map(|c| if c.is_ascii_control() { ' ' } else { c }).collect::<String>()),
        None => "it gave no reason".into(),
    }
}

/// The session's project as it is now: its name and folder, or `None` for a chat with no project.
fn session_project(db: &rusqlite::Connection, session: &str) -> Result<Option<Listed>, Failure> {
    let name: Option<String> = db
        .query_row(
            "SELECT s.project FROM chat_sessions s LEFT JOIN codex_sessions c ON c.id = s.id LEFT JOIN antigravity_sessions a ON a.id = s.id WHERE (s.id = ?1 OR c.thread_id = ?1 OR a.acp_id = ?1) AND s.id NOT IN (SELECT id FROM internal_chats)",
            [session],
            |r| r.get(0),
        )
        .optional()?
        .flatten();
    let Some(name) = name else { return Ok(None) };
    Ok(db
        .query_row("SELECT path FROM projects WHERE name = ?1", [&name], |r| r.get::<_, String>(0))
        .optional()?
        .map(|path| Listed { name, path }))
}

/// The session's project as it is now (`sessionProject` in the reference), for the tools that work on a project's own data.
pub(super) async fn project_of(s: &Server, session: &str) -> Result<Option<Listed>, Failure> {
    let session = session.to_owned();
    api::db(s.clone(), move |db| session_project(db, &session)).await
}

async fn resolve(s: &Server, session: &str, path: &Value, folder: bool) -> Result<Result<Target, String>, Failure> {
    let (server, session, path) = (s.clone(), session.to_owned(), path.clone());
    {
        api::db(server.clone(), move |db| {
            let project = session_project(db, &session)?;
            let home = std::env::var_os("HOME").map(std::path::PathBuf::from).unwrap_or_default();
            let rules = Rules::new(&server.home, &home, Some(server.protected.clone()));
            let scope = folder.then(|| FolderScope {
                places: Places::live(&server.home),
                project_roots: db
                    .prepare("SELECT path FROM projects")
                    .and_then(|mut q| q.query_map([], |r| r.get::<_, String>(0))?.collect::<Result<Vec<_>, _>>())
                    .unwrap_or_default()
                    .into_iter()
                    .map(Into::into)
                    .collect(),
            });
            Ok(resolve_target(&rules, &home, project.as_ref(), &path, scope.as_ref()))
        })
        .await
    }
}

/// How a failed request reads to the agent: with no device, the file is still where it was.
fn failure(reason: &str, message: &str, target: &Target) -> Value {
    if reason == "no-device" {
        return text_result(&format!("{message} The file is at {}; tell the user where to find it.", target.display), true);
    }
    text_result(message, true)
}

pub(super) async fn call(s: &Server, session: &str, tool: &str, args: &Value) -> Result<Value, Failure> {
    let target = match resolve(s, session, &args["path"], tool == "open_file").await? {
        Ok(t) => t,
        Err(e) => return Ok(text_result(&e, true)),
    };
    if tool == "open_file" { open_file(session, &target, args).await } else { open_preview(session, &target, args).await }
}

async fn ask(session: &str, request: Value, wait: Duration, target: &Target) -> Result<Value, Value> {
    match tab_open_broker().request(session, &request, Some(wait), None).await {
        Outcome::Failed { reason, message } => Err(failure(reason.as_str(), &message, target)),
        Outcome::Answered(result) if result["opened"] != true => {
            Err(text_result(&format!("The user's device could not open {}: {}", target.display, device_error(result["error"].as_str())), true))
        }
        Outcome::Answered(result) => Ok(result),
    }
}

async fn open_file(session: &str, target: &Target, args: &Value) -> Result<Value, Failure> {
    if target.folder {
        let request = json!({"tool": "open_file", "filePath": target.file_path, "projectName": null, "folder": true});
        return Ok(match ask(session, request, OPEN_FILE_WAIT, target).await {
            Ok(_) => text_result(&format!("Opened the file browser at {} on the user's device.", target.display), false),
            Err(e) => e,
        });
    }
    let mut line: Option<u64> = None;
    if !args["line"].is_null() && args.get("line").is_some() {
        match args["line"].as_f64().filter(|n| n.fract() == 0.0 && *n >= 1.0 && *n <= MAX_TAB_LINE) {
            Some(n) => line = Some(n as u64),
            None => return Ok(text_result("`line` must be a whole number from 1.", true)),
        }
    }
    let mut request = json!({"tool": "open_file", "filePath": target.file_path, "projectName": target.project_name});
    if let Some(n) = line {
        request["line"] = json!(n);
    }
    Ok(match ask(session, request, OPEN_FILE_WAIT, target).await {
        Ok(_) => text_result(&format!("Opened {}{} in a PPM tab on the user's device.", target.display, line.map(|n| format!(" at line {n}")).unwrap_or_default()), false),
        Err(e) => e,
    })
}

async fn open_preview(session: &str, target: &Target, args: &Value) -> Result<Value, Failure> {
    let screenshot = args["screenshot"] != false;
    let mut request = json!({"tool": "open_preview", "filePath": target.file_path, "projectName": target.project_name});
    if target.html {
        request["check"] = json!({"screenshot": screenshot});
    }
    let wait = if target.html { OPEN_PREVIEW_WAIT } else { OPEN_FILE_WAIT };
    let result = match ask(session, request, wait, target).await {
        Ok(r) => r,
        Err(e) => return Ok(e),
    };
    if !target.html {
        return Ok(text_result(&format!("Opened {} in a PPM tab on the user's device.", target.display), false));
    }
    Ok(match result.get("report").and_then(|r| crate::design_mcp::format_preview(r, &target.display)) {
        Some(content) => content,
        None => text_result(
            &format!("Opened {} in a PPM tab on the user's device, but it could not be checked: {}.", target.display, device_error(result["error"].as_str())),
            false,
        ),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_device_answer_is_validated_and_its_text_cut() {
        let ok = parse_tab_open_result(&json!({"type":"tab_open_result","requestId":"abcdefgh","opened":true,"error":"x".repeat(400),"shownProject":"demo","extra":1})).unwrap();
        assert_eq!(ok["error"].as_str().unwrap().len(), 300);
        assert_eq!(ok["shownProject"], "demo");
        assert!(ok.get("extra").is_none());
        for bad in [
            json!(null),
            json!({"type":"x","requestId":"abcdefgh","opened":true}),
            json!({"type":"tab_open_result","requestId":"short","opened":true}),
            json!({"type":"tab_open_result","requestId":"abc def gh","opened":true}),
            json!({"type":"tab_open_result","requestId":"abcdefgh","opened":"yes"}),
        ] {
            assert!(parse_tab_open_result(&bad).is_none(), "{bad}");
        }
    }

    /// ppm/186: an Antigravity chat's token names its ACP id, and its project is the chat's, not "none".
    #[test]
    fn the_project_of_an_antigravity_chat_is_found_by_its_acp_id() {
        let dir = tempfile::tempdir().unwrap();
        let s = crate::test_server(dir.path());
        let db = crate::storage::open_known(&s.home, Some(s.db_id)).unwrap();
        db.execute("INSERT INTO projects(name,path,sort_order) VALUES('alpha','/work/alpha',0)", []).unwrap();
        db.execute("INSERT INTO chat_sessions(id,project,title,created) VALUES('ppm-id-1','alpha','Chat','2026-12-16T00:00:00.000Z')", []).unwrap();
        db.execute("INSERT INTO antigravity_sessions(id,acp_id) VALUES('ppm-id-1','acp-id-1')", []).unwrap();
        for named in ["ppm-id-1", "acp-id-1"] {
            let project = session_project(&db, named).unwrap().unwrap_or_else(|| panic!("{named} has no project"));
            assert_eq!((project.name.as_str(), project.path.as_str()), ("alpha", "/work/alpha"));
        }
        assert!(session_project(&db, "acp-id-2").unwrap().is_none(), "an unknown id is still no chat");
        // An internal chat belongs to no project, whichever id names it.
        db.execute("INSERT INTO chat_sessions(id,project,title,created) VALUES('ppm-int','alpha','Int','2026-12-16T00:00:00.000Z')", []).unwrap();
        db.execute("INSERT INTO internal_chats(id,folder) VALUES('ppm-int','/tmp/internal')", []).unwrap();
        db.execute("INSERT INTO antigravity_sessions(id,acp_id) VALUES('ppm-int','acp-int')", []).unwrap();
        assert!(session_project(&db, "acp-int").unwrap().is_none());
    }

    #[test]
    fn a_device_reason_is_one_line_and_has_no_fence() {
        assert_eq!(device_error(None), "it gave no reason");
        assert_eq!(device_error(Some("")), "it gave no reason");
        assert_eq!(device_error(Some("a\nb\u{7f}c")), "a b c");
        assert!(!device_error(Some("```x```")).contains("```"));
    }
}
