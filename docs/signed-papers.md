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
| `merge` | exactly `gh pr merge <N> --repo <owner/name>` with `--squash`/`--merge`/`--rebase`/`--delete-branch`/`--match-head-commit <full sha>` (never `--admin`, `--auto`, `--subject`, `--body`), repo, PR, the base and head branches GitHub named at signing, and the money and rules paths the project declared then | PR open on those branches, every check passed at the head commit (none reported is not green), GitHub's `mergeStateStatus` `CLEAN` (or `HAS_HOOKS`), a blind check when needed; Claude: PPM adds `--match-head-commit <checked sha>` through `updatedInput` and checks the result is still the one merge; Codex cannot change a command, so there the signed command must already pin the commit |
| `session_message` | the target chat and the sha256 of the exact text (`send_to_session`, a message or escalation card) | the chat may be named by any id it goes by (the id PPM gave it, a Codex thread id, an Antigravity ACP id): signed under one, sent under another, it is the same chat (`gate::chat_aliases`) |

- A message paper also locks the permission mode the target chat would run the message in when the paper is proposed
  (`targetMode`, read by PPM with `permission_mode::target_mode`, as the card of such a message shows it; whatever the
  AI names is replaced). When the paper is used, PPM reads the mode again (`gate::same_mode`): another mode, and the
  paper is not used and its book gets `refused` with both modes. The signing card shows it ("While it runs in").
  Papers signed before this name no mode and are not held to one. A proposal must name the exact text, never only
  its sha256, so the user reads what they sign.
- A message whose text looks like a secret (`collab::assistant_guards::looks_like_secret`) can never be signed: PPM
  shows such a message to the user each time.

