//! Voice replies (TTS) are not ported yet (ppm/89 Batch 3). These routes answer what the web asks, in TS's shape, so the
//! voice-reply UI is blocked on purpose — `supported: false` — instead of failing on an HTML page where JSON was expected.
//! Batch 3 replaces this file.
use super::err_resp;
use crate::Server;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde_json::{json, Value};

const MODEL_ID: &str = "supertonic-3";
const UNAVAILABLE: &str = "Voice replies are not available in this build yet";

pub(super) fn status_view() -> Value {
    json!({
        "supported": false,
        "installed": false,
        "modelId": MODEL_ID,
        "downloadBytes": 0,
        "license": {
            "id": "openrail-m-2022-08-18",
            "name": "BigScience OpenRAIL-M",
            "url": "https://huggingface.co/Supertone/supertonic-3/blob/main/LICENSE",
        },
        "licenseAccepted": null,
        "job": null,
        "missingTool": null,
        "voices": [],
        "restrictions": [],
        "ffmpeg": false,
        "settings": {"when": "voice", "sid": 0, "speed": 1, "quality": "high"},
    })
}

fn ok(data: Value) -> Response {
    Json(json!({"ok": true, "data": data})).into_response()
}
fn unavailable() -> Response {
    err_resp(StatusCode::NOT_IMPLEMENTED, UNAVAILABLE)
}

pub(super) fn routes() -> Router<Server> {
    Router::new()
        .route("/api/speech/tts/status", get(|| async { ok(status_view()) }))
        .route("/api/speech/voice-reply-settings", get(|| async { ok(status_view()["settings"].clone()) }).put(|| async { unavailable() }))
        .route("/api/speech/voice-replies", get(|| async { ok(json!({})) }))
        .route("/api/speech/tts/install", post(|| async { unavailable() }))
        .route("/api/speech/tts/uninstall", post(|| async { unavailable() }))
        .route("/api/speech/tts/preview", post(|| async { unavailable() }))
        .route("/api/speech/voice-replies/speak", post(|| async { unavailable() }))
}
