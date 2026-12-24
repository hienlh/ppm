//! A chat's permission mode: which modes exist and which is more permissive, how each is named, what a person or an
//! AI may type for one, the mode a project starts its new chats in, the per-project Bypass approval, and the mode a
//! chat with no mode of its own runs in. Port of `src/shared/chat-permission-mode.ts`,
//! `src/services/chat-mode/project-chat-mode.ts` and `providerDefaultMode` / `chatDefaultMode` of
//! `src/server/ws/chat-deliver-user-message.ts` (TS `76b70b9d1`).
//!
//! Rank, least to most permissive: plan < default ("Ask before edits") < acceptEdits < bypassPermissions. A mode PPM
//! does not know ranks as the most permissive (`permissionRank`), so an unknown mode is asked about, never trusted.

use rusqlite::{Connection, OptionalExtension};
use serde_json::Value;

use crate::smart_approval::project_settings::{CHAT_PERMISSION_MODES, PROJECT_BYPASS_APPROVAL_KEY, PROJECT_DEFAULT_MODE_KEY};

/// `permissionRank`.
pub(crate) fn rank(mode: Option<&str>) -> u8 {
    match mode {
        Some("plan") => 0,
        Some("default") => 1,
        Some("acceptEdits") => 2,
        _ => 3,
    }
}

/// The stricter of two modes (the lower `rank`): what a call is decided in while a turn keeps one mode and the chat has
/// moved to another (ppm/297).
pub(crate) fn stricter<'a>(a: &'a str, b: &'a str) -> &'a str {
    if rank(Some(b)) < rank(Some(a)) { b } else { a }
}

pub(crate) fn is_chat_permission_mode(mode: &str) -> bool {
    CHAT_PERMISSION_MODES.contains(&mode)
}

/// `CHAT_MODE_LABELS`, and a mode PPM does not know by its own name.
pub(crate) fn label(mode: &str) -> &str {
    match mode {
        "plan" => "Plan mode",
        "default" => "Ask before edits",
        "acceptEdits" => "Smart",
        "bypassPermissions" => "Bypass permissions",
        other => other,
    }
}

/// `parseChatPermissionMode`: a mode from what a person or an AI typed (`bypass`, `ask`, `acceptEdits`…).
///
/// TS looks the lower-cased text up in a plain object, so a key `Object.prototype` has (`constructor`, `__proto__`,
/// `toString`…) answers a function or an object rather than nothing. That is a bug, not a mode: it is refused here.
pub(crate) fn parse(raw: &Value) -> Option<&'static str> {
    let text = raw.as_str()?;
    Some(match crate::basic::appearance::js_trim(text).to_lowercase().as_str() {
        "plan" => "plan",
        "default" | "ask" => "default",
        "acceptedits" | "accept-edits" | "edits" | "auto" | "auto-edit" => "acceptEdits",
        "bypasspermissions" | "bypass" => "bypassPermissions",
        _ => return None,
    })
}

/// `isModeRaise`: whether moving a chat from `from` to `to` gives it more rights. An unknown `from` counts as the most
/// permissive.
pub(crate) fn is_mode_raise(from: Option<&str>, to: &str) -> bool {
    rank(Some(to)) > rank(from)
}

/// `looserMode`: the more permissive of two modes; `a` on a tie.
pub(crate) fn looser_mode<'a>(a: &'a str, b: &'a str) -> &'a str {
    if rank(Some(a)) >= rank(Some(b)) { a } else { b }
}

/// `childPermissionMode`: the mode a chat created by another chat starts in — its creator's when the project sets
/// none, else the higher of its creator's and the project's.
pub(crate) fn child_permission_mode<'a>(parent: &'a str, project_default: Option<&'a str>) -> &'a str {
    project_default.map_or(parent, |project| looser_mode(parent, project))
}

/// A registered project's settings JSON; None when the project is not registered or its settings cannot be read.
fn project_settings(db: &Connection, project: &str) -> Option<Value> {
    db.query_row("SELECT 1 FROM projects WHERE name=?1", [project], |_| Ok(())).optional().ok()??;
    let extra: Option<String> =
        db.query_row("SELECT extra FROM project_settings WHERE name=?1", [project], |r| r.get(0)).optional().ok()?;
    Some(extra.and_then(|e| serde_json::from_str(&e).ok()).unwrap_or(Value::Null))
}

