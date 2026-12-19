//! A script schedule's state and live log, and any schedule as a shareable template
//! (`schedules-script.ts`). An import is refused without `trust: true` — the person importing has
//! read the code and trusts it to run as them on this machine — and is always created turned off.
use super::{answer, definition, edit, fail, numeric, script::state, store, view, Reply};
use crate::{api, Server};
use axum::{
    body::Bytes,
    extract::{Path, Query, State},
    http::StatusCode,
    response::IntoResponse,
};
use serde_json::{json, Value};
use std::collections::HashMap;

fn missing() -> super::Out {
    fail(StatusCode::NOT_FOUND, "Schedule not found")
}

/// What Hono answers when a handler throws.
fn thrown() -> axum::response::Response {
    (StatusCode::INTERNAL_SERVER_ERROR, "Internal Server Error").into_response()
}

/// `Number(x) || 0`.
fn after(q: &HashMap<String, String>) -> f64 {
    q.get("after").map_or(0.0, |v| view::js_number(v)).pipe_nan()
}
trait NanZero {
    fn pipe_nan(self) -> f64;
}
impl NanZero for f64 {
    fn pipe_nan(self) -> f64 {
        if self.is_nan() { 0.0 } else { self }
    }
}

pub async fn logs(State(s): State<Server>, Path(id): Path<String>, Query(q): Query<HashMap<String, String>>) -> Reply {
    let live = s.schedules.live();
    let home = s.home.clone();
    let ring_of = s.schedules.clone();
    api::db(s, move |db| {
        let Some(id) = numeric(&id) else { return Ok(missing()) };
        let Some(row) = store::get(db, id)? else { return Ok(missing()) };
        let ring = ring_of.ring(id);
        let ring = ring.lock().unwrap();
        let after = after(&q);
        let lines: Vec<Value> = ring.since(0).into_iter().filter(|l| l["seq"].as_f64().unwrap_or(0.0) > after).collect();
        let _ = &home;
        Ok(answer(StatusCode::OK, api::ok(json!({"status": view::status(db, &live, &row), "lines": lines, "last": ring.last()})).0))
    })
    .await
}

pub async fn get_state(State(s): State<Server>, Path(id): Path<String>) -> Reply {
    let home = s.home.clone();
    api::db(s, move |db| {
        let Some(id) = numeric(&id) else { return Ok(missing()) };
        let Some(row) = store::get(db, id)? else { return Ok(missing()) };
        if row["kind"] != "script" {
            return Ok(fail(StatusCode::BAD_REQUEST, "Only a script schedule has a state"));
        }
        Ok(answer(StatusCode::OK, api::ok(json!({"state": state::masked(&home, &row)})).0))
    })
    .await
}

pub async fn put_state(State(s): State<Server>, Path(id): Path<String>, bytes: Bytes) -> axum::response::Response {
    let live = s.schedules.live();
    let home = s.home.clone();
    let out = api::db(s.clone(), move |db| {
        let Some(id) = numeric(&id) else { return Ok(Some(missing())) };
        let Some(row) = store::get(db, id)? else { return Ok(Some(missing())) };
        if row["kind"] != "script" {
            return Ok(Some(fail(StatusCode::BAD_REQUEST, "Only a script schedule has a state")));
        }
        // A process running now would write its own state over this one when it saves.
        if row["enabled"].as_i64() == Some(1) {
            return Ok(Some(fail(StatusCode::CONFLICT, "Turn the schedule off before replacing its state")));
        }
        if live.scripts.contains_key(&id) || live.always_on.contains_key(&id) {
            return Ok(Some(fail(StatusCode::CONFLICT, "Its process has not stopped yet; try again in a moment")));
        }
        // `c.req.json()` throws on a body that is not JSON, and `"state" in body` on one that is no object.
        let new_state = match serde_json::from_slice::<state::Ordered>(&bytes) {
            Ok(state::Ordered::Obj(fields)) => fields.into_iter().find(|(k, _)| k == "state").map(|(_, v)| v),
            Ok(state::Ordered::Arr(_)) => None,
            _ => return Ok(None),
        };
        let Some(new_state) = new_state else {
            return Ok(Some(fail(StatusCode::BAD_REQUEST, "state is required (null forgets it)")));
        };
        if matches!(new_state, state::Ordered::Null) {
            state::clear(db, id)?;
        } else {
            let mut json = String::new();
            new_state.compact(&mut json);
            if json.contains(super::secrets::MASK) {
                return Ok(Some(fail(StatusCode::BAD_REQUEST, &format!("This state has masked secrets ({}) in it; put the real values back or leave them out", super::secrets::MASK))));
            }
            if let Err(e) = state::save(db, id, &json)? {
                return Ok(Some(fail(StatusCode::BAD_REQUEST, &e)));
            }
        }
        let row = store::get(db, id)?.unwrap();
        Ok(Some(answer(StatusCode::OK, api::ok(json!({"state": state::masked(&home, &row)})).0)))
    })
    .await;
    match out {
        Ok(Some(o)) => o.into_response(),
        Ok(None) => thrown(),
        Err(e) => e.into_response(),
    }
}

