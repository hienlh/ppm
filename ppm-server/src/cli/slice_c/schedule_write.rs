//! `ppm schedule add|edit` (`b22b8718:src/cli/commands/schedule-cmd-write.ts`): the bodies the
//! commands send to `/api/schedules`. The route holds the rules (`scheduler-edit.ts`,
//! `session-schedule-save.ts`), so with no server running the same route runs in this process.
//! `add`, `edit` and `enable` are refused from an AI chat: a schedule runs prompts or scripts in
//! turns nobody started, and the Assistant's `schedule_save` shows the user a card for exactly
//! that. Advisory, like every check keyed on the AI-chat mark.

use super::project_ctx::{read_projects_readonly, C_GREEN, C_RESET, C_YELLOW};
use super::schedule::{fail, js_num, schedule_or_fail, write_call, C_BOLD};
use crate::cli::{
    client::{in_ai_chat, CliClient, CliContext},
    slice_d::{
        cmdr::{Cmd, Matches},
        js_field, js_truthy,
    },
};
use serde_json::{json, Map, Value};

pub(super) fn refuse_in_ai_chat(command: &str) {
    if !in_ai_chat() {
        return;
    }
    fail(&format!(
        "ppm schedule {command} is refused here from an AI chat: a schedule runs prompts or scripts in turns nobody started. \
         Use the Assistant's schedule_save or schedule_propose_script tool (they show the user a card), session_schedule_create to schedule a prompt \
         into your own chat, session_schedule_propose_script to propose a script behind a card, session_schedule_set_enabled to pause or \
         resume one, or give the user the command."
    ));
}

/// `add` and `edit`, registered first as in the reference.
pub(super) fn add_and_edit(schedule: Cmd) -> Cmd {
    schedule
        .sub(
            Cmd::new(
                "add",
                "Add a scheduled agent (--prompt), a script schedule (--script), or a prompt delivered into an existing chat (--session). Cron uses local timezone unless --tz. Do not embed secrets in --prompt. Refused from an AI chat (use schedule_save).",
            )
            .opt("--name <name>", "Schedule name (required, except with --session: the prompt's first line by default)")
            .opt("--cron <expr>", "Cron expression (local timezone, e.g. \"0 7 * * *\"; a script may add seconds first)")
            .opt("--project <nameOrPath>", "Project name or path (required, except with --session: the chat's own)")
            .opt("--session <id>", "Deliver --prompt into this existing chat, once it is idle, instead of a chat of the schedule's own")
            .opt("--tz <zone>", "With --session: IANA time zone the cron is read in, e.g. Europe/London")
            .opt("--once", "With --session: fire once at the next match, then delete itself")
            .opt("--prompt <text>", "Prompt sent to the agent each run")
            .opt("--script <file>", "JavaScript module run each tick, or kept running")
            .opt_default("--mode <mode>", "Script mode: tick (on the cron) or always-on", "\"tick\"")
            .opt_default("--permission-mode <mode>", "Permission mode", "\"bypassPermissions\"")
            .opt("--max-turns <n>", "Max turns per run (prompt only)")
            .opt("--timeout <ms>", "Timeout per run in ms (default 1800000 for a prompt, 300000 for a script tick)")
            .opt("--disabled", "Create disabled"),
        )
        .sub(
            Cmd::new("edit <id>", "Change a schedule: only the options given change. Refused from an AI chat (use schedule_save).")
                .opt("--name <name>", "Schedule name")
                .opt("--description <text>", "Description")
                .opt("--cron <expr>", "Cron expression (local timezone)")
                .opt("--project <nameOrPath>", "Project name or path")
                .opt("--prompt <text>", "Prompt sent to the agent each run (prompt schedules)")
                .opt("--script <file>", "The script to run from now on (script schedules)")
                .opt("--mode <mode>", "Script mode: tick or always-on")
                .opt("--permission-mode <mode>", "Permission mode")
                .opt("--max-turns <n>", "Max turns per run (prompt only)")
                .opt("--timeout <ms>", "Timeout per run in ms"),
        )
}

