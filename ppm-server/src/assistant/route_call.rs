//! The caller every Assistant tool family (project, schedule, git) reaches PPM's own routes through, in-process, with no
//! auth layer: the family's rules are the only boundary, so they are literal and the path is held to them exactly.
//!
//! A rule is a method, a path template (literal segments and `:name` placeholders, each one whole segment, never a pattern)
//! and the query keys that route may be sent. A call is refused, before any router sees it, for a path a router could read
//! differently from the template: dot segments, an encoded `/`, double encoding, a second `?`, a repeated or unknown query
//! key, an empty segment, a path over 4096 characters, a body on a GET, a body that is not a small JSON object. A project
//! route names its project with `:project`, which must be a registered project's exact name (the route's own resolver would
//! also take a path inside a project). Reference: `assistant-mcp/assistant-route-call.ts` + `assistant-route-rules.ts`.
use super::settings_route::{self, CallRoute, RouteResult, MAX_BODY_BYTES};
use crate::{api, Server};
use serde_json::{json, Value};
use std::sync::Arc;

const MAX_PATH_CHARS: usize = 4096;
const METHODS: [&str; 5] = ["GET", "POST", "PUT", "PATCH", "DELETE"];

#[derive(Clone, Copy, Debug)]
pub(crate) struct Rule {
    pub method: &'static str,
    pub path: &'static str,
    /// Query keys this route may be given; any other key, or a key given twice, refuses the call.
    pub query: &'static [&'static str],
}
pub(crate) const fn allow(method: &'static str, path: &'static str) -> Rule {
    Rule { method, path, query: &[] }
}
pub(crate) const fn allow_query(method: &'static str, path: &'static str, query: &'static [&'static str]) -> Rule {
    Rule { method, path, query }
}

