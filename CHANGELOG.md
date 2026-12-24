# Changelog

## [0.28.0] - 2026-12-24

PPM is now written in Rust. It is the same app: the same `ppm` command, the same npm package (`@hienlh/ppm`) and the same data folder, and your 0.27 data moves over by itself.

### Changed
- The server, the command line and the supervisor are one Rust binary, installed by npm or Bun as before.
- Bun 1.3.11 or newer (1.4.4 on Windows) must be on your `PATH`; the install scripts check it.
- The first `ppm start` after the upgrade builds a new database (`ppm-rs.db`) from a copy of your 0.27 data and renames the old files to `ppm.db.bak-v<schema>-<date>`; no other command does this.
- A 0.27 autostart entry is rewritten to start the new build.
- The install scripts for macOS, Linux and Windows install with Bun or npm and pick the newest version that has a build for your machine.
- Stable machines follow the npm tag `latest`, beta machines the tag `next`; a stable machine is never offered a prerelease.

### Added
- Voice replies read aloud on the host (Listen, auto-listen, Telegram voice notes), and voice input follows the language set in Settings → Voice.
- Waiting on you is its own window: a grouped inbox with a key for every action, replies in a pinned area, and cards that say what each button does.
- The PPM Assistant can read and change most of Settings, and can run the Settings window's one-off actions.
- Tasks can have a due time and milestones, and PPM wakes the task's chat at each one.
- Usage caps per account (5-hour, weekly, Claude Fable weekly); an account at its cap is skipped.
- Codex accounts can keep a share of each week for work only Codex does, and Codex chats take audio and video attachments.
- PPM wakes a chat that stopped while still on duty, or that was left waiting on another chat's answer.
- Remote Desktop on Windows opens on PPM's own viewer at once; the lock screen and UAC prompts sit behind an Unlock button.

### Platforms
- macOS (Apple silicon and Intel, macOS 11 or newer), Linux x64 and arm64 (glibc 2.17 or newer) and Windows x64.
- The Windows binary needs the npm package `@hienlh/ppm-win32-x64` of the same version as `@hienlh/ppm`.

### Upgrading from 0.27
- On 0.27.2 or older, go to 0.27.4 first (press Upgrade, or `bun add -g @hienlh/ppm@0.27.4`), then upgrade to 0.28.
- From 0.26, go to 0.26.52 first; older data stops the first start and changes nothing.
- Stop PPM (`ppm down`), install 0.28, then run `ppm start`.
- A 0.27 install from the binary script (`~/.ppm/bin`) must leave your `PATH`, or the old `ppm` keeps winning.

### Going back to 0.27.4
- Stop PPM, move `ppm-rs.db` and `vault-files` aside, rename the `ppm.db.bak-…` and `vault-files.bak-…` files back, and install `@hienlh/ppm@0.27.4`; the steps are in the README.
- You get 0.27's data as it was at the upgrade, and Claude sign-ins that 0.28 refreshed need signing in again.
- After going back, do not press Upgrade: 0.27.4 offers 0.28 again while it is the newest stable version.

Everything else that changed during the betas is listed under 0.28.0-beta.3 and 0.28.0-beta.2 below.

## [0.28.0-beta.3] - 2026-12-20

