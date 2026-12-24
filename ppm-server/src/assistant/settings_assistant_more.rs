//! The rest of Settings → PPM Assistant for the Assistant itself: which provider new Assistant sessions start on, the
//! main session, the folders managers may attach files from, and per manager chat its Telegram detail, its morning
//! digest and its spec approvals. Every write is the pane's own route.
//!
//! Protection: the provider, the main session and a manager's digest are direct. Adding a folder managers may attach
//! files from, and showing a manager's messages in full on Telegram, ask with a card (they widen what leaves the host
//! or reaches the phone); the opposite directions are direct. A manager's spec approvals can only be revoked here:
//! the user grants them, with the pane's switch or on the card the manager chat shows, never the Assistant.
use super::settings_catalog::{settings_field, settings_field_link, Entry, Spec, WriteCall};
use super::settings_entries::{put, write_assistant, Base};
use rusqlite::Connection;
use serde_json::{json, Value};

const CATEGORY: &str = "assistant";

fn assistant(db: &Connection) -> Value {
    super::settings::current(db).unwrap_or(Value::Null)
}
fn added(before: &Value, after: &Value) -> bool {
    let had = before.as_array().cloned().unwrap_or_default();
    after.as_array().is_some_and(|a| a.iter().any(|v| !had.contains(v)))
}

pub(super) fn assistant_more_rows(db: &Connection) -> Vec<Entry> {
    let mut out = vec![
        Base::direct("assistant.default_provider", CATEGORY, "PPM Assistant → New sessions start on", Spec::Enum {
            values: vec!["claude".into(), "codex".into()],
            labels: &[("claude", "Claude"), ("codex", "Codex")],
        })
        .with(
            |db| assistant(db)["default_provider"].as_str().map(|s| json!(s)).unwrap_or(json!("claude")),
            |db, v| write_assistant(db, |s| s["default_provider"] = v.clone()),
        ),
        Base::direct("assistant.main_session", CATEGORY, "PPM Assistant → Main session (an Assistant session id)", Spec::Text { max_length: 120, multiline: false })
            .with(
                |db| super::sessions::main_id(db).ok().flatten().map(Value::from).unwrap_or(json!("")),
                |_, v| put("/api/assistant/main-session", json!({"sessionId": v})),
            ),
        Base::direct("assistant.report_file_dirs", CATEGORY, "PPM Assistant → Folders managers may attach files from", Spec::StringList { max_items: 20, max_length: 400 })
            .with(
                |db| assistant(db)["report_file_dirs"].as_array().cloned().map(Value::Array).unwrap_or(json!([])),
                |db, v| write_assistant(db, |s| s["report_file_dirs"] = v.clone()),
            )
            .when(added, "when it adds a folder")
            .reason("It lets files from another folder be sent off this machine"),
        Base::card("assistant.persona.address_forms", CATEGORY, "PPM Assistant → Persona → Forms of address (\"what it calls you | what it calls itself | when\")", Spec::StringList { max_items: 8, max_length: 260 })
            .with(
                |db| json!(assistant(db)["persona"]["address_forms"].as_array().map(|a| a.iter().map(form_line).collect::<Vec<_>>()).unwrap_or_default()),
                |db, v| {
                    let forms: Vec<Value> = v.as_array().map(|a| a.iter().filter_map(Value::as_str).map(form_record).collect()).unwrap_or_default();
                    write_assistant(db, |s| s["persona"]["address_forms"] = json!(forms))
                },
            )
            .reason("It is text every Assistant session trusts as the user's own"),
    ];
    for (project, detail, digest, approves) in managers(db) {
        let label = |l: &str| format!("PPM Assistant → Manager chats → {project} → {l}");
        let path = format!("/api/assistant/managers/{project}");
        let approvals_key = format!("managers.{project}.spec_approvals");
        let reach = spec_approvals_way(&approvals_key);
        let (p1, p2, p3) = (path.clone(), path.clone(), path);
        let (n1, n2, n3) = (project.clone(), project.clone(), project.clone());
        out.push(
            Base::direct(format!("managers.{project}.telegram_detail"), CATEGORY, label("Telegram shows"), Spec::Enum {
                values: vec!["title".into(), "full".into()],
                labels: &[("title", "Titles only"), ("full", "The whole message")],
            })
            .with(move |db| manager_field(db, &n1).map(|m| m.0).unwrap_or(json!(detail.clone())), move |_, v| patch(&p1, json!({"telegramDetail": v})))
            .when(|_, after| after == &json!("full"), "when it shows whole messages")
            .reason("It puts more of the project's work on the phone"),
        );
        out.push(
            Base::direct(format!("managers.{project}.digest"), CATEGORY, label("In the morning digest"), Spec::Boolean)
                .with(move |db| manager_field(db, &n2).map(|m| m.1).unwrap_or(json!(digest)), move |_, v| patch(&p2, json!({"digest": v}))),
        );
        out.push(
            Base::direct(approvals_key, CATEGORY, label("Approves specs for you"), Spec::Boolean)
                .with(move |db| manager_field(db, &n3).map(|m| m.2).unwrap_or(json!(approves)), move |_, v| patch(&p3, json!({"approves": v})))
                .never(|v| (v == &json!(true)).then_some("Only the user lets a manager chat approve specs."))
                .reached_by(reach),
        );
    }
    out
}

