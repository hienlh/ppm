//! Slice (d) Family 5 — `ppm group-chat` (`group-chat-cmd.ts`, `-request.ts`, `-members.ts`,
//! `b22b8718`): a project's group chats (AI agents talking in one thread), through the routes the
//! group chat panel calls. The panel has no rename; `set` changes what its PATCH route takes, the
//! reply limit. With no PPM running, the routes that only change the database run here after the
//! direct-write notice; posting, stopping and resuming need the running PPM, where the turns run.

use super::{
    cmdr::{Cmd, Matches},
    encode_uri_component,
    ext::{js_stringify, request},
    fail, js_field, js_str_to_number, json_number,
    table::{cell, print_table},
    ReqOpts, C_DIM, C_GREEN, C_RESET,
};
use crate::cli::{
    client::{in_ai_chat, CliClient},
    slice_c::project_ctx,
};
use serde_json::{json, Map, Value};
use std::time::Duration;

const TIMEOUT: Duration = Duration::from_secs(30);
const GROUP_TURNS_SERVER_ONLY: &str = "A group chat's turns run in the running PPM.";
const PROJECT_HELP: &str = "Project name or path (default: the project the current folder is in)";

pub(super) fn family() -> Cmd {
    let details = |c: Cmd| {
        c.opt("--persona <text>", "Who the member is, in a sentence or two")
            .opt("--model <model>", "The model it runs on (default: the provider's)")
            .opt("--color <hex>", "Its colour in the feed (#rrggbb)")
    };
    Cmd::new("group-chat", "Group chats: AI agents talking with each other in one thread")
        .sub(
            Cmd::new("list", "List a project's group chats")
                .opt("-p, --project <name>", PROJECT_HELP)
                .opt("--json", "Print JSON"),
        )
        .sub(
            Cmd::new(
                "show <id>",
                "Show a group chat and its members (with the member ids `members edit` takes)",
            )
            .opt("--json", "Print JSON"),
        )
        .sub(
            Cmd::new("create <name>", "Create a group chat with a leader and members. Refused from an AI chat")
                .required_opt("--leader <name>", "The leader's name")
                .collect_opt("--member <name>", "A member's name (repeat for each)")
                .opt("--max-turns <n>", "Replies one message may set off (1-50)")
                .opt("-p, --project <name>", PROJECT_HELP)
                .opt("--json", "Print JSON"),
        )
        .sub(
            Cmd::new("set <id>", "Change a group chat's settings")
                .required_opt("--max-turns <n>", "Replies one message may set off (1-50)"),
        )
        .sub(
            Cmd::new("members", "Add, change or remove a group chat's members")
                .sub(
                    details(Cmd::new("add <id> <name>", "Add a member to a group chat. Refused from an AI chat"))
                        .opt("--leader", "Make it the leader (the current leader becomes a member)"),
                )
                .sub(
                    details(Cmd::new(
                        "edit <id> <memberId>",
                        "Change a member; what is not given is kept (\"\" clears persona, model or colour)",
                    ))
                    .opt("--name <name>", "A new name")
                    .opt("--leader", "Make it the leader (the current leader becomes a member)"),
                )
                .sub(Cmd::new(
                    "remove <id> <memberId>",
                    "Remove a member (not the leader); its transcript is archived first",
                )),
        )
        .sub(Cmd::new(
            "message <id> <text>",
            "Post a message to a group chat; its agents reply in the running PPM. Refused from an AI chat",
        ))
        .sub(Cmd::new("stop <id>", "Stop a group chat's running replies (it is paused)"))
        .sub(Cmd::new(
            "resume <id>",
            "Answer the last unanswered message of a paused group chat. Refused from an AI chat",
        ))
        .sub(Cmd::new("delete <id>", "Delete a group chat; its members' transcripts are archived first"))
}

/// `refuseGroupChatInAiChat`: commands that start, or add to, AI-to-AI turns nobody started.
/// Advisory, like every check keyed on the AI-chat mark.
fn refuse_in_ai_chat(command: &str) {
    if in_ai_chat() {
        fail(&format!(
            "ppm group-chat {command} is refused here from an AI chat: a group chat runs AI agents talking to each other, in turns nobody started. \
             Give the user the command, or ask them to do it in the group chat panel."
        ));
    }
}

fn group_part(id: &str) -> String {
    format!("/{}", encode_uri_component(id))
}

