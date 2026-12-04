//! `ppm schedule export|import|state|set-state|owners` (`b22b8718:src/cli/commands/schedule-cmd-template.ts`
//! and `schedule-cmd-owners.ts`): schedules as shareable files, a script's state, and linking
//! schedules to the chats that made them. All of it goes through the running server. Nothing here
//! prints a secret's value, not even in an error: a `--secret` pair is never echoed back.

use super::project_ctx::{C_DIM, C_GREEN, C_RESET, C_YELLOW};
use super::schedule::{fail, js_num, server_call, slice16, C_BOLD};
use crate::{
    basic::{appearance::js_trim, settings_config::js_string},
    cli::{
        client::{CliClient, CliContext},
        slice_d::{
            cmdr::{Cmd, Matches},
            js_field,
        },
    },
    schedules::definition::{js_json, missing_required, ordered, parse_template},
};
use serde_json::{json, Map, Value};
use std::collections::HashMap;

pub(super) fn commands(schedule: Cmd) -> Cmd {
    schedule
        .sub(
            Cmd::new("export <id>", "Write a schedule as a shareable template — never its secrets, state or history")
                .opt("-o, --output <file>", "Write to this file instead of standard output"),
        )
        .sub(
            Cmd::new("import <file>", "Create a schedule from a template, turned off. Read its code before you trust it.")
                .required_opt("--project <name>", "Project it runs in")
                .collect_opt("--set <key=value>", "Value of an input (repeatable)")
                .collect_opt("--secret <key=value|key=@file>", "Value of a secret input; @file reads it from a file (repeatable)")
                .opt("--trust", "I have read this code and trust it to run on this machine"),
        )
        .sub(Cmd::new("state <id>", "Print a script schedule's state, secrets masked"))
        .sub(Cmd::new(
            "set-state <id> <file>",
            "Replace a script schedule's state with a JSON file; the schedule must be off",
        ))
        .sub(
            Cmd::new(
                "owners",
                "Link schedules with no owning chat to the chat that made them, read from the session trace (through the running PPM)",
            )
            .opt("--dry-run", "Only list what would be linked"),
        )
}

pub(super) async fn run(ctx: CliContext, leaf: &str, id: &str, m: &Matches) {
    match leaf {
        "export" => export(ctx, id, m.value("--output")).await,
        "import" => import(ctx, id, m).await,
        "state" => state(ctx, id).await,
        "set-state" => set_state(ctx, id, m.arg(1).unwrap_or_default()).await,
        "owners" => owners(ctx, m.flag("--dry-run")).await,
        other => unreachable!("cmdr matched a schedule path no handler owns: {other:?}"),
    }
}

/// Node's `error.code` for the failures a file read gives; `None` when it has none to name.
fn errno_name(e: &std::io::Error) -> Option<&'static str> {
    Some(match e.raw_os_error()? {
        1 => "EPERM",
        2 => "ENOENT",
        5 => "EIO",
        13 => "EACCES",
        20 => "ENOTDIR",
        21 => "EISDIR",
        24 => "EMFILE",
        36 => "ENAMETOOLONG",
        40 => "ELOOP",
        _ => return None,
    })
}

/// `JSON.stringify(value, null, 2)`.
fn js_pretty(v: &Value, depth: usize) -> String {
    let pad = "  ".repeat(depth + 1);
    let close = "  ".repeat(depth);
    match v {
        Value::Array(a) if !a.is_empty() => {
            let items: Vec<String> = a.iter().map(|x| format!("{pad}{}", js_pretty(x, depth + 1))).collect();
            format!("[\n{}\n{close}]", items.join(",\n"))
        }
        Value::Object(o) if !o.is_empty() => {
            let items: Vec<String> =
                o.iter().map(|(k, x)| format!("{pad}{}: {}", Value::from(k.as_str()), js_pretty(x, depth + 1))).collect();
            format!("{{\n{}\n{close}}}", items.join(",\n"))
        }
        other => js_json(other),
    }
}

/// `serializeScheduleTemplate`: the template in its written order, two-space indent, a closing newline.
fn serialize_template(template: &Value) -> String {
    let ordered_template = template.as_object().map_or_else(|| template.clone(), ordered);
    format!("{}\n", js_pretty(&ordered_template, 0))
}

async fn export(ctx: CliContext, id: &str, output: Option<&str>) {
    let mut client = CliClient::new(ctx);
    let data = server_call(&mut client, "GET", &format!("/schedules/{id}/export"), None).await;
    let text = serialize_template(&data["template"]);
    match output.filter(|o| !o.is_empty()) {
        Some(file) => {
            std::fs::write(file, &text).unwrap_or_else(|e| fail(&e.to_string()));
            eprintln!("{C_GREEN}✓{C_RESET} Wrote {file}");
        }
        None => print!("{text}"),
    }
    eprintln!("{C_DIM}Non-secret input values were included as defaults. Secrets were left out.{C_RESET}");
    for warning in data["warnings"].as_array().map(Vec::as_slice).unwrap_or(&[]) {
        eprintln!("{C_YELLOW}⚠{C_RESET} {}", js_string(warning));
    }
}

