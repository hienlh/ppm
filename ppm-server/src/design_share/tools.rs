//! `design_share_create`, `design_share_list`, `design_share_revoke`: the Share dialog's routes as tools of
//! `/api/sessions-mcp`, for a project's chats and the PPM Assistant. They call the same handlers the dialog calls
//! (`links::create`, `links::list`, `links::update`), so a link made here is the link the dialog would make.
//!
//! Protection: `design_share_create` gives out a link anyone holding it can open, so it asks the user on a card
//! (`kind: "design_share"`) and does nothing without a yes; list and revoke run at once (revoking only takes
//! access away, and the owner's list shows what is already out).

use super::{address, links};
use crate::{
    api::{self, Failure},
    collab::approvals,
    design_preview::slug_ok,
    mcp_http::text_result,
    Server,
};
use axum::{
    extract::{Path, State},
    response::Response,
    Json,
};
use rusqlite::{params, OptionalExtension};
use serde_json::{json, Value};

pub(crate) const CREATE_TOOL: &str = "design_share_create";
pub(crate) const LIST_TOOL: &str = "design_share_list";
pub(crate) const REVOKE_TOOL: &str = "design_share_revoke";

const DAY_MS: i64 = 24 * 60 * 60 * 1000;

pub(crate) fn is_tool(name: &str) -> bool {
    matches!(name, CREATE_TOOL | LIST_TOOL | REVOKE_TOOL)
}

/// The days a link may open for: the presets of the Share dialog.
pub(crate) fn parse_days(value: Option<&Value>) -> Result<i64, &'static str> {
    match value {
        None | Some(Value::Null) => Ok(7),
        Some(v) => match v.as_i64() {
            Some(d @ (1 | 7 | 30)) => Ok(d),
            _ => Err("`days` must be 1, 7 or 30."),
        },
    }
}

/// `mode: "review"` only goes ahead when links open on the review-only address.
pub(crate) fn check_mode(mode: &str, address: &Value) -> Result<(), String> {
    match mode {
        "public" => Ok(()),
        "review" if address["via"] == "share-host" && address["url"].is_string() => Ok(()),
        "review" => Err("mode \"review\" needs the review-only address, and it is off or not connected, so nothing was created. Ask the user to turn it on in the design's Share dialog, or use mode \"public\" to open the link at PPM's own public address.".into()),
        _ => Err("`mode` must be \"public\" or \"review\".".into()),
    }
}

/// A route's JSON answer: its `data`, or the error text it gave.
async fn answer(res: Result<Response, Failure>) -> Result<Value, String> {
    let res = res.unwrap_or_else(axum::response::IntoResponse::into_response);
    let ok = res.status().is_success();
    let bytes = axum::body::to_bytes(res.into_body(), 4 * 1024 * 1024).await.map_err(|e| e.to_string())?;
    let v: Value = serde_json::from_slice(&bytes).map_err(|e| e.to_string())?;
    if ok {
        Ok(v["data"].clone())
    } else {
        Err(v["error"].as_str().unwrap_or("The share route refused the request").to_owned())
    }
}

fn result(v: &Value, failed: bool) -> Value {
    text_result(&serde_json::to_string_pretty(v).unwrap_or_default(), failed)
}

fn fail(msg: &str) -> Value {
    text_result(msg, true)
}

/// The link as the AI reads it: the route's fields and the full URL.
fn with_url(address: &Value, design: &str, link: &Value) -> Value {
    let mut out = link.clone();
    out["design"] = json!(design);
    out["url"] = match (address["url"].as_str(), link["path"].as_str()) {
        (Some(base), Some(path)) => json!(format!("{}{path}", base.trim_end_matches('/'))),
        _ => Value::Null,
    };
    out
}

async fn is_design_session(s: &Server, caller: &str) -> Result<bool, Failure> {
    let caller = caller.to_owned();
    api::db(s.clone(), move |db| {
        Ok(db.query_row(
            "SELECT EXISTS(SELECT 1 FROM session_designs WHERE session_id IN (?1,(SELECT id FROM codex_sessions WHERE thread_id=?1),(SELECT thread_id FROM codex_sessions WHERE id=?1)))",
            [&caller],
            |r| r.get::<_, bool>(0),
        )?)
    })
    .await
}

async fn current_address(s: &Server) -> Result<Value, String> {
    match address::get(State(s.clone())).await {
        Ok(Json(v)) => Ok(v["data"].clone()),
        Err(Failure(_, message)) => Err(message),
    }
}

