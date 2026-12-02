# Rust parity handoff

Baseline `main@e9104613` in `~/Projects/ppm-rs`. The TypeScript oracle is `~/Projects/ppm@b22b8718`. Antigravity implements new work. Codex independently reviews and integrates on main. The project manager assigns available coder slots. P9 has its own owner.

## Reviewer A pause · 2026-12-02 00:37 +07

- Integrated on main: journal and Claude turn-index A, Codex turn-index B (`f96bff18`), P10 Settings (`04e433a8`, whole-server TLS review queued at `de39cdab`), and P8 Cards/Telegram (`c96240a9`). Cards contains only three cherry-picks and its tree matches B’s accepted `9767017f`. Integrated Cargo passed 805 server tests, P1 passed 75 checks, Telegram passed 35 steps per side, Assistant passed 164 per side, and card-files (including restart) and spec-mcp passed.
- Trace writer: timeline surrogate fix at `4e0ce803` verified. Integration held for the first cold turn after an Assistant permission restart being marked as a warm follow-up. Await the coder’s committed fix and paired immediate/deferred restart evidence. Tabs work_stats waits for the integrated trace writer and a real-turn fixture without seeded rows.
- Permission Slice 3 (`89200033`) held for unsupported PowerShell auto-approval, classifier corpus parity and integration with current main. Digest (`f869b2f4`) held by B for delivery/start acknowledgement ordering, session-origin steer ownership and Boot 3 card wake delivery. Chat search Slice D (`a7f303aa`) held by B for provider-aware disk session coverage and stale index invalidation.
- Schedules phase gate and valid-request audit await submissions. Reviewer A is paused until the user requests resumption. Windows/macOS native validation and the openssl-sys dependency audit remain queued.

## Checkouts and verification

Every row below uses **8303 Rust / 8305 TypeScript for independent review**. Run one paired suite at a time on those ports. Branch labels below describe existing work or the base for a fresh coder worktree. Paths are under `~/Projects/`.

| Work label | Branch and worktree | State at handoff |
| --- | --- | --- |
| main | `main` / `ppm-rs` | Integration and gate baseline |
| P8, Network, Devices, Settings, Operations | New coder worktree from current main for each assigned slice | Unassigned unless listed below. Devices begins with web-browser. Former Settings helper stopped cleanly. Its settings/SQLite work and account-strategy correction already have equivalents on main. |
| Tabs | `p8-tab-tools` / `ppm-rs-tab-tools` at 8ed0cb81 | B1 candidate. Original pair 8333/8335. B2–B4 unstarted. Preserve untracked proof-text.json in sibling `ppm-rs-assistant-peers/tests/contracts/device-ui-traces`. |
| Logs | `p10-logs-trace` / `ppm-rs-p10-logs` | Former helper ports 8383/8385. Trace already integrated. Inspect remaining commits and WIP before picking up logs. |
| Provider | `p10-antigravity` / `ppm-rs-antigravity` | B reviews before main integration. Covers Antigravity and Cursor. Provider Edit capture through 97e3b676 is already integrated. |
| Account switch | `p10-switch` / `ppm-rs-p10b` | Owner chose TS immediate same-turn replay on 429/usage-limit/401. Reserved to e405d171. Original pair 8323/8325. Review after acceptance. Extend account-retry and p5-accounts. |

Use `tests/contracts/db-driver/preflight.sh`, a dedicated Cargo target, and `scripts/locked-cargo.sh test` and `build <fixture-dir>`. Require 10 GiB unallocated Btrfs space, netconsole and freeze-watch active, CPU quota 800%, memory 8 GiB and zero swap. Use bwrap, synthetic homes and fixture credentials. Keep live homes, real accounts, tunnels and host services out of fixtures. Use apply_patch for edits. A reported slice needs independent diff review, cargo tests, paired valid requests and refusal paths. Record commit, binary SHA-256 and counts. Send failures to the coder with file and line, reproducer and both observed outcomes.

## P8 work list

Unless marked Tabs, start from **P8** in the checkout table. Reference paths below are under TypeScript `src/`. Fixture names refer to `tests/contracts/`. The existing checklist records earlier evidence; some boxes predate integrated fixtures.