/// `key=value`. The pair is not quoted in the error: it may be a secret.
fn split_pair<'a>(pair: &'a str, flag: &str) -> Result<(&'a str, &'a str), String> {
    match pair.find('=') {
        Some(eq) if eq > 0 => Ok((&pair[..eq], &pair[eq + 1..])),
        _ => Err(format!("{flag} takes key=value")),
    }
}

/// `coerceInputValue`: text from a command line, as the type the input declares.
fn coerce_input_value(decl: &Value, raw: &str) -> Result<Value, String> {
    let key = js_field(decl, "key");
    match decl["type"].as_str() {
        Some("number") => {
            let n = js_num(raw);
            if !js_trim(raw).is_empty() && n.is_finite() {
                Ok(if n.fract() == 0.0 && n.abs() < 9_007_199_254_740_992.0 { json!(n as i64) } else { json!(n) })
            } else {
                Err(format!("\"{key}\" must be a number"))
            }
        }
        Some("boolean") => match js_trim(raw).to_lowercase().as_str() {
            "true" | "1" | "yes" | "on" => Ok(json!(true)),
            "false" | "0" | "no" | "off" => Ok(json!(false)),
            _ => Err(format!("\"{key}\" must be true or false")),
        },
        _ => Ok(json!(raw)),
    }
}

/// A secret kept in a file, so it never sits in the shell's history; one trailing newline dropped.
fn read_secret_file(path: &str, key: &str) -> Result<String, String> {
    let bytes = std::fs::read(path)
        .map_err(|e| format!("Cannot read the file for the secret \"{key}\": {}", errno_name(&e).unwrap_or("unreadable")))?;
    let text = String::from_utf8_lossy(&bytes).into_owned();
    let text = text.strip_suffix('\n').map(|t| t.strip_suffix('\r').unwrap_or(t)).unwrap_or(&text);
    Ok(text.to_owned())
}

/// The body of `POST /api/schedules/import` for `file`, and whether `--trust` was given; an error
/// says what it cannot use.
fn import_body(file: &str, project: &str, sets: &[String], secrets: &[String], trust: bool) -> Result<Value, String> {
    let bytes = std::fs::read(file).map_err(|e| {
        format!("Cannot read {file}: {}", errno_name(&e).map_or_else(|| e.to_string(), str::to_owned))
    })?;
    let text = String::from_utf8_lossy(&bytes).into_owned();
    let template = parse_template(&Value::String(text))
        .map_err(|errors| format!("{file} is not a template PPM can import:\n  {}", errors.join("\n  ")))?;
    let mut decls: HashMap<String, &Value> = HashMap::new();
    for d in template["inputs"].as_array().map(Vec::as_slice).unwrap_or(&[]) {
        decls.insert(js_field(d, "key"), d);
    }
    let mut input_values = Map::new();
    for pair in sets {
        let (key, raw) = split_pair(pair, "--set")?;
        let Some(decl) = decls.get(key) else {
            return Err(format!("The template has no input named \"{key}\""));
        };
        if decl["type"] == "secret" {
            return Err(format!("\"{key}\" is a secret; pass it with --secret"));
        }
        input_values.insert(key.to_owned(), coerce_input_value(decl, raw)?);
    }
    let mut secret_values = Map::new();
    for pair in secrets {
        let (key, raw) = split_pair(pair, "--secret")?;
        if decls.get(key).map(|d| &d["type"]) != Some(&json!("secret")) {
            return Err(format!("The template has no secret input named \"{key}\""));
        }
        let value = match raw.strip_prefix('@') {
            Some(path) => read_secret_file(path, key)?,
            None => raw.to_owned(),
        };
        secret_values.insert(key.to_owned(), json!(value));
    }
    Ok(json!({
        "template": template,
        "projectName": project,
        "inputValues": input_values,
        "secrets": secret_values,
        "trust": trust,
    }))
}

