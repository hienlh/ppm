//! Changing one chat's permission mode, for the PPM Assistant and a manager chat (`session_set_mode`) and for
//! `ppm chat mode` (`POST /chat/sessions/:id/permission-mode`). Port of `src/services/chat-mode/chat-mode-change.ts`
//! and `chat-mode-change-live.ts` (TS `76b70b9d1`):
//!
//! - Lowering a mode (or keeping it) needs nobody's approval: it is applied at once.
//! - Raising it shows the user a card first (the session tools' broker, which neither Full mode nor a remembered rule
//!   answers for this kind) and is refused when nobody can be asked.
//! - Bypass is allowed once per project: the first card allowing a chat of the project into Bypass records it, and
//!   later raises to Bypass there ask nothing.
//! - PPM Assistant chats and chats an extension bound with a tool policy are refused: their policy decides the mode.
//!
//! Where the new mode takes effect is the chat socket's business (`Chats::apply_permission_mode`).

use serde_json::{json, Value};

use super::permission_mode::{is_mode_raise, label};
use crate::{api, collab::approvals, Server};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum AskedBy {
    Assistant,
    Manager,
    Cli,
}

impl AskedBy {
    fn as_str(self) -> &'static str {
        match self {
            Self::Assistant => "assistant",
            Self::Manager => "manager",
            Self::Cli => "cli",
        }
    }
    fn label(self) -> &'static str {
        match self {
            Self::Assistant => "PPM Assistant",
            Self::Manager => "This project's manager chat",
            Self::Cli => "The ppm command",
        }
    }
}

