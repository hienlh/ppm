//! `ppm design` (`b22b8718:src/cli/commands/design-cmd.ts`): a project's designs, through the
//! routes the Designs sidebar calls. Through the running PPM when one holds the database, else the
//! same routes run in this process. A delete asks for `--yes` and otherwise only says what would
//! go. An export is saved to a file.

use super::project_ctx::{
    api_download, api_request, current_project_name, encode_uri_component, fail, path_resolve,
    print_table, project_api_path, C_DIM, C_GREEN, C_RESET, C_YELLOW,
};
use super::project_ctx::DEFAULT_TIMEOUT;
use crate::cli::{
    client::{CliClient, CliContext},
    slice_d::{
        cmdr::{Cmd, Matches},
        js_field, pretty_json,
    },
};
use serde_json::{json, Map, Value};
use std::time::Duration;

fn design_leaf(spec: &str, desc: &str) -> Cmd {
    Cmd::new(spec, desc)
        .opt(
            "-p, --project <name>",
            "Project name or path (default: the project the current folder is in)",
        )
        .opt("--json", "Print the route's answer as JSON")
}

pub(super) fn family() -> Cmd {
    Cmd::new(
        "design",
        "A project's designs: list, create, rename, delete, history, restore, export, share",
    )
    .sub(design_leaf("list", "List the project's designs, newest first"))
    .sub(super::design_share::command())
    .sub(
        design_leaf("create <title>", "Create an empty design (the AI fills it from a design chat)")
            .opt_default("--kind <kind>", "page or slides", "\"page\"")
            .opt("--system <id>", "The app it belongs to (default: the project's default app)"),
    )
    .sub(design_leaf("rename <slug> <title>", "Change a design's title (its folder keeps its slug)"))
    .sub(
        design_leaf(
            "delete <slug>",
            "Delete a design's folder and its history; without --yes, only says what would go",
        )
        .opt("-y, --yes", "Delete it"),
    )
    .sub(design_leaf("history <slug>", "List a design's snapshots, newest first"))
    .sub(design_leaf(
        "restore <slug> <snapshotId>",
        "Put a design back to a snapshot (the current state is kept as a snapshot first)",
    ))
    .sub(
        design_leaf(
            "export <slug>",
            "Save a design as a zip of its folder, or as one self-contained HTML file",
        )
        .opt("--zip", "The design's folder as a zip")
        .opt("--html", "One self-contained HTML file of its entry page")
        .required_opt("-o, --output <file>", "Where to save it"),
    )
}

/// `designPath(opts, sub, query)`: `/project/<project>/designs<sub>[?query]`.
fn design_path(project: &str, sub: &str, query: &[(&str, String)]) -> String {
    project_api_path(project, &format!("designs{sub}"), query)
}

fn slug_part(slug: &str) -> String {
    format!("/{}", encode_uri_component(slug))
}

/// `report(opts, data, line)`: the route's answer as JSON with `--json`, else one line.
fn report(as_json: bool, data: &Value, line: &str) {
    if as_json {
        println!("{}", pretty_json(data));
    } else {
        println!("{line}");
    }
}

async fn call(client: &mut CliClient, method: &str, path: &str, body: Option<Value>) -> Value {
    match api_request(client, method, path, body, DEFAULT_TIMEOUT).await {
        Ok(v) => v,
        Err(e) => fail(&e.to_string()),
    }
}

