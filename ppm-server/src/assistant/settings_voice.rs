//! What `settings_get` with `area: "voice"` adds besides the Voice Input settings: the state of the speech-to-text
//! engine on this host, read-only (`whisper`). Changing the model is `settings_install` (component `whisper`, option
//! the model id); the GPU/CPU choice and "Use GPU" are separate keys (`settings_voice_gpu.rs`).
//!
//! - `model`: the model installed (id, label, size in bytes), `ready` once whisper.cpp, the model and the VAD model are all on
//!   disk. whisper.cpp loads the model afresh for each recording, so "ready" is also "loaded on the next use".
//! - `language`: the setting `voice.language` (`auto` or a two-letter code) names the recordings' language. Unset, the
//!   chat box sends the browser's language and the server and Telegram let Whisper detect it.
//! - `ffmpeg`: whether ffmpeg is found, which Telegram voice notes (Ogg) and recordings other than WAV need. Never the
//!   path itself: it would name the user's home folder.
//! - `gpu`: the build installed, the backend whisper.cpp chose when probed, the "Use GPU" switch
//!   (`voice.whisper.use_gpu`) and the last GPU failure (`settings_voice_gpu::gpu_block`).
//! - `lastRun`: the last voice message's timings (`speech::voice::last_timings`: Whisper, clean-up, conversion and total
//!   milliseconds, GPU or CPU, when); null until the first one since PPM started.
use serde_json::{json, Value};
use std::path::Path;

/// The recordings' language when neither the recording nor Voice Input names one: Whisper detects it
/// (`speech::voice`). The chat box sends the browser's language unless Voice Input names one.
const DEFAULT_LANGUAGE: &str = "auto";

/// The `whisper` block from what the speech module reports and whether ffmpeg was found.
pub(crate) fn whisper_block(status: &Value, ffmpeg_found: bool, last_run: Option<Value>) -> Value {
    let model = &status["model"];
    json!({
        "installed": !status["binary"].is_null(),
        "ready": status["ready"] == true,
        "model": if model.is_object() { json!({"id": model["id"], "label": model["label"], "bytes": model["bytes"]}) } else { Value::Null },
        "modelsAvailable": status["models"].as_array().map(|m| m.iter().filter_map(|x| x["id"].as_str()).collect::<Vec<_>>()).unwrap_or_default(),
        "changeModelWith": "settings_install with component \"whisper\" and the model id as option",
        "language": {"default": DEFAULT_LANGUAGE, "setting": "voice.language", "note": "The setting voice.language names the recordings' language (auto or a two-letter code). Unset, the chat mic uses the browser's language, and voice messages and Telegram let Whisper detect it."},
        "ffmpeg": {"found": ffmpeg_found, "neededFor": "Telegram voice notes and recordings that are not WAV"},
        "lastRun": last_run.unwrap_or(Value::Null),
    })
}

/// Adds `whisper` to a `settings_get` answer for the voice area.
pub(crate) fn add_to_answer(answer: &mut Value, args: &Value, speech: &crate::speech::SpeechState, home: &Path) {
    if args["area"] != "voice" {
        return;
    }
    let status = crate::speech::install::get_whisper_status(speech, home);
    let ffmpeg = crate::media_h264::find_ffmpeg_binary(if cfg!(windows) { "ffmpeg.exe" } else { "ffmpeg" }).is_some();
    answer["whisper"] = whisper_block(&status, ffmpeg, crate::speech::voice::last_timings());
    answer["whisper"]["gpu"] = super::settings_voice_gpu::gpu_block(home);
}

const VOICE: &str = "voice";
const ASSISTANT_PROJECT: &str = "__assistant__";