fn member_part(id: &str, member_id: &str) -> String {
    format!("{}/members/{}", group_part(id), encode_uri_component(member_id))
}

async fn group_request(
    client: &mut CliClient,
    method: &str,
    sub: &str,
    body: Option<Value>,
    server_only: bool,
) -> Value {
    let opts = ReqOpts { server_only: server_only.then_some(GROUP_TURNS_SERVER_ONLY), ..ReqOpts::default() };
    request(client, method, &format!("/group-chat{sub}"), body, TIMEOUT, opts).await
}

/// `new Date(ms).toISOString().replace("T", " ").slice(0, 16)`: `YYYY-MM-DD HH:MM` in UTC (the first
/// 16 characters, so `+YYYYYY-MM-DD HH` for an extended year). A value
/// outside what a Date holds is a RangeError, which `run()` prints. (The group routes answer a
/// number; a string would go through Date's text parser, which is not reproduced.)
fn when(ms: Option<&Value>) -> Result<String, String> {
    let invalid = || "Invalid time value".to_owned();
    let ms = match ms {
        Some(Value::Number(n)) => n.as_f64().unwrap_or(f64::NAN),
        Some(Value::Null) => 0.0,
        Some(Value::Bool(b)) => f64::from(u8::from(*b)),
        _ => return Err(invalid()),
    };
    if !ms.is_finite() || ms.abs() > 8.64e15 {
        return Err(invalid());
    }
    let t = ms.trunc() as i64;
    let days = t.div_euclid(86_400_000);
    let minute_of_day = t.rem_euclid(86_400_000) / 60_000;
    let (year, month, day) = civil_from_days(days);
    let year = if (0..=9999).contains(&year) {
        format!("{year:04}")
    } else {
        format!("{}{:06}", if year < 0 { '-' } else { '+' }, year.abs())
    };
    // `.slice(0, 16)` cuts the rendered text, so an extended year ("+010000-…") is two characters
    // longer and loses the whole ":MM" suffix. Everything here is ASCII, so bytes are characters.
    let text = format!("{year}-{month:02}-{day:02} {:02}:{:02}", minute_of_day / 60, minute_of_day % 60);
    Ok(text[..16.min(text.len())].to_owned())
}

/// The proleptic Gregorian date of a day count from 1970-01-01.
fn civil_from_days(days: i64) -> (i64, i64, i64) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    (yoe + era * 400 + i64::from(month <= 2), month, day)
}

fn group_rows(groups: &[Value]) -> Result<Vec<Vec<String>>, String> {
    groups
        .iter()
        .map(|g| {
            Ok(vec![
                cell(g.get("id")),
                cell(g.get("name")),
                cell(g.get("status")),
                js_field(g, "maxTurns"),
                when(g.get("createdAt"))?,
            ])
        })
        .collect()
}

fn member_rows(members: &[Value]) -> Vec<Vec<String>> {
    members
        .iter()
        .map(|m| {
            ["id", "name", "role", "model", "status"].iter().map(|k| cell(m.get(*k))).collect()
        })
        .collect()
}

fn print_group(group: &Value) {
    println!("{}  {C_DIM}{}{C_RESET}", js_field(group, "name"), js_field(group, "id"));
    println!(
        "  Status: {}   Max turns per reply burst: {}   Project: {}",
        js_field(group, "status"),
        js_field(group, "maxTurns"),
        js_field(group, "projectName")
    );
    let members = match &group["members"] {
        Value::Array(items) => items.as_slice(),
        Value::Null if group.get("members").is_some() => fail("Cannot read properties of null (reading 'map')"),
        _ => fail("Cannot read properties of undefined (reading 'map')"),
    };
    print_table(&["Member id", "Name", "Role", "Model", "Status"], &member_rows(members));
}

/// The project a command works in: `-p`, else the registered project holding the current folder
/// (an empty `-p ""` is falsy in JS, so it means the same as no `-p`).
fn project_of(client: &CliClient, flag: Option<&str>) -> (String, String) {
    project_ctx::resolve_project(client.context(), flag.filter(|p| !p.is_empty())).unwrap_or_else(|e| fail(&e))
}

