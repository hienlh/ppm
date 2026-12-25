# Signed papers (ppm/482)

The user signs, in advance, one exact action a chat may later run without a card, even in a turn PPM opened on its own
(a schedule, a wake-up). Design: `plans/reports/261225-ppm482-signed-approval-design.md` (main checkout). Wave 1: the
core and a limit reset. Wave 2: what the user signs in advance (group C): a message sent out with its exact draft, a
merge once CI is green, a message to a chat.

## The book

- `ppm-server/src/papers/store.rs`, tables `approval_papers`, `approval_paper_uses`: what was signed, for which chat,
  the window (at most 7 days), uses (1 to 5), who signed (`user`), through which channel (`ws`: the card in the chat;
  `telegram`) and when; every presentation, refusal (with why), use and revocation. An AI's answer (`assistant`) and the
  card-answer route (`assistant_card`, callable by any PPM token holder) never sign.
- Each check re-reads the row, re-hashes its locked target and re-checks PPM's limits, so no row opens an on-the-spot
  action or more than 5 uses or 7 days; the hash has no secret key, so the database itself stays the boundary against
  someone who can write it.

## What a paper may stand for (`papers/target.rs`, `papers/target_shell.rs`)

| Kind | Locked | Checked again when used (`papers/conditions.rs`) |
|---|---|---|
| `settings_action` | `settings_run` `claude_limit_reset` (account, grant optional) or `codex_reset_credit` (account) | — |
| `message` | the exact shell command (recipient and place are in it) and the sha256 of the one draft file it sends | the draft file hashes the same; Claude: PPM sends its own copy of the text it just checked (`<PPM home>/paper-drafts`, through `updatedInput`), so the file cannot be swapped before the send |
| `merge` | exactly `gh pr merge <N> --repo <owner/name>` with `--squash`/`--merge`/`--rebase`/`--delete-branch`/`--subject`/`--body`/`--match-head-commit <full sha>` (never `--admin`, `--auto`), repo, PR, the base and head branches GitHub named at signing, and the money and rules paths the project declared then | PR open on those branches, every check passed at the head commit (none reported is not green), GitHub's `mergeStateStatus` `CLEAN` (or `HAS_HOOKS`), a blind check when needed; Claude: PPM adds `--match-head-commit <checked sha>` through `updatedInput` and checks the result is still the one merge; Codex cannot change a command, so there the signed command must already pin the commit |
| `session_message` | the target chat and the sha256 of the exact text (`send_to_session`, a message or escalation card) | — |

- Every shell command a paper locks is one plain command line: no `;`, `&`, `|`, redirection, `$`, backquote, brace,
  glob, `~` or line break anywhere (and no backslash in bash), so nothing rides after the signed words or the pin.
- A message command is one fixed sender reading one draft file, nothing else: `gh pr comment`, `gh issue comment` or
  `gh pr review --comment` with `--repo` and `--body-file`; or bash's `curl` posting `@<file>` to a messaging service's
  `https://` address (Slack, Telegram, Discord, Teams, mail APIs…) with only `-X POST`, a `Content-Type` header and the
  quiet and fail flags. No interpreter or script (its text would not be locked), no approving review, no other header (a
  key would land on the card and in the book). Jira and Slack skill scripts cannot be signed yet.
- A merge into `main`, `master`, `prod`, `production`, `release` or `live` is signed on the spot, like a push there.
- Only the exact command matches: other flags, another PR, another shell, extra words are no match.

## Blind checks (`papers/blind.rs`)

- A merge needs one when the signer marked the PR (`blindCheck: true`: it touches money or rules) or it changes a path
  the project declares in `.ppm/papers.json` (`{"blindCheck": ["src/payroll/**"]}`): the paths declared when the user
  signed (locked with the paper) and any declared since, so the chat's own folder cannot narrow them. A PR that changes
  `.ppm/papers.json` itself needs one. GitHub lists at most 100 files: a PR at that limit needs one whenever any path is
  declared.
- A project with no declaration needs none, and the signing card says so loudly; for a Nxsys repo: "The Nxsys project has
  not declared its money and rules paths yet, so this merge needs no blind check."