/// `projectDefaultModeForPath`: the mode a project starts its new chats in (Project menu → Permissions). None when the
/// project sets none, is not registered (the PPM Assistant's work dir is not), or its settings cannot be read.
pub(crate) fn project_default_mode(db: &Connection, project: &str) -> Option<String> {
    project_settings(db, project)?
        .get(PROJECT_DEFAULT_MODE_KEY)
        .and_then(Value::as_str)
        .filter(|m| is_chat_permission_mode(m))
        .map(str::to_owned)
}

/// `projectBypassAllowed`: the user allowed Bypass for the project's chats once, on a mode card (`{ at }`, written only
/// by the server). False when unreadable.
pub(crate) fn project_bypass_allowed(db: &Connection, project: &str) -> bool {
    project_settings(db, project).is_some_and(|settings| {
        settings
            .get(PROJECT_BYPASS_APPROVAL_KEY)
            .and_then(|v| v.get("at"))
            .and_then(Value::as_str)
            .is_some_and(|at| !at.is_empty())
    })
}

/// `recordProjectBypassApproval`: merged into the project's settings, the other keys kept.
pub(crate) fn record_project_bypass_approval(db: &Connection, project: &str) -> rusqlite::Result<()> {
    let at = serde_json::json!({ "at": crate::schedules::store::iso_now() }).to_string();
    db.execute(
        "INSERT INTO project_settings(name,extra) SELECT name,json_object(?2,json(?3)) FROM projects WHERE name=?1
         ON CONFLICT(name) DO UPDATE SET extra=json_set(CASE WHEN json_valid(extra) AND json_type(extra)='object' THEN extra ELSE '{}' END,'$.'||?2,json(?3))",
        rusqlite::params![project, PROJECT_BYPASS_APPROVAL_KEY, at],
    )?;
    Ok(())
}

/// Every id a chat's mode may be kept or asked under: `chat_ids` (itself, a Codex chat's id and thread id) plus the stored
/// id behind an Antigravity `acp_id` or a Cursor `cli_id` the session list names it by, and those public ids of a stored id.
pub(crate) fn mode_ids(db: &Connection, session: &str) -> rusqlite::Result<Vec<String>> {
    let mut ids = crate::schedules::view::chat_ids(db, session)?;
    for sql in ["SELECT id FROM antigravity_sessions WHERE acp_id=?1", "SELECT id FROM cursor_sessions WHERE cli_id=?1"] {
        if let Some(stored) = db.query_row(sql, [session], |r| r.get::<_, String>(0)).optional()? {
            ids.push(stored);
        }
    }
    let stored = ids.clone();
    for id in &stored {
        for sql in ["SELECT acp_id FROM antigravity_sessions WHERE id=?1", "SELECT cli_id FROM cursor_sessions WHERE id=?1"] {
            if let Some(public) = db.query_row(sql, [id], |r| r.get::<_, Option<String>>(0)).optional()?.flatten() {
                ids.push(public);
            }
        }
    }
    ids.sort();
    ids.dedup();
    Ok(ids)
}

/// `projectDefaultModeForSession`: the project default of the project a chat belongs to, under any id it has had.
pub(crate) fn project_default_mode_for_session(db: &Connection, session: &str) -> Option<String> {
    for id in mode_ids(db, session).ok()? {
        let project: Option<String> =
            db.query_row("SELECT project FROM chat_sessions WHERE id=?1", [&id], |r| r.get(0)).optional().ok().flatten();
        if let Some(project) = project {
            return project_default_mode(db, &project);
        }
    }
    None
}

/// `getStoredPermissionModeAnyAlias`.
pub(crate) fn stored_any_alias(db: &Connection, session: &str) -> Option<String> {
    mode_ids(db, session).ok()?.into_iter().find_map(|id| {
        db.query_row("SELECT mode FROM chat_permission_modes WHERE id=?1", [&id], |r| r.get::<_, String>(0))
            .optional()
            .ok()
            .flatten()
            .filter(|m| !m.is_empty())
    })
}

