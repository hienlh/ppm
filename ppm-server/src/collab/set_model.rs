//! `session_set_model`: the PPM Assistant (any registered project) or a project's manager chat (its own project, itself
//! included) changes one chat's model and/or effort, the same change the chat footer's model chip makes. Every other chat is
//! refused. Nobody is asked, up or down: the change applies at once (an idle chat's next message, a running turn's next turn)
//! and the user is told afterwards on a note card (`chat::model_change`). Undo is this tool again with the old values.

use super::*;
use crate::chat::model_change::{self, Change, Subject, Want, DEFAULT};
use crate::chat::session_picks::Pick;
use crate::mcp_http::text_result;
use serde_json::Value;

pub(crate) const SESSION_SET_MODEL_TOOL: &str = "session_set_model";
const MAX_MODEL_CHARS: usize = 120;
const NOT_ALLOWED: &str = "Only PPM Assistant and a project's manager chat can change a chat's model. Ask the user to pick it in that chat's model chip instead.";

fn json_result(value: &Value, is_error: bool) -> Value {
    text_result(&serde_json::to_string_pretty(value).unwrap_or_default(), is_error)
}

/// On unless the user switched it off in Settings → Tools, for the PPM Assistant and manager chats only.
pub(crate) fn tool_on(ai: &Value, is_assistant: bool, is_manager: bool) -> bool {
    ai["ppm_tools"][SESSION_SET_MODEL_TOOL].as_bool().unwrap_or(true) && (is_assistant || is_manager)
}

/// Why the tool did nothing for the chat: the switch is off, or the chat may not use it.
pub(crate) fn off_message(ai: &Value, is_assistant: bool, is_manager: bool) -> String {
    if ai["ppm_tools"][SESSION_SET_MODEL_TOOL].as_bool() == Some(false) || is_assistant || is_manager {
        format!("The user turned off {SESSION_SET_MODEL_TOOL} in PPM's settings (Settings → Tools), so it did nothing.")
    } else {
        NOT_ALLOWED.into()
    }
}

/// What the call works on, read in one step.
struct Resolved {
    /// The caller as the note names it: "PPM Assistant", or the manager chat's own title.
    by_chat: String,
    target: Result<Subject, String>,
    is_manager: bool,
}

fn subject_of(to: &send::Session) -> Subject {
    Subject {
        session_id: to.id.clone(),
        provider_id: to.provider.into(),
        title: if to.title.is_empty() { to.id.clone() } else { to.title.clone() },
        project_name: to.project.clone(),
        project_key: to.project_path.clone(),
    }
}

