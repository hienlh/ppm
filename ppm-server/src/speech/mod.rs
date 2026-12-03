//! Speech-to-text & voice message HTTP routes (`/api/speech/*`).
//! Note: `GET`/`PUT /api/speech/voice-settings` live in `crate::voice_settings`.
pub mod catalog;
pub mod gpu;
pub mod install;
pub mod transcribe;
pub mod voice;

use crate::{api, Server};
use axum::body::Bytes;
use axum::extract::{DefaultBodyLimit, Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};
use std::time::Instant;

const MAX_AUDIO_BYTES: usize = 25 * 1024 * 1024;
const MAX_TEST_AUDIO_BYTES: usize = 1_100_000;
const AUDIO_BODY_LIMIT: usize = 26 * 1024 * 1024;

#[derive(Default)]
pub struct InstallSlot {
    pub job: Option<install::InstallJobState>,
    pub uninstalling: bool,
    pub generation: u64,
}

#[derive(Clone, Default)]
pub struct SpeechState {
    pub install: Arc<Mutex<InstallSlot>>,
    pub probing: Arc<AtomicBool>,
    pub nvidia_cache: Arc<tokio::sync::Mutex<Option<(Instant, Option<gpu::NvidiaGpu>)>>>,
}

pub fn routes() -> Router<Server> {
    let audio_routes = Router::new()
        .route("/api/speech/test", post(post_test))
        .route("/api/speech/transcribe", post(post_transcribe))
        .route("/api/speech/voice-message", post(voice::post_voice_message))
        .method_not_allowed_fallback(crate::static_files::unmatched_req)
        .layer(DefaultBodyLimit::max(AUDIO_BODY_LIMIT));

    Router::new()
        .route("/api/speech/status", get(get_status))
        .route("/api/speech/install", post(post_install))
        .route("/api/speech/uninstall", post(post_uninstall))
        .route("/api/speech/gpu", post(post_gpu))
        .route("/api/speech/gpu/check", post(post_gpu_check))
        .route("/api/speech/voice-learn", post(voice::post_voice_learn))
        .merge(audio_routes)
}

fn err_resp(status: StatusCode, msg: impl Into<String>) -> Response {
    (status, Json(json!({ "ok": false, "error": msg.into() }))).into_response()
}

fn valid_lang(lang: &str) -> bool {
    lang == "auto" || (lang.len() == 2 && lang.bytes().all(|b| b.is_ascii_lowercase()))
}

async fn full_whisper_status(s: &Server) -> Value {
    let mut status = install::get_whisper_status(&s.speech, &s.home);
    let model = catalog::installed_model(&s.home);
    let model_path = if status["ready"] == true {
        model.map(|m| catalog::whisper_model_dir(&s.home).join(m.file))
    } else {
        None
    };
    let gpu = gpu::whisper_gpu_status(&s.speech, &s.home, model_path.as_deref()).await;
    if let Some(obj) = status.as_object_mut() {
        obj.insert("gpu".into(), gpu);
    }
    status
}

async fn get_status(State(s): State<Server>) -> Response {
    api::ok(full_whisper_status(&s).await).into_response()
}

async fn post_install(State(s): State<Server>, body: Bytes) -> Response {
    let parsed: Value = serde_json::from_slice(&body).unwrap_or_else(|_| json!({}));
    let build = match parsed.get("build") {
        None => None,
        Some(Value::String(b)) if b == "cpu" || b == "cuda" => Some(b.as_str()),
        Some(_) => return err_resp(StatusCode::BAD_REQUEST, "build must be cpu or cuda"),
    };

    if build == Some("cuda") {
        let gpu = gpu::whisper_gpu_status(&s.speech, &s.home, None).await;
        if gpu["installedBuild"] != "cuda" && gpu["cudaBuild"].is_null() {
            return err_resp(
                StatusCode::CONFLICT,
                "No NVIDIA GPU with CUDA 12.4 or newer was found on this host",
            );
        }
    }

    let model = parsed.get("model").and_then(Value::as_str);
    match install::start_whisper_install(&s.speech, &s.home, model, build) {
        Ok(job) => api::ok(json!(job)).into_response(),
        Err(e) => err_resp(StatusCode::CONFLICT, e),
    }
}

async fn post_uninstall(State(s): State<Server>, body: Bytes) -> Response {
    let parsed: Value = if body.is_empty() {
        json!({})
    } else {
        serde_json::from_slice(&body).unwrap_or_else(|_| json!({}))
    };
    let expected_model = match parsed.get("expectedModel") {
        None | Some(Value::Null) => None,
        Some(Value::String(id)) if !id.is_empty() => Some(id.as_str()),
        Some(_) => {
            return err_resp(
                StatusCode::BAD_REQUEST,
                "expectedModel must be a non-empty string",
            )
        }
    };
    match install::uninstall_whisper_expected(&s.speech, &s.home, expected_model) {
        Ok(()) => api::ok(full_whisper_status(&s).await).into_response(),
        Err(e) => err_resp(StatusCode::CONFLICT, e),
    }
}

async fn post_gpu(State(s): State<Server>, body: Bytes) -> Response {
    let parsed: Value = serde_json::from_slice(&body).unwrap_or_else(|_| json!({}));
    let Some(use_gpu) = parsed.get("useGpu").and_then(Value::as_bool) else {
        return err_resp(StatusCode::BAD_REQUEST, "useGpu must be true or false");
    };
    gpu::set_gpu_preference(&s.home, use_gpu);
    api::ok(full_whisper_status(&s).await).into_response()
}

