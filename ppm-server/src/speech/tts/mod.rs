//! Voice replies (TS `text-to-speech/`, `voice-reply/`, `server/routes/speech-voice-reply.ts`): an answer read aloud on
//! this host by sherpa-onnx + Supertonic 3 in a bun child per job, stored as an Ogg/Opus voice note. Listen in the chat
//! (`/voice-replies/speak`, streamed piece by piece), auto-listen after a voice message (`follower`), the same voice note
//! on Telegram, and Settings → Voice (install, voice, speed, a fixed sentence to pick a voice by ear).
pub mod audio;
pub mod catalog;
pub mod follower;
pub mod index;
pub mod install;
pub mod paths;
pub mod reply_keys;
pub mod reply_settings;
pub mod runner;
pub mod spoken;
pub mod spoken_strip;
pub mod stream;

use crate::assistant::telegram::ports;
use crate::{api, Server};
use axum::body::Body;
use axum::extract::{Path as UrlPath, Query, State};
use axum::http::{header, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::path::Path;
use stream::{Made, StreamEvent};

/// Text of one answer handed to speech: as much as a reply made by itself reads.
const MAX_LISTEN_CHARS: usize = 12_000;
/// The longest answer text taken at all; the key is the whole of it, never the part that is read.
const MAX_ANSWER_BODY_CHARS: usize = 400_000;
const SETTINGS_KEY: &str = "voice_reply";

/// The sentence "Listen" reads, per language; anything else hears the English one.
fn preview_text(lang: &str) -> Option<&'static str> {
    match lang {
        "vi" => Some("Dạ, em đã xem xong rồi ạ. Anh cần em làm gì thêm thì cứ nói em nhé."),
        "en" => Some("Hi, I've finished checking everything. Just tell me if you need anything else."),
        _ => None,
    }
}

fn ok(data: Value) -> Response {
    Json(json!({"ok": true, "data": data})).into_response()
}
fn fail(status: StatusCode, msg: impl Into<String>) -> Response {
    (status, Json(json!({"ok": false, "error": msg.into()}))).into_response()
}

fn now_ms() -> i64 {
    jiff::Timestamp::now().as_millisecond()
}

fn first_chars(text: &str, max: usize) -> &str {
    text.char_indices().nth(max).map_or(text, |(i, _)| &text[..i])
}

/// The stored settings row, normalized (`readVoiceReplySettings`).
pub async fn read_settings(s: &Server) -> Value {
    let row = api::db(s.clone(), |db| Ok(crate::notifications::read(db, SETTINGS_KEY))).await.ok().flatten();
    reply_settings::normalize(&row.unwrap_or(Value::Null))
}

fn status_view(home: &Path, settings: Value) -> Value {
    let mut v = install::status(home);
    v["voices"] = catalog::voices();
    v["restrictions"] = json!(catalog::OPENRAIL_M_RESTRICTIONS);
    v["ffmpeg"] = json!(audio::ffmpeg().is_some());
    v["settings"] = settings;
    v
}

/// A finished reply, on `/ws/global` and to the Telegram bridge (`emitVoiceReplyReady`).
fn emit_ready(s: &Server, entry: &Value, session: &str, keys: &[String], source: &str, ogg: bool, requested: bool) {
    let mut e = entry.clone();
    e["type"] = json!("voice-reply:ready");
    e["sessionId"] = json!(session);
    e["keys"] = json!(keys);
    e["source"] = json!(source);
    e["telegramReady"] = json!(ogg);
    if requested {
        e["requested"] = json!(true);
    }
    let _ = s.events.send(e.to_string());
    if source == "telegram" && ogg {
        send_to_telegram(entry, session);
    }
}

fn emit_started(s: &Server, session: &str, stream_id: &str, keys: &[String], requested: bool) {
    let mut e = json!({"type": "voice-reply:started", "sessionId": session, "streamId": stream_id, "keys": keys});
    if requested {
        e["requested"] = json!(true);
    }
    let _ = s.events.send(e.to_string());
}

/// `deliverTelegramVoiceReply`: the voice note to every chat the bridge serves for this session.
fn send_to_telegram(entry: &Value, session: &str) {
    let Some(path) = entry["path"].as_str() else { return };
    let bytes = match std::fs::read(path) {
        Ok(b) => b,
        Err(e) => {
            log_warn!("assistant-telegram", "voice reply not sent: its audio could not be read ({e})");
            return;
        }
    };
    let name = Path::new(path).file_name().and_then(|n| n.to_str()).unwrap_or("voice-reply.ogg");
    let caption = reply_settings::caption(entry["lang"].as_str().unwrap_or("en"));
    crate::assistant::telegram::bridge::send_voice_reply_to_session(session, bytes, name, caption);
}