- Every shell command a paper locks is one plain command line of a few ASCII characters (`target_shell::plain_command`:
  letters, digits, the space and `-_./:=+'`; bash also `@` and `"`; PowerShell also `\`), with no empty word and no word
  ending in `\`. PPM and the shell then read the same words: no separator, redirection, substitution, glob, tab, line
  break, Unicode blank, dash or quote, PowerShell `,`, `--%` or splat, so nothing rides after the signed words or the pin.
- A message command is one fixed sender reading one draft file, nothing else: `gh pr comment`, `gh issue comment` or
  `gh pr review --comment` with `--repo` and `--body-file`. No interpreter or script (its text would not be locked), no
  approving review. **No `curl`**: a Slack, Discord or Teams webhook address or a Telegram bot token is a secret, and no
  card and no paper book holds a secret. Slack, Telegram, Jira, mail and skill scripts cannot be signed in wave 2.
- A merge takes no free text (`--subject`, `--body`): a value PPM reads as text is where a shell splitting words
  differently could slip in `--admin`.
- A merge into a release branch is signed on the spot, like a push there. One rule serves both
  (`hard_limit_shell::is_protected_branch`), in any letter case: `main`, `master`, `trunk`, `stable`, `prod`,
  `production`, `release(s)` or `live` as the first or last part of the name (`release/1.2`, `eu/prod`); a first part
  such as `release-1.2`, `prod2`, `production_us` or `eu-prod`; the same in the last part under `env/`, `environments/`
  or `deploy/` (`env/prod-eu`). `staging`, `develop` and `hotfix/x` can be signed. It misses `v1.2`, `1.x`,
  `api-prod-eu`, `eu-prod2`, `eu-live`, `app-release` and `main-v2`.
- The base is judged when the paper is proposed (as GitHub names it) and again when it is used: PPM asks GitHub for the
  PR's base and refuses one that differs from the signed base. **Open gap**: `gh pr merge` cannot be told which base is
  meant, so a base changed on GitHub between that check and the moment `gh` runs is not seen. The commit is pinned; the
  base is not.
- Only the exact command matches: other flags, another PR, another shell, extra words are no match.

## Blind checks (`papers/blind.rs`)

- A merge needs one when the signer marked the PR (`blindCheck: true`: it touches money or rules) or it changes a path
  the project declares in `.ppm/papers.json` (`{"blindCheck": ["src/payroll/**"]}`): the file on the PR's base branch on
  GitHub (read with `gh api`), the one in the chat's project folder, and the paths declared when the user signed (locked
  with the paper), so the chat's own folder cannot narrow them. A PR that changes
  `.ppm/papers.json` itself needs one. GitHub lists at most 100 files: a PR at that limit needs one whenever any path is
  declared.
- A project with no declaration needs none, and the signing card says so loudly; for a Nxsys repo: "The Nxsys project has
  not declared its money and rules paths yet, so this merge needs no blind check."
- Any chat records a verdict with `blind_check_submit` (repo, PR, full head sha, match/differs/unsure, cases, sources);
  PPM records the calling chat. A merge paper counts only a check by a chat other than the one presenting it, the one
  named on it and the one that proposed it, and not one any of them opened (`chat_spawns`, at any depth; a Codex chat's
  row id and thread id count as the same chat); any `differs`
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
- `collab/approvals.rs request` (a message or escalation card of `send_to_session`), through
  `gate::spend_and_announce`, which spends the paper and tells the chat the call ran on it.
- The PPM Assistant's `send_to_session` to a chat that is not a project's manager chat, in a turn PPM opened on its own
  (`collab/send.rs`): without a held paper it is refused as before (`UNATTENDED_MANAGERS_ONLY`); with one, the secret
  guard and the one-hour duplicate guard still stand, then `gate::spend_and_announce` must spend it for exactly that text
  to exactly that chat, or the message is refused as before. A target whose account would refuse the turn is refused
  before the use is spent.
- Whichever road spent it (this one or a card's), the book gets `spent`, then `done` once the message is delivered, or
  `failed` with why: delivery failed, the target's mode changed before the send, or the pair limit stopped it after an
  escalation card was answered by the paper (`collab/send.rs` `PaperUse`).
- Not `collab/deferred_live.rs`: only script-schedule proposals pass there, which no paper may allow yet.
- When no chat holds a paper, none of this is worked out.

## Every refusal while a paper is held goes in its book (`gate::note_refusal`)

A chat that holds a paper and is refused a call a paper could name (a shell command, a message to a chat, a Settings
action) gets a `refused` line in that paper's book with the guard's reason: the Assistant's broker (any answer but
yes), the session tools' cards (`collab/approvals.rs`, any refusal), the Assistant's message guards in `collab/send.rs`
(paused pair, secret, duplicate, budget, account, managers only), the session tools' call limits and a target PPM
cannot find, the refusal of a card in a turn PPM opened on its own (`chat/socket.rs`, Claude, Codex and Antigravity),
the Overnight fence and the machine guard. The held paper is found when the guard runs, so a line written a moment
later, or after a card waited, still lands after the turn let the paper go. The line names only what a paper locks (a
message's chat and the sha256 of its text), never the text. When the held paper did not match the call, the book also
has the paper's own reason (`the paper allows only …`); that reason is the only line for a shell command a later rule
refuses (Smart, a remembered rule, the judge, the Codex Assistant's read-only shell, the user's "no" on its card).

## Refused when proposed: a paper the chat could never use (`papers/usable.rs`)

`paper_propose` refuses before any card a paper whose chat could never use it, so the user never signs one that does
nothing: a Settings action for a chat that is not a PPM Assistant chat; a message to a chat the holder cannot message at
all (itself, an unknown chat, an Assistant chat, another project's chat from a project chat); the Assistant's message to
a project's manager chat (it never asks, so a paper would never be used); a shell paper for a chat other than Claude or
Codex (only their commands are checked against a paper); a merge paper for a Codex chat whose signed command does not
pin `--match-head-commit <sha>`.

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
- Reading the PR from GitHub (`gh pr view` and `gh api`, up to 30 seconds each) holds that chat's tool call while it waits.
- A PPM home whose path holds a character outside the plain set (a `(`, say) makes Claude message papers fail closed: PPM
  cannot name its copy of the draft, so the paper is not used (no use is spent).
- Whether Codex's command string quotes exactly the arguments it runs on Windows is not proven; the plain set keeps the
  words PPM reads and the words a shell passes the same for the commands papers allow.
- Nothing stops `gh` reading its own config (`~/.config/gh`, `GH_HOST`, `GH_TOKEN`) or a shell alias: a chat that can
  write those can still change what a signed `gh` command does.
- Papers signed before these rules (a merge with `--subject` or `--body`) no longer match: they fail safe, and the card is
  shown as before.
- A paper names a chat by the id given at signing; a Codex chat renamed later is still matched through its ids.
- The paper tools on `ppm-sessions` are not in Settings → Tools' switch list (`chat/tool-names.json`): they stay on.
- A message sent on a paper whose delivery then fails still uses up that use; the book says `failed` and why.
- `paper_propose` does not refuse a project chat's message paper that would never be asked for (the target runs with no
  more permissions than the sender, so no card comes up): modes can change before the paper is used.

## Later waves

- Messages to Slack, Telegram, Discord, Teams or mail: once PPM sends them itself through a channel of its own or the
  vault, so no webhook address or bot token is on the command, the card or the paper book. Until then a `curl` cannot be
  signed (`target_shell::message_draft`).
- Tell a person's press in PPM from a call made with the PPM token, so the "Waiting on you" bar can sign too.
- DEV/staging deploys and spending within a limit, the second confirmation on signing, a Settings page and Telegram list,
  PPM opening the blind-check chat itself, a refund when the call a paper stood for fails, script-schedule papers
  (`collab/deferred_live.rs`).
