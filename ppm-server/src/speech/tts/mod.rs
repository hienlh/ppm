//! Voice replies (TS `src/services/text-to-speech/` and `routes/speech-voice-reply.ts`): an answer read aloud on this
//! host with sherpa-onnx and Supertonic 3. This part is the engine, its install, the `voice_reply` settings row and
//! Settings → Voice's routes (status, Install, Remove, Listen), and Listen on a chat's answers (`/voice-replies*`, made
//! by [`crate::speech::voice_reply`]), followed piece by piece while it is read (`/voice-replies/stream/{id}`).
pub(crate) mod catalog;
pub(crate) mod choice;
pub(crate) mod ffi;
pub(crate) mod install;
pub(crate) mod korva;
pub(crate) mod layout;
pub(crate) mod lease;
pub(crate) mod pauses;
pub(crate) mod runner;
pub(crate) mod settings;
pub(crate) mod synth;
pub(crate) mod txn;
pub(crate) mod vieneu;

use super::err_resp;
use crate::{api, Server};
use axum::body::Bytes;
use axum::extract::{Path as UrlPath, Query, State};
use axum::http::{header, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::Router;
use serde_json::{json, Value};
use std::path::Path;

/// The sentence Listen reads, per language; any other language hears the English one.
fn preview_text(lang: &str) -> Option<&'static str> {
    match lang {
        "vi" => Some("Dạ, em đã xem xong rồi ạ. Anh cần em làm gì thêm thì cứ nói em nhé."),
        "en" => Some("Hi, I've finished checking everything. Just tell me if you need anything else."),
        _ => None,
    }
}

/// Too little memory for a speech process of a model needing `needs_mb` (Supertonic 3: 600, its model and ONNX Runtime
/// hold ~450 MB while it runs): a reading would push the host into swap or the OOM killer.
pub(crate) fn memory_too_low(needs_mb: i64) -> bool {
    let commit = crate::metrics::read_system_commit();
    crate::metrics::commit_exhausted(commit.as_ref()) || commit.is_some_and(|c| c.free_mb < needs_mb)
}

pub(crate) fn ffmpeg_available() -> bool {
    crate::media_h264::find_ffmpeg_binary("ffmpeg").is_some()
}

