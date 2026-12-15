# ppm/312 — Codex audio/video MVP

Approved feature card edbdd0b5; base 2f12b96c4. No merge/install/push.

- [x] PPM-owned 0.177.4 CLI, override precedence and one-setting PATH rollback.
- [x] Audio/video processing: owned uploads, bounded extraction, schema + active model capability checks.
- [x] Composer attachments and voice originals; preserve queue/steer/resume references.
- [x] Assistant send-media tool and protected settings coverage.
- [x] Focused Rust tests + provider_lint + Windows cross-build on Mac.
- [x] One full tsc, Windows browser screenshots, scratch real-CLI defect test.
- [x] Review/docs/commit and report.

Contract: `mediaPaths: string[]` references existing durable chat uploads. Server validates paths and formats; model input is localAudio plus timestamped localImage items. At most four attachments per turn, 128 MiB each, 10 minutes, frame cap 1–120 (default 40). Unsupported native audio fails explicitly; video falls back to frames with an explicit notice. Generated media remains in the chat-media cache for transcript replay. Settings under ai: codex_cli_version (Card), codex_media_enabled (Card), codex_media_frame_cap (Direct).

Native subagent shell is blocked by ppm/310; manager requested root-only execution. Root performs review directly; no independent-review claim.