- Any chat records a verdict with `blind_check_submit` (repo, PR, full head sha, match/differs/unsure, cases, sources);
  PPM records the calling chat. A merge paper counts only a check by a chat other than the one presenting it, the one
  named on it and the one that proposed it, and not one any of them opened (`chat_spawns`, at any depth); any `differs`
  or `unsure` from such a chat holds it back. A new commit needs a new check. PPM does not yet open the checking chat
  itself, and a chat holding another chat's session token could still write as it.

## On the spot, never by paper

Deploying to production, public releases, writing or deleting real data, the vault, widening permissions or a chat's
mode, changing rules (`target::on_the_spot`, checked first everywhere; for shell commands its own word list, then the
Smart hard limits' production, delete, secret and permission kinds). Tested to never meet the signable list.

## Where a paper is checked (`papers/gate.rs`)

- `approval_broker::request_with_paper` (the Assistant's own tools, a limit reset).
- A chat's shell tool calls: Claude's permission hook (`chat/socket.rs`, after the machine guard, the Overnight fence and
  Bypass's own allow) and Codex's command approvals (after the machine guard; not in Bypass, which runs the command
  anyway, and never for a command sent as a raw word list, which joined back could read as another command). A
  command that may be heavy keeps the ordinary road, so it still waits for the machine's queue.
- `collab/approvals.rs request` (a message or escalation card of `send_to_session`).
- Not `collab/deferred_live.rs`: only script-schedule proposals pass there, which no paper may allow yet.
- When no chat holds a paper, none of this is worked out.

## Tools

- `ppm-assistant` (`papers/tools.rs`, `papers/propose.rs`): `paper_propose` (card, always asks, Full mode included;
  refused in a turn PPM opened on its own; `chat` names the chat that may present it, this Assistant chat by default; it
  reads the PR's branches from GitHub and the draft file's text before the card, and the card shows them), `paper_use`,
  `paper_list`, `paper_revoke`. No tool edits, moves or copies a paper.
- `ppm-sessions` (every project chat, not the Assistant): `paper_use` and `blind_check_submit`.
- Card lines: `src/web/lib/ppm-tool-summaries-papers.ts`.

## Where a paper is signed

- On the `paper_propose` card in the PPM Assistant's own chat (`ws`), or on Telegram. Every Telegram button press
  passes `check_access` first (`assistant/telegram/inbound.rs` `press_action`): only a private chat, connected and
  pressed by the person who connected it. A press by anyone else, or in a group, answers nothing and is only logged.
- The card's facts say so ("Sign it"). The card is the Assistant's own, so it is not mirrored into the "Waiting on you"
  bar (`waiting_cards.rs`: the Assistant's own sessions are left out); the card-answer route the bar uses
  (`assistant_card`) never signs, since any PPM token holder can call it.

## The night case (wave 1)

1. Evening: Miu calls `paper_propose` (reset of account X, until 08:00 UK, 1 use); the user signs on the card.
2. 07:30: a wake-up turn opens Miu's chat (unattended). Miu calls `paper_use` with the number, then
   `settings_run claude_limit_reset`. The broker spends the one use and the reset runs; the settings history records
   it as allowed on a card with the paper named in its note, and the paper's book gets `spent` then `done` or `failed`.
3. Without `paper_use`, or with any other call, the turn is refused as before.

## Known limits

- A reset that fails after its paper was spent still uses up that use: sign a second use if a retry should be possible.
  A shell command's outcome is not written to the book (only `spent`).
- A held paper lapses after 30 minutes even when PPM never saw the turn end.
- Codex sends the draft file itself, checked a moment before: a writer in that moment could still swap it.
- Reading the PR from GitHub (`gh pr view`, up to 30 seconds) holds that chat's tool call while it waits.
- A paper names a chat by the id given at signing; a Codex chat renamed later is still matched through its ids.
- The paper tools on `ppm-sessions` are not in Settings → Tools' switch list (`chat/tool-names.json`): they stay on.
- The Assistant cannot use a paper in an unattended turn for `send_to_session` to a non-manager chat: `collab/send.rs`
  refuses that before any card.

## Later waves

- Tell a person's press in PPM from a call made with the PPM token, so the "Waiting on you" bar can sign too.
- DEV/staging deploys and spending within a limit, the second confirmation on signing, a Settings page and Telegram list,
  PPM opening the blind-check chat itself, a refund when the call a paper stood for fails, script-schedule papers
  (`collab/deferred_live.rs`).
