//! `ppm tags` CLI command group (`b22b8718:src/cli/commands/tags-cmd.ts`):
//! `list`, `add`, `rename`, `remove`.

use super::project_ctx::{
    current_project_name, fail, project_request, C_DIM, C_GREEN, C_RESET, C_YELLOW,
    DEFAULT_TIMEOUT,
};
use crate::cli::{
    client::{CliClient, CliContext},
    slice_d::{
        cmdr::{Cmd, Matches},
        js_field, pretty_json,
    },
};
use serde_json::{json, Value};

const DEFAULT_COLOR: &str = "#6b7280";

pub(crate) fn parse_tag_color(raw: &str) -> Result<String, String> {
    let hex = raw.strip_prefix('#').unwrap_or(raw);
    if hex.len() == 6 && hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        Ok(format!("#{}", hex.to_ascii_lowercase()))
    } else {
        Err(format!("\"{raw}\" is not a colour: give #rrggbb"))
    }
}

fn find_tag<'a>(tags: &'a [Value], name_or_id: &str) -> Option<&'a Value> {
    let lower = name_or_id.to_lowercase();
    if let Some(found) = tags
        .iter()
        .find(|t| t["name"].as_str().is_some_and(|n| n.to_lowercase() == lower))
    {
        return Some(found);
    }
    if !name_or_id.is_empty() && name_or_id.bytes().all(|b| b.is_ascii_digit()) {
        if let Ok(wanted_id) = name_or_id.parse::<i64>() {
            return tags.iter().find(|t| t["id"].as_i64() == Some(wanted_id));
        }
    }
    None
}

async fn resolve_tag(client: &mut CliClient, project: &str, name_or_id: &str) -> (i64, String) {
    let list = match project_request(client, "GET", project, "/tags", None, DEFAULT_TIMEOUT).await {
        Ok(v) => v,
        Err(e) => fail(&e.to_string()),
    };
    let tags = list["tags"].as_array().map(Vec::as_slice).unwrap_or(&[]);
    let Some(found) = find_tag(tags, name_or_id) else {
        fail(&format!("No tag \"{name_or_id}\" in project {project}"));
    };
    let id = found["id"].as_i64().unwrap_or_else(|| {
        fail(&format!("No tag \"{name_or_id}\" in project {project}"));
    });
    let name = found["name"].as_str().unwrap_or(name_or_id).to_owned();
    (id, name)
}

pub(super) fn family() -> Cmd {
    let project = ("-p, --project <name>", "Project name or path (default: the current folder's project)");
    Cmd::new("tags", "Manage a project's chat tags")
        .sub(
            Cmd::new("list", "List a project's tags and how many chats carry each")
                .opt(project.0, project.1)
                .opt("--json", "Print JSON"),
        )
        .sub(
            Cmd::new("add <name>", "Create a tag")
                .opt(project.0, project.1)
                .opt_default("--color <hex>", "Colour as #rrggbb", &format!("\"{DEFAULT_COLOR}\"")),
        )
        .sub(Cmd::new("rename <tag> <newName>", "Rename a tag").opt(project.0, project.1))
        .sub(
            Cmd::new("remove <tag>", "Delete a tag; its chats keep existing, untagged")
                .opt(project.0, project.1),
        )
}

pub(super) async fn run(ctx: CliContext, m: &Matches) {
    let project =
        current_project_name(&ctx, m.value("--project")).unwrap_or_else(|e| fail(&e));
    let mut client = CliClient::new(ctx);
    let client = &mut client;
    match m.path.last().map(String::as_str) {
        Some("list") => cmd_list(client, &project, m.flag("--json")).await,
        Some("add") => cmd_add(client, &project, m).await,
        Some("rename") => cmd_rename(client, &project, m).await,
        Some("remove") => cmd_remove(client, &project, m).await,
        other => unreachable!("cmdr matched a tags path no handler owns: {other:?}"),
    }
}

