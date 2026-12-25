# ppm/468: Rust still to build (Mac)

Branch `feat/ppm468-card-snooze`. Nothing in `ppm-server` has been compiled yet (no cargo on HIEN-PC). The first build may
turn up small compile errors; fix them on the same branch.

## Changed files (ppm-server/src)
- New: `assistant/card_snooze.rs`, `card_snooze_choices.rs`, `card_snooze_service.rs`, `card_snooze_tool.rs`,
  `card_snooze_tests.rs`, `card_snooze_choices_tests.rs`, `assistant/telegram/card_snooze_buttons.rs`
- Changed: `storage.rs` (migration), `assistant/schema.sql`, `assistant/mod.rs`, `cards.rs` (routes, render),
  `card_store.rs` (cas clears the snooze), `report_update.rs` (an urgent card rewritten while snoozed comes back), `report_cleanup.rs` (list filter, order, expiry), `managers.rs`,
  `card_outbound.rs` (snoozed/resurfaced/unsnoozed + 4 tests), `waiting_cards.rs` (+1 test), `startup.rs` (wake loop),
  `hub_tools.rs` (`chats_attention.snoozed`), `hub-tools.json` (`card_snooze`), `tool_policy.rs`, `mcp.rs`,
  `instructions/read-tools.md`, `telegram/card_relay.rs`, `telegram/backend.rs`, `telegram/inbound.rs`, `telegram/mod.rs`

## Commands (own worktree, own CARGO_TARGET_DIR, RUST_MIN_STACK=16777216)
1. `cargo build -p ppm-server`
2. Each filter, reporting how many tests it ran (a filter that runs 0 tests is a failure):
   - `cargo test -p ppm-server assistant::card_snooze_tests` (17)
   - `cargo test -p ppm-server assistant::card_snooze_choices_tests` (9)
   - `cargo test -p ppm-server assistant::card_snooze_tool` (1)
   - `cargo test -p ppm-server assistant::telegram::card_snooze_buttons` (4)
   - `cargo test -p ppm-server assistant::card_outbound` (3 golden traces + 5 new)
   - `cargo test -p ppm-server assistant::report_tools` and `assistant::report_update` (a re-filed or rewritten urgent card comes back)
   - `cargo test -p ppm-server assistant::waiting_cards` (includes `a_snoozed_card_is_not_rung_as_overdue`)
   - `cargo test -p ppm-server assistant::report_cleanup` and `assistant::card_store` (order/filter changes)
   - `cargo test -p ppm-server assistant::hub_tools` and `assistant::tool_policy` (new tool listed and allowed)
   - `cargo test -p ppm-server storage` (migration on an older database)
   - `cargo test -p ppm-server assistant::telegram` (keyboard, inbound, relay)
3. Then the whole `cargo test -p ppm-server assistant::` and `cargo clippy -p ppm-server`.

## Worth a look after it builds
- `chats_attention` gained `snoozed` and `waitingCounts.snoozed`: any golden output of it must take the new keys.
- `card_relay.rs` `snoozed()` / `resurfaced()` edit Telegram copies; the approval and question copies (relay's own
  approval cards) are left alone, so "⏰ Later" is on manager cards and reports only.
- E2E with the real server: `SNOOZE_LIVE_API=1 node tests/e2e/waiting-card-snooze-e2e.mjs` with this branch's binary.