pub(super) async fn run(ctx: CliContext, m: &Matches) {
    let leaf = m.path.last().cloned().unwrap_or_default();
    let as_json = m.flag("--json");
    // `design share <create|list|revoke>` shares its leaf names with the design commands above.
    if m.path.get(1).map(String::as_str) == Some("share") {
        let project = current_project_name(&ctx, m.value("--project")).unwrap_or_else(|e| fail(&e));
        return super::design_share::run(CliClient::new(ctx), m, &project).await;
    }
    // `export` checks its own flags before it looks for the project.
    if leaf == "export" && m.flag("--zip") == m.flag("--html") {
        fail("Pass one of --zip or --html");
    }
    let project = current_project_name(&ctx, m.value("--project")).unwrap_or_else(|e| fail(&e));
    let slug = m.arg(0).unwrap_or_default().to_owned();
    if leaf == "export" {
        return export(&ctx, m, &project, &slug, as_json).await;
    }
    let mut client = CliClient::new(ctx);
    let c = &mut client;
    match leaf.as_str() {
        "list" => {
            let data = call(c, "GET", &design_path(&project, "", &[]), None).await;
            if as_json {
                println!("{}", pretty_json(&data));
                return;
            }
            let designs = data["designs"].as_array().map(Vec::as_slice).unwrap_or(&[]);
            if designs.is_empty() {
                println!("{C_DIM}No designs yet.{C_RESET}");
                return;
            }
            let rows: Vec<Vec<String>> = designs
                .iter()
                .map(|d| {
                    ["slug", "title", "kind", "system", "updatedAt"]
                        .iter()
                        .map(|k| js_field(d, k))
                        .collect()
                })
                .collect();
            print_table(&["Slug", "Title", "Kind", "App", "Updated"], &rows);
        }
        "create" => {
            let mut body = Map::new();
            body.insert("title".into(), json!(slug));
            body.insert("kind".into(), json!(m.value("--kind").unwrap_or("page")));
            if let Some(system) = m.value("--system").filter(|s| !s.is_empty()) {
                body.insert("system".into(), json!(system));
            }
            let made = call(c, "POST", &design_path(&project, "", &[]), Some(Value::Object(body))).await;
            report(
                as_json,
                &made,
                &format!(
                    "{C_GREEN}✓{C_RESET} Design {} created (designs/{}/{})",
                    js_field(&made, "slug"),
                    js_field(&made, "slug"),
                    js_field(&made, "entry")
                ),
            );
        }
        "rename" => {
            let title = m.arg(1).unwrap_or_default();
            let renamed = call(
                c,
                "PATCH",
                &design_path(&project, &slug_part(&slug), &[]),
                Some(json!({ "title": title })),
            )
            .await;
            report(
                as_json,
                &renamed,
                &format!("{C_GREEN}✓{C_RESET} Design {slug} is now \"{}\"", js_field(&renamed, "title")),
            );
        }
        "delete" => delete(c, &project, &slug, m.flag("--yes"), as_json).await,
        "history" => {
            let snapshots =
                call(c, "GET", &design_path(&project, &format!("{}/history", slug_part(&slug)), &[]), None).await;
            if as_json {
                println!("{}", pretty_json(&snapshots));
                return;
            }
            let list = snapshots.as_array().map(Vec::as_slice).unwrap_or(&[]);
            if list.is_empty() {
                println!("{C_DIM}No snapshots yet.{C_RESET}");
                return;
            }
            let rows: Vec<Vec<String>> = list
                .iter()
                .map(|s| ["id", "reason", "createdAt", "fileCount"].iter().map(|k| js_field(s, k)).collect())
                .collect();
            print_table(&["Snapshot", "Reason", "Taken", "Files"], &rows);
        }
        "restore" => {
            let id = m.arg(1).unwrap_or_default();
            let sub = format!("{}/history/{}/restore", slug_part(&slug), encode_uri_component(id));
            let done = call(c, "POST", &design_path(&project, &sub, &[]), None).await;
            report(as_json, &done, &format!("{C_GREEN}✓{C_RESET} Design {slug} restored to {id}"));
        }
        other => unreachable!("cmdr matched a design path no handler owns: {other:?}"),
    }
}

async fn delete(client: &mut CliClient, project: &str, slug: &str, yes: bool, as_json: bool) {
    if !yes {
        let found = call(client, "GET", &design_path(project, &slug_part(slug), &[]), None).await;
        let history = call(
            client,
            "GET",
            &design_path(project, &format!("{}/history", slug_part(slug)), &[]),
            None,
        )
        .await;
        let count = history.as_array().map_or(0, Vec::len);
        println!(
            "Would delete design {} \"{}\": the folder designs/{}/ and {count} history snapshot{}.",
            js_field(&found, "slug"),
            js_field(&found, "title"),
            js_field(&found, "slug"),
            if count == 1 { "" } else { "s" }
        );
        println!("{C_DIM}Nothing was deleted. Run again with --yes to delete it.{C_RESET}");
        return;
    }
    let done = call(
        client,
        "DELETE",
        &design_path(project, &slug_part(slug), &[("confirm", slug.to_owned())]),
        None,
    )
    .await;
    report(as_json, &done, &format!("{C_GREEN}✓{C_RESET} Design {} deleted", js_field(&done, "deleted")));
}

async fn export(ctx: &CliContext, m: &Matches, project: &str, slug: &str, as_json: bool) {
    let kind = if m.flag("--zip") { "zip" } else { "html" };
    let path = design_path(project, &format!("{}/export/{kind}", slug_part(slug)), &[]);
    let res = api_download(ctx, &path, Duration::from_secs(120))
        .await
        .unwrap_or_else(|e| fail(&e.to_string()));
    let file = path_resolve(m.value("--output").unwrap_or_default());
    if let Some(parent) = file.parent() {
        std::fs::create_dir_all(parent).unwrap_or_else(|e| fail(&e.to_string()));
    }
    std::fs::write(&file, &res.body).unwrap_or_else(|e| fail(&e.to_string()));
    let bytes = res.body.len();
    let warnings: u64 = res
        .headers
        .get("x-ppm-export-warnings")
        .and_then(|v| v.trim().parse().ok())
        .unwrap_or(0);
    let file_text = file.to_string_lossy().into_owned();
    let line = format!(
        "{C_GREEN}✓{C_RESET} Saved {file_text} ({bytes} bytes){}",
        if warnings > 0 {
            format!(
                "\n{C_YELLOW}!{C_RESET} {warnings} asset{} could not be inlined",
                if warnings == 1 { "" } else { "s" }
            )
        } else {
            String::new()
        }
    );
    report(as_json, &json!({ "file": file_text, "bytes": bytes, "warnings": warnings }), &line);
}
