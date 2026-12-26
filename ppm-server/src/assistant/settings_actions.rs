//! `settings_run`: the one-off actions of the Settings window, for the PPM Assistant. Each is the pane's own button,
//! called through its route in-process (`settings_route`), after the card the broker decides on, and recorded in the
//! change log as kind `action` (not undoable: nothing an action did can be put back by running it again).
//!
//! Protection, per action:
//! - Direct (no card in Full mode, one in Ask mode): syncing memory, sending a test notification, checking the GPU,
//!   adding or editing a design app. Nothing is spent or deleted.
//! - Always a card, Full mode included: clearing the query log (deleted for good), spending a Claude limit reset or a
//!   Codex reset credit (a scarce grant), removing a design app (it can delete the app's files).
use super::approval_broker::{self as broker, Ask, Verdict};
use super::settings_log::{self, NewChange};
use super::settings_route;
use super::settings_tools as tools;
use super::settings_write::{not_approved, Answer, Refusal};
use crate::{api, Server};
use serde_json::{json, Value};

pub(crate) const RUN_TOOL: &str = "settings_run";
pub(crate) const ACTIONS: [&str; 10] = [
    "memory_sync", "notification_test", "gpu_check", "query_log_clear", "claude_limit_reset", "codex_reset_credit", "design_app_add", "design_app_edit",
    "design_app_remove", "claude_usage_refresh",
];
const ASSISTANT_PROJECT: &str = "__assistant__";
const SPENDS: &str = "It spends one of the account's free resets, which do not come back";
/// The Settings pane's own "read every account's usage now" call (`getAllAccountUsages({ refresh: true })`).
const ALL_USAGE_REFRESH: &str = "/api/accounts/usage?refresh=1";

/// One action, worked out from the arguments before anything is asked: the route it calls and how it asks.
#[derive(Debug, PartialEq)]
pub(crate) struct Planned {
    pub method: &'static str,
    pub path: String,
    pub body: Option<Value>,
    pub label: String,
    /// Why it asks even in Full mode, or None for a direct action.
    pub always_ask: Option<&'static str>,
}

fn text<'a>(args: &'a Value, key: &str) -> Option<&'a str> {
    args[key].as_str().map(str::trim).filter(|s| !s.is_empty())
}
/// A project name as a path segment: no separators, no dot-dot, nothing a URL would read as more than one segment.
fn segment(s: &str) -> bool {
    !s.is_empty() && s.len() <= 200 && !s.contains(['/', '\\', '?', '#', '%']) && s != "." && s != ".."
}
fn id(s: &str) -> bool {
    (1..=64).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}
fn need<'a>(args: &'a Value, key: &str, ok: fn(&str) -> bool) -> Result<&'a str, String> {
    text(args, key).filter(|v| ok(v)).ok_or_else(|| format!("`{key}` is missing or not valid."))
}