| Item | State and next evidence | TypeScript starting point | Fixture to extend or rerun |
| --- | --- | --- | --- |
| Org and managers | Verify card delivery for rules events, manager replacement, modes, delegation, approval/revert diffs and recovery. Reuse existing rules-card implementation. | services/assistant-managers/manager-rules-events.ts, manager-rules.service.ts, server/routes/org.ts | p8-org, p8-assistant, p8-specs |
| Collaboration and virtual project | Third-party wait interruption already paired. Exercise create/list/resume/migrate/delete, main chat adoption and replacement, reporting lines and ordinary-project isolation. | server/routes/chat.ts, services/chat.service.ts, services/assistant-mcp/assistant-chat-tools.ts | p6-controls, p8-assistant |
| Settings and permission policy | Settings writes and undo paired. Cover persona/defaults, private paths, vault redaction, permission changes mid-session and per-call shell decisions. | services/assistant/assistant-settings.service.ts, assistant-tool-policy.ts, server/routes/chat-permission-mode.ts | p8-assistant-settings, p8-settings-mcp, p8-assistant |
| Assistant MCP and notebook | Project/git/schedule families have fixtures. Inventory remaining chat, hub, Org, tunnels, logs and system tools. Test scoped credential revocation, notebook writer restrictions and unattended provenance. | services/assistant-mcp/, services/assistant-hub/ | p8-assistant-tools-{projects,git,schedules}, p8-settings-mcp, p8-assistant |
| Device broker and tab tools (Tabs) | UI table-open to consume-once grid audit already paired. Review B1 open_file/open_preview first. Implement memory store/search, journal and turn index, then outstanding URL/branch/terminal/browser tools. Test strict requester, expiry, revocation and read proofs. | services/assistant-mcp/, services/memory/{memory-store,memory-search}.ts, services/tab-tools-mcp/{memory-tools,memory-tool-definitions}.ts | p8-tab-tools on helper branch, basic-tab-tools, p8-assistant-tools-ui, p8-memory, p8-journal |
| Cards and Telegram | Exercise report attribution, attachments, concurrent answers, withdrawal, forwarding, follow-up, reconnect, duplicate updates, silent delivery and main-chat replacement. | services/assistant-hub/, services/assistant-mcp/; see architecture/ppm-assistant.md in TS docs | p8-assistant, p8-card-files, p8-telegram, p8-telegram-bridge |
| Wake, watches and restart news | Startup order and watch reconciliation paired. e9104613 reads seeded persisted outcomes. The provider event writer (chat runs into `session-trace.db`) is paired by p8-trace. Add interrupted/background trace scans, actual watch creation/cancel/migration and wake delivery with coalescing, quiet hours and clock changes. | services/assistant-hub/assistant-hub-startup.ts, services/assistant-watch/assistant-watch.service.ts, services/restart-news/restart-news-lifecycle.ts | p10-trace, p8-trace, p8-startup, wake traces and p8-assistant |
| Digest and chat lifecycle | Pair opted-in manager, late/missing replies, collection restart and final digest card. Verify priorities, origin, cancel, card and turn events in headless and connected chats. | services/assistant-hub/assistant-hub-startup.ts, services/chat.service.ts | p8-startup, p8-assistant, p8-telegram-bridge |
| Schedules and phase gate | REST integration previously passed 445 steps plus restart. Run timed schedule, task handoff, journal event on second client, group reply, notification producers and journal/assistant/task E2E on integrated binary. | server/routes/schedules.ts and route sources indexed in docs/api-inventory.md | p8-schedules, p8-notifications, p8-notify-manager, p8-journal, p8-tasks, p8-group, p8-route-coverage |
| Valid-request audit | Recheck 193 HTTP pairs and group WS, fixture on every row. Media 501 paired with TS. Main catch-all is temporary while P10 is incomplete. At whole-server sweep pair unknown paths, signed in/out, GET and POST, and distinguish unmounted valid routes. | server/helpers/media-route-handlers.ts, server/routes/static.ts | basic-media-unavailable, p1-p7-route-coverage, p8-route-coverage; docs/not-implemented.md |
| Whole-server sweep: TLS dependencies | Identify the crates that pull in `openssl-sys` and assess whether rustls can cover their requirements without system OpenSSL. Verify with native builds in the Windows VM and on the Mac. | ppm-server/Cargo.toml, Cargo.lock | Native Windows and macOS review pending. |

## P10 family list

Counts are total HTTP registrations in the pinned inventory. The route-source column uses stems from its handler index, relative to `src/server/routes/` except `index` in `src/server/`. Fixture names marked **new** are proposed additions. Pair every valid path and the three device WebSockets, including reconnect/refusal. The account slice is on main through 6e275906. Also verify the account settings malformed-body and numeric parsing differences reported by the Settings helper.

