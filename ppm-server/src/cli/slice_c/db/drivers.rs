//! `ppm db driver` (`db-cmd-drivers.ts`): the drivers some connections need (MySQL / MariaDB, SSH
//! tunnels), through `/api/db/drivers` — so the running PPM installs it and can use it at once. A
//! driver is named by its **id** from PPM's fixed catalog; no request names a package, a version or
//! a registry.

use crate::cli::{
    client::CliClient,
    slice_c::project_ctx::{encode_uri_component, fail, C_CYAN, C_DIM, C_GREEN, C_RESET},
    slice_d::{
        cmdr::{Cmd, Matches},
        js_field, js_value_string, ppm_api_request_with, pretty_json, print_table, ReqOpts,
        LONG_REQUEST_TIMEOUT,
    },
};
use serde_json::Value;
use std::time::Duration;

const LONG_HINT: &str = "PPM keeps installing in the background; check with `ppm db driver list`.";
const DEFAULT_TIMEOUT: Duration = Duration::from_secs(30);
const REMOVE_TIMEOUT: Duration = Duration::from_secs(120);

pub(super) fn family() -> Cmd {
    Cmd::new(
        "driver",
        "Install or remove the drivers some connections need (MySQL / MariaDB, SSH tunnels)",
    )
    .sub(Cmd::new("list", "List database drivers and whether each is installed").opt("--json", "Output as JSON"))
    .sub(Cmd::new("install <id>", "Download and install a database driver (e.g. mysql)"))
    .sub(Cmd::new("remove <id>", "Remove an installed database driver"))
}

/// `run()`: a failed request ends in the `Error: …` line.
async fn request(client: &mut CliClient, method: &str, path: &str, timeout: Duration, opts: ReqOpts<'_>) -> Value {
    let body = (method == "POST").then(|| serde_json::json!({}));
    ppm_api_request_with(client, method, path, body, timeout, opts)
        .await
        .unwrap_or_else(|e| fail(&e))
}

/// `stateOf`: what the Status column says about one driver.
fn state_of(d: &Value) -> String {
    match d["state"].as_str() {
        Some("installed") => "installed".to_owned(),
        Some("outdated") => {
            let version = &d["installed"]["version"];
            let shown = if version.is_null() { "?".to_owned() } else { js_value_string(version) };
            format!("outdated ({shown})")
        }
        _ => "not installed".to_owned(),
    }
}

pub(super) async fn run(client: &mut CliClient, m: &Matches) {
    match m.path.get(2).map(String::as_str) {
        Some("list") => list(client, m.flag("--json")).await,
        Some("install") => install(client, m.arg(0).unwrap_or_default()).await,
        Some("remove") => remove(client, m.arg(0).unwrap_or_default()).await,
        other => unreachable!("not a db driver command: {other:?}"),
    }
}

async fn list(client: &mut CliClient, json_out: bool) {
    let drivers = request(client, "GET", "/db/drivers", DEFAULT_TIMEOUT, ReqOpts::default()).await;
    if json_out {
        return println!("{}", pretty_json(&drivers));
    }
    let rows: Vec<Vec<String>> = drivers
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or_default()
        .iter()
        .map(|d| {
            vec![
                js_field(d, "id"),
                js_field(d, "displayName"),
                js_field(d, "usedFor"),
                format!("{}@{}", js_field(d, "package"), js_field(d, "version")),
                state_of(d),
            ]
        })
        .collect();
    print_table(&["ID", "Driver", "For", "Package", "Status"], &rows);
}

async fn install(client: &mut CliClient, id: &str) {
    println!("{C_CYAN}Installing{C_RESET} the {id} driver...");
    let opts = ReqOpts { progress: true, timeout_hint: Some(LONG_HINT), ..ReqOpts::default() };
    let path = format!("/db/drivers/{}/install", encode_uri_component(id));
    let done = request(client, "POST", &path, LONG_REQUEST_TIMEOUT, opts).await;
    // `done.installed?.version ?? done.version`
    let installed = &done["installed"]["version"];
    let version = if installed.is_null() { js_field(&done, "version") } else { js_value_string(installed) };
    println!("{C_GREEN}✓{C_RESET} Installed {}@{version}", js_field(&done, "package"));
}

async fn remove(client: &mut CliClient, id: &str) {
    let drivers = request(client, "GET", "/db/drivers", DEFAULT_TIMEOUT, ReqOpts::default()).await;
    let current = drivers.as_array().and_then(|list| list.iter().find(|d| d["id"].as_str() == Some(id)));
    if let Some(current) = current.filter(|d| d["state"] == "missing") {
        return println!("{C_DIM}The {} driver is not installed.{C_RESET}", js_field(current, "displayName"));
    }
    let path = format!("/db/drivers/{}", encode_uri_component(id));
    request(client, "DELETE", &path, REMOVE_TIMEOUT, ReqOpts::default()).await;
    let name = current.map(|d| js_field(d, "displayName")).unwrap_or_else(|| id.to_owned());
    println!("{C_GREEN}Removed{C_RESET} the {name} driver. A PPM that already loaded it keeps using it until restarted.");
}