fn status_view(home: &Path, slot: &install::JobSlot, settings: Value) -> Value {
    let mut view = install::status(home, slot, crate::speech::catalog::current_platform(), crate::speech::catalog::current_arch(), &settings, catalog::vnni_supported());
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

/// What `POST /api/speech/tts/uninstall` removes. Exactly `{}` (what clients from before ppm/177 send: everything, only
/// while Supertonic 3 is all that is installed), `{ "model": <a catalog id> }` or `{ "all": true }`; anything else
/// (bad JSON, an array, `null`s, `false`, an unknown id, both keys) is refused, never read as "everything".
fn removal_of(body: &[u8]) -> Result<install::Removal, String> {
    let bad = || "expected {}, {\"model\": <id>} or {\"all\": true}".to_string();
    let Ok(Value::Object(o)) = serde_json::from_slice::<Value>(body) else { return Err(bad()) };
    match (o.len(), o.get("model"), o.get("all")) {
        (0, _, _) => Ok(install::Removal::Unnamed),
        (1, _, Some(Value::Bool(true))) => Ok(install::Removal::All),
        (1, Some(Value::String(id)), _) => catalog::model(id).map(install::Removal::Model).ok_or_else(|| format!("unknown voice model: {id}")),
        _ => Err(bad()),
    }
}

async fn post_uninstall(State(s): State<Server>, body: Bytes) -> Response {
    let what = match removal_of(&body) {
        Ok(w) => w,
        Err(e) => return err_resp(StatusCode::BAD_REQUEST, e),
    };
    match install::uninstall(&s.home, &s.speech.tts_job, what) {
        Ok(()) => current_status(&s).await,
        Err(e) => err_resp(StatusCode::CONFLICT, e.message()),
    }
}

/// The 409 Listen and the preview answer when no model is installed, with the reason a client can branch on.
fn not_installed() -> Response {
    (StatusCode::CONFLICT, axum::Json(json!({"ok": false, "error": "Voice replies are not installed on this host", "reason": "not_installed"}))).into_response()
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
    let settles = patch.contains_key("enabled");
    let saved = api::db(s.clone(), move |db| {
        let next = settings::update(db, &patch)?;
        // The switch is also the feature question's answer, as a switch saved in Settings → Tools is.
        let settled = settles && crate::bootstrap::choices::settle_decided_in_settings(db)?;
        Ok((next, settled))
    })
    .await;
    match saved {
        Ok((v, settled)) => {
            if settled {
                let _ = s.events.send(json!({"type": "feature-intros:changed", "change": "settings"}).to_string());
            }
            api::ok(v).into_response()
        }
        Err(e) => e.into_response(),
    }
}

/// `POST /api/speech/tts/preview { sid?, speed?, quality?, lang? }` → `audio/wav`: the fixed sentence in that voice.
/// Nothing the user wrote is read here.
async fn post_preview(State(s): State<Server>, body: Bytes) -> Response {
    let body = body_object(&body);
    if !install::installed(&s.home) {
        return not_installed();
    }
    // One Listen at a time, behind no queue of others: each is a ~450 MB process for up to 90 s.
    if runner::busy() {
        return err_resp(StatusCode::CONFLICT, "A voice is already being read on this host; try again in a moment");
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
    // The model and voice replies read with before any language is known.
    let home = s.home.clone();
    let installed = tokio::task::spawn_blocking(move || install::installed_models(&home)).await.unwrap_or_default();
    let Some(reads) = choice::default_reads(&chosen, &installed, catalog::vnni_supported()) else { return not_installed() };
    let needs = reads.model.needs_mb;
    if tokio::task::spawn_blocking(move || memory_too_low(needs)).await.unwrap_or(false) {
        return err_resp(StatusCode::SERVICE_UNAVAILABLE, "The machine is out of memory; Listen can wait");
    }
    let lang = body["lang"].as_str().filter(|l| reads.model.speaks(l) && preview_text(l).is_some()).unwrap_or("en");
    let _lease = lease::take(reads.model.components);
    let tmp = catalog::tmp_dir(&s.home);
    if let Err(e) = std::fs::create_dir_all(&tmp) {
        return err_resp(StatusCode::INTERNAL_SERVER_ERROR, e.to_string());
    }
    let out = tmp.join(format!("preview-{}.wav", &uuid::Uuid::new_v4().simple().to_string()[..8]));
    let req = synth::Request::for_model(
        reads.model,
        &|id| catalog::component_dir(&s.home, id),
        synth::Reading { text: preview_text(lang).unwrap(), lang, sid: reads.sid as u32, speed: chosen["speed"].as_f64().unwrap_or(1.0) as f32, steps: settings::steps(&chosen, reads.model), out_path: out.clone(), stream: false },
    );
    let timeout = Some(runner::SYNTH_TIMEOUT * reads.model.timeout_factor);
    let memory = Some(runner::MemoryGate::of(reads.model, None));
    let res = runner::run(&req, runner::RunOptions { timeout, memory_max_mb: runner::memory_max_mb(reads.model), memory, ..Default::default() }).await;
    let wav = match res.error() {
        // Memory ran short while it waited for the queue: the same answer as the check above.
        Some(runner::OUT_OF_MEMORY) => return err_resp(StatusCode::SERVICE_UNAVAILABLE, "The machine is out of memory; Listen can wait"),
        Some(e) => Err(e.to_owned()),
        None => std::fs::read(&out).map_err(|e| e.to_string()),
    };
    let _ = std::fs::remove_file(&out);
    match wav {
        Ok(bytes) => ([(header::CONTENT_TYPE, "audio/wav"), (header::CACHE_CONTROL, "no-store")], bytes).into_response(),
        Err(e) => err_resp(StatusCode::INTERNAL_SERVER_ERROR, e),
    }
}

/// The most an answer sent to Listen may hold (UTF-16 units, as TS counts): the text key is worked out from all of it.
const MAX_ANSWER_BODY_CHARS: usize = 400_000;

/// `GET /api/speech/voice-replies?session=<id>`: the session's voice replies by key, for the chat's players.
async fn get_voice_replies(State(s): State<Server>, Query(q): Query<std::collections::HashMap<String, String>>) -> Response {
    let session = q.get("session").cloned().unwrap_or_default();
    if session.is_empty() {
        return err_resp(StatusCode::BAD_REQUEST, "session is required");
    }
    let home = s.home.clone();
    let stored = tokio::task::spawn_blocking(move || crate::speech::voice_reply::index::read(&home, &session)).await.unwrap_or_default();
    api::ok(json!(stored)).into_response()
}

/// A turn id Listen may key a reply by (TS `/^[\w:.-]{1,200}$/`).
fn turn_id_ok(id: &str) -> bool {
    (1..=200).contains(&id.len()) && id.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b':' | b'.' | b'-'))
}

