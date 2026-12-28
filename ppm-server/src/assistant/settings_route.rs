//! How the settings tools write: the Settings panes' own routes, called in-process (no socket, no auth — the
//! caller has already been through its card or is the user's own press). The allowlist below is the boundary:
//! the password, the access token, the vault, account sign-ins and exports, MCP servers, keybindings and UI
//! preferences are out of reach of these routers even though the routers hold them, and `config-key` takes only the
//! catalog's two keys.
use crate::Server;
use axum::{
    body::Body,
    http::Request,
    Router,
};
use serde_json::{json, Value};
use std::{future::Future, pin::Pin, sync::Arc};
use tower::ServiceExt;

pub const ROUTE_NOT_ALLOWED: &str = "route_not_allowed";
pub(crate) const MAX_BODY_BYTES: usize = 1024 * 1024;

/// The literal writes the Settings panes and installers make: method and exact path.
pub const SETTINGS_ROUTES: &[(&str, &str)] = &[
    ("PUT", "/api/settings/device-name"),
    ("PUT", "/api/settings/config-key"),
    ("PUT", "/api/settings/theme"),
    ("PUT", "/api/settings/ai"),
    ("PUT", "/api/settings/next-message-suggestions"),
    ("PUT", "/api/settings/session-trace"),
    ("PUT", "/api/settings/query-audit"),
    ("PATCH", "/api/settings/files"),
    ("PUT", "/api/settings/clawbot"),
    ("PUT", "/api/settings/design"),
    ("PUT", crate::proxy::oauth_passthrough::TOOL_PASSTHROUGH_ROUTE),
    ("PUT", "/api/notifications/settings"),
    ("PUT", "/api/speech/voice-settings"),
    ("PUT", "/api/speech/voice-reply-settings"),
    ("PUT", "/api/assistant/settings"),
    ("PUT", "/api/assistant/main-session"),
    ("PUT", "/api/memory/settings"),
    // Only the one switch "Chats may use PPM's browser without asking"; `/api/web-browser/settings` replaces the whole object and stays out.
    ("PUT", crate::assistant::settings_misc::WEB_BROWSER_NO_ASK_ROUTE),
    ("PUT", "/api/settings/ui-prefs"),
    ("PUT", "/api/accounts/settings"),
    ("PUT", "/api/codex-accounts/strategy"),
    ("PUT", "/api/codex-fallback"),
    ("PUT", "/api/antigravity-accounts/strategy"),
    ("PUT", "/api/settings/learn"),
    ("PUT", crate::assistant::settings_learn_and_update_channel::CHANNEL_ROUTE),
    ("POST", "/api/speech/install"),
    ("POST", "/api/speech/uninstall"),
    ("POST", "/api/speech/gpu"),
    ("POST", "/api/speech/tts/install"),
    ("POST", "/api/speech/tts/uninstall"),
    ("POST", "/api/lsp/install"),
    ("POST", "/api/lsp/uninstall"),
    ("POST", "/api/remote-desktop/relay/install"),
    ("POST", "/api/remote-desktop/relay/uninstall"),
];

/// A database driver's id as the catalog spells them (`mysql`, `ssh`): `/^[a-z][a-z0-9-]{0,31}$/`.
fn is_driver_id(id: &str) -> bool {
    let bytes = id.as_bytes();
    (1..=32).contains(&bytes.len())
        && bytes[0].is_ascii_lowercase()
        && bytes.iter().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || *b == b'-')
}

