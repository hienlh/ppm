//! Voice replies (TS `src/services/text-to-speech/` and `routes/speech-voice-reply.ts`): an answer read aloud on this
//! host with sherpa-onnx and Supertonic 3. This part is the engine, its install, the `voice_reply` settings row and
//! Settings → Voice's routes (status, Install, Remove, Listen). Reading a chat's answers (`/voice-replies*`) comes next.
pub(crate) mod catalog;
pub(crate) mod ffi;
pub(crate) mod install;
pub(crate) mod layout;
pub(crate) mod pauses;
pub(crate) mod runner;
pub(crate) mod settings;
pub(crate) mod synth;

use super::err_resp;
use crate::{api, Server};
use axum::body::Bytes;
use axum::extract::State;
use axum::http::{header, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::Router;
use serde_json::{json, Value};
use std::path::Path;

/// Free memory a reading needs: the model and ONNX Runtime hold ~450 MB while it runs.
const SYNTH_NEEDS_MB: i64 = 600;

/// The sentence Listen reads, per language; any other language hears the English one.
fn preview_text(lang: &str) -> Option<&'static str> {
    match lang {
        "vi" => Some("Dạ, em đã xem xong rồi ạ. Anh cần em làm gì thêm thì cứ nói em nhé."),
        "en" => Some("Hi, I've finished checking everything. Just tell me if you need anything else."),
        _ => None,
    }
}

/// Too little memory for a speech process: a reading would push the host into swap or the OOM killer.
pub(crate) fn memory_too_low() -> bool {
    let commit = crate::metrics::read_system_commit();
    crate::metrics::commit_exhausted(commit.as_ref()) || commit.is_some_and(|c| c.free_mb < SYNTH_NEEDS_MB)
}

pub(crate) fn ffmpeg_available() -> bool {
    crate::media_h264::find_ffmpeg_binary("ffmpeg").is_some()
}

fn status_view(home: &Path, slot: &install::JobSlot, settings: Value) -> Value {
    let mut view = install::status(home, slot, crate::speech::catalog::current_platform(), crate::speech::catalog::current_arch());
    view["voices"] = json!(catalog::VOICES);
    view["restrictions"] = json!(catalog::RESTRICTIONS);
    view["ffmpeg"] = json!(ffmpeg_available());
    view["settings"] = settings;
    view
}

async fn read_settings(s: &Server) -> Result<Value, api::Failure> {
    api::db(s.clone(), |db| Ok(settings::read(db))).await
}

async fn current_status(s: &Server) -> Response {
    match read_settings(s).await {
        Ok(settings) => api::ok(status_view(&s.home, &s.speech.tts_job, settings)).into_response(),
        Err(e) => e.into_response(),
    }
}

fn body_object(body: &Bytes) -> Value {
    serde_json::from_slice::<Value>(body).ok().filter(Value::is_object).unwrap_or_else(|| json!({}))
}

async fn get_status(State(s): State<Server>) -> Response {
    current_status(&s).await
}

async fn post_install(State(s): State<Server>, body: Bytes) -> Response {
    let body = body_object(&body);
    let model = body["model"].as_str().unwrap_or(catalog::MODEL_ID).to_owned();
    // 409 for both: a license not yet accepted, or an install already running / no library here.
    match install::start(&s.home, &s.speech.tts_job, &model, body["acceptLicense"] == true, Default::default()) {
        Ok(_) => current_status(&s).await,
        Err(e) => err_resp(StatusCode::CONFLICT, e.message()),
    }
}

async fn post_uninstall(State(s): State<Server>) -> Response {
    match install::uninstall(&s.home, &s.speech.tts_job) {
        Ok(()) => current_status(&s).await,
        Err(e) => err_resp(StatusCode::CONFLICT, e),
    }
}

async fn get_settings(State(s): State<Server>) -> Response {
    match read_settings(&s).await {
        Ok(v) => api::ok(v).into_response(),
        Err(e) => e.into_response(),
    }
}