fn literal_segment(s: &str) -> bool {
    let mut chars = s.chars();
    chars.next().is_some_and(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-') && chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
}
fn param_segment(s: &str) -> bool {
    s.strip_prefix(':').is_some_and(|n| n.chars().next().is_some_and(|c| c.is_ascii_alphabetic()) && n.chars().all(|c| c.is_ascii_alphanumeric()))
}
fn query_key(s: &str) -> bool {
    s.chars().next().is_some_and(|c| c.is_ascii_alphabetic()) && s.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
}

/// What may follow one chat session's id: its pin, tag and read marks, and the review of its file changes.
const CHAT_SESSION_MARKS: [&str; 6] = ["pin", "tag", "read", "unread", "file-changes", "account"];
const FILE_CHANGES_ROUTES: [&str; 5] = ["answer", "undo", "revert-turn", "diff", "turns"];
const CHAT_SESSION_LITERALS: [&str; 3] = ["running", "unread", "bulk-tag"];

/// `/api/project/<name>/git/...`, one chat session with its marks and change review, and the tag list: the only project
/// routes a family reaches. Never a file read or write, a transcript or an upload.
pub(crate) fn is_project_family_path(path: &str) -> bool {
    let seg: Vec<&str> = path.split('/').collect();
    if seg.len() < 4 || seg[1] != "api" || seg[2] != "project" || seg[3].is_empty() {
        return false;
    }
    match seg.get(4).copied() {
        Some("git") => seg.len() > 5,
        Some("tags") => seg.len() == 5,
        Some("chat") if seg.get(5) == Some(&"sessions") => {
            let Some(id) = seg.get(6).filter(|id| !id.is_empty() && !CHAT_SESSION_LITERALS.contains(id)) else { return false };
            let _ = id;
            match seg.len() {
                7 => true,
                8 => CHAT_SESSION_MARKS.contains(&seg[7]),
                9 => seg[7] == "file-changes" && FILE_CHANGES_ROUTES.contains(&seg[8]),
                _ => false,
            }
        }
        _ => false,
    }
}

/// `/api/projects`, `/api/projects/<name>` and `/api/projects/<name>/color`: never a literal route (`reorder` is matched before
/// `:name`), the clone, the image upload or the settings.
pub(crate) fn is_project_list_path(path: &str) -> bool {
    let seg: Vec<&str> = path.split('/').collect();
    if seg.len() < 3 || seg[1] != "api" || seg[2] != "projects" {
        return false;
    }
    if seg.len() == 3 {
        return true;
    }
    if seg[3].is_empty() || ["reorder", "git", "suggest-dirs", "last-clone-dir"].contains(&seg[3]) {
        return false;
    }
    seg.len() == 4 || (seg.len() == 5 && seg[4] == "color")
}

/// The exact tunnel and Tailscale status routes the tunnel family may reach: never named-tunnel
/// login/setup/disable, never Tailscale enable/disable/login, never frame-ancestors, never
/// share-host/cloud/preview.
pub(crate) fn is_tunnel_family_path(path: &str) -> bool {
    matches!(
        path,
        "/api/tunnels"
            | "/api/tunnels/transports"
            | "/api/tunnels/:pid"
            | "/api/tunnel"
            | "/api/tunnel/enabled"
            | "/api/tunnel/named/status"
            | "/api/tailscale/state"
    )
}

/// The exact saved-connection routes the `db_connection_*` family may reach: never export/import,
/// never query/data/tables/structure, never login/disconnect, never unsaved `/api/db/test`.
pub(crate) fn is_db_connection_family_rule(method: &str, path: &str) -> bool {
    matches!(
        (method, path),
        ("GET", "/api/db/connections")
            | ("GET", "/api/db/connections/:id/config")
            | ("POST", "/api/db/connections")
            | ("PUT", "/api/db/connections/:id")
            | ("DELETE", "/api/db/connections/:id")
            | ("POST", "/api/db/connections/:id/test")
    )
}

/// Why `rule` is not one this caller can enforce exactly as written, or None.
pub(crate) fn rule_problem(rule: &Rule) -> Option<String> {
    if !METHODS.contains(&rule.method) {
        return Some(format!("unknown method {}", rule.method));
    }
    if !rule.path.starts_with("/api/") {
        return Some("the path must start with /api/".into());
    }
    let seg: Vec<&str> = rule.path.split('/').skip(1).collect();
    if let Some(bad) = seg.iter().find(|s| !literal_segment(s) && !param_segment(s)) {
        return Some(format!("bad segment \"{bad}\""));
    }
    // Stricter than the reference, which only fences the routers it mounts: here the router also holds the file and
    // filesystem routes, so a family may name nothing but its own prefixes.
    if !["projects", "project", "schedules", "tunnels", "tunnel", "tailscale", "db"].contains(&seg[1]) {
        return Some(format!("no tool family reaches /api/{}", seg[1]));
    }
    if seg[1] == "db" && !is_db_connection_family_rule(rule.method, rule.path) {
        return Some("a database route may only reach the saved connections' list, config, save, delete and test routes".into());
    }
    if ["tunnels", "tunnel", "tailscale"].contains(&seg[1]) && !is_tunnel_family_path(rule.path) {
        return Some("a tunnel route may only reach port-forward and link status/toggle routes".into());
    }
    if seg[1] == "project" && seg.get(2) != Some(&":project") {
        return Some("a project route names its project with :project".into());
    }
    if seg[1] == "project" && !is_project_family_path(rule.path) {
        return Some("a project route may only reach the project's git, chat-session and tag routes".into());
    }
    if seg[1] == "projects" && !is_project_list_path(rule.path) {
        return Some("a project list route may only reach the list, a project and its colour".into());
    }
    let mut keys: Vec<&str> = vec![];
    for key in rule.query {
        if !query_key(key) || keys.contains(key) {
            return Some(format!("bad or repeated query key \"{key}\""));
        }
        keys.push(key);
    }
    None
}

fn refuse(error: impl Into<String>) -> RouteResult {
    RouteResult::refused(error)
}

fn hex(b: u8) -> Option<u8> {
    (b as char).to_digit(16).map(|d| d as u8)
}
/// `decodeURIComponent`: every `%` needs two hex digits and the bytes must be UTF-8.
fn percent_decode(raw: &str, plus_is_space: bool) -> Option<String> {
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'%' => {
                let (hi, lo) = (bytes.get(i + 1).copied().and_then(hex)?, bytes.get(i + 2).copied().and_then(hex)?);
                out.push(hi * 16 + lo);
                i += 3;
            }
            b'+' if plus_is_space => {
                out.push(b' ');
                i += 1;
            }
            b => {
                out.push(b);
                i += 1;
            }
        }
    }
    String::from_utf8(out).ok()
}
fn control(s: &str) -> bool {
    s.chars().any(|c| c.is_control())
}
/// A path segment decoded, or None when it is malformed or names something other than one segment. A `%` that survives one
/// decoding was encoded twice, and a router decoding once more would read a different path (`%252F` → `%2F` → `/`).
fn decode_segment(raw: &str) -> Option<String> {
    let decoded = percent_decode(raw, false)?;
    if decoded.is_empty() || decoded == "." || decoded == ".." || decoded.contains(['/', '\\', '%', '?', '#']) || control(&decoded) {
        return None;
    }
    Some(decoded)
}

