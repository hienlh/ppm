use crate::Server;
use serde_json::{json, Value};
use std::{
    collections::{HashMap, VecDeque},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

pub struct Context {
    pub(super) server: std::sync::Weak<Server>,
    pub(super) generation:String,
    pub(super) home: Arc<std::path::PathBuf>,
    pub(super) db_id: (u64, u64),
    pub(super) presence: super::worker_api::Presence,
    notify_budget: Budget,
}
impl From<&Server> for Context {
    fn from(server: &Server) -> Self {
        Self {
            server:server.weak.clone(),
            generation:uuid::Uuid::new_v4().to_string(),
            home: server.home.clone(),
            db_id: server.db_id,
            presence: server.presence.clone(),
            notify_budget: server.notify_budget.clone(),
        }
    }
}

#[derive(Default, Clone)]
pub struct Budget(Arc<Mutex<HashMap<String, VecDeque<Instant>>>>);
impl Budget {
    fn take(&self, id: &str, now: Instant) -> bool {
        let mut keys = self.0.lock().unwrap();
        if keys.len() >= 256 && !keys.contains_key(id) {
            if let Some(old) = keys
                .iter()
                .min_by_key(|(_, hits)| hits.back())
                .map(|(id, _)| id.clone())
            {
                keys.remove(&old);
            }
        }
        let hits = keys.entry(id.to_owned()).or_default();
        while hits
            .front()
            .is_some_and(|t| now.duration_since(*t) >= Duration::from_secs(3600))
        {
            hits.pop_front();
        }
        if hits.len() == 30 {
            return false;
        }
        hits.push_back(now);
        true
    }
}
fn validate_open(open: &Value, manifest: &Value) -> Result<(), String> {
    if !open.is_object() {
        return Err("open must be { command, args? } or { view }".into());
    }
    let command = open.get("command").is_some();
    if command == open.get("view").is_some() {
        return Err("open must name exactly one of command or view".into());
    }
    let field = if command { "command" } else { "view" };
    let id = open[field].as_str().unwrap_or("");
    if id.is_empty()
        || id.len() > 200
        || !id
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"._-".contains(&c))
    {
        return Err(format!(
            "open.{field} must be 1 to 200 letters, digits, \".\", \"-\" or \"_\""
        ));
    }
    let c = &manifest["contributes"];
    if !c["commands"]
        .as_array()
        .into_iter()
        .flatten()
        .any(|v| v["command"] == id)
    {
        return Err(format!(
            "open.{field} \"{id}\" is not declared in this extension's contributes.commands"
        ));
    }
    if !c["deepLinkCommands"]
        .as_array()
        .into_iter()
        .flatten()
        .any(|v| v == id)
    {
        return Err(format!(
            "open.{field} \"{id}\" is not in this extension's contributes.deepLinkCommands"
        ));
    }
    if let Some(args) = open.get("args") {
        if !command {
            return Err("open.args only goes with open.command".into());
        }
        if args.is_null() {
            return Ok(());
        }
        let list = args.as_array().ok_or("open.args must be an array")?;
        if list.len() > 8 {
            return Err("open.at most 8 args".into());
        }
        if list.iter().any(|v| v.is_object() || v.is_array()) {
            return Err(
                "open.args may only hold strings, finite numbers, booleans and null".into(),
            );
        }
        if args.to_string().len() > 1024 {
            return Err("open.args must be at most 1024 bytes as JSON".into());
        }
    }
    Ok(())
}
fn validate(s: &Context, p: &Value, manifest: &Value) -> Result<(), String> {
    if !manifest["id"].is_string() || p["extensionId"] != manifest["id"] {
        return Err("extensionId must name an installed, enabled extension".into());
    }
    if !p["title"]
        .as_str()
        .is_some_and(|v| (1..=120).contains(&v.encode_utf16().count()))
    {
        return Err("title must be 1 to 120 characters".into());
    }
    if !p["body"]
        .as_str()
        .is_some_and(|v| v.encode_utf16().count() <= 1000)
    {
        return Err("body must be a string of at most 1000 characters".into());
    }
    if ["open", "sessionId", "path"]
        .iter()
        .filter(|k| p.get(**k).is_some())
        .count()
        > 1
    {
        return Err("Give at most one of open, sessionId or path".into());
    }
    for (key, sql) in [
        (
            "projectName",
            "SELECT EXISTS(SELECT 1 FROM projects WHERE name=?1)",
        ),
        (
            "sessionId",
            "SELECT EXISTS(SELECT 1 FROM chat_sessions WHERE id=?1)",
        ),
    ] {
        if let Some(value) = p.get(key) {
            let name = value
                .as_str()
                .filter(|v| !v.is_empty())
                .ok_or_else(|| format!("{key} must be a non-empty string"))?;
            let db =
                crate::storage::open_known(&s.home, Some(s.db_id)).map_err(|e| e.to_string())?;
            if !db
                .query_row(sql, [name], |r| r.get::<_, bool>(0))
                .map_err(|e| e.to_string())?
            {
                return Err(if key == "projectName" {
                    format!("Project \"{name}\" is not registered")
                } else {
                    "sessionId does not name a session that exists".into()
                });
            }
        }
    }
    if let Some(path) = p.get("path") {
        if !path
            .as_str()
            .is_some_and(|v| v.starts_with('/') && !v.starts_with("//") && !v.starts_with("/\\"))
        {
            return Err("path must be an in-app path, such as \"/project/name\"".into());
        }
    }
    if let Some(open) = p.get("open") {
        validate_open(open, manifest)?;
    }
    Ok(())
}
/// Checks one `notify:send` call and, when it is good, charges the extension's budget and builds what the
/// dispatcher sends. A refused call sends nothing and costs nothing. The error is the wire answer.
pub fn prepare(s: &Context, p: &Value, manifest: &Value) -> Result<crate::notifications::Payload, Value> {
    let refused = |code: &str, message: &str| json!({"ok":false,"error":{"code":code,"message":message}});
    validate(s, p, manifest).map_err(|m| refused("BAD_REQUEST", &m))?;
    let id = p["extensionId"].as_str().unwrap();
    if !s.notify_budget.take(id, Instant::now()) {
        return Err(refused("RATE_LIMITED", "At most 30 notifications an hour per extension"));
    }
    let project = p["projectName"].as_str().unwrap_or("");
    let mut provider = p["providerId"].as_str().filter(|v| !v.is_empty()).map(str::to_owned);
    if let Some(session) = p["sessionId"].as_str() {
        if provider.is_none() {
            let db = crate::storage::open_known(&s.home, Some(s.db_id)).map_err(|e| refused("BAD_REQUEST", &e.to_string()))?;
            let codex = db
                .query_row("SELECT EXISTS(SELECT 1 FROM codex_sessions WHERE id=?1)", [session], |r| r.get::<_, bool>(0))
                .unwrap_or(false);
            provider = Some(if codex { "codex" } else { "claude" }.into());
        }
    }
    let explicit = match p.get("open") {
        Some(open) => Some(crate::notifications::extension_deep_link(Some(project), open)),
        None => p["path"].as_str().map(str::to_owned),
    };
    let name = manifest["displayName"].as_str().filter(|v| !v.is_empty()).unwrap_or(id);
    Ok(crate::notifications::Payload {
        title: format!("{name}: {}", p["title"].as_str().unwrap()),
        body: p["body"].as_str().unwrap().to_owned(),
        project: project.to_owned(),
        provider_id: provider.clone(),
        path: Some(crate::notifications::notification_path(
            project,
            p["sessionId"].as_str().unwrap_or(""),
            provider.as_deref(),
            explicit.as_deref(),
        )),
        ..Default::default()
    })
}