/// A project given by name or path, as its path.
fn project_path_of(ctx: &CliContext, name_or_path: &str) -> String {
    read_projects_readonly(ctx)
        .unwrap_or_else(|e| fail(&e))
        .into_iter()
        .find(|(name, path)| name == name_or_path || path == name_or_path)
        .map(|(_, path)| path)
        .unwrap_or_else(|| fail(&format!("Project not found: {name_or_path}")))
}

fn read_script(file: &str) -> String {
    match std::fs::read(file) {
        Ok(bytes) => String::from_utf8_lossy(&bytes).into_owned(),
        Err(_) => fail(&format!("Cannot read {file}")),
    }
}

/// `Number(text)` as `JSON.stringify` sends it: a whole number as an integer, NaN and Infinity as null.
fn number_json(text: &str) -> Value {
    let n = js_num(text);
    if !n.is_finite() {
        Value::Null
    } else if n.fract() == 0.0 && n.abs() < 9_007_199_254_740_992.0 {
        json!(n as i64)
    } else {
        json!(n)
    }
}

/// An option JavaScript reads as truthy: given, and not the empty string.
fn truthy<'a>(m: &'a Matches, flag: &str) -> Option<&'a str> {
    m.value(flag).filter(|v| !v.is_empty())
}

/// ` next fire: …` when the route computed one.
fn next_fire(created: &Value) -> String {
    if js_truthy(&created["next_fire_at"]) {
        format!(", next fire: {}", js_field(created, "next_fire_at"))
    } else {
        String::new()
    }
}

pub(super) async fn add(ctx: CliContext, m: &Matches) {
    refuse_in_ai_chat("add");
    if let Some(session) = truthy(m, "--session") {
        return add_session(ctx, m, session).await;
    }
    if truthy(m, "--tz").is_some() || m.flag("--once") {
        fail("--tz and --once are for a schedule delivered into a chat (--session)");
    }
    let (Some(name), Some(project)) = (truthy(m, "--name"), truthy(m, "--project")) else {
        fail("--name and --project are required (or --session to deliver into an existing chat)");
    };
    let project_path = project_path_of(&ctx, project);
    let mode = m.value("--mode").unwrap_or("tick");
    let mut body = Map::new();
    if let Some(script) = truthy(m, "--script") {
        if truthy(m, "--prompt").is_some() || truthy(m, "--max-turns").is_some() {
            fail("--prompt and --max-turns are for a prompt schedule, not --script");
        }
        body.insert("kind".into(), json!("script"));
        body.insert("mode".into(), json!(mode));
        body.insert("script".into(), json!(read_script(script)));
        if let Some(cron) = truthy(m, "--cron") {
            body.insert("cron_expr".into(), json!(cron));
        }
    } else {
        let (Some(prompt), Some(cron)) = (truthy(m, "--prompt"), truthy(m, "--cron")) else {
            fail("--prompt and --cron are required (or --script for a script schedule)");
        };
        if mode != "tick" {
            fail("A prompt schedule runs on its cron; --mode is for --script");
        }
        body.insert("kind".into(), json!("prompt"));
        body.insert("cron_expr".into(), json!(cron));
        body.insert("prompt".into(), json!(prompt));
        if let Some(turns) = truthy(m, "--max-turns") {
            body.insert("max_turns".into(), number_json(turns));
        }
    }
    body.insert("name".into(), json!(name));
    body.insert("project_path".into(), json!(project_path));
    body.insert("permission_mode".into(), json!(m.value("--permission-mode").unwrap_or("bypassPermissions")));
    body.insert("enabled".into(), json!(!m.flag("--disabled")));
    if let Some(timeout) = truthy(m, "--timeout") {
        body.insert("timeout_ms".into(), number_json(timeout));
    }
    let mut client = CliClient::new(ctx);
    let created = write_call(&mut client, "POST", "/schedules", Some(Value::Object(body))).await;
    println!(
        "{C_GREEN}✓{C_RESET} Schedule {C_BOLD}#{}{C_RESET} created ({}{})",
        js_field(&created, "id"),
        if created["kind"] == "script" { js_field(&created, "mode") } else { "prompt".to_owned() },
        next_fire(&created),
    );
}

