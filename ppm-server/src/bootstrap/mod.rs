// Temporary read contracts. Each entry in routes.json names its replacement phase.
use crate::{api, Server};
use axum::{
    extract::{Path, State},
    http::StatusCode,
    routing::get,
    Json, Router,
};
use rusqlite::OptionalExtension;
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::HashMap;

#[derive(Deserialize)]
struct Read {
    route: String,
    phase: u8,
    #[serde(default)]
    data: Value,
    #[serde(default)]
    deferred: bool,
}

pub fn routes() -> Router<Server> {
    let reads: Vec<Read> =
        serde_json::from_str(include_str!("routes.json")).expect("bootstrap contracts");
    let mut router = Router::new();
    for read in reads {
        if read.deferred { continue; }
        let route = read.route.clone();
        let phase = read.phase;
        router = router.route(&route, get(move |State(s): State<Server>, Path(params): Path<HashMap<String,String>>| async move {
            let mut data = read.data;
            api::db(s, move |db| {
                if let Some(name) = params.get("name") { api::project_path(db,name)?; }
                if read.route == "/api/android/capabilities" {
                    data["sdk"]["avdHome"] = json!(std::path::PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join(".android/avd"));
                }
                if read.route == "/api/feature-intros" {
                    let prefs: Option<String> = db.query_row("SELECT value FROM settings WHERE key='ui_prefs'",[],|r|r.get(0)).optional()?;
                    let prefs: Value = serde_json::from_str(prefs.as_deref().unwrap_or("{}"))?;
                    if let Some(pending)=data["pending"].as_array_mut(){
                        pending.retain(|item| !item["uiPref"].as_str().is_some_and(|key| prefs[key].is_boolean()));
                    }
                }
                Ok(api::ok(data))
            }).await
        }).fallback(move || async move {
            (StatusCode::NOT_IMPLEMENTED,Json(json!({"ok":false,"error":format!("Writes to this feature are unavailable until P{phase}")})))
        }));
    }
    router
}