/// The rest of Voice Input that `settings_set` changes: the self-learning switches, the Vietnamese fixes, a project's
/// own words, and how answers are read aloud. All of it concerns the user's own transcripts and what is read to them,
/// so every change is direct (no card in Full mode, one in Ask mode).
pub(super) fn voice_more_rows(db: &rusqlite::Connection) -> Vec<super::settings_catalog::Entry> {
    use super::settings_catalog::Spec;
    use super::settings_entries::{put, Base};
    let config = |db: &rusqlite::Connection| crate::voice_settings::read_config(db);
    let mut out = vec![];
    for (key, stored, body, label) in [
        ("voice.self_learning", "self_learning", "selfLearning", "Learn your words by itself"),
        ("voice.learn_auto_vocabulary", "learn_auto_vocabulary", "learnAutoVocabulary", "Pick up words from the project"),
        ("voice.learn_from_cleanup", "learn_from_cleanup", "learnFromCleanup", "Learn from the clean-up's corrections"),
        ("voice.learn_from_chat", "learn_from_chat", "learnFromChat", "Learn from how the AI read your words"),
        ("voice.weekly_summary", "weekly_summary", "weeklySummary", "Weekly summary of what it learned"),
        ("voice.vietnamese_fixes", "vietnamese_fixes", "vietnameseFixes", "Fix Vietnamese words by context"),
    ] {
        out.push(
            Base::direct(key, VOICE, format!("Voice Input → {label}"), Spec::Boolean)
                .with(move |db| json!(config(db)[stored] == true), move |_, v| put("/api/speech/voice-settings", json!({ body: v }))),
        );
    }
    out.push(
        Base::direct("voice.language", VOICE, "Voice Input → Recording language", Spec::Text { max_length: 4, multiline: false })
            .with(
                move |db| json!(crate::voice_settings::chosen_language(&config(db)).unwrap_or("")),
                |_, v| put("/api/speech/voice-settings", json!({"language": v.as_str().filter(|l| !l.is_empty())})),
            )
            .never(|v| match v.as_str() {
                Some(l) if l.is_empty() || crate::voice_settings::valid_language(l) => None,
                _ => Some("Use auto, a two-letter code such as en or vi, or empty to follow the browser"),
            })
            .noted("Empty: the chat mic uses the browser's language, and voice messages and Telegram let Whisper detect it. auto: Whisper detects it everywhere."),
    );
    for project in super::settings_entries::voice_projects(db) {
        let label = if project == ASSISTANT_PROJECT { "PPM Assistant".to_owned() } else { project.clone() };
        let (read_p, write_p) = (project.clone(), project.clone());
        out.push(
            Base::direct(format!("voice.project_words.{project}"), VOICE, format!("Voice Input → Words · {label}"), Spec::StringList { max_items: 300, max_length: 80 })
                .with(
                    move |db| crate::voice_settings::project_words(&config(db), &read_p)["words"].as_array().cloned().map(Value::Array).unwrap_or(json!([])),
                    move |_, v| put("/api/speech/voice-settings", json!({"project": write_p.clone(), "projectWords": v})),
                ),
        );
    }
    let reply = |db: &rusqlite::Connection| crate::speech::tts::settings::read(db);
    let put_reply = |field: &'static str| move |_: &rusqlite::Connection, v: &Value| put("/api/speech/voice-reply-settings", json!({ field: v }));
    out.push(Base::direct("voice.reply.enabled", VOICE, "Voice Input → Read answers aloud", Spec::Boolean).with(move |db| json!(reply(db)["enabled"] == true), put_reply("enabled")));
    out.push(
        Base::direct("voice.reply.when", VOICE, "Voice Input → Read aloud after", Spec::Enum {
            values: vec!["voice".into(), "always".into()],
            labels: &[("voice", "A voice message"), ("always", "Every message")],
        })
        .with(move |db| reply(db)["when"].clone(), put_reply("when")),
    );
    out.push(
        Base::direct("voice.reply.engine", VOICE, "Voice Input → Which voice reads", Spec::Enum {
            values: vec!["browser".into(), "host".into()],
            labels: &[("browser", "The browser's own voice"), ("host", "The PPM voice on this machine")],
        })
        .with(move |db| reply(db)["engine"].clone(), put_reply("engine"))
        .reason("It makes PPM read every answer on this machine, one short Haiku call each")
        .when(|_, new| new == "host", "The PPM voice then reads every answer, and each one costs a short Haiku call and a speech process on this machine")
        .noted("browser: the page reads an answer with the browser's voice (a Telegram turn still gets a voice note from the PPM voice, if installed). host: the PPM voice reads every answer."),
    );
    out.push(
        Base::direct("voice.reply.model", VOICE, "Voice Input → PPM voice model", Spec::Enum {
            values: crate::speech::tts::catalog::MODELS.iter().map(|m| m.id.to_owned()).collect(),
            labels: &[("supertonic-3", "Supertonic 3"), ("vieneu-v3-turbo", "VieNeu-TTS v3 Turbo"), ("vieneu-v3-turbo-int8", "VieNeu-TTS v3 Turbo (int8)"), ("korva-tts", "KorvaTTS")],
        })
        .with(move |db| reply(db).get("model").cloned().unwrap_or(json!("supertonic-3")), put_reply("model"))
        .noted("Only an installed model reads; installing one is Settings → Voice Input."),
    );
    out.push(Base::direct("voice.reply.voice", VOICE, "Voice Input → Voice (a number of the model's voices: 0 to 9, VieNeu up to 24)", Spec::Int { min: 0, max: 24, unit: None }).with(move |db| reply(db)["sid"].clone(), put_reply("sid")));
    out.push(
        Base::direct("voice.reply.speed", VOICE, "Voice Input → Speed", Spec::Decimal { min: 0.8, max: 1.3, unit: Some("×"), unset: None })
            .with(move |db| reply(db)["speed"].clone(), put_reply("speed")),
    );
    out.push(
        Base::direct("voice.reply.quality", VOICE, "Voice Input → Quality", Spec::Enum { values: vec!["high".into(), "fast".into()], labels: &[("high", "High"), ("fast", "Fast")] })
            .with(move |db| reply(db)["quality"].clone(), put_reply("quality")),
    );
    out
}