### Added
- Usage caps per account (5-hour, weekly, Claude Fable weekly); an account at its cap is skipped.
- Accounts added with a 1-year setup-token show their usage.
- Tasks can have a due time and milestones; PPM wakes the task's chat at each one.
- Limits on messages between chats count per time window and can be set per pair or per project.
- A message-limit card can allow the pair until its task closes, on Telegram too.
- Org chart: vertical tree layout (default on phones), with agents listed apart from chats.
- An AI can make an existing chat an agent; you are told on the team-change note.
- Telegram: a free message gives the Assistant the cards the bot just sent, so "that card" is understood.
- Remote Desktop types text on a Linux X11 host, including Return and Tab.
- Waiting on you is its own window, redesigned as a grouped inbox: a key for every action, Enter to send, replies in a pinned area, and a layout that follows the window's width.
- A reply answers its card for good, and PPM makes sure the manager's answer comes back as a card; a card shows the earlier card it answers.
- Cards can ask for several choices at once, on Telegram too; a decision card is withdrawn when its task closes.
- The Assistant is one status-bar pill with a breakdown popover (a narrow cell on phones), and waiting cards show as compact rows in its stream.
- Open on a card's file opens PPM's ordinary editor tab; Markdown opens read-only with no raw HTML or outside pictures.
- Done and failed reports can be dismissed in bulk, and reports left unseen for 3 days (a setting) leave the waiting counts.
- Cards say what each button does, ask before an irreversible choice, offer Cancel, and update in place; fewer urgent cards.
- Tasks waiting on you are flagged and their manager is reminded, with a switch for the daily reminder.
- The Assistant can propose global and project manager rules on approval cards, and suggests rules for standing instructions.
- A held rules change gets Approve and Revert buttons, on Telegram too.
- Chats a manager opens get the project's `.ppm/child.md` rules.
- Machine guard (Settings → AI Provider): stops a chat from building ppm-server natively or opening PPM's live database.
- Every project chat is told which PPM features it can use (switch in Settings → Tools).
- The Assistant can change a chat's model and effort, and check or switch a chat's account (switching asks on a card).
- Codex chats take audio and video attachments (Codex CLI 0.177.4).
- Codex asks its questions with a question card in every permission mode, and the Assistant can read Codex chats.
- Remote Desktop on Windows reaches UAC prompts and the lock screen through Console Host; the Assistant can list and remove its passkeys after a card.
- The Assistant reads PowerShell commands with PowerShell's own parser before running one unasked.
- The composer shows when a Claude chat's prompt cache has gone cold; a cold chat may move to another account.
- Remote Desktop opens on PPM's own viewer at once; admin screens (UAC, lock screen) sit behind an Unlock button, and can open over Tailscale with no passkey where the machine allows it.
- Remote Desktop's "ignoring input" banner offers Show desktop and Unlock admin screens.
- Design share links from the CLI (`ppm design share create|list|revoke`) and from chats, which ask on a card first.
- PPM wakes a chat that stopped while still on duty, and one left waiting on another chat's answer (Settings → AI Provider); the Assistant lists background work and recent wakes.
- A chat is told which background task ended when PPM closes the CLI that was answering it.
- Codex accounts can keep a share of each week for work only Codex does (images, video, scripts); off unless an account sets it.
- A manager card that looks like one already open is filed only once it says how the two relate.
- The Assistant's own sends to manager chats have an hourly and daily budget (a setting, on by default).

### Fixed
- Org chart lists each manager's newest and in-use chats first, and hides "0 agents · 0 chats".
- A chat made an agent with no superior given reports to the chat that opened it.
- A task's page refreshes when its schedules change; a milestone's wake-up is listed once.
- A PPM server started by hand refuses a database a running PPM already holds.
- Clearer log lines when a review-address connector fails or a named tunnel restarts.
- An account that hits its spend limit is held until its reset and shown on its card, and a retry no longer repeats your message.
- Codex: an account out of credits is held and the chat moves to an allowed account; a stale stop notice clears.
- Usage refreshes after an import and per account, recovers from a failed sign-in, and says why a read was skipped.
- A Claude chat that cannot start within 60 seconds stops with a clear error and keeps its queued messages; account holds show in the chat.
- Waiting counts agree everywhere: decisions and unseen reports are counted apart in the status bar, the Assistant and Telegram.
- A chat keeps its identity when its provider moves it to a new session.
- Answered cards, the restart reason and the build are kept across a restart.
- Telegram: a busy database no longer loses a card's copy, and an updated card's buttons keep working.
- Antigravity sign-in keeps its token in the account's own folder.
- Windows: PPM's Chrome starts, supervisor helpers open no console window, orphaned quick tunnels are cleaned up, and the CLI no longer calls a free port taken.
- Windows: clearer passkey errors and simpler Console Host enrolment in the Remote Desktop viewer.
- macOS: PPM's Chrome no longer asks for the keychain and is closed when no longer used.
- The free-memory warning and hold levels scale to the machine when you have not set them, instead of a fixed 15 and 10 GB.
- Upgrading from beta.1 or beta.2: the memory levels now scale with the machine and the Assistant's send budget is on; change either in Settings.
- Bypass permission mode and remembered design approvals are honoured, and question cards still show in bypass.
- A chat created by another chat keeps the model and effort it was given.
- Usage shows a stale reset as stale and retries once early; two token refreshes no longer collide.
- The account-switch notice stays until the CLI answers.
- A refused attempt is replayed only after its CLI has exited, so a retry never runs beside it.
- The secret guard knows more names for a key, including Vietnamese ones, and refuses only values that look like secrets.
- A typed reply keeps its result on the card it answered; closed reply cards leave Waiting on you and reminders stop.
- Every Assistant turn sees the cards you answered.
- Remote Desktop keeps its checklist when a fix is one tap away.
- Voice input no longer assumes Vietnamese: it listens for the language set in Settings → Voice; with none set, the chat mic uses your browser's language and voice messages let Whisper detect it. The clean-up's Vietnamese fixes apply to Vietnamese speech only. Existing and imported 0.27 installs keep Vietnamese.
- The daily journal summary is written in the language of the day's work (English when unclear), not always in Vietnamese.
- Codex fallback to Business accounts only is a per-project setting, off by default; projects that had the rule keep it.
- linux-arm64 is not in this beta: Linux ARM machines stay on their current version.

