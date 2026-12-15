# ppm/156 — Voice replies (TS group H) and the voice settings

Branch `feat/p156-voice-replies` (worktree `~/Projects/ppm-rs-p156`), from main `6f04bc37`. TS reference: main `bf4c50172`, commits `26aa487ae` … `9480035b1` (ppm/161, 179, 180).

The user's choice (card 441f77aa, 2026-12-15): **the browser's own voice by default, the sherpa-onnx voice on the PPM host as an option**, and the same choice for speech to text. Three commits, in this order.

## Commit 1 — Read aloud with the browser's voice (default)

- `voice_reply` gains `engine: "browser" | "host"` (default `browser`; a deliberate difference from TS, which has only the host). `GET/PUT /api/speech/voice-reply-settings` become real (config row `voice_reply`, TS `normalizeVoiceReplyConfig` plus `engine`); `PUT` with `enabled` settles the feature intros as TS does.
- Web: `src/web/lib/browser-voice.ts` — Web Speech `speechSynthesis`: picks the best voice for the answer's language (vi when Vietnamese letters, else en; prefers natural/neural/online/enhanced voices, the page's region for English; a per-device pick in Settings overrides), reads sentence by sentence (one utterance each: Chrome stops a long utterance after ~15 s and Android cannot `pause()`), pause/resume by re-speaking from the current sentence, unlocked inside the Send/mic tap (iOS speaks only after a tap).
- What is read: TS `stripForSpeech` (moved to `src/shared/`), the whole stripped answer up to 12,000 characters. No Haiku rewrite: the browser voice reads digits and acronyms acceptably, it starts at once, and the text is already on the screen (nothing leaves the device).
- Listen: always drawn where `speechSynthesis` exists; Stop and Pause/Resume while it reads. Auto-listen: the tab that sent the message reads the answer when its turn ends `done` and not stopped, after a voice or dictated message (`when: "voice"`) or any message (`always`).
- Settings → Voice → Read aloud: Browser (default) / PPM voice on this computer, browser voice per language with Test, speed. Says plainly that Telegram voice notes need the PPM voice installed.

## Commit 2 — Speech to text: Browser or PPM on this computer

- Cause of "the browser option is gone": since TS `c92c1285c` (2026-11-20, voice messages) the mic records a voice message whenever `voice_message.enabled` is on, and Settings hides the "Speech to text" choice. The live ppm-rs has `voice_message.enabled: true`.
- Settings → Voice always shows the choice: Browser (default where the browser has `SpeechRecognition`) / PPM on this computer (Whisper; with voice messages on, the mic records a voice message as today). Says why the browser cannot (Firefox has no recogniser; plain HTTP blocks the mic). Device-local, as `voiceEngine` already is.

## Commit 3 — The PPM voice on this computer (TS H as is)

- `ppm-server/src/speech/tts/`: catalog (sherpa-onnx v2.0.3 `-lib` archives + Supertonic 3, pinned SHA-256), install/uninstall (409 without `acceptLicense`, `tts/license-accepted.json`, `.part` + verify + staging + swap, Windows' own `tar.exe`, `bzip2` named when missing), `speech_pauses.rs`, the synth protocol.
- FFI: `#[repr(C)]` structs written from the v2.0.3 header with compile-time size/offset asserts (456/424/104 as TS pins), the library opened with `dlopen`/`LoadLibraryW`, the progress callback for piece-by-piece output. One reply = one `ppm-server __tts_synth__` process (fresh per reply, one at a time, 90 s SIGKILL timeout, library folder first in `LD_LIBRARY_PATH`/`DYLD_LIBRARY_PATH`/`PATH`).
- Voice replies: spoken text (strip + Haiku `{lang, spoken}` + fallback, vault scrub), the follower on the chat lifecycle (same rules as voice self-learning), Ogg/Opus via ffmpeg, the per-session index (`voice:`, `turn:`, `text:` keys), the stream registry and `GET /api/speech/voice-replies/stream/:id` NDJSON, `/speak`, `/tts/preview`, `voice-reply:ready|started` on `/ws/global`, Telegram `sendVoice` for a turn opened from Telegram (caption "Giọng đọc AI"). With `engine: "browser"` the host makes replies only for Telegram turns; the tab speaks itself.
- Tests: TS unit tests ported to Rust (struct layout, pauses, catalog/runner, install with local archives, spoken text, follower, stream, index/settings, keys); TS web tests as is. Real end to end on a scratch home (downloads go there).

## Out of scope

- GPU (TS does not use it either). Card voice replies (`card-voice-reply*`) stay as the web has them unless the server half is trivially the same routes.
- The `voice-replies-2026-12` feature intro: added only if its TS text fits a browser default; otherwise left out and recorded.

## Platforms

Linux x64/arm64 (GNU tar needs `bzip2`), macOS universal2 (`DYLD_LIBRARY_PATH`), Windows x64/arm64 (`tar.exe` by full path, `PATH`, UTF-8 `char*` — the reason the CLI is never used). Built and tested here on Linux; Windows/macOS by `cargo check --target` where the toolchains allow.
