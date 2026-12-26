//! `design_create`: what `ppm design create` does, through the same design route, called in-process. Direct: a new
//! design is a folder of the project's own `designs/`, as the command made it.
use super::cli_tools::{answer, opt_text, project_for, project_route, refuse, route_refusal};
use crate::{api::Failure, Server};
use serde_json::{json, Value};

/// `design_create`: a new design in the project's `designs/` folder, as `ppm design create` makes it.
pub(super) async fn call(s: &Server, caller_project: &str, args: &Value) -> Result<Value, Failure> {
    let title = match opt_text(args, "title", 120) {
        Ok(Some(t)) => t.to_owned(),
        Ok(None) => return Ok(refuse("`title` is required: what the design is, in a few words.")),
        Err(e) => return Ok(refuse(&e)),
    };
    let kind = match opt_text(args, "kind", 10) {
        Ok(None) => "page",
        Ok(Some(k @ ("page" | "slides"))) => k,
        _ => return Ok(refuse("`kind` must be \"page\" or \"slides\".")),
    };
    let system = match opt_text(args, "system", 64) {
        Ok(v) => v.map(str::to_owned),
        Err(e) => return Ok(refuse(&e)),
    };
    let (project, _) = match project_for(s, caller_project, args).await? {
        Ok(pair) => pair,
        Err(refusal) => return Ok(refusal),
    };
    let mut body = json!({"title": title, "kind": kind});
    if let Some(system) = system {
        body["system"] = json!(system);
    }
    let res = crate::assistant::settings_route::dispatch(s, "POST", &project_route(&project, "designs"), Some(body.to_string())).await;
    let Some(made) = res.data.clone().filter(|_| res.ok) else {
        return Ok(route_refusal("No design was created", &res));
    };
    let slug = made["slug"].as_str().unwrap_or_default();
    let entry = made["entry"].as_str().unwrap_or("index.html");
    Ok(answer(&json!({
        "ok": true,
        "project": project,
        "design": made,
        "message": format!("Created designs/{slug}/{entry}. It shows in the project's Designs list."),
    })))
}