pub(crate) struct Checked {
    pub json: Option<String>,
    /// The decoded project name of a `/api/project/<name>/…` route.
    pub project: Option<String>,
}

/// One call against `rules` (already validated): the JSON to send and the project it names, or why it is refused.
pub(crate) fn check_call(rules: &[Rule], method: &str, path: &str, body: Option<&Value>) -> Result<Checked, RouteResult> {
    if !METHODS.contains(&method) {
        return Err(refuse(format!("Method {} is not allowed", method.chars().take(10).collect::<String>())));
    }
    if path.chars().count() > MAX_PATH_CHARS || path.is_empty() || !path.bytes().all(|b| (0x21..=0x7e).contains(&b)) {
        return Err(refuse("The path is malformed"));
    }
    if !path.starts_with('/') || path.starts_with("//") || path.contains(['\\', '#']) {
        return Err(refuse("The path is malformed"));
    }
    let (pathname, raw_query) = match path.split_once('?') {
        Some((p, q)) => (p, Some(q)),
        None => (path, None),
    };
    if raw_query.is_some_and(|q| q.is_empty() || q.contains('?')) {
        return Err(refuse("The query is malformed"));
    }
    // What a URL parser would rewrite is not the path the rule was matched against.
    if pathname.contains(['"', '<', '>', '`', '{', '}']) || raw_query.is_some_and(|q| q.contains(['"', '<', '>', '\''])) {
        return Err(refuse("The path is not in canonical form"));
    }
    let segments: Vec<&str> = pathname.split('/').skip(1).collect();
    let mut decoded = vec![];
    for segment in &segments {
        decoded.push(decode_segment(segment).ok_or_else(|| refuse("The path has an empty, dot or encoded-separator segment"))?);
    }
    // Literal segments compare raw, so `st%61ge` is not `stage` even though a router would decode it.
    let rule = rules.iter().find(|r| {
        r.method == method && {
            let template: Vec<&str> = r.path.split('/').skip(1).collect();
            template.len() == segments.len() && template.iter().zip(&segments).all(|(t, s)| t.starts_with(':') || t == s)
        }
    });
    let Some(rule) = rule else {
        return Err(refuse(format!("{method} {} is not a route this tool may call", pathname.chars().take(200).collect::<String>())));
    };
    if let Some(query) = raw_query {
        let mut seen: Vec<String> = vec![];
        for pair in query.split('&').filter(|p| !p.is_empty()) {
            let (key, value) = pair.split_once('=').unwrap_or((pair, ""));
            let key = percent_decode(key, true).unwrap_or_else(|| key.to_owned());
            let value = percent_decode(value, true).unwrap_or_else(|| value.to_owned());
            let shown: String = key.chars().take(40).collect();
            if !rule.query.contains(&key.as_str()) {
                return Err(refuse(format!("The query key \"{shown}\" is not allowed on this route")));
            }
            if seen.contains(&key) {
                return Err(refuse(format!("The query key \"{shown}\" is given twice")));
            }
            if control(&value) {
                return Err(refuse(format!("The query value of \"{key}\" has control characters")));
            }
            seen.push(key);
        }
    }
    let project = (segments.get(1) == Some(&"project")).then(|| decoded[2].clone());
    if method == "GET" || method == "DELETE" {
        return if body.is_some() { Err(refuse(format!("A {method} call takes no body"))) } else { Ok(Checked { json: None, project }) };
    }
    if body.is_some_and(|b| !b.is_object()) {
        return Err(refuse("The body must be a JSON object"));
    }
    let json = body.cloned().unwrap_or_else(|| json!({})).to_string();
    if json.len() > MAX_BODY_BYTES {
        return Err(refuse("The body is too large"));
    }
    Ok(Checked { json: Some(json), project })
}