/// `POST /api/speech/voice-replies/speak { session, text, turnId? }` → `{ entry, keys }` for an answer that already has
/// its reply, else `{ streamId, keys }` at once: Listen. The reply is then read piece by piece and followed at
/// `GET /voice-replies/stream/<streamId>`, so the first sentence plays while the rest is still being made; it is stored
/// under the answer's keys as before.
async fn post_speak(State(s): State<Server>, body: Bytes) -> Response {
    use crate::speech::voice_reply::{events, index, speak};
    let body = body_object(&body);
    let session = body["session"].as_str().unwrap_or("").to_owned();
    let text = body["text"].as_str().unwrap_or("").to_owned();
    if !index::is_session_id(&session) {
        return err_resp(StatusCode::BAD_REQUEST, "session is required");
    }
    if text.chars().all(events::is_js_space) {
        return err_resp(StatusCode::BAD_REQUEST, "text is required");
    }
    if text.encode_utf16().count() > MAX_ANSWER_BODY_CHARS {
        return err_resp(StatusCode::PAYLOAD_TOO_LARGE, "This answer is too long to read aloud");
    }
    let turn_id = body["turnId"].as_str().filter(|t| turn_id_ok(t)).map(str::to_owned);
    // The one refusal known before the answer's language is: nothing installed. Every later one (a language no
    // installed model reads) ends the stream with `{ error, status: 422, reason, lang }`.
    if !install::installed(&s.home) {
        return not_installed();
    }
    // Keyed by the whole answer, as the chat works its key out; only the part that is read is cut.
    let keys = events::keys_of(&text, None, turn_id.as_deref());
    if let Some(entry) = speak::existing(&s, &session, &keys).await {
        return api::ok(json!({"entry": entry, "keys": keys})).into_response();
    }
    // Auto-listen may be reading this very answer, or another device pressed first: one stream.
    let job = speak::Job { session_id: session, answer: text, keys: keys.clone(), source: "ws", anchor: None, requested: true };
    let (stream, _) = speak::start(&s, job, Default::default());
    api::ok(json!({"streamId": stream.id, "keys": keys})).into_response()
}

/// A stream id as [`crate::speech::voice_reply::stream`] makes them (TS `/^[0-9a-f-]{36}$/`).
fn stream_id_ok(id: &str) -> bool {
    id.len() == 36 && id.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f' | b'-'))
}

/// `GET /api/speech/voice-replies/stream/<id>` → `application/x-ndjson`: every piece read so far, then each new one as it
/// is read (`{ pcm: base64 16-bit mono, sr }`), then `{ done: entry, keys }` or `{ error, status }`. A client that stops
/// listening never stops the reading. No idle cut: before the first piece it waits for Haiku and for any reading queued
/// ahead (up to 90 s each).
async fn get_stream(UrlPath(id): UrlPath<String>) -> Response {
    if !stream_id_ok(&id) {
        return err_resp(StatusCode::NOT_FOUND, "unknown stream");
    }
    let rx = crate::speech::voice_reply::stream::follow(&id);
    let lines = futures_util::stream::unfold(rx, |mut rx| async move {
        let event = rx.recv().await?;
        Some((Ok::<_, std::convert::Infallible>(Bytes::from(format!("{}\n", event.line()))), rx))
    });
    (
        [
            (header::CONTENT_TYPE, "application/x-ndjson; charset=utf-8"),
            // Proxies (a Cloudflare tunnel, nginx) must pass each line on as it comes.
            (header::CACHE_CONTROL, "no-cache, no-transform"),
            (header::HeaderName::from_static("x-accel-buffering"), "no"),
        ],
        axum::body::Body::from_stream(lines),
    )
        .into_response()
}