async fn put_settings(State(s): State<Server>, body: Bytes) -> Response {
    let Some(body) = serde_json::from_slice::<Value>(&body).ok().filter(Value::is_object) else {
        return err_resp(StatusCode::BAD_REQUEST, "expected a JSON object");
    };
    let patch = settings::patch_of(&body);
    match api::db(s.clone(), move |db| Ok(settings::update(db, &patch)?)).await {
        Ok(v) => api::ok(v).into_response(),
        Err(e) => e.into_response(),
    }
}

/// `POST /api/speech/tts/preview { sid?, speed?, quality?, lang? }` → `audio/wav`: the fixed sentence in that voice.
/// Nothing the user wrote is read here.
async fn post_preview(State(s): State<Server>, body: Bytes) -> Response {
    let body = body_object(&body);
    if !install::installed(&s.home) {
        return err_resp(StatusCode::CONFLICT, "Voice replies are not installed on this host");
    }
    // One Listen at a time, behind no queue of others: each is a ~450 MB process for up to 90 s.
    if runner::busy() {
        return err_resp(StatusCode::CONFLICT, "A voice is already being read on this host; try again in a moment");
    }
    if tokio::task::spawn_blocking(memory_too_low).await.unwrap_or(false) {
        return err_resp(StatusCode::SERVICE_UNAVAILABLE, "The machine is out of memory; Listen can wait");
    }
    let stored = match read_settings(&s).await {
        Ok(v) => v,
        Err(e) => return e.into_response(),
    };
    let mut merged = stored;
    for (k, v) in body.as_object().into_iter().flatten() {
        merged[k] = v.clone();
    }
    let chosen = settings::normalize(&merged);
    let lang = body["lang"].as_str().filter(|l| catalog::is_spoken_language(l) && preview_text(l).is_some()).unwrap_or("en");
    let tmp = catalog::tmp_dir(&s.home);
    if let Err(e) = std::fs::create_dir_all(&tmp) {
        return err_resp(StatusCode::INTERNAL_SERVER_ERROR, e.to_string());
    }
    let out = tmp.join(format!("preview-{}.wav", &uuid::Uuid::new_v4().simple().to_string()[..8]));
    let req = synth::Request {
        lib_dir: catalog::lib_dir(&s.home),
        model_dir: catalog::model_dir(&s.home),
        text: preview_text(lang).unwrap().into(),
        lang: lang.into(),
        sid: chosen["sid"].as_i64().unwrap_or(0) as i32,
        speed: chosen["speed"].as_f64().unwrap_or(1.0) as f32,
        steps: settings::steps(&chosen),
        num_threads: 4,
        out_path: out.clone(),
        stream: false,
        max_chunk_chars: None,
    };
    let res = runner::run(&req, Default::default()).await;
    let wav = match res.error() {
        Some(e) => Err(e.to_owned()),
        None => std::fs::read(&out).map_err(|e| e.to_string()),
    };
    let _ = std::fs::remove_file(&out);
    match wav {
        Ok(bytes) => ([(header::CONTENT_TYPE, "audio/wav"), (header::CACHE_CONTROL, "no-store")], bytes).into_response(),
        Err(e) => err_resp(StatusCode::INTERNAL_SERVER_ERROR, e),
    }
}

/// Reading a chat's answers aloud is the next part of voice replies; until then these answer in TS's shape.
fn not_yet() -> Response {
    err_resp(StatusCode::NOT_IMPLEMENTED, "Reading answers aloud is not available in this build yet")
}

pub(super) fn routes() -> Router<Server> {
    Router::new()
        .route("/api/speech/tts/status", get(get_status))
        .route("/api/speech/tts/install", post(post_install))
        .route("/api/speech/tts/uninstall", post(post_uninstall))
        .route("/api/speech/tts/preview", post(post_preview))
        .route("/api/speech/voice-reply-settings", get(get_settings).put(put_settings))
        .route("/api/speech/voice-replies", get(|| async { api::ok(json!({})).into_response() }))
        .route("/api/speech/voice-replies/speak", post(|| async { not_yet() }))
}