async fn import(ctx: CliContext, file: &str, m: &Matches) {
    let trust = m.flag("--trust");
    let body = import_body(
        file,
        m.value("--project").unwrap_or_default(),
        m.many("--set").unwrap_or_default(),
        m.many("--secret").unwrap_or_default(),
        trust,
    )
    .unwrap_or_else(|e| fail(&e));
    if !trust {
        fail(&format!("Read the code in {file} first, then pass --trust to say you trust it to run on this machine"));
    }
    let mut client = CliClient::new(ctx);
    let created = server_call(&mut client, "POST", "/schedules/import", Some(body)).await;
    println!(
        "{C_GREEN}✓{C_RESET} Schedule {C_BOLD}#{}{C_RESET} \"{}\" imported, turned off",
        js_field(&created, "id"),
        js_field(&created, "name"),
    );
    let decls = created["inputs"].as_array().cloned().unwrap_or_default();
    let values = created["inputValues"].as_object().cloned().unwrap_or_default();
    let set: Vec<String> = created["secretsSet"]
        .as_array()
        .map(|a| a.iter().map(js_string).collect())
        .unwrap_or_default();
    let missing = missing_required(&decls, &values, &set);
    if missing.is_empty() {
        println!("  Turn it on with: ppm schedule enable {}", js_field(&created, "id"));
    } else {
        println!("  Fill in {} before turning it on", missing.join(", "));
    }
}

async fn state(ctx: CliContext, id: &str) {
    let mut client = CliClient::new(ctx);
    let data = server_call(&mut client, "GET", &format!("/schedules/{id}/state"), None).await;
    match &data["state"] {
        Value::Null => println!("{C_DIM}No state.{C_RESET}"),
        other => println!("{}", js_string(other)),
    }
}

async fn set_state(ctx: CliContext, id: &str, file: &str) {
    // Not the parser's message: it quotes the text it stopped at, which may be a token.
    let text = std::fs::read(file).unwrap_or_else(|_| fail(&format!("{file} cannot be read")));
    let state: Value = serde_json::from_slice(&text)
        .or_else(|_| serde_json::from_str(&String::from_utf8_lossy(&text)))
        .unwrap_or_else(|_| fail(&format!("{file} is not valid JSON")));
    let mut client = CliClient::new(ctx);
    server_call(&mut client, "PUT", &format!("/schedules/{id}/state"), Some(json!({ "state": state }))).await;
    println!("{C_GREEN}✓{C_RESET} State of schedule #{id} replaced");
}

/// One line per schedule: `#39 slack-watch → QL Slack (3fb25aae) — created it`.
fn owner_plan_lines(plans: &[Value]) -> Vec<String> {
    plans
        .iter()
        .map(|p| {
            let title = |key: &str, otherwise: &str| if p[key].is_null() { otherwise.to_owned() } else { js_field(p, key) };
            let owner = format!("{} ({})", title("ownerTitle", "Untitled chat"), slice16(&js_field(p, "sessionId"), 8));
            let why = if p["reason"] == "creator" {
                "created it".to_owned()
            } else {
                format!(
                    "its script reports to it; created by {} ({})",
                    title("creatorTitle", "a chat"),
                    slice16(&js_field(p, "creator"), 8)
                )
            };
            format!("#{} {} → {owner} — {why}", js_field(p, "id"), js_field(p, "name"))
        })
        .collect()
}