pub(super) fn routes() -> Router<Server> {
    Router::new()
        .route("/api/speech/tts/status", get(get_status))
        .route("/api/speech/tts/install", post(post_install))
        .route("/api/speech/tts/uninstall", post(post_uninstall))
        .route("/api/speech/tts/preview", post(post_preview))
        .route("/api/speech/voice-reply-settings", get(get_settings).put(put_settings))
        .route("/api/speech/voice-replies", get(get_voice_replies))
        .route("/api/speech/voice-replies/speak", post(post_speak))
        .route("/api/speech/voice-replies/stream/{id}", get(get_stream))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::speech::voice_reply::stream::{self, Outcome};

    async fn text(r: Response) -> String {
        String::from_utf8(axum::body::to_bytes(r.into_body(), 1 << 20).await.unwrap().to_vec()).unwrap()
    }

    #[tokio::test]
    async fn a_reading_is_followed_as_ndjson_lines_and_an_id_of_another_shape_is_404() {
        assert_eq!(get_stream(UrlPath("../../etc".into())).await.status(), StatusCode::NOT_FOUND);
        assert_eq!(get_stream(UrlPath("0000000A-0000-0000-0000-000000000000".into())).await.status(), StatusCode::NOT_FOUND);
        let (reading, _) = stream::start(&uuid::Uuid::new_v4().to_string(), "text:route", |sink| async move {
            sink.chunk(vec![1, 0], 24_000);
            Outcome::Failed { status: 503, message: "The answer could not be read aloud".into() }
        });
        reading.wait().await;
        let r = get_stream(UrlPath(reading.id.clone())).await;
        assert_eq!(r.status(), StatusCode::OK);
        assert_eq!(r.headers()[header::CONTENT_TYPE], "application/x-ndjson; charset=utf-8");
        assert_eq!(r.headers()[header::CACHE_CONTROL], "no-cache, no-transform");
        assert_eq!(r.headers()["x-accel-buffering"], "no");
        assert_eq!(text(r).await, "{\"pcm\":\"AQA=\",\"sr\":24000}\n{\"error\":\"The answer could not be read aloud\",\"status\":503}\n");
        // A well-formed id nobody is reading: one line saying so, as TS answers.
        let gone = get_stream(UrlPath("00000000-0000-0000-0000-000000000000".into())).await;
        assert_eq!(gone.status(), StatusCode::OK);
        assert_eq!(text(gone).await, "{\"error\":\"This reply is no longer being read\",\"status\":404}\n");
    }

    #[tokio::test]
    async fn listen_with_nothing_installed_is_refused_before_any_stream_with_its_reason() {
        let dir = tempfile::tempdir().unwrap();
        let s = crate::test_server(dir.path().join("home"));
        let mut events = s.events.subscribe();
        let body = Bytes::from(json!({"session": uuid::Uuid::new_v4().to_string(), "text": "Version 2 shipped."}).to_string());
        let r = post_speak(State(s.clone()), body).await;
        assert_eq!(r.status(), StatusCode::CONFLICT);
        let v: Value = serde_json::from_str(&text(r).await).unwrap();
        assert_eq!((v["reason"].as_str(), v["error"].as_str()), (Some("not_installed"), Some("Voice replies are not installed on this host")));
        assert!(events.try_recv().is_err(), "no stream was started");
    }

    #[tokio::test]
    async fn uninstall_takes_a_model_or_all_and_never_reads_an_unknown_model_as_everything() {
        let _serial = runner::TEST_SERIAL.lock().await;
        let dir = tempfile::tempdir().unwrap();
        let s = crate::test_server(dir.path().join("home"));
        install::fake_install(&s.home);
        std::fs::write(catalog::license_file(&s.home), br#"{"supertonic-3":{"at":"x"}}"#).unwrap();
        std::fs::write(catalog::manifest_file(&s.home), br#"{"models":["supertonic-3"]}"#).unwrap();
        // Every file under the voice folder with its bytes: a refused body must change none of them.
        fn snapshot(dir: &std::path::Path) -> Vec<(String, Vec<u8>)> {
            let mut out = Vec::new();
            for e in std::fs::read_dir(dir).unwrap() {
                let p = e.unwrap().path();
                if p.is_dir() {
                    out.extend(snapshot(&p).into_iter().map(|(n, b)| (format!("{}/{n}", p.file_name().unwrap().to_string_lossy()), b)));
                } else {
                    out.push((p.file_name().unwrap().to_string_lossy().into_owned(), std::fs::read(&p).unwrap()));
                }
            }
            out.sort();
            out
        }
        let before = snapshot(&catalog::tts_dir(&s.home));
        for body in [
            &br#"{"model":"nope"}"#[..],
            br#"{"model":7}"#,
            br#"{"model":null}"#,
            br#"{"all":false}"#,
            br#"{"all":"true"}"#,
            br#"{"all":true,"model":"nope"}"#,
            br#"{"all":true,"model":"supertonic-3"}"#,
            br#"{"other":1}"#,
            br#"[]"#,
            br#"null"#,
            br#"{cut"#,
            b"",
        ] {
            let r = post_uninstall(State(s.clone()), Bytes::from_static(body)).await;
            assert_eq!(r.status(), StatusCode::BAD_REQUEST, "{}", String::from_utf8_lossy(body));
            assert_eq!(snapshot(&catalog::tts_dir(&s.home)), before, "{} removed nothing", String::from_utf8_lossy(body));
        }
        // The body older web and Android clients send, with Supertonic all there is: everything goes, as before.
        assert_eq!(post_uninstall(State(s.clone()), Bytes::from_static(b"{}")).await.status(), StatusCode::OK);
        assert!(!install::installed(&s.home));
        install::fake_install(&s.home);
        assert_eq!(post_uninstall(State(s.clone()), Bytes::from_static(br#"{"model":"supertonic-3"}"#)).await.status(), StatusCode::OK);
        assert!(!catalog::tts_dir(&s.home).exists());
        install::fake_install(&s.home);
        assert_eq!(post_uninstall(State(s.clone()), Bytes::from_static(br#"{"all":true}"#)).await.status(), StatusCode::OK);
        assert!(!catalog::tts_dir(&s.home).exists());
    }

    #[tokio::test]
    async fn saving_the_auto_listen_switch_answers_its_feature_question_and_other_fields_do_not() {
        let dir = tempfile::tempdir().unwrap();
        let s = crate::test_server(dir.path().join("home"));
        let mut events = s.events.subscribe();
        let intro = |s: Server| async move {
            api::db(s, |db| crate::bootstrap::choices::read(db, "feature_intros")).await.unwrap()["voice-replies-2026-12"].clone()
        };
        assert_eq!(put_settings(State(s.clone()), Bytes::from_static(br#"{"speed":1.1}"#)).await.status(), StatusCode::OK);
        assert!(intro(s.clone()).await["answer"].is_null(), "only the switch answers it");
        assert_eq!(put_settings(State(s.clone()), Bytes::from_static(br#"{"enabled":true}"#)).await.status(), StatusCode::OK);
        let state = intro(s.clone()).await;
        assert_eq!((state["answer"].as_str(), state["via"].as_str()), (Some("on"), Some("settings")));
        let mut told = false;
        while let Ok(e) = events.try_recv() {
            told |= e.contains("feature-intros:changed");
        }
        assert!(told, "browsers are told the question is answered");
    }
}