/// A caller confined to `rules`. A rule that cannot be enforced exactly as written is dropped, so a mistake in a family's
/// list refuses calls rather than widening them.
pub(crate) fn caller(s: Server, rules: &'static [Rule]) -> CallRoute {
    let valid: Arc<Vec<Rule>> = Arc::new(
        rules
            .iter()
            .filter(|r| match rule_problem(r) {
                Some(problem) => {
                    plog!(Error, "assistant-route-call", "", "route rule {} {} dropped: {problem}", r.method, r.path);
                    false
                }
                None => true,
            })
            .copied()
            .collect(),
    );
    Arc::new(move |method, path, body| {
        let (s, valid) = (s.clone(), valid.clone());
        Box::pin(async move {
            let checked = match check_call(&valid, method, &path, body.as_ref()) {
                Ok(c) => c,
                Err(refused) => {
                    plog!(Warn, "assistant-route-call", "", "refused {method} {}: {}", path.chars().take(200).collect::<String>(), refused.error_text());
                    return refused;
                }
            };
            if let Some(name) = checked.project {
                let problem = api::db(s.clone(), move |db| Ok(super::project_scope::registered_problem(db, &name))).await.unwrap_or_else(|_| Some("PPM could not read its projects".into()));
                if let Some(error) = problem {
                    return RouteResult { status: 404, ok: false, data: None, error: Some(error), code: Some("project_not_found".into()) };
                }
            }
            settings_route::dispatch(&s, method, &path, checked.json).await
        })
    })
}

#[cfg(test)]
mod tests {
    use super::super::settings_route::ROUTE_NOT_ALLOWED;
    use super::*;

    const RULES: &[Rule] = &[
        allow("GET", "/api/projects"),
        allow("PATCH", "/api/projects/:name"),
        allow("PATCH", "/api/projects/:name/color"),
        allow("DELETE", "/api/projects/:name"),
        allow_query("GET", "/api/project/:project/git/status", &["repo"]),
        allow("POST", "/api/project/:project/git/stage"),
    ];

    fn refused(method: &str, path: &str, body: Option<Value>) -> RouteResult {
        match check_call(RULES, method, path, body.as_ref()) {
            Ok(_) => panic!("{method} {path} should be refused"),
            Err(r) => r,
        }
    }

