# P8 Assistant `settings_set` / `settings_undo` and the settings-save listeners

The write half of the Assistant's settings tools (`settings_get` and `settings_history` landed with `p8-assistant-settings`), with what a write needs before it may run: the approval broker, Full-mode policy and turn provenance. Reference: TypeScript pin `b22b8718` (`assistant-settings-tools/settings-write-tools.ts`, `assistant-mcp/assistant-approval-broker.ts`, `assistant/assistant-full-mode.ts`, `assistant-turn-provenance.ts`, `assistant-settings.service.ts`).

## A write, step by step (`assistant/settings_write.rs`)

1. Tools off (`assistant.settings_tools`) → the `OFF` text, nothing else. The tools are also not listed while off.
2. **Plan** (`settings_tools::plan_set` / `plan_undo`): every key is looked up, every value checked, refused/unknown/secret keys named, unchanged values dropped. Nothing is asked about a call that cannot run; nothing is written.
3. **Ask** (`approval_broker::request`). The verdict comes from one place and only `Approved` runs anything:
   - a turn PPM started on its own (`watch`) is refused without a card (`UNATTENDED_REFUSAL`);
   - Full mode (`permission_mode = full`) answers it itself **only** for a turn the user opened, a change with no `always_ask` reason (every setting in the `card` tier, and a `direct` one the catalog says asks for this value, such as lowering a retention limit or silencing the approval alert), under 10 actions in the turn and 30 in the hour;
   - otherwise a card goes on the Assistant session (`approval_request`, `origin: "endpoint"`, the server-built `summary`), and the MCP call waits for the first answer.
4. **Stale check** (`settings_tools::apply_set`): after Allow every value is read again; if one moved while the card waited nothing is written and the answer is `outcome: "stale"`.
5. **Write** through the panes' own routes (`settings_route::in_process`), then the change is recorded with `approval: "card" | "full"` and `origin: "ppm" | "telegram"`. A failure part-way names what was already changed.

A denied, withdrawn, timed-out or unavailable call answers an error `{outcome, action, reason, note}` ("Nothing was done, and this is final…").

## Approval broker (`assistant/approval_broker.rs`)

- A card waits **without limit** unless `PPM_ASSISTANT_APPROVAL_TIMEOUT_MS` (100 ms … under the provider's tool timeout) is set; the window starts when the card is on screen, not while it queues behind another.
- At most 4 requests waiting per session, 20 asked per minute per session, 64 waiting in all (the reference's device-broker limits and wording).
- One card slot per chat: a request that finds it taken polls every 100 ms until it is free (the reference queues).
- An answer counts only from the session it was asked in; the first answer wins.
- **Ends**: the HTTP call dropping (the `Card` guard clears the card), the user stopping the turn, the turn ending, the user typing a message instead (withdrawn); `Verdict::{Approved, Denied, Timeout, Withdrawn, Unavailable}`.
- The answer arrives on the chat socket (`approval_response` with `requestId`/`approved`), which the socket reader hands to the broker before the provider's loop sees it.

## Turn provenance (`chat/socket.rs`, `assistant/full_mode.rs`)

The server notes who opened each turn from the flags only it sets on the queued message: `_fromUserSocket` (typed in a PPM tab) → user; `_systemTurn` (PPM's own message, e.g. a task decision) → `PpmUi`; `_watchTurn` → `Watch`; none → another chat's message. A client's own `_systemTurn`, `_watchTurn`, `_extension` and `_collabExpectedMode` are stripped by the socket reader. The origin is fixed by the turn's **first** message (typing into a PPM-started turn does not make it the user's) and cleared when the turn ends, which also resets the per-turn Full-mode count and withdraws cards still waiting.

## Settings-save listeners (`assistant/save_listeners.rs`)

`SaveBus` is `onAssistantSettingsSaved`: every save of the `assistant` row — the pane's `PUT /api/assistant/settings` (which is also how a settings tool writes) and the new-features answer (`bootstrap/choices.rs`) — calls the listeners with the settings before and after; a save that changed nothing is not news and a panicking listener does not stop the others. `startup_permissions_changed` is the pure decision the reference's chat listener uses.

## Deviations and open dependencies

- **Telegram provenance**: `TurnOrigin::Telegram` exists and records `origin: "telegram"`, but nothing sets it: the Telegram bridge's `ChatControl` port is installed only in tests, so a Telegram-typed turn cannot reach Full mode here yet.
- **`watch` turns**: refused by the broker, but no sender marks a turn `_watchTurn` until the Assistant wake queue is installed.
- **Digest `rearm`** (the reference's other save listener): the digest scheduler is not started by the server, so nothing subscribes.
- **Restart of idle Assistant chats** when `startup_permissions_changed`: not needed. The reference keeps a provider subprocess alive between turns and has to restart it; this build starts the CLI per turn with the current settings, so the next turn already runs under them (a turn in progress finishes under the old mode in both).
- **Other hard limits** of Full mode (git push, public links, database writes, private folders, extension commands, another chat's card) belong to tools this build does not have; `full_mode::hard_limit` is the one place they join.
- **Trace**: the reference writes an `assistant_auto_approved` trace event for each action Full mode let through; here the settings change row (`approval: "full"`) is the record, as there is no server trace writer in this build.
- **Not ported**: `settings_install` / `settings_install_status` (they need the installers).
- A card queued behind another is polled, not queued (above).

## Verifying

```
CARGO_TARGET_DIR=<own dir> scripts/locked-cargo.sh test assistant::
CARGO_TARGET_DIR=<own dir> scripts/locked-cargo.sh build <dir>
PORT_RUST=8343 PORT_REFERENCE=8345 PPM_RS_BINARY=<dir>/ppm-server tests/contracts/run-on-private-ports.sh p8-settings-mcp
```

The contract compares the tool's text, not the frame around it (`output` is the bare text in Rust and a JSON string of content blocks in the reference), and a stopped turn only by what it did (the reference ends it with a `done` frame, Rust with the chat going idle — the Stop contract's business). It found and fixed two Rust wording slips from the read half: `settings_get`'s `value` came after `shown`, and a write's answer put `changes` before `approval`. `start-chat-fixture.ts` serves the scripted API only to suites it names, so `p8-settings-mcp` is in its list and in `run-p1.sh`'s.

Unit tests: `full_mode.rs` (the decision table, the caps, origins), `approval_broker.rs` (limits, first answer, session binding, withdraw), `save_listeners.rs` (bus, startup switches). The paired contract `p8-settings-mcp` drives the real Claude CLI against the fake Anthropic API only (`tests/e2e/fixtures/bash-script-anthropic-api.ts`: `ASSISTANT: get|set <json>`, `undo <id>`, `sets <n>`) and compares both servers step by step: allow, deny, a value that moved while the card waited, the turn stopped while it waited, refusals that ask nobody, Undo (allow, again, missing, moved since, deny), Full mode (no card for a direct setting, a card for a permission-changing one, the eleventh action of a turn asks, the count restarts next turn), back to Ask, and the tools off.