async fn post_gpu_check(State(s): State<Server>) -> Response {
    if install::is_busy(&s.speech) {
        return err_resp(StatusCode::CONFLICT, "An install is running");
    }
    let platform = catalog::current_platform();
    let binary = catalog::find_whisper_binary(&s.home, platform);
    let model = catalog::installed_model(&s.home);
    let (Some(binary), Some(model)) = (binary, model) else {
        return err_resp(
            StatusCode::CONFLICT,
            "Whisper is not installed on this host",
        );
    };
    let model_path = catalog::whisper_model_dir(&s.home).join(model.file);
    gpu::spawn_probe_whisper_backend(s.speech.clone(), (*s.home).clone(), binary, model_path);
    api::ok(full_whisper_status(&s).await).into_response()
}

async fn post_test(
    State(s): State<Server>,
    Query(q): Query<HashMap<String, String>>,
    body: Bytes,
) -> Response {
    let lang = q.get("lang").map(String::as_str).unwrap_or("vi");
    if !valid_lang(lang) {
        return err_resp(StatusCode::BAD_REQUEST, "invalid lang");
    }
    let device = q.get("device").map(String::as_str).unwrap_or("default");
    if device != "default" && device != "cpu" {
        return err_resp(StatusCode::BAD_REQUEST, "device must be default or cpu");
    }
    if body.is_empty() {
        return err_resp(StatusCode::BAD_REQUEST, "empty audio");
    }
    if body.len() > MAX_TEST_AUDIO_BYTES {
        return err_resp(
            StatusCode::PAYLOAD_TOO_LARGE,
            "A test can be at most 30 seconds",
        );
    }
    let status = install::get_whisper_status(&s.speech, &s.home);
    let model = catalog::installed_model(&s.home);
    let Some(model) = model.filter(|_| status["ready"] == true) else {
        return err_resp(
            StatusCode::CONFLICT,
            "Whisper is not installed on this host",
        );
    };
    match transcribe::transcribe_test(&s.home, &body, lang, device == "cpu").await {
        Ok(out) => {
            let gpu_st = gpu::whisper_gpu_status(&s.speech, &s.home, None).await;
            let dev = if out.ran_on == "gpu" {
                gpu_st["device"].clone()
            } else {
                Value::Null
            };
            api::ok(json!({
                "text": out.text,
                "ms": out.ms,
                "ranOn": out.ran_on,
                "backend": out.backend,
                "fellBack": out.fell_back,
                "model": model.label,
                "device": dev,
            }))
            .into_response()
        }
        Err(e) => err_resp(StatusCode::INTERNAL_SERVER_ERROR, e),
    }
}

async fn post_transcribe(
    State(s): State<Server>,
    Query(q): Query<HashMap<String, String>>,
    body: Bytes,
) -> Response {
    let lang = q.get("lang").map(String::as_str).unwrap_or("vi");
    if !valid_lang(lang) {
        return err_resp(StatusCode::BAD_REQUEST, "invalid lang");
    }
    if body.is_empty() {
        return err_resp(StatusCode::BAD_REQUEST, "empty audio");
    }
    if body.len() > MAX_AUDIO_BYTES {
        return err_resp(StatusCode::PAYLOAD_TOO_LARGE, "audio too long");
    }
    let status = install::get_whisper_status(&s.speech, &s.home);
    if status["ready"] != true {
        return err_resp(
            StatusCode::CONFLICT,
            "Whisper is not installed on this host",
        );
    }
    match transcribe::transcribe_wav(&s.home, &body, lang, None).await {
        Ok(out) => api::ok(json!(out)).into_response(),
        Err(e) => err_resp(StatusCode::INTERNAL_SERVER_ERROR, e),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gpu_parsers_match_reference() {
        assert_eq!(gpu::parse_cuda_version("| CUDA Version: 12.4 |"), Some((12, 4)));
        assert_eq!(gpu::parse_cuda_version("| CUDA UMD Version: 13.3 |"), Some((13, 3)));
        assert!(gpu::cuda_at_least((12, 4), (12, 4)));
        assert!(!gpu::cuda_at_least((12, 3), (12, 4)));
        assert_eq!(
            gpu::parse_gpu_query("NVIDIA GeForce RTX 4070, 560.70\n"),
            Some(("NVIDIA GeForce RTX 4070".into(), "560.70".into()))
        );
        assert_eq!(
            gpu::parse_whisper_backend("whisper_backend_init_gpu: using CUDA0 backend\nDevice 0: NVIDIA RTX 4070, compute capability 8.9"),
            Some(("cuda".into(), Some("NVIDIA RTX 4070".into())))
        );
        assert_eq!(
            gpu::parse_whisper_backend("whisper_backend_init_gpu: no GPU found"),
            Some(("none".into(), None))
        );
    }

    #[test]
    fn voice_word_change_and_rewrite_guard() {
        assert!(!voice::is_learnable_edit("hello world", "hello world"));
        assert!(voice::is_learnable_edit(
            "fix the bug in hồ nô router right now please",
            "fix the bug in Hono router right now please"
        ));
        assert!(!voice::looks_rewritten("hồ nô router", "Hono router"));
        assert!(voice::looks_rewritten(
            "check status",
            "here is a completely unrelated essay with many brand new words invented by the model"
        ));
    }
}