pub(super) async fn run(client: &mut CliClient, m: Matches) {
    let json_out = m.flag("--json");
    match m.path.get(1).map(String::as_str) {
        Some("list") => {
            let (name, path) = project_of(client, m.value("--project"));
            let answer =
                group_request(client, "GET", &format!("?projectPath={}", encode_uri_component(&path)), None, false).await;
            if json_out {
                return println!("{}", js_stringify(&answer, Some(2)));
            }
            let groups: &[Value] = answer.as_array().map(Vec::as_slice).unwrap_or_default();
            if groups.is_empty() {
                return println!("{C_DIM}No group chats in {name}.{C_RESET}");
            }
            let rows = group_rows(groups).unwrap_or_else(|e| fail(&e));
            print_table(&["Id", "Name", "Status", "Max turns", "Created"], &rows);
        }
        Some("show") => {
            let found = group_request(client, "GET", &group_part(m.arg(0).unwrap_or_default()), None, false).await;
            if json_out {
                return println!("{}", js_stringify(&found, Some(2)));
            }
            print_group(&found);
        }
        Some("create") => {
            refuse_in_ai_chat("create");
            let (project_name, project_path) = project_of(client, m.value("--project"));
            let leader = m.value("--leader").unwrap_or_default();
            let mut members = vec![json!({"role": "leader", "name": leader})];
            members.extend(m.many("--member").unwrap_or_default().iter().map(|n| json!({"role": "member", "name": n})));
            let mut body = Map::new();
            body.insert("projectName".into(), json!(project_name));
            body.insert("projectPath".into(), json!(project_path));
            body.insert("name".into(), json!(m.arg(0).unwrap_or_default()));
            body.insert("members".into(), Value::Array(members));
            if let Some(n) = m.value("--max-turns") {
                body.insert("maxTurns".into(), json_number(js_str_to_number(n)));
            }
            let made = group_request(client, "POST", "", Some(Value::Object(body)), false).await;
            if json_out {
                return println!("{}", js_stringify(&made, Some(2)));
            }
            println!(
                "{C_GREEN}✓{C_RESET} Group chat \"{}\" created: {}",
                js_field(&made, "name"),
                js_field(&made, "id")
            );
        }
        Some("set") => {
            let n = m.value("--max-turns").unwrap_or_default();
            let body = json!({ "maxTurns": json_number(js_str_to_number(n)) });
            let updated =
                group_request(client, "PATCH", &group_part(m.arg(0).unwrap_or_default()), Some(body), false).await;
            println!(
                "{C_GREEN}✓{C_RESET} {}: at most {} replies per message",
                js_field(&updated, "name"),
                js_field(&updated, "maxTurns")
            );
        }
        Some("members") => members(client, &m).await,
        Some("message") => {
            refuse_in_ai_chat("message");
            let id = m.arg(0).unwrap_or_default();
            let body = json!({ "content": m.arg(1).unwrap_or_default() });
            group_request(client, "POST", &format!("{}/message", group_part(id)), Some(body), true).await;
            println!("{C_GREEN}✓{C_RESET} Posted; the agents reply in the group chat panel");
        }
        Some("stop") => {
            let id = m.arg(0).unwrap_or_default();
            group_request(client, "POST", &format!("{}/stop", group_part(id)), Some(json!({})), true).await;
            println!("{C_GREEN}✓{C_RESET} Group chat {id} paused");
        }
        Some("resume") => {
            refuse_in_ai_chat("resume");
            let id = m.arg(0).unwrap_or_default();
            group_request(client, "POST", &format!("{}/resume", group_part(id)), Some(json!({})), true).await;
            println!("{C_GREEN}✓{C_RESET} Group chat {id} resumed");
        }
        Some("delete") => {
            let id = m.arg(0).unwrap_or_default();
            group_request(client, "DELETE", &group_part(id), None, false).await;
            println!("{C_GREEN}✓{C_RESET} Group chat {id} deleted");
        }
        other => unreachable!("not a group-chat command: {other:?}"),
    }
}