#[derive(Clone, Debug)]
pub(crate) struct Target {
    pub(crate) session_id: String,
    pub(crate) provider_id: String,
    pub(crate) title: String,
    pub(crate) project_name: String,
    /// A PPM Assistant chat: its mode is its policy's.
    pub(crate) assistant: bool,
    /// An extension bound it with a tool policy.
    pub(crate) bound_by_extension: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Change {
    Unchanged { session_id: String, mode: String },
    Changed {
        session_id: String,
        from: String,
        to: &'static str,
        raised: bool,
        allowed_by: &'static str,
        restart: &'static str,
        /// The running subprocess took the mode without a restart (`AppliedChatMode.live`).
        live: Option<super::live_mode::TakesEffect>,
        /// With `SafePoint`: a spawned agent runs, and the turn keeps its old mode until it finishes.
        waiting_for_agent: bool,
    },
    Refused { refusal: &'static str, message: String, from: Option<String>, to: Option<String> },
}

const REASON_MAX: usize = 500;

fn bypass_for_project(project: &str) -> String {
    format!("Chats in {project} can be moved to Bypass without asking again. Revoke it in the project's menu → Permissions.")
}
const BYPASS_WARNING: &str = "Bypass runs every tool without asking: whatever this chat does next will not ask you first.";
/// When an allowed change applies, as the card states it (`TAKES_EFFECT`).
const TAKES_EFFECT: &str = "At once, a running turn included: from its next step (a Codex chat is paused between two steps, once no command is running, and goes on; while it runs an agent, after the agent finishes)";

/// `modeChangeSummary`: what the raise card shows, built from what the server checked.
pub(crate) fn summary(target: &Target, mode: &str, asked_by: AskedBy, reason: Option<&str>, from: &str) -> Value {
    let mut facts = vec![
        json!({"label": "Chat", "value": format!("{} ({})", target.title, target.session_id)}),
        json!({"label": "Project", "value": target.project_name}),
        json!({"label": "Now", "value": label(from)}),
        json!({"label": "After", "value": label(mode)}),
        json!({"label": "Asked by", "value": asked_by.label()}),
        json!({"label": "Takes effect", "value": TAKES_EFFECT}),
    ];
    if mode == "bypassPermissions" {
        facts.push(json!({"label": "After this", "value": bypass_for_project(&target.project_name)}));
    }
    let mut out = json!({
        "headline": format!("Give \"{}\" more rights: {} → {}", target.title, label(from), label(mode)),
        "facts": facts,
    });
    let reason = reason.map(|r| utf16_prefix(crate::basic::appearance::js_trim(r), REASON_MAX)).filter(|r| !r.is_empty());
    if let Some(reason) = reason {
        out["body"] = json!({"label": "Why", "text": reason, "format": "text"});
    }
    if mode == "bypassPermissions" {
        out["warning"] = json!(BYPASS_WARNING);
    }
    out
}

/// `String.prototype.slice(0, units)` for text that is cut short: whole characters only (a pair is never split).
pub(crate) fn utf16_prefix(s: &str, units: usize) -> &str {
    let mut used = 0;
    for (at, c) in s.char_indices() {
        if used + c.len_utf16() > units {
            return &s[..at];
        }
        used += c.len_utf16();
    }
    s
}

/// The mode the chat runs in now (`chatTargetMode(…).mode`).
async fn current_mode(s: &Server, session: &str, provider: &str) -> Result<String, api::Failure> {
    let live = s.chats.chat_target_states();
    let (session, provider) = (session.to_owned(), provider.to_owned());
    api::db(s.clone(), move |db| {
        let ai = crate::chat::prepare::config(db)?;
        Ok(super::permission_mode::target_mode(db, &ai, &live, &session, &provider).0)
    })
    .await
}

/// `changeChatMode`. `ask_in` is the chat whose approval slot shows the card (`project`, `session`).
pub(crate) async fn change(
    s: &Server,
    target: &Target,
    mode: &'static str,
    asked_by: AskedBy,
    ask_in: (&str, &str),
    reason: Option<&str>,
) -> Result<Change, api::Failure> {
    if target.assistant {
        return Ok(Change::Refused {
            refusal: "assistant_session",
            message: "A PPM Assistant chat runs under its own permission setting (Settings → PPM Assistant), not a chat mode.".into(),
            from: None,
            to: None,
        });
    }
    if target.bound_by_extension {
        return Ok(Change::Refused {
            refusal: "bound",
            message: "An extension manages this chat's permissions with a tool policy, so its mode cannot be changed here.".into(),
            from: None,
            to: None,
        });
    }
    let from = current_mode(s, &target.session_id, &target.provider_id).await?;
    if from == mode {
        return Ok(Change::Unchanged { session_id: target.session_id.clone(), mode: mode.into() });
    }
    let raised = is_mode_raise(Some(&from), mode);
    let project = target.project_name.clone();
    let bypass_allowed = raised
        && mode == "bypassPermissions"
        && api::db(s.clone(), move |db| Ok(super::permission_mode::project_bypass_allowed(db, &project))).await?;
    let allowed_by = if bypass_allowed {
        "project"
    } else if raised {
        let input = json!({
            "kind": "mode", "targetSessionId": target.session_id, "targetTitle": target.title,
            "projectName": target.project_name, "providerId": target.provider_id, "fromMode": from, "toMode": mode,
            "askedBy": asked_by.as_str(), "summary": summary(target, mode, asked_by, reason, &from),
        });
        // The command's card sits in the changed chat's own entry, which no tab may have open (`ensureCardEntry`).
        if asked_by == AskedBy::Cli
            && crate::chat::socket::open_for_delivery_provider(
                s.clone(),
                ask_in.0.to_owned(),
                ask_in.1.to_owned(),
                &target.provider_id,
            )
            .await
            .is_err()
        {
            return Ok(Change::Refused {
                refusal: "not_allowed",
                message: format!("The mode was not changed. Project \"{}\" is not registered any more.", ask_in.0),
                from: Some(from),
                to: Some(mode.into()),
            });
        }
        match approvals::request(s, ask_in.0, ask_in.1, input, false).await {
            approvals::Outcome::Allowed(_) => "card",
            approvals::Outcome::Refused { message, .. } => {
                return Ok(Change::Refused {
                    refusal: "not_allowed",
                    message: format!("The mode was not changed. {message}"),
                    from: Some(from),
                    to: Some(mode.into()),
                })
            }
        }
    } else {
        "none"
    };
    // Read again after the card: the chat may have been given another mode while the user read it.
    let now = if allowed_by == "card" { current_mode(s, &target.session_id, &target.provider_id).await? } else { from.clone() };
    if now != from {
        return Ok(Change::Refused {
            refusal: "not_allowed",
            message: format!(
                "The mode was not changed: the chat moved from {} to {} while the card was open. Ask again if it is still needed.",
                label(&from),
                label(&now)
            ),
            from: Some(now),
            to: Some(mode.into()),
        });
    }
    if allowed_by == "card" && mode == "bypassPermissions" {
        let project = target.project_name.clone();
        api::db(s.clone(), move |db| Ok(super::permission_mode::record_project_bypass_approval(db, &project)?)).await?;
    }
    let applied = s.chats.apply_permission_mode(s, &target.session_id, mode).await?;
    Ok(Change::Changed {
        session_id: applied.session_id,
        from,
        to: mode,
        raised,
        allowed_by,
        restart: applied.restart,
        live: applied.live,
        waiting_for_agent: applied.waiting_for_agent,
    })
}

/// `describeModeChange`: one line saying what happened, for the AI's tool result and the command's output.
pub(crate) fn describe(result: &Change, title: &str) -> String {
    match result {
        Change::Refused { message, .. } => message.clone(),
        Change::Unchanged { mode, .. } => format!("\"{title}\" already runs in {}; nothing changed.", label(mode)),
        Change::Changed { from, to, allowed_by, restart, live, waiting_for_agent, .. } => {
            use super::live_mode::TakesEffect;
            let when = match (*live, *waiting_for_agent, *restart) {
                (Some(TakesEffect::NextToolCall), _, _) => "It applies at once: the chat's next step, in the running turn too, runs in the new mode.",
                (Some(TakesEffect::SafePoint), true, _) => "The chat is running an agent: its turn keeps the old mode until the agent finishes, then stops and PPM continues the chat in the new mode.",
                (Some(TakesEffect::SafePoint), false, _) => "It applies at once: the running turn stops between two steps, once no command is running, and PPM continues the chat in the new mode.",
                (_, _, "after-turn") => "Its running turn finishes in the old mode; the new one applies from its next turn.",
                (_, _, "now") => "Its idle session was restarted, so its next message starts in the new mode.",
                _ => "Its next message starts in the new mode.",
            };
            let who = match *allowed_by {
                "card" => " (the user allowed it)",
                "project" => " (the user had allowed Bypass for this project)",
                _ => "",
            };
            format!("\"{title}\" changed from {} to {}{who}. {when}", label(from), label(to))
        }
    }
}

pub fn routes() -> axum::Router<Server> {
    axum::Router::new().route(
        "/api/project/{name}/chat/sessions/{id}/permission-mode",
        axum::routing::post(set_mode),
    )
}

/// What the route reads of a chat before changing its mode.
struct Known {
    held: bool,
    provider: String,
    title: String,
    assistant: bool,
    bound: bool,
}

fn known(db: &rusqlite::Connection, project: &str, id: &str) -> rusqlite::Result<Option<Known>> {
    use rusqlite::OptionalExtension;
    let assistant: bool = db.query_row(
        "SELECT EXISTS(SELECT 1 FROM assistant_sessions a LEFT JOIN codex_sessions c ON c.id=a.id WHERE a.id=?1 OR c.thread_id=?1)",
        [id],
        |r| r.get(0),
    )?;
    let row: Option<(String, Option<String>)> = db
        .query_row(
            // The id the session list names a chat by: a Codex thread id, an Antigravity `acp_id` or a Cursor `cli_id`.
            "SELECT s.id,s.project FROM chat_sessions s LEFT JOIN codex_sessions c ON c.id=s.id
             LEFT JOIN antigravity_sessions ag ON ag.id=s.id LEFT JOIN cursor_sessions cur ON cur.id=s.id
             WHERE (s.id=?1 OR c.thread_id=?1 OR ag.acp_id=?1 OR cur.cli_id=?1) AND s.id NOT IN (SELECT id FROM internal_chats) LIMIT 1",
            [id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    let (row_id, owner) = match row {
        Some((row_id, owner)) => (row_id, owner.unwrap_or_else(|| crate::assistant::sessions::PROJECT.into())),
        None if assistant => (id.to_owned(), crate::assistant::sessions::PROJECT.into()),
        None => return Ok(None),
    };
    let exists = |sql: &str| db.query_row(sql, [id], |r| r.get::<_, bool>(0));
    let provider = if exists("SELECT EXISTS(SELECT 1 FROM codex_sessions WHERE id=?1 OR thread_id=?1)")?
        || exists("SELECT EXISTS(SELECT 1 FROM assistant_sessions WHERE id=?1 AND provider='codex')")?
    {
        "codex".to_owned()
    } else {
        db.query_row(
            "SELECT o.provider FROM other_chat_providers o
             LEFT JOIN antigravity_sessions a ON a.id=o.id LEFT JOIN cursor_sessions c ON c.id=o.id
             WHERE o.id=?1 OR a.acp_id=?1 OR c.cli_id=?1",
            [id],
            |r| r.get::<_, String>(0),
        )
        .optional()?
        .unwrap_or_else(|| "claude".into())
    };
    // `getSessionTitle(id) || id`: only the title PPM persisted (a rename, a first message, a title a tool set). The
    // title a chat was created with lives in its provider's memory in the reference until one of those happens, so a
    // fresh chat answers its id here.
    let title = db
        .query_row("SELECT title FROM session_titles WHERE session_id=?1", [id], |r| r.get::<_, Option<String>>(0))
        .optional()?
        .flatten()
        .filter(|t| !t.is_empty())
        .unwrap_or_else(|| id.to_owned());
    let bound = bound_with_tool_policy(db, &row_id)?;
    Ok(Some(Known { held: owner == project, provider, title, assistant, bound }))
}

/// `boundWithToolPolicy`: an extension bound the chat with a tool policy, which then decides its mode. True when the
/// binding cannot be read.
pub(crate) fn bound_with_tool_policy(db: &rusqlite::Connection, id: &str) -> rusqlite::Result<bool> {
    use rusqlite::OptionalExtension;
    let binding: Option<String> = db
        .query_row(
            "SELECT e.binding FROM extension_sessions e LEFT JOIN codex_sessions c ON c.id=e.id
             WHERE (e.id=?1 OR c.thread_id=?1) AND e.bindable AND NOT e.closed",
            [id],
            |r| r.get(0),
        )
        .optional()?;
    Ok(binding.is_some_and(|b| {
        serde_json::from_str::<Value>(&b).map_or(true, |v| !matches!(v.get("toolPolicy"), None | Some(Value::Null)))
    }))
}

/// `POST /chat/sessions/:id/permission-mode` `{ mode, reason? }` — what `ppm chat mode` calls. Lowering a chat's mode is
/// applied at once; raising it shows a card in that very chat and waits for the user's answer. A chat of another project
/// is 404; a PPM Assistant chat or one an extension bound with a tool policy is 409; a refused raise is 403.
async fn set_mode(
    axum::extract::State(s): axum::extract::State<Server>,
    axum::extract::Path((name, id)): axum::extract::Path<(String, String)>,
    body: axum::body::Bytes,
) -> api::Reply {
    let home = s.home.clone();
    let (project, session) = (name.clone(), id.clone());
    let found = api::db(s.clone(), move |db| {
        api::chat_project_path(db, &home, &project)?;
        Ok(known(db, &project, &session)?)
    })
    .await?;
    let Some(found) = found.filter(|k| k.held) else {
        return Err(api::Failure(axum::http::StatusCode::NOT_FOUND, format!("No chat {id} in project {name}")));
    };
    let body: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
    let Some(mode) = super::permission_mode::parse(&body["mode"]) else {
        return Err(api::bad("mode must be one of: plan, default, acceptEdits, bypassPermissions"));
    };
    let reason = body["reason"].as_str().map(|r| utf16_prefix(r, REASON_MAX));
    let target = Target {
        session_id: id.clone(),
        provider_id: found.provider,
        title: found.title.clone(),
        project_name: name.clone(),
        assistant: found.assistant,
        bound_by_extension: found.bound,
    };
    let result = change(&s, &target, mode, AskedBy::Cli, (&name, &id), reason).await?;
    let message = describe(&result, &found.title);
    Ok(api::ok(match result {
        Change::Refused { refusal, .. } => {
            let status = if refusal == "not_allowed" { axum::http::StatusCode::FORBIDDEN } else { axum::http::StatusCode::CONFLICT };
            return Err(api::Failure(status, message));
        }
        Change::Unchanged { session_id, mode } => json!({
            "sessionId": session_id, "title": found.title, "changed": false, "from": mode, "to": mode, "raised": false,
            "allowedBy": "none", "restart": "none", "message": message,
        }),
        Change::Changed { session_id, from, to, raised, allowed_by, restart, .. } => json!({
            "sessionId": session_id, "title": found.title, "changed": true, "from": from, "to": to, "raised": raised,
            "allowedBy": allowed_by, "restart": restart, "message": message,
        }),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `getSessionTitle(id) || id`: the title a chat was created with is not one PPM persisted, so a fresh chat is
    /// named by its id until a rename (or first message) writes `session_titles`.
    #[test]
    fn a_chat_is_named_by_its_persisted_title_else_its_id() {
        let dir = tempfile::tempdir().unwrap();
        let db = crate::storage::open(dir.path()).unwrap();
        db.execute("INSERT INTO projects(name,path,sort_order) VALUES('demo','/tmp/demo',0)", []).unwrap();
        db.execute(
            "INSERT INTO chat_sessions(id,project,title,created) VALUES('c1','demo','Created with','2026-12-04T00:00:00.000Z')",
            [],
        )
        .unwrap();
        let title = |db: &rusqlite::Connection| known(db, "demo", "c1").unwrap().unwrap().title;
        assert_eq!(title(&db), "c1", "the creation title is not persisted in the reference");
        db.execute("INSERT INTO session_titles(session_id,title) VALUES('c1','')", []).unwrap();
        assert_eq!(title(&db), "c1", "an empty title is no title (`||`)");
        db.execute("UPDATE session_titles SET title='Renamed'", []).unwrap();
        assert_eq!(title(&db), "Renamed");
    }

    fn changed(restart: &'static str, live: Option<super::super::live_mode::TakesEffect>, waiting_for_agent: bool) -> Change {
        Change::Changed {
            session_id: "c1".into(),
            from: "default".into(),
            to: "bypassPermissions",
            raised: true,
            allowed_by: "card",
            restart,
            live,
            waiting_for_agent,
        }
    }

    /// What each way a change took effect tells the caller, in the reference's words.
    #[test]
    fn the_change_says_how_it_took_effect() {
        use super::super::live_mode::TakesEffect;
        let said = |c: Change| describe(&c, "Chat");
        assert!(said(changed("none", Some(TakesEffect::NextToolCall), false)).contains("applies at once: the chat's next step, in the running turn too"));
        assert!(said(changed("none", Some(TakesEffect::SafePoint), false)).contains("stops between two steps, once no command is running"));
        let waiting = said(changed("none", Some(TakesEffect::SafePoint), true));
        assert!(waiting.contains("running an agent") && waiting.contains("until the agent finishes"), "{waiting}");
        assert!(said(changed("after-turn", None, false)).contains("finishes in the old mode"), "the fallback restart");
        assert!(said(changed("now", None, false)).contains("idle session was restarted"));
        assert!(said(changed("none", Some(TakesEffect::NextTurn), false)).contains("Its next message starts in the new mode."));
        assert!(said(changed("none", None, false)).contains("(the user allowed it)"));
    }

    /// The card no longer promises the next turn: it states that a running turn is included.
    #[test]
    fn the_raise_card_states_that_the_change_takes_effect_at_once() {
        let target = Target {
            session_id: "c1".into(),
            provider_id: "claude".into(),
            title: "Chat".into(),
            project_name: "demo".into(),
            assistant: false,
            bound_by_extension: false,
        };
        let card = summary(&target, "bypassPermissions", AskedBy::Cli, None, "default");
        let fact = card["facts"].as_array().unwrap().iter().find(|f| f["label"] == "Takes effect").unwrap();
        let value = fact["value"].as_str().unwrap();
        assert!(value.starts_with("At once, a running turn included"), "{value}");
        assert!(!value.contains("finishes in its current mode"), "{value}");
    }
}
