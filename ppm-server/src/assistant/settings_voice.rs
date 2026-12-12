//! What `settings_get` with `area: "voice"` adds besides the Voice Input settings: the state of the speech-to-text
//! engine on this host, read-only (`whisper`). Changing the model is `settings_install` (component `whisper`, option
//! the model id); the GPU/CPU choice and "Use GPU" are separate keys (`settings_voice_gpu.rs`).
//!
//! - `model`: the model installed (id, label, size in bytes), `ready` once whisper.cpp, the model and the VAD model are all on
//!   disk. whisper.cpp loads the model afresh for each recording, so "ready" is also "loaded on the next use".
//! - `language`: there is no language setting: each recording names its own (`lang`, `auto` or a two-letter code),
//!   and the chat box and Telegram send `vi`.
//! - `ffmpeg`: whether ffmpeg is found, which Telegram voice notes (Ogg) and recordings other than WAV need. Never the
//!   path itself: it would name the user's home folder.
//! - `lastRun`: the last voice message's timings (`speech::voice::last_timings`: Whisper, clean-up, conversion and total
//!   milliseconds, GPU or CPU, when); null until the first one since PPM started.
use serde_json::{json, Value};
use std::path::Path;

/// The recordings' language when the browser or Telegram names none (`speech::voice`, `useWhisperVoiceInput`).
const DEFAULT_LANGUAGE: &str = "vi";

/// The `whisper` block from what the speech module reports and whether ffmpeg was found.
pub(crate) fn whisper_block(status: &Value, ffmpeg_found: bool, last_run: Option<Value>) -> Value {
    let model = &status["model"];
    json!({
        "installed": !status["binary"].is_null(),
        "ready": status["ready"] == true,
        "model": if model.is_object() { json!({"id": model["id"], "label": model["label"], "bytes": model["bytes"]}) } else { Value::Null },
        "modelsAvailable": status["models"].as_array().map(|m| m.iter().filter_map(|x| x["id"].as_str()).collect::<Vec<_>>()).unwrap_or_default(),
        "changeModelWith": "settings_install with component \"whisper\" and the model id as option",
        "language": {"default": DEFAULT_LANGUAGE, "setting": false, "note": "Each recording names its language; the chat box and Telegram send vi. There is no setting for it."},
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
        assert_eq!(b["language"]["default"], "vi");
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