/// The route and protection of `args`, or why it is refused. Pure: nothing is read or written.
pub(crate) fn plan(args: &Value) -> Result<Planned, String> {
    let action = text(args, "action").ok_or_else(|| format!("`action` must be one of: {}.", ACTIONS.join(", ")))?;
    let p = |method, path: String, body: Option<Value>, label: String, always_ask| Planned { method, path, body, label, always_ask };
    Ok(match action {
        "memory_sync" => p("POST", "/api/memory/sync".into(), Some(json!({})), "Memory → Sync now".into(), None),
        "gpu_check" => p("POST", "/api/speech/gpu/check".into(), Some(json!({})), "Voice Input → Check the GPU".into(), None),
        "notification_test" => match text(args, "channel") {
            Some("telegram") => p("POST", "/api/settings/telegram/test".into(), Some(json!({})), "Notifications → Test Telegram".into(), None),
            Some("ntfy") => p("POST", "/api/notifications/ntfy/test".into(), Some(json!({})), "Notifications → Test ntfy".into(), None),
            Some("push") => {
                let body = match text(args, "deviceId") {
                    Some(d) if id(d) => json!({"id": d}),
                    Some(_) => return Err("`deviceId` is not valid.".into()),
                    None => json!({}),
                };
                p("POST", "/api/notifications/push/test".into(), Some(body), "Notifications → Test push".into(), None)
            }
            _ => return Err("`channel` must be telegram, ntfy or push.".into()),
        },
        "query_log_clear" => p("DELETE", "/api/settings/query-audit/logs".into(), None, "Storage → Clear all query logs".into(), Some("It deletes the query log for good")),
        // One account, or with no `accountId` every Claude account: Settings → Accounts' "Read all usage now".
        // Only a missing (or null) `accountId` means every account; one given but empty or not a string is refused.
        "claude_usage_refresh" if !args["accountId"].is_null() && text(args, "accountId").is_none() => {
            return Err("`accountId` is missing or not valid.".into());
        }
        "claude_usage_refresh" => match text(args, "accountId") {
            None => p("GET", ALL_USAGE_REFRESH.into(), None, "Accounts > Claude > Read every account's usage now (scope-limited tokens use a one-token Haiku probe)".into(), None),
            Some(account) if id(account) => {
                p("POST", format!("/api/accounts/{account}/usage/refresh"), Some(json!({})), "Accounts > Claude > Refresh usage (scope-limited tokens use a one-token Haiku probe)".into(), None)
            }
            Some(_) => return Err("`accountId` is missing or not valid.".into()),
        },
        "claude_limit_reset" => {
            let account = need(args, "accountId", id)?;
            let grant = need(args, "grantId", id)?;
            p("POST", format!("/api/accounts/{account}/limit-reset"), Some(json!({"grantId": grant})), "Accounts → Claude → Use a free limit reset".into(), Some(SPENDS))
        }
        "codex_reset_credit" => {
            let account = need(args, "accountId", id)?;
            p("POST", format!("/api/codex-accounts/{account}/reset-credit"), Some(json!({})), "Accounts → Codex → Use a reset credit".into(), Some(SPENDS))
        }
        "design_app_add" => {
            let project = need(args, "project", segment)?;
            let label = text(args, "label").ok_or("`label` is required.")?;
            let platform = text(args, "platform").ok_or("`platform` is required.")?;
            let mut body = json!({"label": label, "platform": platform});
            if let Some(root) = text(args, "root") {
                body["root"] = json!(root);
            }
            p("POST", format!("/api/project/{project}/designs/systems"), Some(body), format!("Design → {project} → Add an app"), None)
        }
        "design_app_edit" => {
            let project = need(args, "project", segment)?;
            let app = need(args, "appId", id)?;
            let mut body = json!({});
            for key in ["label", "platform", "root"] {
                if let Some(v) = text(args, key) {
                    body[key] = json!(v);
                }
            }
            if body.as_object().is_some_and(|o| o.is_empty()) {
                return Err("Name at least one of `label`, `platform`, `root`.".into());
            }
            p("PATCH", format!("/api/project/{project}/designs/systems/{app}"), Some(body), format!("Design → {project} → Edit app {app}"), None)
        }
        "design_app_remove" => {
            let project = need(args, "project", segment)?;
            let app = need(args, "appId", id)?;
            let files = args["deleteFiles"] == true;
            let path = format!("/api/project/{project}/designs/systems/{app}?confirm={app}{}", if files { "&deleteFiles=1" } else { "" });
            let why = if files { "It removes a design app and deletes its files" } else { "It removes a design app" };
            p("DELETE", path, None, format!("Design → {project} → Remove app {app}"), Some(why))
        }
        other => return Err(format!("Unknown action \"{}\". `action` must be one of: {}.", other.chars().take(40).collect::<String>(), ACTIONS.join(", "))),
    })
}

/// Whether `method path` is one of the routes `plan` produces (the settings routes' allowlist asks this).
pub(crate) fn route_allowed(method: &str, path: &str) -> bool {
    let fixed = [
        ("POST", "/api/memory/sync"), ("POST", "/api/speech/gpu/check"), ("POST", "/api/settings/telegram/test"), ("POST", "/api/notifications/ntfy/test"),
        ("POST", "/api/notifications/push/test"), ("DELETE", "/api/settings/query-audit/logs"), ("GET", ALL_USAGE_REFRESH),
    ];
    if fixed.iter().any(|(m, p)| *m == method && *p == path) {
        return true;
    }
    let tail = |prefix: &str, suffix: &str| path.strip_prefix(prefix).and_then(|r| r.strip_suffix(suffix)).is_some_and(id);
    match method {
        "POST" if tail("/api/accounts/", "/usage/refresh") || tail("/api/accounts/", "/limit-reset") || tail("/api/codex-accounts/", "/reset-credit") => true,
        "POST" | "PATCH" | "DELETE" => {
            let Some(rest) = path.strip_prefix("/api/project/") else { return false };
            let Some((project, rest)) = rest.split_once("/designs/systems") else { return false };
            if !segment(project) {
                return false;
            }
            match method {
                "POST" => rest.is_empty(),
                "PATCH" => rest.strip_prefix('/').is_some_and(id),
                _ => {
                    let Some((app, query)) = rest.strip_prefix('/').and_then(|r| r.split_once("?confirm=")) else { return false };
                    id(app) && (query == app || query.strip_prefix(app).is_some_and(|q| q == "&deleteFiles=1"))
                }
            }
        }
        _ => false,
    }
}

