# ppm/528 parts 2-4: fewer approval cards in Design chats and in chats the manager opens

Status: PLAN ONLY, nothing below is implemented. Parts 2-3 loosen approvals, so the user decides first.
Done tonight on branch `fix/ppm528-design-approvals`: ppm/532 (variants past the canvas cap) and part 1
(`design_check` renders the page headlessly when no canvas is open, and takes `file` for a variant).
Part 1 removes the cause of most cards (own server + headless Edge); parts 2-4 cover what is left.

## What the code does today (verified)
- A Design chat runs under `design_policy` (`chat/claude_spawn.rs:390`, only in `acceptEdits`). Pre-approved:
  `design_check` and `Read/Write/Edit/Glob/Grep` through `design_mcp::allow_file_tool` (`design_mcp/mod.rs`):
  the path is resolved component by component (symlinks followed, `..` popped) and must stay under the chat's cwd.
  Everything else, Bash included, becomes a card (`chat/socket.rs:8750`, `:8928`).
- `allow_file_tool` is rooted at the chat's **cwd**, not at `designs/<slug>/`. If the cwd is the project root, a Design
  chat may already Write/Edit anywhere in the project without a card. To verify first (open question 1).
- A Design chat skips the Smart hard limits (`fixed_limits = Vec::new()` for `design_policy`, `socket.rs:8938`).
- The shell splitter for Smart approvals exists (`smart_approval/shell_words.rs`, `shell_groups.rs`,
  `shell_path_anchor.rs`) and the standing rule is: syntax it cannot read = unknown = ask, never a new parser
  (memory m-fb5d9c61).
- The manager already hears of cards: `assistant/manager_signals.rs` mirrors every `approval_request` of a project's
  chats to the owner and times an unanswered card as overdue. Nothing records how many cards a chat kind got.

## Part 2 - commands that stay inside the chat's design folder run without a card
Rule (all must hold, else the call stays a card): the shell call parses with the existing splitter into simple commands
joined only by `&&`, `;` or `|`; every program is in the allowlist below with only the flags listed; every path operand
resolves inside the allowed roots; no expansion the splitter cannot resolve.

| Program | Allowed | Roots |
|---|---|---|
| `ls cat head tail wc grep rg file stat du diff` | read | `designs/<slug>/`, read-only `designs/systems/*`, `designs/tokens.css` |
| `mkdir touch` | write | `designs/<slug>/` |
| `cp mv rm` | write, **files only** (no `-r -R -a -L -H -P`, no globs that reach a directory) | `designs/<slug>/` |
| `sed -n`, `sed -i` | read / write in place | `designs/<slug>/` |
| `> file`, `>> file` | redirect target | `designs/<slug>/` |
| `find` | read; `-exec -execdir -delete -ok -fprint*` refused | as reads |
Never in the allowlist: interpreters (`python node bun sh bash pwsh`), `curl wget nc ssh`, `git`, package managers,
`ln`, `chmod chown`, `xargs`, `tee`, `eval`, `source`, `env`, `sudo`, anything that starts a server or a browser.
PowerShell tool calls: always ask in v1.