/// How long `notify:send` waits for the dispatcher's own answer. Its delay (60 s by default) is far past the
/// extension RPC's 10 s timeout, so a slow outcome answers "queued" while the real send goes on in the background.
const ANSWER_MS: u64 = 2_000;

pub async fn dispatch(server: &Server, extension_id: &str, payload: crate::notifications::Payload) -> Value {
    let (tx, rx) = tokio::sync::oneshot::channel();
    let s = server.clone();
    let opts = crate::notifications::Options {
        coalesce_key: Some(format!("ext:{extension_id}:{}", uuid::Uuid::new_v4())),
        ..Default::default()
    };
    tokio::spawn(async move {
        let _ = tx.send(crate::notifications::broadcast(&s, "extension", payload, opts).await);
    });
    let outcome = match tokio::time::timeout(Duration::from_millis(ANSWER_MS), rx).await {
        Ok(Ok(outcome)) => outcome.as_str(),
        _ => "queued",
    };
    json!({"ok":true,"result":outcome})
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn invalid_calls_do_not_charge_the_extension() {
        let ctx = Context {
            server:Default::default(),
            generation:"fixture".into(),
            home: Arc::new("/unused".into()),
            db_id: (0, 0),
            presence: Default::default(),
            notify_budget: Budget::default(),
        };
        let m = json!({"id":"sample","contributes":{"commands":[{"command":"show"}],"deepLinkCommands":["show"]}});
        let mut p = json!({"extensionId":"sample","title":"hi","body":"","open":{"command":"show","args":[true]}});
        p["path"] = json!("/double");
        assert_eq!(prepare(&ctx, &p, &m).unwrap_err()["error"]["code"], "BAD_REQUEST");
        p.as_object_mut().unwrap().remove("path");
        for _ in 0..30 {
            let payload = prepare(&ctx, &p, &m).unwrap();
            assert_eq!(payload.title, "sample: hi");
            assert_eq!(payload.path.as_deref(), Some("/?extCommand=show&extArgs=W3RydWVd"));
        }
        assert_eq!(prepare(&ctx, &p, &m).unwrap_err()["error"]["code"], "RATE_LIMITED");
    }
    #[test]
    fn a_full_budget_expires_one_hour_after_the_first_send() {
        let budget = Budget::default();
        let now = Instant::now();
        for _ in 0..30 {
            assert!(budget.take("a", now));
        }
        assert!(!budget.take("a", now + Duration::from_secs(3599)));
        assert!(budget.take("b", now));
        assert!(budget.take("a", now + Duration::from_secs(3600)));
    }
}
