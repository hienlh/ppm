//! How the settings tools write: the Settings panes' own routes, called in-process (no socket, no auth — the
//! caller has already been through its card or is the user's own press). The allowlist below is the boundary:
//! the password, the access token, the vault, account sign-ins and exports, MCP servers, keybindings and UI
//! preferences are out of reach of these routers even though the routers hold them, and `config-key` takes only the
//! catalog's two keys. A route in the list that this build does not serve answers 501, as the real server does.
use crate::Server;
use axum::{
    body::Body,
    http::{Request, StatusCode},
    Json, Router,
};
use serde_json::{json, Value};
use std::{future::Future, pin::Pin, sync::Arc};
use tower::ServiceExt;

pub const ROUTE_NOT_ALLOWED: &str = "route_not_allowed";
pub(crate) const MAX_BODY_BYTES: usize = 1024 * 1024;

/// The writes the Settings panes make: method and exact path.
pub const SETTINGS_ROUTES: &[(&str, &str)] = &[
    ("PUT", "/api/settings/device-name"),
    ("PUT", "/api/settings/config-key"),
    ("PUT", "/api/settings/theme"),
    ("PUT", "/api/settings/ai"),
    ("PUT", "/api/settings/session-trace"),
    ("PUT", "/api/settings/query-audit"),
    ("PATCH", "/api/settings/files"),
    ("PUT", "/api/settings/clawbot"),
    ("PUT", "/api/settings/design"),
    ("PUT", "/api/notifications/settings"),
    ("PUT", "/api/speech/voice-settings"),
    ("PUT", "/api/assistant/settings"),
    ("PUT", "/api/accounts/settings"),
];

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
    if !SETTINGS_ROUTES.iter().any(|(m, p)| *m == method && *p == path) {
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
    let text = body.to_string();
    if text.len() > MAX_BODY_BYTES {
        return Err(RouteResult::refused("The body is too large"));
    }
    Ok(Some(text))
}

async fn unavailable() -> (StatusCode, Json<Value>) {
    (StatusCode::NOT_IMPLEMENTED, Json(json!({"ok":false,"error":"Feature unavailable in this build"})))
}

/// The routers the allowlist reaches, with no auth layer: the allowlist is the gate.
fn app(s: &Server) -> Router {
    Router::new()
        .merge(crate::basic::routes())
        .merge(crate::notifications::routes())
        .merge(crate::chat::prepare::routes())
        .merge(crate::files::routes())
        .merge(crate::assistant::routes())
        .merge(crate::schedules::routes())
        .merge(crate::git::routes())
        .merge(crate::database::audit_retention::routes())
        .merge(crate::accounts::routes())
        .merge(crate::voice_settings::routes())
        .route("/api/project/{name}/git/repos", axum::routing::get(crate::api::repos))
        // The project list (the rest of that path is the project routes `basic` serves); a family reaches it only by its own rule.
        .route("/api/projects", axum::routing::get(crate::api::list))
        .fallback(unavailable)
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
    match app(s).oneshot(request).await {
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
        assert!(check("PATCH", "/api/settings/files", Some(&json!({}))).is_ok());
        for (method, path) in [
            ("PUT", "/api/settings/auth/password"), ("PUT", "/api/settings/proxy"), ("GET", "/api/settings/theme"), ("POST", "/api/settings/theme"),
            ("PUT", "/api/settings/theme?x=1"), ("PUT", "/api/settings/mcp"), ("PUT", "/api/settings/keybindings"), ("PUT", "/api/settings/ui-prefs"),
            ("PUT", "/api/settings/clawbot/telegram"), ("DELETE", "/api/accounts/x"), ("PUT", "/api/db/connections/1/config"), ("PUT", "/api/settings//theme"),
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
}