#[cfg(test)]
mod rows_tests {
    use super::*;
    use crate::assistant::settings_catalog::{change_tier, Lookup, Tier};
    use crate::assistant::settings_entries::lookup;

    fn scratch() -> rusqlite::Connection {
        let db = rusqlite::Connection::open_in_memory().unwrap();
        db.execute_batch(
            "CREATE TABLE settings(key TEXT PRIMARY KEY, value TEXT NOT NULL);
             CREATE TABLE projects(name TEXT, path TEXT, sort_order INTEGER);
             INSERT INTO projects VALUES('demo','/d',0);",
        )
        .unwrap();
        db
    }
    fn entry(db: &rusqlite::Connection, key: &str) -> Box<crate::assistant::settings_catalog::Entry> {
        match lookup(db, key) {
            Lookup::Setting(e) => e,
            _ => panic!("{key} is not a setting"),
        }
    }

    #[test]
    fn the_rows_read_their_defaults_and_write_the_panes_routes() {
        let db = scratch();
        let fixes = entry(&db, "voice.vietnamese_fixes");
        assert_eq!((fixes.read)(&db), json!(true), "on unless switched off");
        assert_eq!((fixes.write)(&db, &json!(false)).body, json!({"vietnameseFixes": false}));
        assert_eq!((entry(&db, "voice.self_learning").read)(&db), json!(false), "off until chosen");
        let words = entry(&db, "voice.project_words.demo");
        assert_eq!((words.read)(&db), json!([]));
        assert_eq!((words.write)(&db, &json!(["Kubernetes"])).body, json!({"project":"demo","projectWords":["Kubernetes"]}));
        assert_eq!((entry(&db, "voice.reply.speed").read)(&db), json!(1.0));
        assert_eq!((entry(&db, "voice.reply.when").write)(&db, &json!("always")).path, "/api/speech/voice-reply-settings");
        assert_eq!((entry(&db, "voice.reply.enabled").read)(&db), json!(false));
        assert_eq!(change_tier(&entry(&db, "voice.reply.enabled"), &json!(false), &json!(true)), Tier::Direct);
        // Which voice reads: the browser's is the default; asking the PPM voice to read every answer costs a Haiku call each.
        let engine = entry(&db, "voice.reply.engine");
        assert_eq!((engine.read)(&db), json!("browser"));
        assert_eq!((engine.write)(&db, &json!("host")).path, "/api/speech/voice-reply-settings");
        assert_eq!(change_tier(&engine, &json!("browser"), &json!("host")), Tier::Card);
        assert_eq!(change_tier(&engine, &json!("host"), &json!("browser")), Tier::Direct);
        assert_eq!((entry(&db, "voice.reply.model").read)(&db), json!("supertonic-3"));
    }