    #[test]
    fn a_listed_call_passes_and_names_its_project() {
        assert!(check_call(RULES, "GET", "/api/projects", None).is_ok());
        let c = check_call(RULES, "POST", "/api/project/My%20App/git/stage", Some(&json!({"files":["a"]}))).unwrap();
        assert_eq!(c.project.as_deref(), Some("My App"));
        assert_eq!(c.json.as_deref(), Some("{\"files\":[\"a\"]}"));
        assert!(check_call(RULES, "GET", "/api/project/app/git/status?repo=sub%2Fa", None).is_ok());
        assert_eq!(check_call(RULES, "PATCH", "/api/projects/app", None).unwrap().json.as_deref(), Some("{}"));
    }

    #[test]
    fn a_path_a_router_would_read_differently_is_refused() {
        for path in [
            "/api/projects/..", "/api/projects/%2e%2e", "/api/projects/%2E", "/api/projects/./x", "/api/projects//x", "/api/projects/", "/api/projects/a%2Fb",
            "/api/projects/a%5Cb", "/api/projects/a%252Fb", "/api/projects/a%25", "/api/projects/a%zz", "/api/projects/a%ff", "/api/projects/a%00b",
            "/api/projects/a%0ab", "//api/projects", "api/projects", "/api/projects/a\\b", "/api/projects#x", "/api/projects/a b", "/api/projects/a\"b",
            "/api/projects/a<b", "/api/projects/a`b", "/api/projects/a{b", "/api/projects?", "/api/projects?x=1?y=2", "/api/proj%65cts", "/api/projects/reorder/x",
            "/api/project/app/git/st%61tus", "/api/project/app/git/status/", "/api/project/%2e%2e/git/status", "/api/project//git/status",
        ] {
            let r = refused("GET", path, None);
            let r = if r.code.as_deref() == Some(ROUTE_NOT_ALLOWED) { r } else { panic!("{path}: {r:?}") };
            assert_eq!(r.status, 403, "{path}");
        }
        let long = format!("/api/projects/{}", "a".repeat(MAX_PATH_CHARS));
        assert_eq!(refused("GET", &long, None).status, 403);
    }

    #[test]
    fn only_the_listed_method_and_template_pass() {
        for (method, path) in [
            ("POST", "/api/projects"), ("PUT", "/api/projects/a"), ("GET", "/api/projects/a"), ("PATCH", "/api/projects/a/image"), ("DELETE", "/api/projects/a/color"),
            ("GET", "/api/project/a/git/stage"), ("GET", "/api/project/a/files/read"), ("GET", "/api/project/a/git/status/x"), ("TRACE", "/api/projects"), ("GET", "/api/fs/read"),
            ("GET", "/api/settings/theme"), ("GET", "/api/db/connections"),
            // The clone and the image upload share the project list's prefix; no rule names them, so no call reaches them.
            ("POST", "/api/projects/clone"), ("POST", "/api/projects/a/image"), ("GET", "/api/projects/a/image"),
        ] {
            assert_eq!(refused(method, path, None).code.as_deref(), Some(ROUTE_NOT_ALLOWED), "{method} {path}");
        }
    }

    #[test]
    fn query_keys_are_the_rules_and_never_repeat() {
        for path in [
            "/api/project/a/git/status?other=1", "/api/project/a/git/status?repo=a&repo=b", "/api/project/a/git/status?repo=a&x=1", "/api/project/a/git/status?re%70o=a&repo=b",
            "/api/project/a/git/status?repo=a%0a", "/api/project/a/git/status?repo=a'b", "/api/projects?x=1",
        ] {
            assert_eq!(refused("GET", path, None).status, 403, "{path}");
        }
    }

    #[test]
    fn a_body_is_a_small_object_and_a_get_has_none() {
        assert_eq!(refused("GET", "/api/projects", Some(json!({}))).status, 403);
        assert_eq!(refused("DELETE", "/api/projects/a", Some(json!({}))).status, 403);
        assert_eq!(refused("PATCH", "/api/projects/a", Some(json!([1]))).status, 403);
        assert_eq!(refused("PATCH", "/api/projects/a", Some(json!("x"))).status, 403);
        assert_eq!(refused("PATCH", "/api/projects/a", Some(json!({"x":"a".repeat(MAX_BODY_BYTES)}))).status, 403);
    }

