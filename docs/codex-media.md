# Codex audio and video attachments

Codex chats accept MP3, WAV, M4A, OGG, MP4, MOV and WebM uploads. Recorded voice is also sent as native audio. The existing transcript remains in the message. This uses the selected Codex account and its ChatGPT allowance; no OpenAI API key or paid API route is introduced.

PPM resolves `PPM_RS_CODEX_CLI` first. With `path` chosen it runs the `codex` on the server's PATH. Otherwise it installs the exact configured `@openai/codex` version into `<PPM_RS_HOME>/provider-clis/codex/<version>` using npm, without changing the global installation. The default is `0.177.4`. Node.js/npm and registry access are required for the first installation of a pin. When nothing is chosen and npm is missing, PPM runs the `codex` on PATH instead; with a version chosen, or when npm runs and fails, there is no fallback. Changing the pin affects subsequent app-server starts; an already running turn keeps its executable. An unavailable package or failed install is reported rather than silently falling back.

## Controls available to Miu

| `settings_get` / `settings_set` key | Default | Protection | Behavior |
| --- | --- | --- | --- |
| `ai.codex_cli_version` | `default` | Card | `default` (PPM's `0.177.4`, or PATH without npm), `path`, or an exact version >=0.177.4. Also in Settings → AI Provider → Codex and `ppm config set`. Environment override still wins. |
| `ai.codex_media_enabled` | `true` | Card | Enable or refuse native media attachments. |
| `ai.codex_media_frame_cap` | `40` | Direct | Integer 1–120; maximum sampled frames per video. |

`chat_send_media(project, sessionId, path, prompt)` sends media to an existing Codex chat. It always requires a card, including Full mode, and refuses unattended turns. Files must be existing PPM uploads or non-private files inside the target project. Project files are copied into uploads after approval. The target chat's normal permission mode and account selection apply.

## Processing and limits

- FFmpeg and FFprobe must be available. Processing is serialized, uses one decoder thread, and limits each subprocess to 60 seconds.
- At most four media files per message, 128 MiB each, and 600 seconds per file. Media messages remain separate when folding the queue.
- Audio is converted to mono 24 kHz WAV and supplied as `UserInput.localAudio`.
- Video is sampled at one frame per second until the cap; longer videos use evenly spaced samples. Frames fit within 1280 × 1280 pixels and carry timestamps. Video is not sent as a native video input.
- The actual executable must report a supported version and generate a schema with `localAudio`. The actual session's `model/list` must advertise audio for the selected model. Audio-only input is refused when unsupported; video still sends frames with an explicit soundtrack-omitted notice.
- Converted media is cached by source hash, frame cap and audio capability under `<PPM_RS_HOME>/chat-media`. It remains there for reuse; this MVP does not add automatic media-cache eviction.

Sampled frames can miss short visual defects. This is not continuous video playback. Upgrading the CLI can affect all Codex chats' protocol, model catalog, tool behavior and authentication handling; keep the `path` rollback available and validate before installing a release.

## Verification

The Rust media suite includes real FFmpeg decoding and frames-only fallback. `tests/e2e/codex-media-e2e.py` runs the real Windows composer and CLI against a fresh scratch server, saves desktop/phone screenshots, and records exact process cleanup. It needs an existing ChatGPT Codex login, not an API key. Read its header for required environment variables; use fresh directories on D:.