pub(crate) async fn call(
    s: Server,
    caller_project: String,
    caller: String,
    tool: &str,
    args: Value,
) -> Result<Value, Failure> {
    if is_design_session(&s, &caller).await? {
        return Ok(fail("A design session cannot use the session tools."));
    }
    let args = if args.is_object() { args } else { json!({}) };
    let slug = match args.get("design") {
        None | Some(Value::Null) if tool == LIST_TOOL || tool == REVOKE_TOOL => None,
        Some(Value::String(v)) if slug_ok(v) => Some(v.clone()),
        _ => return Ok(fail("`design` must be a design's slug: the name of its folder under designs/.")),
    };
    let proj_arg = args.get("project").cloned();
    let scope = caller_project.clone();
    let (project, project_path) = match api::db(s.clone(), move |db| {
        crate::collab::create::resolve_target_project(db, &scope, proj_arg.as_ref())
    })
    .await
    {
        Ok(pair) => pair,
        Err(Failure(status, msg)) if status.is_client_error() => return Ok(fail(&msg)),
        Err(e) => return Err(e),
    };
    match tool {
        LIST_TOOL => list(&s, &caller, &project, &project_path, slug.as_deref()).await,
        REVOKE_TOOL => revoke(&s, &project, &project_path, slug.as_deref(), &args).await,
        _ => create(&s, &caller_project, &caller, &project, &project_path, &slug.unwrap_or_default(), &args).await,
    }
}

async fn list(s: &Server, caller: &str, project: &str, project_path: &str, slug: Option<&str>) -> Result<Value, Failure> {
    // The list carries every live secret url: no turn PPM started on its own may read it.
    if s.chats.any_turn_origin(caller).is_some_and(crate::assistant::full_mode::TurnOrigin::is_unattended) {
        return Ok(fail(crate::assistant::full_mode::UNATTENDED_REFUSAL));
    }
    let slugs: Vec<String> = match slug {
        Some(v) => vec![v.to_owned()],
        None => {
            let path = project_path.to_owned();
            api::db(s.clone(), move |db| {
                links::schema(db)?;
                let mut q = db.prepare("SELECT DISTINCT slug FROM design_share_links WHERE project_path=? ORDER BY slug")?;
                let rows = q.query_map([&path], |r| r.get::<_, String>(0))?.collect::<Result<Vec<_>, _>>()?;
                Ok(rows)
            })
            .await?
        }
    };
    let address = match current_address(s).await {
        Ok(v) => v,
        Err(e) => return Ok(fail(&e)),
    };
    let mut out = Vec::new();
    for design in slugs {
        let res = links::list(State(s.clone()), Path((project.to_owned(), design.clone()))).await;
        match answer(res).await {
            Ok(data) => {
                for link in data["links"].as_array().cloned().unwrap_or_default() {
                    if link["status"] == "active" {
                        out.push(with_url(&address, &design, &link));
                    }
                }
            }
            Err(e) => return Ok(fail(&e)),
        }
    }
    Ok(result(&json!({"ok": true, "project": project, "links": out}), false))
}

async fn revoke(
    s: &Server,
    project: &str,
    project_path: &str,
    slug: Option<&str>,
    args: &Value,
) -> Result<Value, Failure> {
    let Some(id) = args["id"].as_str().filter(|v| !v.is_empty() && v.len() <= 64 && v.bytes().all(|b| b.is_ascii_alphanumeric())) else {
        return Ok(fail("`id` must be a share link's id (see design_share_list)."));
    };
    let design = match slug {
        Some(v) => v.to_owned(),
        None => {
            let (path, wanted) = (project_path.to_owned(), id.to_owned());
            let found = api::db(s.clone(), move |db| {
                links::schema(db)?;
                Ok(db
                    .query_row("SELECT slug FROM design_share_links WHERE project_path=? AND id=?", params![path, wanted], |r| r.get::<_, String>(0))
                    .optional()?)
            })
            .await?;
            match found {
                Some(v) => v,
                None => return Ok(fail(&format!("No share link {id} in project \"{project}\"."))),
            }
        }
    };
    let res = links::update(
        State(s.clone()),
        Path((project.to_owned(), design.clone(), id.to_owned())),
        Json(json!({"revoke": true})),
    )
    .await;
    Ok(match answer(res).await {
        Ok(data) => result(&json!({"ok": true, "design": design, "link": data["link"], "message": "The link no longer opens."}), false),
        Err(e) => fail(&e),
    })
}

/// A text argument, `default` when absent or null; an error for any other type.
fn text_arg<'a>(args: &'a Value, key: &str, default: &'a str) -> Result<&'a str, ()> {
    match args.get(key) {
        None | Some(Value::Null) => Ok(default),
        Some(Value::String(v)) => Ok(v.as_str()),
        Some(_) => Err(()),
    }
}