async fn owners(ctx: CliContext, dry_run: bool) {
    let mut client = CliClient::new(ctx);
    let res = server_call(&mut client, if dry_run { "GET" } else { "POST" }, "/schedules/owners", None).await;
    let plans = res["plans"].as_array().map(Vec::as_slice).unwrap_or(&[]);
    if plans.is_empty() {
        println!("{C_DIM}No schedule without an owner can be traced to a chat.{C_RESET}");
        return;
    }
    for line in owner_plan_lines(plans) {
        println!("{line}");
    }
    if dry_run {
        println!(
            "{C_DIM}Dry run: nothing was written. Run without --dry-run to link {} schedule(s).{C_RESET}",
            plans.len()
        );
    } else {
        let linked = if res["linked"].is_null() { "0".to_owned() } else { js_field(&res, "linked") };
        println!("{C_GREEN}✓{C_RESET} Linked {linked} schedule(s)");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn decl(key: &str, kind: &str) -> Value {
        json!({ "key": key, "label": key, "type": kind })
    }

    #[test]
    fn an_input_is_read_as_the_type_it_declares() {
        assert_eq!(coerce_input_value(&decl("n", "number"), " 12 "), Ok(json!(12)));
        assert_eq!(coerce_input_value(&decl("n", "number"), "2.5"), Ok(json!(2.5)));
        assert_eq!(coerce_input_value(&decl("n", "number"), ""), Err("\"n\" must be a number".into()));
        assert_eq!(coerce_input_value(&decl("n", "number"), "Infinity"), Err("\"n\" must be a number".into()));
        let max = format!("0x{}8{}", "f".repeat(13), "0".repeat(242));
        assert_eq!(coerce_input_value(&decl("n", "number"), &max), Ok(json!(f64::MAX)));
        assert_eq!(coerce_input_value(&decl("b", "boolean"), " YES "), Ok(json!(true)));
        assert_eq!(coerce_input_value(&decl("b", "boolean"), "off"), Ok(json!(false)));
        assert_eq!(coerce_input_value(&decl("b", "boolean"), "maybe"), Err("\"b\" must be true or false".into()));
        assert_eq!(coerce_input_value(&decl("t", "text"), " as is "), Ok(json!(" as is ")));
    }

    #[test]
    fn a_pair_needs_a_key_and_is_never_quoted() {
        assert_eq!(split_pair("a=b=c", "--set"), Ok(("a", "b=c")));
        assert_eq!(split_pair("a=", "--set"), Ok(("a", "")));
        assert_eq!(split_pair("=x", "--secret"), Err("--secret takes key=value".into()));
        assert_eq!(split_pair("tok_secret", "--secret"), Err("--secret takes key=value".into()));
    }

    #[test]
    fn a_template_is_written_in_order_with_two_space_indent() {
        let text = serialize_template(&json!({
            "name": "n", "ppmScheduleTemplate": 1, "kind": "prompt", "mode": "tick", "cron": "0 7 * * *",
            "prompt": "p", "permissionMode": "default"
        }));
        assert!(text.starts_with("{\n  \"ppmScheduleTemplate\": 1,\n  \"name\": \"n\",\n"), "{text}");
        assert!(text.ends_with("\n}\n"), "{text}");
        assert_eq!(js_pretty(&json!({"a": [], "b": {}, "c": [1.0, "x"]}), 0), "{\n  \"a\": [],\n  \"b\": {},\n  \"c\": [\n    1,\n    \"x\"\n  ]\n}");
    }

    #[test]
    fn owner_lines_name_the_chat_and_why() {
        let plans = vec![
            json!({"id": 39, "name": "slack-watch", "sessionId": "3fb25aae-1111", "reason": "creator", "creator": "3fb25aae-1111", "ownerTitle": "QL Slack", "creatorTitle": null}),
            json!({"id": 7, "name": "x", "sessionId": "aaaaaaaabbbb", "reason": "reporter", "creator": "ccccccccdddd", "ownerTitle": null, "creatorTitle": null}),
        ];
        assert_eq!(
            owner_plan_lines(&plans),
            vec![
                "#39 slack-watch → QL Slack (3fb25aae) — created it".to_owned(),
                "#7 x → Untitled chat (aaaaaaaa) — its script reports to it; created by a chat (cccccccc)".to_owned(),
            ]
        );
    }

    #[test]
    fn an_import_names_what_it_cannot_use_without_quoting_a_secret() {
        let dir = std::env::temp_dir().join(format!("ppm-sched-import-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("t.ppm-schedule.json");
        std::fs::write(
            &file,
            r#"{"ppmScheduleTemplate":1,"name":"T","kind":"script","mode":"tick","cron":"0 7 * * *","script":"export default () => {}","inputs":[{"key":"token","label":"Token","type":"secret"},{"key":"n","label":"N","type":"number"}],"timeoutMs":60000,"permissionMode":"bypassPermissions"}"#,
        )
        .unwrap();
        let f = file.to_string_lossy().into_owned();
        let sets = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert_eq!(import_body(&f, "app", &sets(&["token=x"]), &[], false).unwrap_err(), "\"token\" is a secret; pass it with --secret");
        assert_eq!(import_body(&f, "app", &sets(&["zzz=1"]), &[], false).unwrap_err(), "The template has no input named \"zzz\"");
        assert_eq!(import_body(&f, "app", &sets(&["n=abc"]), &[], false).unwrap_err(), "\"n\" must be a number");
        assert_eq!(import_body(&f, "app", &sets(&["n"]), &[], false).unwrap_err(), "--set takes key=value");
        assert_eq!(import_body(&f, "app", &[], &sets(&["n=1"]), false).unwrap_err(), "The template has no secret input named \"n\"");
        let missing = dir.join("none");
        assert_eq!(
            import_body(&f, "app", &[], &sets(&[&format!("token=@{}", missing.display())]), false).unwrap_err(),
            "Cannot read the file for the secret \"token\": ENOENT"
        );
        let body = import_body(&f, "app", &sets(&["n=3"]), &sets(&["token=s3"]), true).unwrap();
        assert_eq!(body["inputValues"], json!({"n": 3}));
        assert_eq!(body["secrets"], json!({"token": "s3"}));
        assert_eq!(body["projectName"], "app");
        assert_eq!(body["trust"], true);
        let secret_file = dir.join("secret.txt");
        std::fs::write(&secret_file, "from-file\r\n").unwrap();
        let body = import_body(&f, "app", &[], &sets(&[&format!("token=@{}", secret_file.display())]), true).unwrap();
        assert_eq!(body["secrets"], json!({"token": "from-file"}));
        std::fs::write(&file, "not json").unwrap();
        assert_eq!(
            import_body(&f, "app", &[], &[], true).unwrap_err(),
            format!("{f} is not a template PPM can import:\n  This file is not JSON")
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}