Threat model (each row gets a test; the hard cases are in the last column):
| Attack / accident | Decision | Why |
|---|---|---|
| `..` in a path (`cat ../../.env`) | ask | lexical `..` never trusted; resolve against the real folder, then require `starts_with` |
| Absolute path outside (`/etc/passwd`, `C:\Users\...`, UNC, `\\?\`) | ask | not under a root |
| `~`, `$HOME`, `${X}`, backticks, `$(..)`, process substitution | ask | expansion the splitter cannot resolve |
| Symlink / junction / reparse point inside the folder pointing out | ask | canonicalise the longest existing prefix (as `allow_file_tool` does) and refuse any `is_symlink_or_reparse` component |
| Link created earlier in the same call | n/a | no allowlisted program creates links; `cp -r/-a` and `find -L` are excluded |
| Check-to-run race (swap a dir for a link between decision and exec) | residual, accepted | only the chat itself writes there and it cannot make links; documented, not solved |
| Windows: `..` with `\`, drive-relative `C:x`, trailing dot/space, 8.3 names, `file::$DATA`, case | ask | compare after canonicalisation with the platform's case rule (`platform_win::path_starts_with`) |
| Globs (`cat ../*`, `rm *`) | ask unless the glob has no `/` and no `..` and expands inside the folder | expand ourselves, check each match |
| Write outside the folder, or into `designs/<other-slug>/`, `design.json` of another design | ask | root is exactly this chat's slug |
| Secrets inside the folder | ask | run `fixed_hard_limits` first, which design chats skip today |
| Big or destructive write (`rm` of > N files, `> file` over an existing non-empty file) | auto up to N=20 files; beyond that ask | bounds the blast radius of a model mistake |
Files: new `chat/design_shell_scope.rs` (decision, ~200 lines), called next to `allow_file_tool` at both
`design_policy` sites in `chat/socket.rs`; tests `chat/design_shell_scope_tests.rs` (table-driven, unix symlink fixture,
Windows junction fixture on HIEN-PC only). Also narrow `allow_file_tool`'s root from cwd to `designs/<slug>/` for
Write/Edit (Read stays project-wide) if question 1 shows it is the project root.
Cost: ~1 day. Rollback: one config flag `design.shell_scope` (default off until the user turns it on).

## Part 3 - out-of-scope commands are refused with an alternative, not shown as a card
Only for intents PPM can name and has a better way for; anything unrecognised keeps its card.
| Recognised | Reply to the chat (deny, no card) |
|---|---|
| `python -m http.server`, `npx serve`, `php -S`, `bun/node` that listens, `vite`, `live-server` | "Do not serve the design. Call design_check (file=...) to see and check any variant." |
| Edge/Chrome/chromium headless, `--screenshot`, playwright/puppeteer, `start/open <url>` | same |
| `curl/wget` of an external page | "Design pages may load only the design CDNs; fetch nothing else. Ask the user for the asset." |
| Write or `rm` outside `designs/<slug>/` | "Write only inside designs/<slug>/; ask the user to change anything else." |
Deny, not ask, because the user has no useful decision to make; the chat is told what to do instead. Risk: a wrong match
blocks real work, so patterns are matched on the parsed program + flags (not substrings) and every deny is logged to the
card counter (part 4b) as "refused" so false denials show up.

## Part 4a - the manager hears first, for chats it opened
Today the manager is told after the card is shown. Options, user's call:
- **A (recommended)**: unchanged card for the user, but the manager gets the full call (tool, input, cwd, child) the moment it
  appears, with a one-line "why" from the child's last message, so it can answer for the user in chat or pre-empt.
- B: the manager may approve calls that are inside part 2's scope or purely read-only; everything with a hard limit, network,
  secrets, outside the project, or destructive always goes to the user. Manager approval is recorded with its chat id and shown
  on the card ("approved by manager"), and falls back to the user's card after 60 s so a busy manager never blocks.
- C: manager decides everything (not recommended: memories m-7c1c0445 / m-0f515f45 say an AI shell can hold the PPM token, so a
  manager "approval" is weaker proof than the user's).
A child may never approve for itself or for a sibling. B needs the same threat table as part 2 for the manager's allowlist.

## Part 4b - count approval cards per chat kind over 7 days
No table records cards today. Add `approval_card_log(at, chat_kind, project_key, tool, outcome)`, chat_kind in
{design, manager_child, ordinary, assistant, extension, unattended}, outcome in {answered_ok, answered_no, auto_scope,
auto_rule, refused, overdue}; written where the card is shown and where it is answered (`chat/socket.rs`, one helper).
Read by a new Assistant **read** tool `approval_card_counts {days: 7}` (protection level: read, no approval), with a card
per CLAUDE.md "Every PPM tool gets a card": reader in `src/web/lib/ppm-tool-summaries-sessions.ts`, entry in
`ppm-tool-card-coverage.test.ts`. Rows older than 30 days pruned. Migration name by domain: `approval_card_log`.
Success metric: Design and manager-child cards per day drop below the ordinary-chat average after parts 1-3.

## Order, tests, open questions
Order: 4b first (it measures the rest), then 2, 3, then 4a. Each lands with its table-driven test and a Mac-lane run.
Open questions for the user:
1. What is a Design chat's cwd: project root or `designs/<slug>/`? (decides whether Write/Edit is already too wide)
2. Part 2 allowlist: is `rm` of files inside the design folder acceptable without a card?
3. Part 3: deny with an alternative for the four recognised intents, yes or no?
4. Part 4a: A, B or C?
5. Codex Design chats: `default_tools_approval_mode:"approve"` covers `design_check` only; does a Codex shell go through the same card path? Not checked.