async fn tags_request(
    client: &mut CliClient,
    method: &str,
    project: &str,
    sub: &str,
    body: Option<Value>,
) -> Value {
    match project_request(client, method, project, sub, body, DEFAULT_TIMEOUT).await {
        Ok(v) => v,
        Err(e) => fail(&e.to_string()),
    }
}

async fn cmd_list(client: &mut CliClient, project: &str, as_json: bool) {
    let list = tags_request(client, "GET", project, "/tags", None).await;
    if as_json {
        println!("{}", pretty_json(&list));
        return;
    }
    let tags = list["tags"].as_array().map(Vec::as_slice).unwrap_or(&[]);
    if tags.is_empty() {
        println!("{C_YELLOW}No tags in {project}.{C_RESET}");
        return;
    }
    let default_id = list["defaultTagId"].as_i64();
    for t in tags {
        let id = t["id"].as_i64().unwrap_or(0);
        let name = t["name"].as_str().unwrap_or("");
        let color = t["color"].as_str().unwrap_or("");
        let count = list["counts"][id.to_string()].as_i64().unwrap_or(0);
        let is_default = if default_id == Some(id) { " (default)" } else { "" };
        println!("{id:>4}  {name}  {C_DIM}{color} · {count} chats{is_default}{C_RESET}");
    }
}

async fn cmd_add(client: &mut CliClient, project: &str, m: &Matches) {
    let name = m.arg(0).unwrap_or_default();
    let color = parse_tag_color(m.value("--color").unwrap_or(DEFAULT_COLOR)).unwrap_or_else(|e| fail(&e));
    let tag = tags_request(client, "POST", project, "/tags", Some(json!({ "name": name, "color": color }))).await;
    println!(
        "{C_GREEN}Added:{C_RESET} {} ({}) in {project}",
        js_field(&tag, "name"),
        js_field(&tag, "id")
    );
}

async fn cmd_rename(client: &mut CliClient, project: &str, m: &Matches) {
    let (id, old_name) = resolve_tag(client, project, m.arg(0).unwrap_or_default()).await;
    let new_name = m.arg(1).unwrap_or_default();
    tags_request(client, "PATCH", project, &format!("/tags/{id}"), Some(json!({ "name": new_name }))).await;
    println!("{C_GREEN}Renamed:{C_RESET} {old_name} → {new_name}");
}

async fn cmd_remove(client: &mut CliClient, project: &str, m: &Matches) {
    let (id, old_name) = resolve_tag(client, project, m.arg(0).unwrap_or_default()).await;
    tags_request(client, "DELETE", project, &format!("/tags/{id}"), None).await;
    println!("{C_GREEN}Removed:{C_RESET} {old_name}");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_tag_color_accepts_6_hex_with_or_without_hash_and_rejects_invalid() {
        assert_eq!(parse_tag_color("#FF00aa").unwrap(), "#ff00aa");
        assert_eq!(parse_tag_color("22C55E").unwrap(), "#22c55e");
        assert!(parse_tag_color("#fff").is_err());
        assert!(parse_tag_color("none").is_err());
        assert!(parse_tag_color("#zzzzzz").is_err());
    }

    #[test]
    fn find_tag_prefers_case_insensitive_name_then_numeric_id() {
        let tags = vec![
            json!({"id": 1, "name": "Todo", "color": "#22c55e"}),
            json!({"id": 2, "name": "42", "color": "#3b82f6"}),
            json!({"id": 42, "name": "Bug", "color": "#ef4444"}),
        ];
        assert_eq!(find_tag(&tags, "todo").unwrap()["id"], 1);
        // Name match wins over numeric ID match (matches TS `find(name) ?? find(id)`).
        assert_eq!(find_tag(&tags, "42").unwrap()["id"], 2);
        assert_eq!(find_tag(&tags, "1").unwrap()["name"], "Todo");
        assert!(find_tag(&tags, "missing").is_none());
    }
}