## [0.28.0-beta.2] - 2026-12-12

### Added
- Voice replies read aloud on the host: Listen, auto-listen, and Telegram voice notes.
- Telegram voice notes are decoded in-process; ffmpeg is no longer needed on the host.
- Suggested next message after each turn you typed, in the chat and under the Assistant's Telegram answer (asked once, as a new feature).
- After a restart, PPM tells each project's manager chat which of its chats were cut off, so they are resumed even if the Assistant is not.
- Answered cards keep each round of your reply and the manager's answer.
- Telegram: the pinned card list's button brings a card down to the bottom of the chat.
- Cards: Open chat (also on a report's Telegram copy), and Read on a card's file.
- The PPM Assistant can now read and change the AI Provider, Tools, Voice Input (including Whisper's GPU switch), Accounts, PPM Assistant, Memory and interface settings, run the Settings window's one-off actions, and link you to the exact Settings field when a setting is yours to change.
- Limits on automatic messages between chats, and removed "Allow & remember" rules can be restored.
- Claude account cards show Fable's own weekly use and what a Fable reset gives back.
- Codex: Settings lists the Codex models and only the effort levels each one supports; a saved effort a model lacks runs at the nearest one.
- Schedules: a run keeps the turn it opened, so the Schedules window opens it in place; 6-field crons are described in words.
- The manager is told when a delegated chat fails, waits on memory or leaves a wake unanswered.
- `ppm_status` names the Remote Desktop addresses.
- Antigravity rules are shared from every folder agy reads them from.
- Shell code blocks offer Send to terminal again, beside Run.

### Fixed
- Upgrading from 0.27: only `ppm start` moves your 0.27 data in; any other command says so and changes nothing.
- A chat can withdraw up to 50 of its own cards in one turn, and a Telegram message you send counts as your turn.
- Manager chats and the Assistant reply in the language of your own words.
- Windows: a database imported from TS 0.27 is keyed by each project's path, so manager chats, tasks and the Tasks switch are found again; card replies no longer fail with 502.
- Windows: PPM started by a scheduled task or WMI (no `HOME`) no longer serves a blank page.
- Windows: the autostart task names the right account; system prompts reach the Claude CLI as files; import is refused while 0.27 runs.
- The PPM Assistant can message manager chats during restart news instead of raising approval cards.
- macOS: `ppm stop` no longer stops an unrelated process that reused a recorded pid.
- The query audit and `ppm db history` work when the PPM folder is reached through a symlinked folder.
- A message that opens a turn now shows on every device; a message sent while the AI works keeps its task chips.
- A turn the Claude CLI opens by itself resumes correctly after an account switch, and a release that cuts one says so.
- Telegram: one reader per bot on the machine, each message handled once; the answer's "…" draft opens at once.
- A done or failed card stays when its task closes; a rules change can be decided from its Telegram card.
- An HTML preview link can no longer open the home folder or a drive root.
- A script's chat no longer overwrites an existing chat's permission mode.
- A folder git does not recognise answers "not a git repository" instead of a server error.
- MCP sign-in is a dismissible notice and never holds a turn.
- Installs run the Claude CLI that ships with the pinned SDK.