/// The two ways the user grants spec approvals. The phone app has the card only, so the link alone is not enough.
fn spec_approvals_way(key: &str) -> String {
    format!(
        "Do not try to turn it on yourself. The user has a switch for it on PPM's web page; hand them this link to it: {}. \
         If they are at PPM, you may instead open it on their screen with ui_open_tab {{\"kind\":\"settings\",\"section\":\"{CATEGORY}\",\"field\":\"{}\"}}. \
         If they are not at PPM's web page (the phone app has no switch), write to that project's manager chat with send_to_session and ask for the spec work: \
         its first manager_spec_review, manager_spec_task, manager_spec_run or manager_spec_setup call shows the user a card there to allow it.",
        settings_field_link(&format!("{CATEGORY}:managers"), key),
        settings_field(key)
    )
}

/// A form of address as one line, "anh | em | when we joke", for the agent to read and write.
fn form_line(f: &Value) -> Value {
    let part = |k: &str| f[k].as_str().unwrap_or("").to_owned();
    json!([part("user"), part("self"), part("when")].join(" | ").trim_end_matches([' ', '|']).to_owned())
}
/// The record the persona stores for one such line; the route checks each field's length.
fn form_record(line: &str) -> Value {
    let mut parts = line.splitn(3, '|').map(str::trim);
    json!({"user": parts.next().unwrap_or(""), "self": parts.next().unwrap_or(""), "when": parts.next().unwrap_or("")})
}

fn patch(path: &str, body: Value) -> WriteCall {
    WriteCall { method: "PATCH", path: path.to_owned(), body }
}

/// `(project, telegram detail, digest, approves)` for every project that has a manager chat.
fn managers(db: &Connection) -> Vec<(String, String, bool, bool)> {
    db.prepare("SELECT p.name, m.telegram_detail, m.digest, coalesce(m.approves,0) FROM manager_chats m JOIN projects p ON p.path=m.project_key ORDER BY p.name")
        .and_then(|mut st| st.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?.collect())
        .unwrap_or_default()
}
fn manager_field(db: &Connection, project: &str) -> Option<(Value, Value, Value)> {
    managers(db).into_iter().find(|m| m.0 == project).map(|(_, d, g, a)| (json!(d), json!(g), json!(a)))
}

