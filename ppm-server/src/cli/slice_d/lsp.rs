//! Slice (d) Family 4 — `ppm lsp` (`lsp-cmd.ts`, `b22b8718`): the editor's language servers,
//! through the routes Settings → Language servers and the editor's Install button call. A server
//! is named by its id (`ppm lsp list`); `install -p <project>` installs for that project.

use super::{
    cmdr::{Cmd, Matches},
    ext::{js_stringify, request},
    js_field, js_truthy, js_value_string,
    table::print_table,
    ReqOpts, C_DIM, C_GREEN, C_RESET, LONG_REQUEST_TIMEOUT,
};
use crate::cli::{client::CliClient, slice_c::project_ctx};
use serde_json::{json, Value};
use std::time::Duration;

const LONG_HINT: &str = "PPM keeps installing in the background; check with `ppm lsp list`.";
const LIST_TIMEOUT: Duration = Duration::from_secs(60);
const REMOVE_TIMEOUT: Duration = Duration::from_secs(120);

pub(super) fn family() -> Cmd {
    Cmd::new("lsp", "Language servers for the editor: list, install, remove")
        .sub(
            Cmd::new("list", "List the language servers PPM knows, and whether this machine has each")
                .opt("--json", "Print JSON"),
        )
        .sub(
            Cmd::new("install <id>", "Install a language server by its id (may take minutes)")
                .opt("-p, --project <name>", "Install for this project (its toolchain), not machine-wide"),
        )
        .sub(Cmd::new(
            "remove <id>",
            "Remove a language server PPM installed (one on PATH or in a project is left alone)",
        ))
}

/// `stateOf`: what the State column says about one server.
fn state_of(s: &Value) -> String {
    if js_truthy(&s["installed"]) {
        return if js_truthy(&s["origin"]) {
            format!("installed ({})", js_value_string(&s["origin"]))
        } else {
            "installed".to_owned()
        };
    }
    if js_truthy(&s["installable"]) { "not installed" } else { "not installed (manual)" }.to_owned()
}

/// `s.languages.join(", ")`: a `null` element prints empty, as `Array.prototype.join` does.
fn languages(s: &Value) -> String {
    match &s["languages"] {
        Value::Array(items) => items
            .iter()
            .map(|i| if i.is_null() { String::new() } else { js_value_string(i) })
            .collect::<Vec<_>>()
            .join(", "),
        _ => String::new(),
    }
}

fn list_rows(answer: &Value) -> Vec<Vec<String>> {
    answer["servers"]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or_default()
        .iter()
        .map(|s| vec![js_field(s, "id"), js_field(s, "displayName"), languages(s), state_of(s)])
        .collect()
}

pub(super) async fn run(client: &mut CliClient, m: Matches) {
    match m.path.get(1).map(String::as_str) {
        Some("list") => list(client, m.flag("--json")).await,
        Some("install") => install(client, m.arg(0).unwrap_or_default(), m.value("--project")).await,
        Some("remove") => remove(client, m.arg(0).unwrap_or_default()).await,
        other => unreachable!("not an lsp command: {other:?}"),
    }
}

async fn list(client: &mut CliClient, json_out: bool) {
    let answer = request(client, "GET", "/lsp/servers", None, LIST_TIMEOUT, ReqOpts::default()).await;
    if json_out {
        return println!("{}", js_stringify(&answer, Some(2)));
    }
    print_table(&["ID", "Server", "Languages", "State"], &list_rows(&answer));
    println!("{C_DIM}Installs go to {}{C_RESET}", js_field(&answer, "installDir"));
}

async fn install(client: &mut CliClient, id: &str, project: Option<&str>) {
    println!("{C_DIM}Installing {id}...{C_RESET}");
    let opts = ReqOpts { progress: true, timeout_hint: Some(LONG_HINT), ..ReqOpts::default() };
    let body = Some(json!({ "serverId": id }));
    // `opts.project ? … : …`: an empty `-p ""` is machine-wide.
    let done = match project.filter(|p| !p.is_empty()) {
        Some(name_or_path) => {
            let name = project_ctx::project_name_of(client.context(), name_or_path)
                .unwrap_or_else(|e| super::fail(&e));
            let path = project_ctx::project_api_path(&name, "/lsp/install", &[]);
            request(client, "POST", &path, body, LONG_REQUEST_TIMEOUT, opts).await
        }
        None => request(client, "POST", "/lsp/install", body, LONG_REQUEST_TIMEOUT, opts).await,
    };
    println!(
        "{C_GREEN}✓{C_RESET} Installed {}. Open files using it reconnect by themselves.",
        js_field(&done, "displayName")
    );
}

async fn remove(client: &mut CliClient, id: &str) {
    let done = request(
        client,
        "POST",
        "/lsp/uninstall",
        Some(json!({ "serverId": id })),
        REMOVE_TIMEOUT,
        ReqOpts::default(),
    )
    .await;
    println!("{C_GREEN}✓{C_RESET} Removed {}.", js_field(&done, "displayName"));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_server_is_installed_not_installed_or_manual() {
        assert_eq!(state_of(&json!({"installed": true})), "installed");
        assert_eq!(state_of(&json!({"installed": true, "origin": "PATH"})), "installed (PATH)");
        assert_eq!(state_of(&json!({"installed": true, "origin": ""})), "installed");
        assert_eq!(state_of(&json!({"installed": false, "installable": true})), "not installed");
        assert_eq!(state_of(&json!({"installed": false, "installable": false})), "not installed (manual)");
        assert_eq!(state_of(&json!({})), "not installed (manual)");
    }

    #[test]
    fn rows_join_languages_and_print_missing_fields_as_javascript_does() {
        let rows = list_rows(&json!({"servers": [
            {"id": "ts", "displayName": "TypeScript", "languages": ["typescript", null, "javascript"], "installed": true},
            {"id": "x", "languages": []},
        ]}));
        assert_eq!(rows[0], ["ts", "TypeScript", "typescript, , javascript", "installed"]);
        assert_eq!(rows[1], ["x", "undefined", "", "not installed (manual)"]);
        assert!(list_rows(&json!({})).is_empty());
    }
}