/// Reads `answer` aloud for `session` and stores it under `keys`; the body of every stream (Listen and auto-listen).
async fn make_reply(s: Server, publisher: stream::Publisher, session: String, answer: String, keys: Vec<String>, source: String, requested: bool) -> Made {
    let started = std::time::Instant::now();
    let settings = read_settings(&s).await;
    let hint = spoken::spoken_language_of(&session, now_ms());
    let Some(spoken) = spoken::build(&s, first_chars(&answer, MAX_LISTEN_CHARS), &session, hint.as_deref()).await else {
        return Made::Failed { status: 422, message: "There is nothing in this answer the voice can read".into() };
    };
    let built_ms = started.elapsed().as_millis();
    let first = std::sync::Arc::new(std::sync::Mutex::new(None::<u128>));
    let (first_w, t0) = (first.clone(), started);
    let on_chunk: runner::OnChunk = Box::new(move |pcm, sr| {
        first_w.lock().unwrap().get_or_insert(t0.elapsed().as_millis());
        publisher.chunk(pcm, sr);
    });
    let input = audio::input_for(spoken.text.clone(), spoken.lang.clone(), &settings);
    let Some(a) = audio::synthesize(&s.home, input, Some(on_chunk)).await else {
        return Made::Failed { status: 503, message: "The answer could not be read aloud (the machine is short of memory, or the speech process failed)".into() };
    };
    let entry = json!({
        "path": a.path.to_string_lossy(),
        "durationSec": (a.duration_sec * 10.0).round() / 10.0,
        "lang": spoken.lang,
        "sid": settings["sid"],
        "createdAt": jiff::Timestamp::now().to_string(),
    });
    index::record(&s.home, &session, &keys, &entry);
    // Times and the route only: what was said never goes into the log.
    log_info!(
        "voice-reply",
        "voice reply ready in {} ms (first audio {} ms; text {built_ms} ms via {}, speech {} ms, {} s, {})",
        started.elapsed().as_millis(),
        first.lock().unwrap().map_or("?".into(), |m| m.to_string()),
        spoken.via,
        a.synth_ms,
        entry["durationSec"],
        spoken.lang
    );
    emit_ready(&s, &entry, &session, &keys, &source, a.ogg, requested);
    Made::Reply { entry, keys }
}

async fn get_status(State(s): State<Server>) -> Response {
    let settings = read_settings(&s).await;
    ok(status_view(&s.home, settings))
}

async fn post_install(State(s): State<Server>, body: Option<Json<Value>>) -> Response {
    let body = body.map(|Json(b)| b).unwrap_or(Value::Null);
    let model = body["model"].as_str().unwrap_or(catalog::MODEL_ID).to_owned();
    // 409 for both: a license not yet accepted, or an install already running / no library here.
    match install::start(&s.home, &model, body["acceptLicense"] == true) {
        Ok(()) => get_status(State(s)).await,
        Err(e) => fail(StatusCode::CONFLICT, e),
    }
}

async fn post_uninstall(State(s): State<Server>) -> Response {
    match install::uninstall(&s.home) {
        Ok(()) => get_status(State(s)).await,
        Err(e) => fail(StatusCode::CONFLICT, e),
    }
}

async fn get_settings(State(s): State<Server>) -> Response {
    ok(read_settings(&s).await)
}

async fn put_settings(State(s): State<Server>, body: Option<Json<Value>>) -> Response {
    let Some(Json(body)) = body.filter(|Json(b)| b.is_object()) else {
        return fail(StatusCode::BAD_REQUEST, "expected a JSON object");
    };
    let events = s.events.clone();
    let res = api::db(s.clone(), move |db| {
        let next = reply_settings::merge_patch(&crate::notifications::read(db, SETTINGS_KEY).unwrap_or(Value::Null), &body);
        crate::notifications::write(db, SETTINGS_KEY, &next).map_err(|e| api::Failure(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
        // The switch is also the feature question's answer, as a switch saved in Settings → Tools is.
        if body["enabled"].is_boolean() && crate::bootstrap::choices::settle_decided_in_settings(db)? {
            let _ = events.send(json!({"type": "feature-intros:changed", "change": "settings"}).to_string());
        }
        Ok(next)
    })
    .await;
    match res {
        Ok(next) => ok(next),
        Err(api::Failure(status, msg)) => fail(status, msg),
    }
}

async fn get_replies(State(s): State<Server>, Query(q): Query<HashMap<String, String>>) -> Response {
    match q.get("session").filter(|v| !v.is_empty()) {
        Some(session) => ok(Value::Object(index::read(&s.home, session))),
        None => fail(StatusCode::BAD_REQUEST, "session is required"),
    }
}

fn valid_turn_id(t: &str) -> bool {
    (1..=200).contains(&t.len()) && t.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b':' | b'.' | b'-'))
}

