# Changelog

## 0.28.0-beta.3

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

### Fixed
- Org chart lists each manager's newest and in-use chats first, and hides "0 agents · 0 chats".
- A chat made an agent with no superior given reports to the chat that opened it.
- A task's page refreshes when its schedules change; a milestone's wake-up is listed once.
- A PPM server started by hand refuses a database a running PPM already holds.
- Clearer log lines when a review-address connector fails or a named tunnel restarts.

## 0.28.0-beta.2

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
