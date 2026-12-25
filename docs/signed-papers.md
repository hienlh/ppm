# Signed papers (ppm/482, wave 1)

The user signs, in advance, one exact action a later turn may run without a card, even a turn PPM opened on its own
(a schedule, a wake-up). Design: `plans/reports/261225-ppm482-signed-approval-design.md` (main checkout).

## What wave 1 covers

- **The book** (`ppm-server/src/papers/store.rs`, tables `approval_papers`, `approval_paper_uses`): what was signed,
  for which chat, the window (at most 7 days), uses (1 to 5), who signed (`user`), through which channel (`ws`: the card
  in the chat; `telegram`) and when; every presentation, refusal, use and revocation. An AI's answer (`assistant`) and
  the card-answer route (`assistant_card`, callable by any PPM token holder) never sign. Each check re-reads the row,
  re-hashes its locked target and re-checks PPM's limits, so no row opens an on-the-spot action or more than 5 uses or
  7 days; the hash has no secret key, so the database itself stays the boundary against someone who can write it.
- **What a paper may stand for** (`papers/target.rs`): `settings_run` with `claude_limit_reset` (account locked, grant
  optional) or `codex_reset_credit`. Nothing else in this wave.
- **Signed only on the spot, never by paper** (`target::on_the_spot`, checked first everywhere): deploying to
  production, public releases, writing or deleting real data, the vault, widening permissions or a chat's mode,
  changing rules. Tested to never meet the signable list.
- **Where a paper is checked**: `approval_broker::request_with_paper`, before the refusal a turn PPM opened on its own
  gets and before Full mode. Every Assistant tool that asks goes through it; only a call `target::of_call` recognises
  can match, so every other tool asks exactly as before.
- **Tools** (`ppm-assistant`, `papers/tools.rs`): `paper_propose` (card, always asks, Full mode included; refused in a
  turn PPM opened on its own), `paper_use` (direct: holds the paper for this turn only and for one call at a time,
  `papers/hold.rs`),
  `paper_list` and `paper_revoke` (direct). No tool edits, moves or copies a paper. Card lines:
  `src/web/lib/ppm-tool-summaries-papers.ts`.

## The night case

1. Evening: Miu calls `paper_propose` (reset of account X, until 08:00 UK, 1 use); the user signs on the card.
2. 07:30: a wake-up turn opens Miu's chat (unattended). Miu calls `paper_use` with the number, then
   `settings_run claude_limit_reset`. The broker spends the one use and the reset runs; the settings history records
   it as allowed on a card with the paper named in its note, and the paper's book gets `spent` then `done` or `failed`.
3. Without `paper_use`, or with any other call, the turn is refused as before.

## Later waves

Chat tool cards (Claude and Codex, `chat/socket.rs` `approval_with`/`refuse_unattended_card`), `collab/approvals.rs`,
`collab/deferred_live.rs`, group C papers (drafts, merge with CI, DEV deploys), the second confirmation on signing, a
Settings page and Telegram list, and `paper_use` on `ppm-sessions` for every chat.