/// `POST /voice-replies/speak { session, text, turnId? }` → `{ entry, keys }` for an answer that already has its reply,
/// else `{ streamId, keys }` at once (Listen).
async fn post_speak(State(s): State<Server>, body: Option<Json<Value>>) -> Response {
    let body = body.map(|Json(b)| b).unwrap_or(Value::Null);
    let session = body["session"].as_str().unwrap_or("").to_owned();
    let text = body["text"].as_str().unwrap_or("").to_owned();
    if !index::valid_session_id(&session) {
        return fail(StatusCode::BAD_REQUEST, "session is required");
    }
    if text.trim().is_empty() {
        return fail(StatusCode::BAD_REQUEST, "text is required");
    }
    if text.encode_utf16().count() > MAX_ANSWER_BODY_CHARS {
        return fail(StatusCode::PAYLOAD_TOO_LARGE, "This answer is too long to read aloud");
    }
    let turn_id = body["turnId"].as_str().filter(|t| valid_turn_id(t));
    if !paths::installed(&s.home) {
        return fail(StatusCode::CONFLICT, "Voice replies are not installed on this host");
    }
    let keys = reply_keys::keys_of(&text, None, turn_id);
    if let Some(entry) = index::existing(&s.home, &session, &keys) {
        return ok(json!({"entry": entry, "keys": keys}));
    }
    // Auto-listen may be reading this very answer, or another device pressed first: one stream.
    let (s2, sess, ks) = (s.clone(), session.clone(), keys.clone());
    let (id, is_new) = stream::start(&session, &reply_keys::key_for_text(&text), move |p| make_reply(s2, p, sess, text, ks, "ws".into(), true));
    if is_new {
        emit_started(&s, &session, &id, &keys, true);
    }
    ok(json!({"streamId": id, "keys": keys}))
}

fn stream_line(e: &StreamEvent) -> String {
    use base64::Engine;
    let v = match e {
        StreamEvent::Chunk { pcm, sample_rate } => json!({"pcm": base64::engine::general_purpose::STANDARD.encode(&**pcm), "sr": sample_rate}),
        StreamEvent::Done { entry, keys } => json!({"done": entry, "keys": keys}),
        StreamEvent::Error { status, message } => json!({"error": message, "status": status}),
    };
    format!("{v}\n")
}

/// `GET /voice-replies/stream/<id>` → ndjson: every piece read so far, then each new one, then the end. A client that
/// stops listening never stops the reading.
async fn get_stream(UrlPath(id): UrlPath<String>) -> Response {
    if id.len() != 36 || !id.bytes().all(|b| b.is_ascii_hexdigit() || b == b'-') {
        return fail(StatusCode::NOT_FOUND, "unknown stream");
    }
    let (so_far, rx) = stream::follow(&id);
    let head = futures_util::stream::iter(so_far.into_iter().map(|e| Ok::<_, std::convert::Infallible>(stream_line(&e))));
    let tail = futures_util::stream::unfold(rx, |rx| async move {
        let mut rx = rx?;
        loop {
            match rx.recv().await {
                Ok(e) => {
                    let line = stream_line(&e);
                    return Some((Ok(line), (!stream::ends(&e)).then_some(rx)));
                }
                Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                Err(_) => return None,
            }
        }
    });
    use futures_util::StreamExt;
    Response::builder()
        .header(header::CONTENT_TYPE, "application/x-ndjson; charset=utf-8")
        // Proxies (a Cloudflare tunnel, nginx) must pass each line on as it comes.
        .header(header::CACHE_CONTROL, "no-cache, no-transform")
        .header("X-Accel-Buffering", "no")
        .body(Body::from_stream(head.chain(tail)))
        .unwrap()
}