/// A manager-chat route a settings write may call: one registered project's manager settings, nothing below it.
pub(crate) fn manager_path(path: &str) -> bool {
    path.strip_prefix("/api/assistant/managers/").is_some_and(|p| !p.is_empty() && !p.contains('/') && !p.contains(".."))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::assistant::settings_catalog::{change_tier, Lookup, Tier};
    use crate::assistant::settings_entries::lookup;

    fn scratch() -> Connection {
        let db = Connection::open_in_memory().unwrap();
        db.execute_batch(
            "CREATE TABLE settings(key TEXT PRIMARY KEY, value TEXT NOT NULL);
             CREATE TABLE projects(name TEXT, path TEXT, sort_order INTEGER);
             CREATE TABLE manager_chats(project_key TEXT PRIMARY KEY, project_path TEXT, session_id TEXT, provider_id TEXT, digest INTEGER NOT NULL DEFAULT 1, telegram_detail TEXT NOT NULL DEFAULT 'full', approves INTEGER NOT NULL DEFAULT 0);
             INSERT INTO projects VALUES('web','/w',0);
             INSERT INTO manager_chats(project_key,project_path,session_id,provider_id,telegram_detail,approves) VALUES('/w','/w','m-1','claude','title',1);",
        )
        .unwrap();
        db
    }
    fn entry(db: &Connection, key: &str) -> Box<Entry> {
        match lookup(db, key) {
            Lookup::Setting(e) => e,
            _ => panic!("{key} is not a setting"),
        }
    }

    #[test]
    fn manager_rows_read_their_chat_and_write_its_route() {
        let db = scratch();
        let detail = entry(&db, "managers.web.telegram_detail");
        assert_eq!((detail.read)(&db), json!("title"));
        assert_eq!((detail.write)(&db, &json!("full")), WriteCall { method: "PATCH", path: "/api/assistant/managers/web".into(), body: json!({"telegramDetail":"full"}) });
        assert_eq!(change_tier(&detail, &json!("title"), &json!("full")), Tier::Card);
        assert_eq!(change_tier(&detail, &json!("full"), &json!("title")), Tier::Direct);
        assert_eq!((entry(&db, "managers.web.digest").read)(&db), json!(true));
        let approves = entry(&db, "managers.web.spec_approvals");
        assert_eq!((approves.read)(&db), json!(true));
        assert!(approves.never.unwrap()(&json!(true)).is_some(), "granting is never the Assistant's");
        assert!(approves.never.unwrap()(&json!(false)).is_none(), "revoking is allowed");
        db.execute("UPDATE manager_chats SET approves = 0", []).unwrap();
        let refused = crate::assistant::settings_tools::plan_set(&db, &json!({"changes":[{"key":"managers.web.spec_approvals","value":true}]})).err().unwrap();
        assert!(refused.contains("manager chat with send_to_session") && refused.ends_with("Nothing was changed."), "{refused}");
        assert!(refused.contains("/?openSettings=assistant:managers&settingsField=managers.web.spec_approvals") && refused.contains("ui_open_tab"), "{refused}");
        let undo = crate::assistant::settings_apply::undo_block_for(&db, &json!({"key":"managers.web.spec_approvals","before":true,"after":false})).unwrap().to_string();
        assert!(undo.contains("send_to_session") && undo.contains("openSettings=assistant"), "{undo}");
        assert!(matches!(lookup(&db, "managers.api.digest"), Lookup::Unknown));
    }

    #[test]
    fn the_assistants_own_rows_read_defaults_and_a_new_folder_asks() {
        let db = scratch();
        assert_eq!((entry(&db, "assistant.default_provider").read)(&db), json!("claude"));
        let dirs = entry(&db, "assistant.report_file_dirs");
        assert_eq!(change_tier(&dirs, &json!([]), &json!(["/tmp/out"])), Tier::Card);
        assert_eq!(change_tier(&dirs, &json!(["/tmp/out"]), &json!([])), Tier::Direct);
        assert_eq!((entry(&db, "assistant.main_session").write)(&db, &json!("s-1")).path, "/api/assistant/main-session");
        let forms = entry(&db, "assistant.persona.address_forms");
        assert_eq!(forms.tier, Tier::Card);
        assert_eq!(form_record("anh | em | khi đùa"), json!({"user":"anh","self":"em","when":"khi đùa"}));
        assert_eq!(form_line(&json!({"user":"anh","self":"em","when":""})), json!("anh | em"));
        assert!(manager_path("/api/assistant/managers/web"));
        assert!(!manager_path("/api/assistant/managers/web/rules") && !manager_path("/api/assistant/managers/") && !manager_path("/api/assistant/managers/.."));
    }
}