async fn create(
    s: &Server,
    caller_project: &str,
    caller: &str,
    project: &str,
    project_path: &str,
    slug: &str,
    args: &Value,
) -> Result<Value, Failure> {
    let days = match parse_days(args.get("days")) {
        Ok(d) => d,
        Err(m) => return Ok(fail(m)),
    };
    let (Ok(mode), Ok(snapshot)) = (text_arg(args, "mode", "public"), text_arg(args, "snapshot", "current")) else {
        return Ok(fail("`mode` and `snapshot` must be text."));
    };
    if snapshot != "current" && !regex::Regex::new(r"^[0-9]{8}-[0-9]{6}-[0-9a-f]{4}$").unwrap().is_match(snapshot) {
        return Ok(fail("`snapshot` must be \"current\" or a snapshot id from the design's history."));
    }
    let label = match args.get("label") {
        None | Some(Value::Null) => None,
        Some(Value::String(v)) => Some(v.clone()),
        Some(_) => return Ok(fail("`label` must be text of at most 60 characters.")),
    };
    if let Err(msg) = links::label(&json!(label)) {
        return Ok(fail(msg));
    }
    if !std::path::Path::new(project_path).join("designs").join(slug).is_dir() {
        return Ok(fail(&format!("Project \"{project}\" has no design \"{slug}\" (its folder under designs/).")));
    }
    let address = match current_address(s).await {
        Ok(v) => v,
        Err(e) => return Ok(fail(&e)),
    };
    if let Err(m) = check_mode(mode, &address) {
        return Ok(fail(&m));
    }
    if address["url"].is_null() {
        return Ok(fail("PPM has no public address to open a link at, so nothing was created. Ask the user to turn on PPM's public link or the review-only address."));
    }
    // The caller as the card is filed under it (also proves it is a session of this project).
    let (scope, me) = (caller_project.to_owned(), caller.to_owned());
    let original = match api::db(s.clone(), move |db| crate::collab::send::caller_original(db, &scope, &me)).await {
        Ok(v) => v,
        Err(Failure(status, msg)) if status.is_client_error() => return Ok(fail(&msg)),
        Err(e) => return Err(e),
    };
    let card_url = address["url"].clone();
    let shown_expiry = jiff::Timestamp::now().as_millisecond() + days * DAY_MS;
    let card = json!({
        "kind": "design_share",
        "projectName": project,
        "design": slug,
        "days": days,
        "expiresAt": shown_expiry,
        "snapshot": snapshot,
        "label": label,
        "opensAt": address["url"],
        "reviewOnly": address["via"] == "share-host",
    });
    if let Err(message) = approvals::ask(s, caller_project, &original, card, false).await {
        return Ok(fail(&message));
    }
    // The card may have waited a long time: the address, the mode and the expiry are read again, so the link is what
    // the user was told as far as it still can be, and never a link that opens somewhere else.
    let address = match current_address(s).await {
        Ok(v) => v,
        Err(e) => return Ok(fail(&e)),
    };
    if let Err(m) = check_mode(mode, &address) {
        return Ok(fail(&m));
    }
    if address["url"] != card_url {
        return Ok(fail("The address the link would open at changed while the card waited, so nothing was created. Call the tool again to ask again."));
    }
    let expires = jiff::Timestamp::now().as_millisecond() + days * DAY_MS;
    let mut body = json!({"version": snapshot, "expiresAt": expires});
    if let Some(l) = &label {
        body["label"] = json!(l);
    }
    let res = links::create(State(s.clone()), Path((project.to_owned(), slug.to_owned())), Json(body)).await;
    Ok(match answer(res).await {
        Ok(data) => result(
            &json!({"ok": true, "link": with_url(&address, slug, &data["link"]),
                    "message": "The user approved it. Anyone holding the url can open the design until it expires; design_share_revoke stops it."}),
            false,
        ),
        Err(e) => fail(&e),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn days_are_the_dialog_presets_and_default_to_a_week() {
        assert_eq!(parse_days(None), Ok(7));
        assert_eq!(parse_days(Some(&json!(30))), Ok(30));
        assert!(parse_days(Some(&json!(14))).is_err());
        assert!(parse_days(Some(&json!("7"))).is_err());
    }

    #[test]
    fn review_mode_needs_the_review_only_address() {
        let review = json!({"via": "share-host", "url": "https://r.example.com"});
        let ppm = json!({"via": "ppm", "url": "https://p.example.com"});
        assert!(check_mode("public", &ppm).is_ok());
        assert!(check_mode("review", &review).is_ok());
        assert!(check_mode("review", &ppm).is_err());
        assert!(check_mode("open", &review).is_err());
    }

    #[test]
    fn a_link_reads_with_its_full_url_and_no_url_once_revoked() {
        let address = json!({"url": "https://r.example.com/"});
        let live = with_url(&address, "home", &json!({"id": "a", "path": "/s/CODE"}));
        assert_eq!(live["url"], "https://r.example.com/s/CODE");
        assert_eq!(live["design"], "home");
        assert!(with_url(&address, "home", &json!({"id": "a", "path": null}))["url"].is_null());
    }

    #[test]
    fn only_the_three_tools_are_named() {
        assert!(is_tool("design_share_create") && is_tool("design_share_list") && is_tool("design_share_revoke"));
        assert!(!is_tool("design_screenshot"));
    }
}