fn route_allowed(method: &str, path: &str) -> bool {
    if SETTINGS_ROUTES.iter().any(|(m, p)| *m == method && *p == path) {
        return true;
    }
    if crate::assistant::settings_accounts::route_allowed(method, path) {
        return true;
    }
    if method == "PATCH" && crate::assistant::settings_assistant_more::manager_path(path) {
        return true;
    }
    if crate::assistant::settings_misc::route_allowed(method, path) {
        return true;
    }
    if crate::assistant::settings_overnight::route_allowed(method, path) {
        return true;
    }
    if crate::assistant::settings_actions::route_allowed(method, path) {
        return true;
    }
    // One remembered approval: removed, or put back as it was. Never made: rules come only from a press on a card.
    if let Some(rest) = path.strip_prefix("/api/approval-rules/") {
        let rule_id = crate::basic::approvals::rule_id;
        return match method {
            "DELETE" => rule_id(rest),
            "POST" => rest.strip_suffix("/restore").is_some_and(rule_id),
            _ => false,
        };
    }
    let Some(rest) = path.strip_prefix("/api/db/drivers/") else {
        return false;
    };
    if method == "POST" {
        return rest.strip_suffix("/install").is_some_and(is_driver_id);
    }
    if method == "DELETE" {
        return is_driver_id(rest);
    }
    false
}

/// The only keys `PUT /api/settings/config-key` takes from a tool: the catalog's.
pub const CONFIG_KEY_WRITES: [&str; 2] = ["log_level", "auth.enabled"];

#[derive(Clone, Debug, PartialEq)]
pub struct RouteResult {
    pub status: u16,
    pub ok: bool,
    pub data: Option<Value>,
    pub error: Option<String>,
    pub code: Option<String>,
}

impl RouteResult {
    pub(crate) fn refused(error: impl Into<String>) -> Self {
        Self { status: 403, ok: false, data: None, error: Some(error.into()), code: Some(ROUTE_NOT_ALLOWED.into()) }
    }
    /// What the caller says when a write failed.
    pub fn error_text(&self) -> String {
        self.error.clone().unwrap_or_else(|| format!("PPM answered {}", self.status))
    }
}