/// `members add|edit|remove`: the route keeps one leader (making a member leader demotes the
/// current one; a leader is neither demoted nor removed until another member leads).
async fn members(client: &mut CliClient, m: &Matches) {
    let id = m.arg(0).unwrap_or_default();
    match m.path.get(2).map(String::as_str) {
        Some("add") => {
            refuse_in_ai_chat("members add");
            let mut body = Map::new();
            body.insert("name".into(), json!(m.arg(1).unwrap_or_default()));
            body.insert("role".into(), json!(if m.flag("--leader") { "leader" } else { "member" }));
            for key in ["persona", "model", "color"] {
                if let Some(v) = m.value(&format!("--{key}")) {
                    body.insert(key.into(), json!(v));
                }
            }
            let added =
                group_request(client, "POST", &format!("{}/members", group_part(id)), Some(Value::Object(body)), false)
                    .await;
            println!(
                "{C_GREEN}✓{C_RESET} {} joined as {}: {}",
                js_field(&added, "name"),
                js_field(&added, "role"),
                js_field(&added, "id")
            );
        }
        Some("edit") => {
            let mut patch = Map::new();
            for key in ["name", "persona", "model", "color"] {
                if let Some(v) = m.value(&format!("--{key}")) {
                    patch.insert(key.into(), json!(v));
                }
            }
            if m.flag("--leader") {
                patch.insert("role".into(), json!("leader"));
            }
            if patch.is_empty() {
                fail("Nothing to change: give --name, --persona, --model, --color or --leader");
            }
            let path = member_part(id, m.arg(1).unwrap_or_default());
            let updated = group_request(client, "PATCH", &path, Some(Value::Object(patch)), false).await;
            println!("{C_GREEN}✓{C_RESET} {} ({}) updated", js_field(&updated, "name"), js_field(&updated, "role"));
        }
        Some("remove") => {
            let member_id = m.arg(1).unwrap_or_default();
            group_request(client, "DELETE", &member_part(id, member_id), None, false).await;
            println!("{C_GREEN}✓{C_RESET} Member {member_id} removed");
        }
        other => unreachable!("not a group-chat members command: {other:?}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_time_is_utc_minutes_and_a_bad_one_is_a_range_error() {
        let at = |v: Value| when(Some(&v));
        assert_eq!(at(json!(0)).unwrap(), "1970-01-01 00:00");
        assert_eq!(at(json!(1_700_000_000_000_i64)).unwrap(), "2023-11-14 22:13");
        assert_eq!(at(json!(-1)).unwrap(), "1969-12-31 23:59");
        assert_eq!(at(json!(1_700_000_000_999.9)).unwrap(), "2023-11-14 22:13");
        assert_eq!(at(json!(-62_167_219_200_000_i64)).unwrap(), "0000-01-01 00:00");
        assert_eq!(at(json!(253_402_300_800_000_i64)).unwrap(), "+010000-01-01 00");
        assert_eq!(at(json!(-62_198_755_200_000_i64)).unwrap(), "-000001-01-01 00");
        assert_eq!(at(json!(8.64e15)).unwrap(), "+275760-09-13 00");
        assert_eq!(at(json!(-8.64e15)).unwrap(), "-271821-04-20 00");
        assert_eq!(at(Value::Null).unwrap(), "1970-01-01 00:00");
        assert_eq!(at(json!(8.64e15 + 1.0)), Err("Invalid time value".to_owned()));
        assert_eq!(when(None), Err("Invalid time value".to_owned()));
    }

    #[test]
    fn a_group_row_has_blank_cells_for_missing_text_and_undefined_for_the_count() {
        let rows = group_rows(&[
            json!({"id": "g1", "name": "Crew", "status": "idle", "maxTurns": 10, "createdAt": 0}),
            json!({"createdAt": 0}),
        ])
        .unwrap();
        assert_eq!(rows[0], ["g1", "Crew", "idle", "10", "1970-01-01 00:00"]);
        assert_eq!(rows[1], ["", "", "", "undefined", "1970-01-01 00:00"]);
        assert!(group_rows(&[json!({"id": "g1"})]).is_err());
    }

    #[test]
    fn a_member_row_leaves_a_missing_model_blank() {
        let rows = member_rows(&[json!({"id": "m1", "name": "Ann", "role": "leader", "model": null, "status": "idle"})]);
        assert_eq!(rows[0], ["m1", "Ann", "leader", "", "idle"]);
    }

    #[test]
    fn group_and_member_paths_are_encoded() {
        assert_eq!(group_part("a b"), "/a%20b");
        assert_eq!(member_part("g/1", "m 2"), "/g%2F1/members/m%202");
    }

    #[test]
    fn max_turns_is_read_as_a_javascript_number() {
        let body = |t: &str| json_number(js_str_to_number(t));
        assert_eq!(body("5"), json!(5));
        assert_eq!(body(""), json!(0));
        assert_eq!(body("0x10"), json!(16));
        assert_eq!(body("abc"), Value::Null);
        assert_eq!(body("1.5"), json!(1.5));
        assert_eq!(body("Infinity"), Value::Null);
    }
}