pub async fn export(State(s): State<Server>, Path(id): Path<String>) -> Reply {
    let home = s.home.clone();
    api::db(s, move |db| {
        let Some(id) = numeric(&id) else { return Ok(missing()) };
        let Some(row) = store::get(db, id)? else { return Ok(missing()) };
        let inputs: Vec<Value> = serde_json::from_str(row["inputs_json"].as_str().unwrap_or("[]")).unwrap_or_default();
        let values: serde_json::Map<String, Value> = serde_json::from_str(row["input_values_json"].as_str().unwrap_or("{}")).unwrap_or_default();
        let paths = vec![row["project_path"].as_str().unwrap_or("").to_owned(), home.display().to_string(), std::env::var("HOME").unwrap_or_default()];
        let (template, warnings) = definition::template_from(
            &definition::Source {
                name: row["name"].as_str().unwrap_or(""),
                description: row["description"].as_str().unwrap_or(""),
                kind: row["kind"].as_str().unwrap_or("prompt"),
                mode: row["mode"].as_str().unwrap_or("tick"),
                cron_expr: row["cron_expr"].as_str().unwrap_or(""),
                prompt: row["prompt"].as_str().unwrap_or(""),
                script: row["script"].as_str(),
                inputs: &inputs,
                input_values: &values,
                timeout_ms: row["timeout_ms"].as_i64().unwrap_or(0),
                max_turns: row["max_turns"].as_i64(),
                permission_mode: row["permission_mode"].as_str().unwrap_or(""),
            },
            &paths,
        );
        Ok(answer(StatusCode::OK, api::ok(json!({"template": template, "fileName": definition::template_file_name(row["name"].as_str().unwrap_or("")), "warnings": warnings})).0))
    })
    .await
}

pub async fn import(State(s): State<Server>, bytes: Bytes) -> axum::response::Response {
    let home = s.home.clone();
    let out = api::db(s.clone(), move |db| {
        // `await c.req.json()` throws on a body that is not JSON, and `body.trust` on `null` or a primitive.
        let body = match serde_json::from_slice::<Value>(&bytes) {
            Ok(v @ (Value::Object(_) | Value::Array(_))) => v,
            _ => return Ok(None),
        };
        if body.get("trust") != Some(&Value::Bool(true)) {
            return Ok(Some(fail(StatusCode::BAD_REQUEST, "Read the code first: an import needs trust: true, your word that you trust it to run on this machine")));
        }
        let template = match definition::parse_template(body.get("template").unwrap_or(&Value::Null)) {
            Ok(t) => t,
            Err(errors) => return Ok(Some((StatusCode::BAD_REQUEST, axum::Json(json!({"ok":false,"error":errors.join("\n"),"problems":errors}))))),
        };
        let project = body.get("projectName").and_then(Value::as_str).and_then(|n| view::resolve_project(db, n));
        let Some((_, project_path)) = project else {
            return Ok(Some(fail(StatusCode::BAD_REQUEST, "projectName must be a project in PPM")));
        };
        let t = template.as_object().unwrap();
        let mut input = serde_json::Map::new();
        for (to, from) in [("name", "name"), ("description", "description"), ("kind", "kind"), ("mode", "mode"), ("cron_expr", "cron"), ("prompt", "prompt"), ("script", "script"), ("inputs", "inputs"), ("timeout_ms", "timeoutMs"), ("max_turns", "maxTurns"), ("permission_mode", "permissionMode")] {
            if let Some(v) = t.get(from) {
                input.insert(to.into(), v.clone());
            }
        }
        input.insert("project_path".into(), json!(project_path));
        for key in ["inputValues", "secrets"] {
            if let Some(v) = body.get(key) {
                input.insert(key.into(), v.clone());
            }
        }
        // Turning it on is a separate, deliberate step.
        input.insert("enabled".into(), json!(false));
        let created = (|| -> Result<_, edit::EditError> { edit::new_schedule(&input, &home) })();
        let new = match created {
            Ok(n) => n,
            Err(e) => return Ok(Some(super::refused(e))),
        };
        let provider = view::default_provider(db);
        let id = super::insert(db, &new, &provider, None)?;
        let row = store::get(db, id)?.unwrap();
        let live = Default::default();
        Ok(Some(answer(StatusCode::CREATED, api::ok(view::plain_view(db, &home, &live, row)?).0)))
    })
    .await;
    match out {
        Ok(Some(o)) => {
            if o.0.is_success() {
                super::announce(&s);
                s.schedules.rearm();
            }
            o.into_response()
        }
        Ok(None) => thrown(),
        Err(e) => e.into_response(),
    }
}