/// `providerDefaultMode`: a provider's configured mode, Bypass when it names none PPM knows.
pub(crate) fn provider_default_mode(ai: &Value, provider: &str) -> String {
    ai["providers"][provider]["permission_mode"]
        .as_str()
        .filter(|m| is_chat_permission_mode(m))
        .unwrap_or("bypassPermissions")
        .to_owned()
}

/// `chatDefaultMode`: what a chat with no mode of its own runs in, and where that came from.
pub(crate) fn chat_default_mode(db: &Connection, ai: &Value, session: &str, provider: &str) -> (String, &'static str) {
    match project_default_mode_for_session(db, session) {
        Some(mode) => (mode, "project-default"),
        None => (provider_default_mode(ai, provider), "provider-default"),
    }
}

/// `chatTargetMode`: the mode a message would run in now in this chat, and where that came from — a running turn's
/// mode, else the stored one, else the mode the chat's latest message asked for, else `chatDefaultMode`.
pub(crate) fn target_mode(
    db: &Connection,
    ai: &Value,
    chats: &std::collections::HashMap<String, crate::schedules::scheduler::ChatTargetState>,
    session: &str,
    provider: &str,
) -> (String, &'static str) {
    let entry = mode_ids(db, session).unwrap_or_default().into_iter().find_map(|id| chats.get(&id));
    let provider = entry.map_or(provider, |e| e.provider.as_str());
    if let Some(live) = entry.filter(|e| e.running).and_then(|e| e.live_mode.clone()) {
        return (live, "running");
    }
    if let Some(stored) = stored_any_alias(db, session) {
        return (stored, "stored");
    }
    if let Some(asked) = entry.and_then(|e| e.entry_mode.clone()) {
        return (asked, "live");
    }
    chat_default_mode(db, ai, session, provider)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::schedules::scheduler::ChatTargetState;
    use serde_json::json;
    use std::collections::HashMap;

    fn db() -> (tempfile::TempDir, Connection) {
        let dir = tempfile::tempdir().unwrap();
        let db = crate::storage::open(dir.path()).unwrap().detach();
        db.execute("INSERT INTO projects(name,path,sort_order) VALUES('demo','/tmp/demo',0)", []).unwrap();
        db.execute("INSERT INTO chat_sessions(id,project,title,created) VALUES('c1','demo','t','2026-12-04T00:00:00.000Z')", []).unwrap();
        (dir, db)
    }

    #[test]
    fn parse_takes_names_and_aliases_after_a_javascript_trim_and_refuses_object_prototype_keys() {
        for (raw, want) in [
            ("plan", "plan"), ("ask", "default"), ("  Default ", "default"), ("acceptEdits", "acceptEdits"),
            ("accept-edits", "acceptEdits"), ("EDITS", "acceptEdits"), ("auto", "acceptEdits"), ("auto-edit", "acceptEdits"),
            ("bypass", "bypassPermissions"), ("BypassPermissions", "bypassPermissions"), ("\u{feff}bypass", "bypassPermissions"),
        ] {
            assert_eq!(parse(&json!(raw)), Some(want), "{raw:?}");
        }
        // JavaScript's trim keeps U+0085, so neither side reads a mode there.
        for raw in ["\u{85}plan", "", "full", "constructor", "__proto__", "toString", "hasOwnProperty", "valueOf"] {
            assert_eq!(parse(&json!(raw)), None, "{raw:?}");
        }
        assert_eq!(parse(&json!(3)), None);
    }

    #[test]
    fn the_stricter_of_two_modes_is_the_lower_one() {
        assert_eq!(stricter("bypassPermissions", "default"), "default");
        assert_eq!(stricter("plan", "acceptEdits"), "plan");
        assert_eq!(stricter("acceptEdits", "acceptEdits"), "acceptEdits");
    }

    #[test]
    fn rank_raise_and_child_modes_follow_the_typescript_order() {
        assert!(is_mode_raise(Some("default"), "acceptEdits"));
        assert!(!is_mode_raise(Some("bypassPermissions"), "plan"));
        // An unknown current mode counts as the most permissive: nothing is a raise from it.
        assert!(!is_mode_raise(Some("weird"), "bypassPermissions"));
        assert!(!is_mode_raise(None, "bypassPermissions"));
        assert_eq!(child_permission_mode("default", None), "default");
        assert_eq!(child_permission_mode("default", Some("acceptEdits")), "acceptEdits");
        assert_eq!(child_permission_mode("bypassPermissions", Some("plan")), "bypassPermissions");
        assert_eq!(label("acceptEdits"), "Smart");
        assert_eq!(label("weird"), "weird");
    }

    #[test]
    fn the_project_default_and_bypass_approval_are_read_from_a_registered_project_only() {
        let (_dir, db) = db();
        assert_eq!(project_default_mode(&db, "demo"), None);
        assert!(!project_bypass_allowed(&db, "demo"));
        db.execute("INSERT INTO project_settings(name,extra) VALUES('demo',?1)", [json!({"defaultPermissionMode": "nonsense", "keep": 1}).to_string()]).unwrap();
        assert_eq!(project_default_mode(&db, "demo"), None);
        db.execute("UPDATE project_settings SET extra=json_set(extra,'$.defaultPermissionMode','plan')", []).unwrap();
        assert_eq!(project_default_mode(&db, "demo").as_deref(), Some("plan"));
        assert_eq!(project_default_mode_for_session(&db, "c1").as_deref(), Some("plan"));
        assert_eq!(project_default_mode(&db, "other"), None);
        record_project_bypass_approval(&db, "demo").unwrap();
        assert!(project_bypass_allowed(&db, "demo"));
        let extra: Value = serde_json::from_str(&db.query_row("SELECT extra FROM project_settings WHERE name='demo'", [], |r| r.get::<_, String>(0)).unwrap()).unwrap();
        assert_eq!(extra["keep"], 1, "the other settings are kept");
        assert!(extra["bypassApproval"]["at"].as_str().is_some_and(|at| at.ends_with('Z') && at.len() == 24), "{extra}");
        // An unregistered project is never written.
        record_project_bypass_approval(&db, "other").unwrap();
        assert!(!project_bypass_allowed(&db, "other"));
    }

    #[test]
    fn target_mode_prefers_a_running_turn_then_the_stored_mode_then_the_asked_one_then_the_defaults() {
        let (_dir, db) = db();
        let ai = json!({"providers": {"claude": {"permission_mode": "acceptEdits"}, "codex": {"permission_mode": "x"}}});
        let none = HashMap::new();
        assert_eq!(target_mode(&db, &ai, &none, "c1", "claude"), ("acceptEdits".into(), "provider-default"));
        assert_eq!(target_mode(&db, &ai, &none, "c1", "codex"), ("bypassPermissions".into(), "provider-default"));
        db.execute("INSERT INTO project_settings(name,extra) VALUES('demo','{\"defaultPermissionMode\":\"default\"}')", []).unwrap();
        assert_eq!(target_mode(&db, &ai, &none, "c1", "claude"), ("default".into(), "project-default"));
        let live = |running, live: Option<&str>, entry: Option<&str>| {
            HashMap::from([("c1".to_owned(), ChatTargetState { provider: "claude".into(), running, live_mode: live.map(Into::into), entry_mode: entry.map(Into::into) })])
        };
        assert_eq!(target_mode(&db, &ai, &live(false, Some("plan"), Some("acceptEdits")), "c1", "claude"), ("acceptEdits".into(), "live"));
        db.execute("INSERT INTO chat_permission_modes(id,mode) VALUES('c1','bypassPermissions')", []).unwrap();
        assert_eq!(target_mode(&db, &ai, &live(false, Some("plan"), Some("acceptEdits")), "c1", "claude"), ("bypassPermissions".into(), "stored"));
        assert_eq!(target_mode(&db, &ai, &live(true, Some("plan"), Some("acceptEdits")), "c1", "claude"), ("plan".into(), "running"));
    }
}