    #[test]
    fn a_rule_that_reaches_past_its_family_is_dropped() {
        for (m, p) in [
            ("PATCH", "/api/projects/reorder"), ("POST", "/api/projects/:name/image"), ("GET", "/api/projects/suggest-dirs"),
            ("GET", "/api/project/:project/files/read"), ("GET", "/api/project/app/git/status"), ("GET", "/api/project/:project/chat/sessions"), ("GET", "/api/project/:project/chat/sessions/running"),
            ("GET", "/api/project/:project/chat/sessions/:id/messages"), ("GET", "/api/project/:project/git"), ("GET", "/api/fs/:x"), ("GET", "/api/projects/:name/../x"), ("TRACE", "/api/projects"),
            ("GET", "api/projects"),
            // Tunnel boundary: only the 7 port-forward and link status/toggle routes may be ruled in.
            ("POST", "/api/tunnels/frame-ancestors"), ("POST", "/api/tunnel/start"), ("POST", "/api/tunnel/stop"),
            ("POST", "/api/tunnel/named/setup"), ("POST", "/api/tunnel/named/login"), ("POST", "/api/tunnel/named/disable"),
            ("POST", "/api/tailscale/enable"), ("POST", "/api/tailscale/disable"), ("POST", "/api/tailscale/login"),
            ("GET", "/api/share-host"), ("GET", "/api/cloud/status"), ("GET", "/api/preview/sessions"),
            // DB connection boundary: only the 6 saved-connection routes may be ruled in.
            ("POST", "/api/db/connections/export"), ("POST", "/api/db/connections/import"),
            ("POST", "/api/db/connections/:id/query"), ("GET", "/api/db/connections/:id/tables"),
            ("POST", "/api/db/connections/:id/login"), ("POST", "/api/db/connections/:id/disconnect"),
            ("GET", "/api/db/connections/:id"), ("POST", "/api/db/test"), ("POST", "/api/db/ai-approvals/:id"),
        ] {
            assert!(rule_problem(&allow(m, p)).is_some(), "{m} {p}");
        }
        assert!(rule_problem(&allow_query("GET", "/api/projects", &["a", "a"])).is_some());
        assert!(rule_problem(&allow_query("GET", "/api/projects", &["1a"])).is_some());
        for (m, p) in [
            ("GET", "/api/projects"), ("PATCH", "/api/projects/:name/color"), ("GET", "/api/project/:project/git/status"), ("GET", "/api/project/:project/tags"),
            ("POST", "/api/project/:project/chat/sessions/:id/pin"), ("GET", "/api/project/:project/chat/sessions/:id/file-changes/diff"), ("GET", "/api/schedules"), ("PATCH", "/api/schedules/:id"),
            ("GET", "/api/tunnels"), ("GET", "/api/tunnels/transports"), ("POST", "/api/tunnels"), ("DELETE", "/api/tunnels/:pid"),
            ("GET", "/api/tunnel"), ("POST", "/api/tunnel/enabled"), ("GET", "/api/tunnel/named/status"), ("GET", "/api/tailscale/state"),
            ("GET", "/api/db/connections"), ("GET", "/api/db/connections/:id/config"), ("POST", "/api/db/connections"),
            ("PUT", "/api/db/connections/:id"), ("DELETE", "/api/db/connections/:id"), ("POST", "/api/db/connections/:id/test"),
        ] {
            assert_eq!(rule_problem(&allow(m, p)), None, "{m} {p}");
        }
    }

    #[test]
    fn a_query_over_the_template_is_not_a_path() {
        // The template of a rule never carries a query; one sent with a call is checked against the rule's keys only.
        assert!(check_call(RULES, "GET", "/api/projects?repo=a", None).is_err());
    }
}