fn summary(planned: &Planned, args: &Value) -> Value {
    let mut facts = vec![json!({"label":"Action","value":planned.label})];
    for key in ["channel", "accountId", "grantId", "project", "appId", "label", "platform", "root"] {
        if let Some(v) = text(args, key) {
            facts.push(json!({"label":key,"value":v}));
        }
    }
    if args["deleteFiles"] == true {
        facts.push(json!({"label":"Files","value":"deleted too","tone":"warning"}));
    }
    if let Some(why) = planned.always_ask {
        facts.push(json!({"label":"Asks because","value":format!("{why} — asks even in Full mode"),"tone":"warning"}));
    }
    json!({"headline": format!("Run: {}", planned.label), "facts": facts})
}

/// `settings_run` for the Assistant session `session`.
pub(crate) async fn call_run(s: &Server, session: &str, args: &Value) -> Answer {
    let on = api::db(s.clone(), |db| Ok(tools::tools_on(db))).await.unwrap_or(false);
    if !on {
        return Err(Refusal::Text(tools::OFF.into()));
    }
    let planned = plan(args).map_err(|e| Refusal::Text(format!("{e} Nothing was done.")))?;
    let origin = s.chats.turn_origin(ASSISTANT_PROJECT, session).map_or("ppm", |o| o.change_origin());
    let ask = Ask {
        tool: RUN_TOOL,
        input: args.clone(),
        summary: summary(&planned, args),
        connection_id: None,
        touches_private: false,
        always_ask: planned.always_ask.map(|w| format!("{w} — asks even in Full mode")),
    };
    // A paper the user signed in advance (`paper_use` this turn) answers it when it names exactly this call.
    let (verdict, paper) = broker::request_with_paper(s, ASSISTANT_PROJECT, session, ask).await;
    let Verdict::Approved { auto } = verdict else { return Err(not_approved(&planned.label, &verdict)) };
    let route = settings_route::in_process(s.clone());
    let res = route(planned.method, planned.path.clone(), planned.body.clone()).await;
    if let Some(spent) = &paper {
        let note = (!res.ok).then(|| res.error_text());
        crate::papers::gate::finish(s, spent, res.ok, note).await;
    }
    if !res.ok {
        return Err(Refusal::Text(format!("{} did not run: {}", planned.label, res.error_text())));
    }
    let (session_owned, label, key) = (session.to_owned(), planned.label.clone(), format!("action:{}", text(args, "action").unwrap_or("")));
    // A paper is the user's press on a card, given in advance: recorded as allowed on a card, with the paper named
    // (the table's approval column takes only full, card and user, and "user" reads as the user's own undo).
    let approval = if auto && paper.is_none() { "full" } else { "card" };
    let paper_note = paper.as_ref().map(|p| format!("Signed paper {} (the user signed it in advance)", p.paper));
    let events = s.clone();
    let row = api::db(s.clone(), move |db| {
        let row = settings_log::record(
            db,
            &NewChange {
                session_id: Some(session_owned), origin, approval, kind: "action", key, label, before: Value::Null, after: Value::Null, before_text: None,
                after_text: Some("Done".into()), note: paper_note, undoes: None,
            },
            crate::notifications::now_ms(),
        )?;
        settings_log::announce(&events);
        Ok(row)
    })
    .await
    .ok();
    let mut out = json!({
        "outcome": "done",
        "approval": if paper.is_some() { "paper" } else { approval },
        "action": planned.label,
        "result": res.data.unwrap_or(Value::Null),
        "changeId": row.as_ref().map(|r| r["id"].clone()).unwrap_or(Value::Null),
        "note": "A one-off action: it cannot be undone with settings_undo.",
    });
    if let Some(spent) = &paper {
        out["paper"] = json!({"paper": spent.paper, "allows": spent.allows, "usesLeft": spent.uses_left});
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn planned(args: Value) -> Planned {
        plan(&args).unwrap()
    }

    #[test]
    fn spending_and_deleting_always_ask_and_the_rest_do_not() {
        for direct in [json!({"action":"claude_usage_refresh","accountId":"a-1"}), json!({"action":"memory_sync"}), json!({"action":"gpu_check"}), json!({"action":"notification_test","channel":"ntfy"}),
            json!({"action":"design_app_add","project":"web","label":"Admin","platform":"web"}), json!({"action":"design_app_edit","project":"web","appId":"admin","label":"Back office"})] {
            assert_eq!(planned(direct.clone()).always_ask, None, "{direct}");
        }
        for asks in [json!({"action":"query_log_clear"}), json!({"action":"claude_limit_reset","accountId":"a-1","grantId":"g-1"}),
            json!({"action":"codex_reset_credit","accountId":"x-1"}), json!({"action":"design_app_remove","project":"web","appId":"admin"})] {
            assert!(planned(asks.clone()).always_ask.is_some(), "{asks}");
        }
    }

    #[test]
    fn each_action_calls_its_panes_route_and_nothing_else() {
        let refresh=planned(json!({"action":"claude_usage_refresh","accountId":"a-1"}));
        assert_eq!(refresh.path, "/api/accounts/a-1/usage/refresh");
        assert!(route_allowed(refresh.method,&refresh.path));
        // No account named: every Claude account, through the pane's own "read all" call, still direct.
        let all = planned(json!({"action":"claude_usage_refresh"}));
        assert_eq!((all.method, all.path.as_str(), all.body.clone(), all.always_ask), ("GET", "/api/accounts/usage?refresh=1", None, None));
        assert!(route_allowed(all.method, &all.path));
        assert!(plan(&json!({"action":"claude_usage_refresh","accountId":"../x"})).is_err(), "a bad id is refused, not read as every account");
        for bad in [json!(""), json!("  "), json!(7)] {
            assert!(plan(&json!({"action":"claude_usage_refresh","accountId":bad})).is_err(), "{bad} is refused, not read as every account");
        }
        assert_eq!(planned(json!({"action":"claude_usage_refresh","accountId":null})).path, "/api/accounts/usage?refresh=1");
        assert!(!route_allowed("GET", "/api/accounts/usage?refresh=1&x=1"));
        assert!(!route_allowed("POST","/api/accounts/../usage/refresh"));
        assert_eq!(planned(json!({"action":"claude_limit_reset","accountId":"a-1","grantId":"g-1"})),
            Planned { method: "POST", path: "/api/accounts/a-1/limit-reset".into(), body: Some(json!({"grantId":"g-1"})), label: "Accounts → Claude → Use a free limit reset".into(), always_ask: Some(SPENDS) });
        let remove = planned(json!({"action":"design_app_remove","project":"web","appId":"admin","deleteFiles":true}));
        assert_eq!((remove.method, remove.path.as_str()), ("DELETE", "/api/project/web/designs/systems/admin?confirm=admin&deleteFiles=1"));
        assert_eq!(planned(json!({"action":"notification_test","channel":"push","deviceId":"d1"})).body, Some(json!({"id":"d1"})));
        for p in [json!({"action":"memory_sync"}), json!({"action":"query_log_clear"}), json!({"action":"codex_reset_credit","accountId":"x-1"}),
            json!({"action":"design_app_add","project":"web","label":"A","platform":"web"}), json!({"action":"design_app_edit","project":"web","appId":"a","root":"apps/a"}),
            json!({"action":"design_app_remove","project":"web","appId":"a"}), remove_args()] {
            let planned = planned(p.clone());
            assert!(route_allowed(planned.method, &planned.path), "{p} → {} {}", planned.method, planned.path);
        }
        for bad in [json!({"action":"nope"}), json!({"action":"notification_test","channel":"email"}), json!({"action":"claude_limit_reset","accountId":"../x","grantId":"g"}),
            json!({"action":"design_app_add","project":"a/b","label":"A","platform":"web"}), json!({"action":"design_app_edit","project":"web","appId":"a"}), json!({})] {
            assert!(plan(&bad).is_err(), "{bad}");
        }
        for (m, path) in [("POST", "/api/accounts/a-1/limit-reset/x"), ("DELETE", "/api/project/web/designs/systems/a?confirm=b"), ("DELETE", "/api/project/web/designs/systems/a"),
            ("POST", "/api/project/../designs/systems"), ("GET", "/api/memory/sync"), ("POST", "/api/codex-accounts/x/reset-credit?y")] {
            assert!(!route_allowed(m, path), "{m} {path}");
        }
    }

    fn remove_args() -> Value {
        json!({"action":"design_app_remove","project":"web","appId":"a","deleteFiles":true})
    }
}