/// Calls the route that stores a value: `(method, path, body)`.
pub type CallRoute = Arc<dyn Fn(&'static str, String, Option<Value>) -> Pin<Box<dyn Future<Output = RouteResult> + Send>> + Send + Sync>;

/// The JSON to send, or why the call is refused. Nothing outside the allowlist gets past this.
fn check(method: &str, path: &str, body: Option<&Value>) -> Result<Option<String>, RouteResult> {
    if !route_allowed(method, path) {
        let shown: String = path.chars().take(200).collect();
        return Err(RouteResult::refused(format!("{method} {shown} is not a route this tool may call")));
    }
    if method == "GET" || method == "DELETE" {
        return if body.is_some() { Err(RouteResult::refused(format!("A {method} call takes no body"))) } else { Ok(None) };
    }
    let body = body.cloned().unwrap_or_else(|| json!({}));
    if !body.is_object() {
        return Err(RouteResult::refused("The body must be a JSON object"));
    }
    if path == "/api/settings/config-key" && !body["key"].as_str().is_some_and(|k| CONFIG_KEY_WRITES.contains(&k)) {
        return Err(RouteResult::refused("That key is not one the settings tools change"));
    }
    if let Some(refused) = crate::assistant::settings_misc::body_refusal(path, &body) {
        return Err(RouteResult::refused(refused));
    }
    if let Some(refused) = crate::assistant::settings_overnight::body_refusal(path, &body) {
        return Err(RouteResult::refused(refused));
    }
    let text = body.to_string();
    if text.len() > MAX_BODY_BYTES {
        return Err(RouteResult::refused("The body is too large"));
    }
    Ok(Some(text))
}

/// The routers the allowlist reaches, with no auth layer: the allowlist is the gate.
fn app(s: &Server) -> Router {
    Router::new()
        .merge(crate::basic::routes())
        .merge(crate::notifications::routes())
        .merge(crate::chat::prepare::routes())
        .merge(crate::suggestions::routes())
        .merge(crate::files::routes())
        .merge(crate::assistant::routes())
        .merge(crate::network::routes())
        .merge(crate::schedules::routes())
        .merge(crate::git::routes())
        .merge(crate::database::routes())
        .merge(crate::accounts::routes())
        .merge(crate::antigravity::routes())
        .merge(crate::memory::routes())
        .merge(crate::web_browser::routes())
        .merge(crate::design_crud::routes())
        .merge(crate::learn::routes())
        .merge(crate::overnight::routes())
        // Only the channel switch of the upgrade routes: the rest of them replaces this build.
        .route(crate::assistant::settings_learn_and_update_channel::CHANNEL_ROUTE, axum::routing::put(crate::ops::upgrade::set_channel))
        // Declared in main.rs, not in a module router: the same handler, reached here only for the catalog's keys.
        .route("/api/settings/ui-prefs", axum::routing::put(crate::api::prefs))
        .merge(crate::voice_settings::routes())
        .merge(crate::speech::routes())
        .merge(crate::lsp::install::routes())
        .merge(crate::remote_desktop::routes())
        .route("/api/project/{name}/git/repos", axum::routing::get(crate::api::repos))
        .route("/api/project/{name}/tags", axum::routing::get(crate::api::tags))
        // The project list (the rest of that path is the project routes `basic` serves); a family reaches it only by its own rule.
        .route("/api/projects", axum::routing::get(crate::api::list))
        .with_state(s.clone())
}

async fn answer(res: axum::response::Response) -> RouteResult {
    let status = res.status();
    let bytes = match axum::body::to_bytes(res.into_body(), 4 * MAX_BODY_BYTES).await {
        Ok(b) => b,
        Err(e) => return RouteResult { status: 500, ok: false, data: None, error: Some(format!("PPM could not run that route: {e}")), code: None },
    };
    let parsed: Option<Value> = if bytes.is_empty() { Some(Value::Null) } else { serde_json::from_slice(&bytes).ok() };
    let Some(parsed) = parsed else {
        return RouteResult { status: status.as_u16(), ok: false, data: None, error: Some(format!("The route answered {} with a body that is not JSON", status.as_u16())), code: None };
    };
    let envelope = parsed.as_object();
    let ok = status.is_success() && envelope.and_then(|e| e.get("ok")) != Some(&json!(false));
    RouteResult {
        status: status.as_u16(),
        ok,
        data: envelope.and_then(|e| e.get("data")).cloned(),
        error: match envelope.and_then(|e| e.get("error")).and_then(Value::as_str) {
            Some(e) => Some(e.to_owned()),
            None if !ok => Some(format!("The route answered {}", status.as_u16())),
            None => None,
        },
        code: envelope.and_then(|e| e.get("code")).and_then(Value::as_str).map(str::to_owned),
    }
}

/// Runs one already-checked call against the real routers of this server, in-process.
pub(crate) async fn dispatch(s: &Server, method: &'static str, path: &str, json: Option<String>) -> RouteResult {
    dispatch_on(app(s), method, path, json).await
}

/// Runs one call against `router`, in-process, and reads its JSON answer the way [`dispatch`] does. For a caller whose
/// own checks already decided the call, on a router outside the families' allowlist (the extension routes).
pub(crate) async fn dispatch_on(router: Router, method: &'static str, path: &str, json: Option<String>) -> RouteResult {
    let mut request = Request::builder().method(method).uri(path);
    let body = match json {
        Some(text) => {
            request = request.header("content-type", "application/json");
            Body::from(text)
        }
        None => Body::empty(),
    };
    let Ok(request) = request.body(body) else {
        return RouteResult::refused("The path is malformed");
    };
    match router.oneshot(request).await {
        Ok(res) => answer(res).await,
        Err(never) => match never {},
    }
}

/// The caller for production: the real routers of this server, in-process.
pub fn in_process(s: Server) -> CallRoute {
    Arc::new(move |method, path, body| {
        let s = s.clone();
        Box::pin(async move {
            let json = match check(method, &path, body.as_ref()) {
                Ok(json) => json,
                Err(refused) => return refused,
            };
            dispatch(&s, method, &path, json).await
        })
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_panes_writes_pass() {
        assert!(check("PUT", "/api/settings/theme", Some(&json!({"style":"slate"}))).is_ok());
        assert!(check("PUT", "/api/settings/proxy/oauth-tool-passthrough", Some(&json!({"enabled":true}))).is_ok(), "the proxy's one switch");
        assert!(check("PATCH", "/api/settings/files", Some(&json!({}))).is_ok());
        assert!(check("POST", "/api/speech/install", Some(&json!({"model":"base"}))).is_ok());
        assert!(check("POST", "/api/speech/uninstall", Some(&json!({}))).is_ok());
        assert!(check("POST", "/api/lsp/install", Some(&json!({"serverId":"typescript"}))).is_ok());
        assert!(check("POST", "/api/lsp/uninstall", Some(&json!({"serverId":"typescript"}))).is_ok());
        assert!(check("POST", "/api/db/drivers/mysql/install", Some(&json!({}))).is_ok());
        assert_eq!(check("DELETE", "/api/db/drivers/mysql", None).unwrap(), None);
        assert!(check("POST", "/api/remote-desktop/relay/install", Some(&json!({}))).is_ok());
        assert!(check("POST", "/api/remote-desktop/relay/uninstall", Some(&json!({}))).is_ok());
        assert!(check("DELETE", "/api/db/drivers/mysql", Some(&json!({}))).is_err());
        assert!(check("PATCH", "/api/accounts/8d2f0a3e-0000-4000-8000-000000000001", Some(&json!({"status":"active"}))).is_ok());
        assert!(check("PATCH", "/api/accounts/export", Some(&json!({}))).is_err(), "accounts: a reserved path is never an account");
        assert!(check("PATCH", "/api/assistant/managers/web", Some(&json!({"digest":false}))).is_ok());
        assert!(check("PUT", "/api/settings/ui-prefs", Some(&json!({"tabWrap":true}))).is_ok());
        assert!(check("PUT", "/api/settings/ui-prefs", Some(&json!({"tabWrap":true,"recentOpen":[]}))).is_err(), "only the catalog's keys");
        assert!(check("PUT", "/api/memory/settings", Some(&json!({"enabled":true}))).is_ok());
        assert!(check("PUT", "/api/web-browser/ai-without-asking", Some(&json!({"enabled":true}))).is_ok(), "the one browser switch");
        for (method, path) in [("PUT", "/api/web-browser/settings"), ("POST", "/api/web-browser/start"), ("POST", "/api/web-browser/clear-data"), ("GET", "/api/web-browser/ai-without-asking")] {
            let refused = check(method, path, Some(&json!({}))).unwrap_err();
            assert_eq!((refused.status, refused.code.as_deref()), (403, Some(ROUTE_NOT_ALLOWED)), "{method} {path}: the rest of the browser is the user's");
        }
        assert!(check("PUT", "/api/settings/learn", Some(&json!({"reflector":false}))).is_ok());
        assert!(check("PUT", "/api/upgrade/channel", Some(&json!({"channel":"stable"}))).is_ok());
        assert!(check("POST", "/api/upgrade/apply", Some(&json!({}))).is_err(), "upgrading is the user's");
        assert!(check("PUT", "/api/overnight/projects/web/settings", Some(&json!({"enabled":false}))).is_ok());
        assert!(check("PUT", "/api/overnight/projects/web/settings", Some(&json!({"enabled":true,"confirm":"web"}))).is_err(), "the typed name is the user's");
        assert!(check("POST", "/api/overnight/nights/n1/stop", Some(&json!({}))).is_err());
        assert!(check("PUT", "/api/settings/ui-prefs", Some(&json!({"railClassic":true,"shellCommandStyle":"terminal"}))).is_ok());
        assert!(check("PATCH", "/api/projects/web/settings", Some(&json!({"files":{"filesExclude":["dist"]}}))).is_ok());
        assert!(check("PATCH", "/api/projects/web/settings", Some(&json!({"files":{"filesExclude":[]},"prodKeywords":["x"]}))).is_err(), "nothing but file filters");
        assert!(check("PATCH", "/api/projects/a/b/settings", Some(&json!({"files":{"useIgnoreFiles":true}}))).is_err());
        assert!(check("PUT", "/api/assistant/managers/web", Some(&json!({}))).is_err(), "assigning a manager is the manager tools' job");
        // ppm/269: the switch that lets a manager chat approve specs is the user's own press, never a tool's.
        for method in ["POST", "PUT", "PATCH"] {
            assert!(check(method, "/api/assistant/managers/web/spec-approvals", Some(&json!({}))).is_err(), "{method}");
        }
        // Nor may any other tool family name it: a family's rules never start with /api/assistant.
        let rule = crate::assistant::route_call::allow("POST", "/api/assistant/managers/:name/spec-approvals");
        assert!(crate::assistant::route_call::rule_problem(&rule).is_some());
        assert!(check("PATCH", "/api/assistant/managers/web/rules", Some(&json!({}))).is_err());
        let rule = "/api/approval-rules/0f8fad5b-d9cb-469f-a165-70867728950e";
        assert_eq!(check("DELETE", rule, None).unwrap(), None);
        assert!(check("POST", &format!("{rule}/restore"), Some(&json!({}))).is_ok());
        for (method, path) in [
            ("POST", "/api/approval-rules/0f8fad5b-d9cb-469f-a165-70867728950e"), ("PUT", "/api/approval-rules/enabled"),
            ("DELETE", "/api/approval-rules/../settings"), ("POST", "/api/approval-rules/x/restore"), ("PUT", "/api/approval-rules/hard-limits-in-bypass"),
        ] {
            let refused = check(method, path, Some(&json!({}))).unwrap_err();
            assert_eq!((refused.status, refused.code.as_deref()), (403, Some(ROUTE_NOT_ALLOWED)), "{method} {path}");
        }
        for (method, path) in [
            ("PUT", "/api/settings/auth/password"), ("PUT", "/api/settings/proxy"), ("GET", "/api/settings/theme"), ("POST", "/api/settings/theme"),
            ("PUT", "/api/settings/theme?x=1"), ("PUT", "/api/settings/mcp"), ("PUT", "/api/settings/keybindings"), ("PUT", "/api/settings/ui-prefs"),
            ("PUT", "/api/settings/clawbot/telegram"), ("DELETE", "/api/accounts/x"), ("PUT", "/api/db/connections/1/config"), ("PUT", "/api/settings//theme"),
            ("GET", "/api/db/drivers/mysql"), ("POST", "/api/db/drivers/../x/install"), ("DELETE", "/api/db/drivers/MySQL"), ("DELETE", "/api/db/drivers/mysql?a=1"),
        ] {
            let refused = check(method, path, Some(&json!({}))).unwrap_err();
            assert_eq!((refused.status, refused.code.as_deref()), (403, Some(ROUTE_NOT_ALLOWED)), "{method} {path}");
        }
    }

    #[test]
    fn config_key_takes_only_the_catalogs_two_keys() {
        for key in ["log_level", "auth.enabled"] {
            assert!(check("PUT", "/api/settings/config-key", Some(&json!({"key":key,"value":false}))).is_ok());
        }
        for body in [json!({"key":"port","value":1}), json!({"key":"auth.token","value":"x"}), json!({"key":"ai.ppm_tools","value":true}), json!({"value":1}), json!({"key":5})] {
            assert!(check("PUT", "/api/settings/config-key", Some(&body)).is_err(), "{body}");
        }
    }

    #[test]
    fn a_body_must_be_a_small_object() {
        assert!(check("PUT", "/api/settings/theme", Some(&json!([1]))).is_err());
        assert!(check("PUT", "/api/settings/theme", Some(&json!({"x":"a".repeat(MAX_BODY_BYTES)}))).is_err());
        assert_eq!(check("PUT", "/api/settings/theme", None).unwrap(), Some("{}".into()));
    }

    async fn stored_browser_row(s: &Server) -> Value {
        crate::api::db(s.clone(), |db| crate::bootstrap::choices::read(db, "web_browser")).await.map_err(|e| e.1).unwrap()
    }

    /// ppm/541: the Assistant's browser route flips one field and leaves the others as stored, refuses a body that is
    /// not a boolean, and refuses a request that came through a public link (as `aiControl` does).
    #[tokio::test]
    async fn the_browser_switch_route_changes_only_its_field() {
        let dir = tempfile::tempdir().unwrap();
        let s = crate::test_server(dir.path());
        let before = json!({"enabled": true, "maxTabs": 3, "allowLan": false, "aiControl": true});
        let text = before.to_string();
        crate::api::db(s.clone(), move |db| {
            db.execute("INSERT INTO settings(key,value) VALUES('web_browser',?) ON CONFLICT(key) DO UPDATE SET value=excluded.value", [text])?;
            Ok(())
        })
        .await
        .map_err(|e| e.1)
        .unwrap();
        let put = |enabled: Value| dispatch(&s, "PUT", "/api/web-browser/ai-without-asking", Some(json!({"enabled": enabled}).to_string()));

        let on = put(json!(true)).await;
        assert!(on.ok, "{on:?}");
        let row = stored_browser_row(&s).await;
        assert_eq!((row["aiWithoutAsking"].clone(), row["maxTabs"].clone(), row["allowLan"].clone(), row["enabled"].clone()), (json!(true), json!(3), json!(false), json!(true)));
        assert_eq!(on.data.unwrap()["aiWithoutAsking"], true);

        let bad = put(json!("yes")).await;
        assert_eq!(bad.status, 400);
        assert_eq!(stored_browser_row(&s).await["aiWithoutAsking"], true, "a refused body changes nothing");

        // From a public link the one that lets chats in without asking is not changed, as aiControl is not.
        let request = Request::builder()
            .method("PUT")
            .uri("/api/web-browser/ai-without-asking")
            .header("content-type", "application/json")
            .header("x-forwarded-for", "203.0.113.9")
            .body(Body::from(json!({"enabled": false}).to_string()))
            .unwrap();
        let refused = answer(app(&s).oneshot(request).await.unwrap()).await;
        assert_eq!((refused.status, refused.code.as_deref()), (403, Some("public-access")));
        assert_eq!(stored_browser_row(&s).await["aiWithoutAsking"], true);

        // The Settings pane's whole-object save leaves the switch as stored, so a page with an old copy cannot turn it back on.
        let saved = dispatch(&s, "PUT", "/api/web-browser/settings", Some(json!({"enabled": true, "maxTabs": 5, "aiWithoutAsking": false}).to_string())).await;
        assert!(saved.ok, "{saved:?}");
        let row = stored_browser_row(&s).await;
        assert_eq!((row["maxTabs"].clone(), row["aiWithoutAsking"].clone()), (json!(5), json!(true)));
        assert_eq!(dispatch(&s, "PUT", "/api/web-browser/ai-without-asking", Some(json!({"enabled": true}).to_string())).await.data.unwrap()["maxTabs"], 5);

        assert!(put(json!(false)).await.ok);
        let row = stored_browser_row(&s).await;
        assert_eq!((row["aiWithoutAsking"].clone(), row["maxTabs"].clone()), (json!(false), json!(5)));
        let saved = dispatch(&s, "PUT", "/api/web-browser/settings", Some(json!({"enabled": true, "aiWithoutAsking": true}).to_string())).await;
        assert!(saved.ok);
        assert_eq!(stored_browser_row(&s).await["aiWithoutAsking"], false, "the whole-object save cannot switch it on");
    }
}
