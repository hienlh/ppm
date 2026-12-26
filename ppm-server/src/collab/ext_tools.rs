//! `ext_list`, `ext_run`, `ext_install`: what `ppm ext list`, `ppm ext run` and `ppm ext install` do, through the same
//! extension routes (`extensions::catalog::routes`), called in-process. Listing is direct; running a command and
//! installing a package ask the user on a card first unless the chat's mode let the command run unasked (`ask_first`).
use super::cli_tools::{answer, ask_first, opt_text, refuse, route_refusal, summary, EXT_INSTALL, EXT_LIST};
use crate::{api::Failure, assistant::settings_route::{dispatch_on, RouteResult}, Server};
use serde_json::{json, Value};

/// How long a command may run, in milliseconds, as `ppm ext run --timeout` takes it.
const MIN_TIMEOUT_MS: i64 = 1_000;
const MAX_TIMEOUT_MS: i64 = 600_000;
const DEFAULT_TIMEOUT_MS: i64 = 60_000;
/// Arguments a call may pass to a command.
const MAX_ARGS: usize = 32;

async fn route(s: &Server, method: &'static str, path: &str, body: Option<Value>) -> RouteResult {
    let router = crate::extensions::catalog::routes().with_state(s.clone());
    dispatch_on(router, method, path, body.map(|b| b.to_string())).await
}

pub(super) async fn call(s: &Server, caller_project: &str, caller: &str, tool: &str, args: &Value) -> Result<Value, Failure> {
    match tool {
        EXT_LIST => Ok(list(s).await),
        EXT_INSTALL => install(s, caller_project, caller, args).await,
        _ => run(s, caller_project, caller, args).await,
    }
}

/// The commands an extension's manifest declares, as `{command, title}`.
fn commands_of(manifest: &Value) -> Vec<Value> {
    manifest["contributes"]["commands"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|c| c["command"].as_str().map(|cmd| json!({"command": cmd, "title": c["title"]})))
        .collect()
}

/// One extension as the AI reads it: never its whole manifest.
pub(super) fn listed(e: &Value) -> Value {
    json!({
        "id": e["id"],
        "displayName": e["displayName"],
        "version": e["version"],
        "enabled": e["enabled"],
        "activated": e["activated"],
        "commands": commands_of(&e["manifest"]),
    })
}

async fn list(s: &Server) -> Value {
    let res = route(s, "GET", "/api/extensions", None).await;
    match res.data.as_ref().and_then(Value::as_array).filter(|_| res.ok) {
        Some(rows) => answer(&json!({"extensions": rows.iter().map(listed).collect::<Vec<_>>()})),
        None => route_refusal("PPM could not list the extensions", &res),
    }
}

/// The installed extension that declares `command`, as the list gives it.
fn owner_of<'a>(rows: &'a [Value], command: &str) -> Option<&'a Value> {
    rows.iter().find(|e| commands_of(&e["manifest"]).iter().any(|c| c["command"] == command))
}

/// `args` as the route takes them: absent, or an array of at most [`MAX_ARGS`] values.
fn command_args(args: &Value) -> Result<Vec<Value>, String> {
    match args.get("args") {
        None | Some(Value::Null) => Ok(Vec::new()),
        Some(Value::Array(a)) if a.len() <= MAX_ARGS => Ok(a.clone()),
        Some(_) => Err(format!("`args` must be an array of at most {MAX_ARGS} values.")),
    }
}

fn timeout_ms(args: &Value) -> Result<i64, String> {
    match args.get("timeout_ms") {
        None | Some(Value::Null) => Ok(DEFAULT_TIMEOUT_MS),
        Some(v) => v
            .as_i64()
            .filter(|n| (MIN_TIMEOUT_MS..=MAX_TIMEOUT_MS).contains(n))
            .ok_or_else(|| format!("`timeout_ms` must be a whole number from {MIN_TIMEOUT_MS} to {MAX_TIMEOUT_MS}.")),
    }
}