pub(crate) async fn call(s: Server, project: String, caller: String, args: Value) -> Result<Value, Failure> {
    let is_assistant = project == crate::assistant::sessions::PROJECT;
    let args = if args.is_object() { args } else { json!({}) };
    let (scope, me, raw) = (project.clone(), caller.clone(), args["session_id"].clone());
    let resolved = api::db(s.clone(), move |db| {
        let ai = crate::chat::prepare::config(db)?;
        let from = send::resolve_caller(db, &scope, &me, &ai)?;
        let is_manager = !is_assistant && crate::assistant::report_tools::is_reporting_manager(db, &from.original)?;
        let target = match raw.as_str() {
            Some(id) if id == from.original || id == from.id => Ok(subject_of(&from)),
            Some(id) if valid(id) => match send::session(db, &scope, id, &ai) {
                Ok(to) => Ok(subject_of(&to)),
                Err(Failure(status, message)) if status.is_client_error() => Err(message),
                Err(other) => return Err(other),
            },
            _ => Err("`session_id` is not a session id.".to_owned()),
        };
        let by_chat = if is_assistant {
            "PPM Assistant".to_owned()
        } else if from.title.is_empty() {
            "The project's manager chat".to_owned()
        } else {
            from.title.clone()
        };
        Ok(Resolved { by_chat, target, is_manager })
    })
    .await?;
    if !s.collab_calls.take(&caller) {
        return Ok(text_result("At most 30 session tool calls a minute; wait a little before the next.", true));
    }
    let Some(_slot) = s.collab_slots.acquire(&caller) else {
        return Ok(text_result("At most 3 session tool calls may run at once; wait for one to finish.", true));
    };
    if !is_assistant && !resolved.is_manager {
        return Ok(text_result(NOT_ALLOWED, true));
    }
    // What was asked: a model, an effort, or both.
    let is_default = |v: &str| v.trim().eq_ignore_ascii_case(DEFAULT);
    let model = match args.get("model") {
        None | Some(Value::Null) => Pick::Keep,
        Some(Value::String(m)) if is_default(m) => Pick::Clear,
        Some(Value::String(m)) if !m.trim().is_empty() && m.chars().count() <= MAX_MODEL_CHARS => Pick::Set(m.trim().to_owned()),
        Some(_) => return Ok(text_result("`model` must be a model id, as the chat's model chip lists it, or `default`.", true)),
    };
    let effort = match args.get("effort") {
        None | Some(Value::Null) => Pick::Keep,
        Some(Value::String(e)) if is_default(e) => Pick::Clear,
        Some(v) => match crate::chat::session_picks::valid_effort(v) {
            Some(e) => Pick::Set(e.to_owned()),
            None => {
                let message = format!("`effort` must be one of: {}, or `default`.", crate::chat::session_picks::EFFORT_LEVELS.join(", "));
                return Ok(text_result(&message, true));
            }
        },
    };
    if model == Pick::Keep && effort == Pick::Keep {
        return Ok(text_result("Give `model`, `effort` or both: that is what the tool changes.", true));
    }
    if args.get("reason").is_some_and(|r| !r.is_null() && !r.is_string()) {
        return Ok(text_result("`reason` must be text.", true));
    }
    let reason = args["reason"].as_str().map(|r| {
        crate::chat::mode_change::utf16_prefix(crate::basic::appearance::js_trim(r), model_change::REASON_MAX).to_owned()
    });
    let subject = match resolved.target {
        Ok(subject) => subject,
        Err(message) => return Ok(text_result(&message, true)),
    };
    if !model_change::provider_has_picks(&subject.provider_id) {
        return Ok(text_result("PPM changes the model and effort of Claude and Codex chats only.", true));
    }
    // The model must be one the chat's own provider offers; a chat never changes provider here.
    if let Pick::Set(model) = &model {
        if let Err(message) = model_change::check_model(&s, &subject.provider_id, &subject.project_name, model).await {
            return Ok(json_result(
                &json!({
                    "ok": false, "session_id": subject.session_id, "provider": subject.provider_id, "title": subject.title,
                    "project": subject.project_name, "refused": "model", "message": message,
                }),
                true,
            ));
        }
    }
    let result = model_change::change(&s, &subject, Want { model, effort }).await?;
    let base = json!({
        "ok": true, "session_id": subject.session_id, "provider": subject.provider_id, "title": subject.title,
        "project": subject.project_name,
    });
    Ok(match result {
        Change::Unchanged { picks } => {
            let mut out = base;
            out["changed"] = json!(false);
            out["model"] = json!(picks.model);
            out["effort"] = json!(picks.effort);
            out["message"] = json!(format!("\"{}\" already runs that model and effort; nothing changed.", subject.title));
            json_result(&out, false)
        }
        Change::Changed { from, to, session_id, running, undo } => {
            let (when, said) = model_change::takes_effect(running);
            let note = model_change::note(&subject, &resolved.by_chat, &from, &to, reason.as_deref());
            // A pick that became the chat's own without changing what it runs on has nothing to tell the user.
            if !note.changes.is_empty() {
                crate::org::announce_org_change(&s, note).await;
            }
            let mut out = base;
            out["session_id"] = json!(session_id);
            out["changed"] = json!(true);
            out["from"] = model_change::picks_json(&from);
            out["to"] = model_change::picks_json(&to);
            out["takes_effect"] = json!(when);
            // Undo is this tool again with these values: each pick the chat had of its own, else `default`, which clears it.
            out["undo"] = model_change::picks_json(&undo);
            let mut message = format!("{said} The user was told on a card and can pick the old values in the chat's model chip.");
            if to.model.as_deref().is_some_and(|m| m.contains("haiku")) && to.effort.is_some() {
                message.push_str(" Haiku takes no effort level, so the effort has no effect on it.");
            }
            out["message"] = json!(message);
            json_result(&out, false)
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_assistant_and_a_manager_chat_have_the_tool_and_the_user_can_turn_it_off() {
        let none = json!({});
        assert!(tool_on(&none, true, false), "on by default for the Assistant");
        assert!(tool_on(&none, false, true), "and for a manager chat");
        assert!(!tool_on(&none, false, false), "an ordinary chat never has it");
        let off = json!({"ppm_tools": {"session_set_model": false}});
        assert!(!tool_on(&off, true, true));
        assert!(off_message(&off, true, false).contains("turned off session_set_model"));
        assert_eq!(off_message(&none, false, false), NOT_ALLOWED);
    }

    const MANAGER: &str = "11111111-1111-4111-8111-111111111111";
    const WORKER: &str = "22222222-2222-4222-8222-222222222222";
    const OTHER_PROJECT_CHAT: &str = "33333333-3333-4333-8333-333333333333";
    const PLAIN: &str = "44444444-4444-4444-8444-444444444444";

    /// A project `demo` with a manager chat, a worker chat and a plain chat, and a second project with a chat of its own.
    fn setup() -> (tempfile::TempDir, Server) {
        let dir = tempfile::tempdir().unwrap();
        let server = crate::test_server(dir.path().join("home"));
        let (demo, other) = (dir.path().join("demo"), dir.path().join("other"));
        std::fs::create_dir_all(&demo).unwrap();
        std::fs::create_dir_all(&other).unwrap();
        {
            let db = server._db_anchor.lock().unwrap();
            db.execute("INSERT INTO projects(name,path,sort_order) VALUES('demo',?1,0)", [demo.to_str().unwrap()]).unwrap();
            db.execute("INSERT INTO projects(name,path,sort_order) VALUES('other',?1,1)", [other.to_str().unwrap()]).unwrap();
            for (id, project, title) in [(MANAGER, "demo", "QL Demo"), (WORKER, "demo", "Worker"), (PLAIN, "demo", "Plain"), (OTHER_PROJECT_CHAT, "other", "Elsewhere")] {
                db.execute("INSERT INTO chat_sessions(id,project,title,created) VALUES(?1,?2,?3,'2026-12-10T00:00:00.000Z')", rusqlite::params![id, project, title]).unwrap();
                // A chat is named by the title PPM persisted (`session_titles`), as the session tools read it.
                db.execute("INSERT INTO session_titles(session_id,title) VALUES(?1,?2)", rusqlite::params![id, title]).unwrap();
            }
            db.execute(
                "INSERT INTO manager_chats(project_key,project_path,session_id,provider_id,assigned_by,assigned_at) VALUES(?1,?1,?2,'claude','user',1)",
                rusqlite::params![demo.to_str().unwrap(), MANAGER],
            )
            .unwrap();
        }
        (dir, server)
    }

    async fn ask(server: &Server, caller: &str, args: Value) -> (bool, Value) {
        let out = call(server.clone(), "demo".into(), caller.into(), args).await.unwrap();
        let text = out["content"][0]["text"].as_str().unwrap_or("");
        (out["isError"] == true, serde_json::from_str(text).unwrap_or_else(|_| json!({"text": text})))
    }

    fn picks_of(server: &Server, id: &str) -> (Option<String>, Option<String>) {
        crate::chat::session_picks::stored(&server._db_anchor.lock().unwrap(), id).unwrap()
    }

    #[tokio::test]
    async fn a_manager_changes_its_workers_model_and_the_user_gets_a_card_naming_it() {
        let (_dir, server) = setup();
        let (is_error, out) = ask(&server, MANAGER, json!({"session_id": WORKER, "model": "claude-sonnet-5-5", "effort": "medium", "reason": "Quiet work"})).await;
        assert!(!is_error, "{out}");
        assert_eq!(out["changed"], true);
        assert_eq!(out["from"]["model"], "claude-opus-5-6", "what the chat ran on: its provider's setting");
        assert_eq!(out["to"], json!({"model": "claude-sonnet-5-5", "effort": "medium"}));
        assert_eq!(out["takes_effect"], "now", "an idle chat");
        assert_eq!(out["undo"], json!({"model": "default", "effort": "default"}), "the chat had no pick of its own: undo clears them");
        assert_eq!(picks_of(&server, WORKER), (Some("claude-sonnet-5-5".into()), Some("medium".into())));
        let db = server._db_anchor.lock().unwrap();
        let (title, payload): (String, String) = db
            .query_row("SELECT title,payload_json FROM assistant_cards WHERE kind='rules_note' AND session_id=?1", [WORKER], |r| Ok((r.get(0)?, r.get(1)?)))
            .unwrap();
        assert_eq!(title, "QL Demo changed the model of \"Worker\"", "the card names the caller chat");
        let payload: Value = serde_json::from_str(&payload).unwrap();
        let facts = payload["teamChange"]["facts"].as_array().unwrap();
        assert_eq!((facts[0]["label"].as_str(), facts[0]["from"].as_str(), facts[0]["to"].as_str()), (Some("Model"), Some("claude-opus-5-6"), Some("claude-sonnet-5-5")));
        assert_eq!(facts[1]["label"], "Effort");
        assert_eq!(payload["teamChange"]["agentSessionId"], WORKER, "the card opens the chat");
    }

    #[tokio::test]
    async fn undo_puts_a_chat_back_even_when_it_ran_on_its_providers_defaults() {
        let (_dir, server) = setup();
        // No stored picks, no provider model: the chat inherits everything.
        let (is_error, first) = ask(&server, MANAGER, json!({"session_id": WORKER, "model": "claude-haiku-5-5", "effort": "low"})).await;
        assert!(!is_error, "{first}");
        assert_eq!(picks_of(&server, WORKER), (Some("claude-haiku-5-5".into()), Some("low".into())));
        let undo = first["undo"].clone();
        let (is_error, back) = ask(&server, MANAGER, json!({"session_id": WORKER, "model": undo["model"], "effort": undo["effort"], "reason": "Undo"})).await;
        assert!(!is_error && back["changed"] == true, "{back}");
        assert_eq!(picks_of(&server, WORKER), (None, None), "the overrides are gone, not turned into permanent ones");
        assert_eq!(back["to"], json!({"model": "claude-opus-5-6", "effort": "high"}), "it runs on its provider's setting again");
        // `default` on a chat with no pick of its own changes nothing, and a chat's own pick is kept when only the other is cleared.
        let (_, again) = ask(&server, MANAGER, json!({"session_id": WORKER, "model": "default"})).await;
        assert_eq!(again["changed"], false, "{again}");
        let (_, _) = ask(&server, MANAGER, json!({"session_id": WORKER, "model": "claude-sonnet-5-5", "effort": "max"})).await;
        let (_, half) = ask(&server, MANAGER, json!({"session_id": WORKER, "effort": "default"})).await;
        assert_eq!(picks_of(&server, WORKER), (Some("claude-sonnet-5-5".into()), None), "{half}");
        assert_eq!(half["undo"], json!({"model": "claude-sonnet-5-5", "effort": "max"}));
    }

    #[tokio::test]
    async fn session_status_tells_what_a_chat_runs_on_and_which_picks_are_its_own() {
        let (_dir, server) = setup();
        let status = |server: &Server| {
            let server = server.clone();
            async move {
                let out = crate::collab::status(server, "demo".into(), MANAGER.into(), json!({"session_ids": [WORKER]}), false).await.unwrap();
                let v: Value = serde_json::from_str(out["content"][0]["text"].as_str().unwrap()).unwrap();
                v["sessions"][0]["picks"].clone()
            }
        };
        let before = status(&server).await;
        assert_eq!((before["model"].as_str(), before["effort"].as_str()), (Some("claude-opus-5-6"), Some("high")), "a closed chat shows what its next turn runs on");
        assert_eq!((before["modelIsChatsOwn"].clone(), before["appliesFrom"].as_str()), (json!(false), Some("now")));
        ask(&server, MANAGER, json!({"session_id": WORKER, "model": "claude-sonnet-5-5"})).await;
        let after = status(&server).await;
        assert_eq!((after["model"].as_str(), after["modelIsChatsOwn"].clone(), after["effortIsChatsOwn"].clone()), (Some("claude-sonnet-5-5"), json!(true), json!(false)));
    }

    #[tokio::test]
    async fn an_ordinary_chat_and_another_projects_chat_are_refused_and_nothing_changes() {
        let (_dir, server) = setup();
        let (refused, out) = ask(&server, PLAIN, json!({"session_id": WORKER, "model": "claude-sonnet-5-5"})).await;
        assert!(refused && out["text"].as_str().unwrap().contains("Only PPM Assistant and a project's manager chat"), "{out}");
        let (refused, out) = ask(&server, MANAGER, json!({"session_id": OTHER_PROJECT_CHAT, "model": "claude-sonnet-5-5"})).await;
        assert!(refused, "a manager reaches only its own project: {out}");
        assert_eq!(picks_of(&server, WORKER), (None, None));
        assert_eq!(picks_of(&server, OTHER_PROJECT_CHAT), (None, None));
    }

    #[tokio::test]
    async fn a_chat_never_changes_provider_and_a_bad_effort_or_empty_call_is_refused() {
        let (_dir, server) = setup();
        let (refused, out) = ask(&server, MANAGER, json!({"session_id": WORKER, "model": "gpt-6.1-sol"})).await;
        assert!(refused, "{out}");
        assert_eq!(out["refused"], "model");
        assert!(out["message"].as_str().unwrap().contains("keeps its provider"), "{out}");
        assert_eq!(picks_of(&server, WORKER), (None, None));
        let (refused, out) = ask(&server, MANAGER, json!({"session_id": WORKER, "effort": "extra"})).await;
        assert!(refused && out["text"].as_str().unwrap().contains("`effort` must be one of: low, medium, high, xhigh, max"), "{out}");
        let (refused, out) = ask(&server, MANAGER, json!({"session_id": WORKER})).await;
        assert!(refused && out["text"].as_str().unwrap().contains("Give `model`, `effort` or both"), "{out}");
    }

    #[tokio::test]
    async fn effort_alone_is_changed_and_the_same_picks_again_change_nothing() {
        let (_dir, server) = setup();
        let (is_error, out) = ask(&server, MANAGER, json!({"session_id": WORKER, "effort": "low"})).await;
        assert!(!is_error, "{out}");
        assert_eq!((out["from"]["effort"].as_str(), out["to"]["effort"].as_str()), (Some("high"), Some("low")));
        assert_eq!(out["to"]["model"], "claude-opus-5-6", "the model stays");
        assert_eq!(picks_of(&server, WORKER), (None, Some("low".into())));
        let (is_error, out) = ask(&server, MANAGER, json!({"session_id": WORKER, "effort": "low"})).await;
        assert!(!is_error && out["changed"] == false, "{out}");
        let cards: i64 = server._db_anchor.lock().unwrap().query_row("SELECT count(*) FROM assistant_cards WHERE session_id=?1", [WORKER], |r| r.get(0)).unwrap();
        assert_eq!(cards, 1, "a change that did nothing tells the user nothing");
        // A manager may change its own chat, too.
        let (is_error, out) = ask(&server, MANAGER, json!({"session_id": MANAGER, "model": "claude-haiku-5-5"})).await;
        assert!(!is_error, "{out}");
        assert!(out["message"].as_str().unwrap().contains("Haiku takes no effort"), "{out}");
    }
}