    #[test]
    fn the_recording_language_is_unset_by_default_and_the_assistant_reads_and_sets_it() {
        let db = scratch();
        let lang = entry(&db, "voice.language");
        assert_eq!((lang.read)(&db), json!(""), "unset: the browser's language, or Whisper detects it");
        assert_eq!((lang.write)(&db, &json!("vi")).body, json!({"language": "vi"}));
        assert_eq!((lang.write)(&db, &json!("")).body, json!({"language": null}), "empty clears it");
        let never = lang.never.unwrap();
        assert!(never(&json!("auto")).is_none() && never(&json!("en")).is_none() && never(&json!("")).is_none());
        assert!(never(&json!("vi-VN")).is_some() && never(&json!("EN")).is_some());
        db.execute("INSERT INTO settings(key,value) VALUES('voice_message','{\"language\":\"vi\"}')", []).unwrap();
        assert_eq!((lang.read)(&db), json!("vi"));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_block_says_what_is_installed_and_never_a_path() {
        let status = json!({"binary":"/home/someone/.ppm/whisper/whisper-cli","ready":true,
            "model":{"id":"large-v3-turbo","label":"Large v3 Turbo","note":"best","bytes":1624555275u64},
            "models":[{"id":"small"},{"id":"large-v3-turbo"}]});
        let b = whisper_block(&status, true, Some(json!({"whisperMs": 880})));
        assert_eq!(b["installed"], true);
        assert_eq!(b["ready"], true);
        assert_eq!(b["model"], json!({"id":"large-v3-turbo","label":"Large v3 Turbo","bytes":1624555275u64}));
        assert_eq!(b["modelsAvailable"], json!(["small", "large-v3-turbo"]));
        assert_eq!(b["language"]["default"], "auto");
        assert_eq!(b["language"]["setting"], "voice.language");
        assert_eq!(b["ffmpeg"]["found"], true);
        assert_eq!(b["lastRun"]["whisperMs"], 880);
        assert!(!b.to_string().contains("/home/someone"), "no path reaches the Assistant");

        let none = whisper_block(&json!({"binary":null,"ready":false,"model":null}), false, None);
        assert_eq!((none["installed"].clone(), none["model"].clone(), none["lastRun"].clone()), (json!(false), Value::Null, Value::Null));
    }

    #[test]
    fn only_the_voice_area_gets_the_block() {
        let tmp = tempfile::tempdir().unwrap();
        let speech = crate::speech::SpeechState::default();
        let mut other = json!({"area":"general"});
        add_to_answer(&mut other, &json!({"area":"general"}), &speech, tmp.path());
        assert!(other.get("whisper").is_none());
        let mut voice = json!({"area":"voice"});
        add_to_answer(&mut voice, &json!({"area":"voice"}), &speech, tmp.path());
        assert_eq!(voice["whisper"]["installed"], false);
    }
}