async fn run(s: &Server, caller_project: &str, caller: &str, args: &Value) -> Result<Value, Failure> {
    let command = match opt_text(args, "command", 200) {
        Ok(Some(c)) => c.to_owned(),
        Ok(None) => return Ok(refuse("`command` is required: a command an installed extension declares (see ext_list).")),
        Err(e) => return Ok(refuse(&e)),
    };
    let (params, timeout) = match (command_args(args), timeout_ms(args)) {
        (Ok(p), Ok(t)) => (p, t),
        (Err(e), _) | (_, Err(e)) => return Ok(refuse(&e)),
    };
    // Which extension runs it is part of what the user is asked, so it is found before the card.
    let catalog = route(s, "GET", "/api/extensions", None).await;
    let Some(rows) = catalog.data.as_ref().and_then(Value::as_array).filter(|_| catalog.ok) else {
        return Ok(route_refusal("PPM could not list the extensions", &catalog));
    };
    let Some(owner) = owner_of(rows, &command) else {
        return Ok(refuse(&format!("No installed extension declares the command {command} (see ext_list).")));
    };
    let ext = format!("{} ({})", owner["displayName"].as_str().unwrap_or("Extension"), owner["id"].as_str().unwrap_or("?"));
    let shown_args = if params.is_empty() { String::new() } else { serde_json::to_string_pretty(&params).unwrap_or_default() };
    let card = summary(
        format!("Run the command {command} of {ext}"),
        &[("Extension", ext.clone()), ("Command", command.clone()), ("Arguments", shown_args)],
        Some("An extension command runs the extension's own code with PPM's rights."),
    );
    let cli = format!("ppm ext run {command}");
    if let Err(refusal) = ask_first(s, caller_project, caller, "ext_run", None, card, &cli).await? {
        return Ok(refusal);
    }
    let body = json!({"command": command, "args": params, "timeoutMs": timeout});
    let res = route(s, "POST", "/api/extensions/commands/execute", Some(body)).await;
    Ok(match res.data.clone().filter(|_| res.ok) {
        Some(data) => answer(&data),
        None => route_refusal(&format!("{command} did not run to the end"), &res),
    })
}

/// An npm package name, as the install route checks it.
fn package_name(args: &Value) -> Result<String, String> {
    let bad = || "`name` must be an npm package name, such as \"ppm-ext-hello\" or \"@scope/ppm-ext-hello\".".to_owned();
    let name = opt_text(args, "name", 214).map_err(|_| bad())?.ok_or_else(bad)?;
    let part = |v: &str| v.as_bytes().first().is_some_and(u8::is_ascii_alphanumeric) && v.bytes().all(|c| c.is_ascii_alphanumeric() || b"-._~".contains(&c));
    let ok = match name.split_once('/') {
        Some((scope, pkg)) => scope.strip_prefix('@').is_some_and(part) && part(pkg),
        None => part(name),
    };
    if ok { Ok(name.to_owned()) } else { Err(bad()) }
}

async fn install(s: &Server, caller_project: &str, caller: &str, args: &Value) -> Result<Value, Failure> {
    let name = match package_name(args) {
        Ok(n) => n,
        Err(e) => return Ok(refuse(&e)),
    };
    let card = summary(
        format!("Install the extension package {name} from npm"),
        &[("Package", name.clone())],
        Some("An extension runs its own code on this machine with PPM's rights. Install only one you trust."),
    );
    let cli = format!("ppm ext install {name}");
    if let Err(refusal) = ask_first(s, caller_project, caller, EXT_INSTALL, None, card, &cli).await? {
        return Ok(refusal);
    }
    let res = route(s, "POST", "/api/extensions/install", Some(json!({"name": name}))).await;
    Ok(match res.data.clone().filter(|_| res.ok) {
        Some(m) => answer(&json!({"installed": {"id": m["id"], "displayName": m["displayName"], "version": m["version"]}, "package": name})),
        None => route_refusal(&format!("{name} was not installed"), &res),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_command_is_found_in_the_manifest_that_declares_it() {
        let rows = vec![
            json!({"id": "a", "manifest": {"contributes": {"commands": [{"command": "a.one", "title": "One"}]}}}),
            json!({"id": "b", "manifest": {"contributes": {"commands": [{"command": "b.two"}]}}}),
            json!({"id": "c", "manifest": {}}),
        ];
        assert_eq!(owner_of(&rows, "b.two").unwrap()["id"], "b");
        assert!(owner_of(&rows, "c.none").is_none());
        let shown = listed(&json!({"id": "a", "version": "1.0.0", "enabled": true, "manifest": rows[0]["manifest"]}));
        assert_eq!(shown["commands"], json!([{"command": "a.one", "title": "One"}]));
        assert!(shown.get("manifest").is_none(), "the whole manifest is never handed out");
    }

    #[test]
    fn odd_arguments_are_refused_before_anything_runs() {
        assert_eq!(command_args(&json!({})).unwrap(), Vec::<Value>::new());
        assert!(command_args(&json!({"args": "x"})).is_err());
        assert!(command_args(&json!({"args": vec![1; MAX_ARGS + 1]})).is_err());
        assert_eq!(timeout_ms(&json!({})).unwrap(), DEFAULT_TIMEOUT_MS);
        assert!(timeout_ms(&json!({"timeout_ms": 10})).is_err());
        assert!(timeout_ms(&json!({"timeout_ms": "60000"})).is_err());
        assert_eq!(package_name(&json!({"name": "@scope/ppm-ext-hello"})).unwrap(), "@scope/ppm-ext-hello");
        for bad in [json!({}), json!({"name": 7}), json!({"name": "../evil"}), json!({"name": "a b"}), json!({"name": "@/x"})] {
            assert!(package_name(&bad).is_err(), "{bad}");
        }
    }
}