/// `add --session`: the chat decides the project, provider and mode.
async fn add_session(ctx: CliContext, m: &Matches, session: &str) {
    if ["--project", "--script", "--max-turns", "--timeout"].iter().any(|f| truthy(m, f).is_some()) {
        fail("--project, --script, --max-turns and --timeout do not apply with --session: the schedule runs in that chat, on its settings");
    }
    let (Some(prompt), Some(cron)) = (truthy(m, "--prompt"), truthy(m, "--cron")) else {
        fail("--prompt and --cron are required with --session");
    };
    let mut body = Map::new();
    body.insert("kind".into(), json!("session"));
    body.insert("target_session_id".into(), json!(session));
    body.insert("cron_expr".into(), json!(cron));
    body.insert("prompt".into(), json!(prompt));
    body.insert("recurring".into(), json!(!m.flag("--once")));
    body.insert("enabled".into(), json!(!m.flag("--disabled")));
    if let Some(name) = truthy(m, "--name") {
        body.insert("name".into(), json!(name));
    }
    if let Some(tz) = truthy(m, "--tz") {
        body.insert("timezone".into(), json!(tz));
    }
    let mut client = CliClient::new(ctx);
    let created = write_call(&mut client, "POST", "/schedules", Some(Value::Object(body))).await;
    println!(
        "{C_GREEN}✓{C_RESET} Schedule {C_BOLD}#{}{C_RESET} created (into chat {}{})",
        js_field(&created, "id"),
        js_field(&created, "target_session_id"),
        next_fire(&created),
    );
}

/// `edit` flags a schedule delivered into a chat has no use for: it runs on that chat's settings.
const NOT_FOR_SESSION: [(&str, &str); 4] = [
    ("--project", "project_path"),
    ("--permission-mode", "permission_mode"),
    ("--max-turns", "max_turns"),
    ("--timeout", "timeout_ms"),
];

pub(super) async fn edit(ctx: CliContext, id: &str, m: &Matches) {
    refuse_in_ai_chat("edit");
    let current = schedule_or_fail(&ctx, id);
    let is_session = current["kind"] == "session";
    // Only what was given: an empty string is given, `undefined` is not.
    let given = |flag: &str| m.value(flag);
    let project_path = match truthy(m, "--project") {
        Some(p) if !is_session => Some(project_path_of(&ctx, p)),
        _ => None,
    };
    let mut body = Map::new();
    let mut put = |key: &str, value: Option<Value>| {
        if let Some(v) = value {
            body.insert(key.to_owned(), v);
        }
    };
    put("name", given("--name").map(|v| json!(v)));
    put("description", given("--description").map(|v| json!(v)));
    put("cron_expr", given("--cron").map(|v| json!(v)));
    put("project_path", project_path.map(|v| json!(v)));
    put("prompt", given("--prompt").map(|v| json!(v)));
    put("script", given("--script").map(|f| json!(read_script(f))));
    put("mode", given("--mode").map(|v| json!(v)));
    put("permission_mode", given("--permission-mode").map(|v| json!(v)));
    put("max_turns", given("--max-turns").map(number_json));
    put("timeout_ms", given("--timeout").map(number_json));
    if is_session {
        let mut ignored = Vec::new();
        for (flag, field) in NOT_FOR_SESSION {
            if given(flag).is_some() {
                ignored.push(flag);
                body.remove(field);
            }
        }
        if !ignored.is_empty() {
            eprintln!(
                "{C_YELLOW}!{C_RESET} Ignored {}: schedule #{id} runs in its chat, on that chat's settings",
                ignored.join(", ")
            );
        }
    }
    if body.is_empty() {
        fail("Nothing to change; pass at least one option (see --help)");
    }
    let mut client = CliClient::new(ctx);
    write_call(&mut client, "PATCH", &format!("/schedules/{}", js_field(&current, "id")), Some(Value::Object(body))).await;
    println!("{C_GREEN}✓{C_RESET} Schedule #{id} updated");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_number_is_sent_as_json_stringify_sends_it() {
        assert_eq!(number_json("5"), json!(5));
        assert_eq!(number_json("5.0"), json!(5));
        assert_eq!(number_json("2.5"), json!(2.5));
        assert_eq!(number_json("abc"), Value::Null);
        assert_eq!(number_json("Infinity"), Value::Null);
        assert_eq!(number_json(""), json!(0));
    }
}