| Family | HTTP | Checkout | State and acceptance work | TS route source | Fixture |
| --- | ---: | --- | --- | --- | --- |
| remote-desktop | 12 | Devices | Capabilities bootstrap only. Pair control and streaming on a disposable peer. | `remote-desktop.ts` | new p10-remote-desktop |
| android | 19 | Devices | Pair emulator lifecycle and socket, including disconnect and revoked access. | `android.ts` | new p10-android |
| web-browser | 10 | Devices | First Devices slice. Pair session lifecycle, stale nonces and socket. | `web-browser.ts` | new p10-web-browser |
| preview | 3 | Network | Start, reuse, list and stop a preview tunnel using a fake process. | `port-forwarding.ts` | new p10-preview |
| tunnel | 11 | Network | Quick and named tunnel lifecycle, status, dismissal and recovery. | `tunnel.ts`, `named-tunnel.ts` | new p10-tunnel |
| tunnels | 5 | Network | Port-forward registry and per-port actions, shared with preview. | `tunnels.ts` | new p10-tunnels |
| share-host | 5 | Network | Pair setup, zone, quick host and enable/disable. | `share-host.ts` | new p10-share-host |
| tailscale | 4 | Network | Pair state, login, cancellation and service changes with fake CLI. | `tailscale.ts` | new p10-tailscale |
| cloud | 8 | Network | Pair account linking, alias changes, status and logout against fake upstream. | `cloud.ts` | new p10-cloud |
| loopback | 1 | main | Integrated 178740c1. Eleven paired checks. | `oauth-loopback.ts` | p10-loopback |
| speech | 11 | Settings | Voice settings integrated. Cover remaining install, GPU, test, transcription and learning paths with fake tools. | `speech.ts`, `speech-voice-message.ts` | p5-voice-settings + new p10-speech |
| vault | 18 | Settings | Pending. Use synthetic secrets and verify refusals and redaction. | `vault.ts` | new p10-vault |
| proxy | 10 | Settings | Pending. Use synthetic loopback upstream and verify forwarding policy. | `proxy.ts` (mounted at `/proxy`) | new p10-proxy |
| antigravity-accounts | 10 | Provider | B acceptance pending. Pair accounts and provider lifecycle with fixture credentials. | `antigravity-accounts.ts` | p5-accounts + provider fixture |
| jira | 32 | Settings | Pending. Exercise success and error responses from a fake Jira API. | `jira-config-routes.ts`, `jira-watcher-routes.ts` | new p10-jira |
| cli | 1 | Operations | Pending. | `cli-hello.ts` | new p10-cli |
| logs | 14 | Logs | Reader and issues commits ba88caa4 and 53123967 are on the helper branch. Live-event WIP in api.rs, logs/mod.rs and logs/live.rs. Wait for the helper to finish the slice. | `logs.ts`, `index.ts` | p10-logs, p10-logs-issues |
| trace | 2 | main | HTTP family integrated at d3882835. Provider event writing remains P8 work. | `trace.ts` | p10-trace, p8-startup |
| upgrade | 2 | Operations | Bootstrap read exists. Verify valid operations in a disposable VM. | `upgrade.ts` | new p10-upgrade |
| debug | 1 | Operations | Pair conditional registration with debug enabled and disabled. | `debug-crash.ts` | new p10-debug |
| system | 14 | Operations | Existing process and resource fixtures cover part. Diff every registration and verify service actions in VM. | `resources.ts`, `index.ts`, `host-info.ts`, `system-services.ts` | basic-system-info, basic-system-procs, basic-system-processes |
| settings | 52 | Settings | Inventory includes existing routes. Reconcile valid writes, voice catalog expansion/validation and ai.ppm_tools.*. | `settings.ts`, `settings-config-key.ts`, `design-settings.ts`, `mcp.ts`, `settings-proxy.ts`, `settings-themes.ts` | basic-settings-*, p8-settings-mcp |

The provider chats share the chat HTTP registrations. Compare `src/providers/` with the provider branches and extend the provider chat fixtures as well as the account fixtures. For the final gate use the 779-registration inventory, named fixtures, valid requests and a source grep for production `NOT_IMPLEMENTED`. Record deviations with a paired fixture and a row in `docs/deviations.md`.

## Windows

- SQLite `git_commit_drafts.repo` and `git_discards.repo` keys use plain Win32 `C:\…` paths (preserving `\\?\…` only for verbatim-only paths such as trailing-dot/space names or `Volume{GUID}`), matching TypeScript (`C:\…`); no compatibility shim for earlier `\\?\` rows is kept because `ppm-rs` never ran on Windows outside the 2026-12-02 scratch VM smoke.