/// `POST /tts/preview { sid?, speed?, quality?, lang? }` → audio/wav: the fixed sentence in that voice. Nothing the
/// user wrote is read here.
async fn post_preview(State(s): State<Server>, body: Option<Json<Value>>) -> Response {
    let body = body.map(|Json(b)| b).unwrap_or(json!({}));
    if !paths::installed(&s.home) {
        return fail(StatusCode::CONFLICT, "Voice replies are not installed on this host");
    }
    // One Listen at a time, behind no queue of others: each is a ~450 MB process for up to 90 s.
    if runner::busy() {
        return fail(StatusCode::CONFLICT, "A voice is already being read on this host; try again in a moment");
    }
    if audio::memory_too_low() {
        return fail(StatusCode::SERVICE_UNAVAILABLE, "The machine is out of memory; Listen can wait");
    }
    let mut merged = read_settings(&s).await;
    if let (Some(m), Some(b)) = (merged.as_object_mut(), body.as_object()) {
        for (k, v) in b {
            m.insert(k.clone(), v.clone());
        }
    }
    let settings = reply_settings::normalize(&merged);
    let lang = body["lang"].as_str().filter(|l| reply_settings::is_spoken_language(l) && preview_text(l).is_some()).unwrap_or("en");
    let tmp = paths::tmp_dir(&s.home);
    if let Err(e) = std::fs::create_dir_all(&tmp) {
        return fail(StatusCode::INTERNAL_SERVER_ERROR, e.to_string());
    }
    let id: String = uuid::Uuid::new_v4().simple().to_string().chars().take(8).collect();
    let out = tmp.join(format!("preview-{id}.wav"));
    let req = runner::SynthRequest {
        lib_dir: paths::lib_dir(&s.home),
        model_dir: paths::model_dir(&s.home),
        text: preview_text(lang).unwrap_or_default().into(),
        lang: lang.into(),
        sid: settings["sid"].as_i64().unwrap_or(0),
        speed: settings["speed"].as_f64().unwrap_or(1.0),
        steps: reply_settings::steps(&settings),
        num_threads: 4,
        out_path: out.clone(),
        stream: false,
    };
    let res = runner::run(req, None).await;
    let wav = res.and_then(|_| std::fs::read(&out).map_err(|e| e.to_string()));
    let _ = std::fs::remove_file(&out);
    match wav {
        Ok(bytes) => ([(header::CONTENT_TYPE, "audio/wav"), (header::CACHE_CONTROL, "no-store")], bytes).into_response(),
        Err(e) => fail(StatusCode::INTERNAL_SERVER_ERROR, e),
    }
}

pub(super) fn routes() -> Router<Server> {
    Router::new()
        .route("/api/speech/tts/status", get(get_status))
        .route("/api/speech/tts/install", post(post_install))
        .route("/api/speech/tts/uninstall", post(post_uninstall))
        .route("/api/speech/tts/preview", post(post_preview))
        .route("/api/speech/voice-reply-settings", get(get_settings).put(put_settings))
        .route("/api/speech/voice-replies", get(get_replies))
        .route("/api/speech/voice-replies/speak", post(post_speak))
        .route("/api/speech/voice-replies/stream/{id}", get(get_stream))
}

/// Auto-listen (`startVoiceReplies`): follows the chat lifecycle for the server's life.
pub fn start(server: Server) {
    let Some(p) = ports::get() else { return };
    let mut rx = p.lifecycle.subscribe();
    tokio::spawn(async move {
        let mut tracker = follower::Tracker::default();
        // The settings row and the install, read for each user message; the gate itself must not await.
        let mut gate = (Value::Null, false);
        loop {
            let ev = match rx.recv().await {
                Ok(ev) => ev,
                Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {
                    tracker.on_lagged();
                    continue;
                }
                Err(_) => return,
            };
            if let ports::Lifecycle::Migrated { old_session_id, new_session_id } = &ev {
                spoken::rename_spoken_language(old_session_id, new_session_id);
            }
            let now = now_ms();
            if matches!(ev, ports::Lifecycle::UserMessage { .. }) {
                gate = (read_settings(&server).await, paths::installed(&server.home));
            }
            let (cfg, installed) = (&gate.0, gate.1);
            let Some(speak) = tracker.on_event(&ev, now, || follower::Gate {
                enabled: reply_settings::enabled(cfg),
                installed,
                always: cfg["when"] == "always",
            }) else {
                continue;
            };
            let s = server.clone();
            tokio::spawn(async move {
                if !reply_settings::enabled(&read_settings(&s).await) {
                    return;
                }
                let f = speak.followed;
                let keys = reply_keys::keys_of(&speak.answer, f.voice_path.as_deref(), None);
                // Listen was pressed on this answer already: it has its reply, and someone has heard it.
                if index::existing(&s.home, &f.session_id, &keys).is_some() {
                    return;
                }
                let (s2, sess, ks, answer, source) = (s.clone(), f.session_id.clone(), keys.clone(), speak.answer.clone(), f.source.clone());
                let (id, is_new) = stream::start(&f.session_id, &reply_keys::key_for_text(&speak.answer), move |p| make_reply(s2, p, sess, answer, ks, source, false));
                if is_new {
                    emit_started(&s, &f.session_id, &id, &keys, false);
                }
            });
        }
    });
}
