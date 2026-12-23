# The PPM Assistant: what still asks in Full mode, and how to make it hand work over

Research only. Nothing here is implemented. Read from the live build's code (commit `7b7a77343`, paths under `ppm-server/src/`). Line numbers are for that commit unless marked. Found by reading code; anything not run or not certain says so.

## Summary

- **"Full mode" and `act_on_own` are two different switches.** `act_on_own` only frees the AI's own tools (shell, files, web). `permission_mode = full` frees those *and* PPM's own cards (new chats, messages to other chats, git, schedules, settings). With only `act_on_own` on, many cards stay.
- **"Don't ask me" already exists**: set `assistant.permission_mode` to `full`. The card of 22/12 would not have appeared in it, because the user had started the turn. What Full mode still asks about is listed in part A. Most of it is a real safety limit; a few items are only friction (A5).
- **"Hand it to the manager" is only a prompt rule today.** The recommendation is a new setting, off by default: when the Assistant calls a shell, edit or file tool in the folder of a project that has a manager chat, and the call is not a plain read, PPM refuses that call and answers "send this to manager chat X". No card. Quick reads keep working.
- To get both halves of the wish, turn on both: Full mode, and the new setting.

## A. What still asks, or is refused, in Full mode on a turn the user started

"Off switch" = an existing setting that stops the card. "Limit" = protects something real. "Friction" = the user could reasonably not want it.

### A1. The AI's own tools on Claude (`act_on_own` or Full mode)

Decided in `assistant/shell_decision.rs:274-335`.

| Trigger | Where | Protects | Off switch | Verdict |
|---|---|---|---|---|
| Shell command that names a private folder (`~/.ssh`, `~/.aws`, PPM's own folder and backups…), any `..`, or a `ppm*.db` file | `shell_decision.rs:190`, `:322` | Keys, PPM's database | None | Limit. The `..` part is friction: `cd ../x` inside a project also asks |
| Shell command that sends something out: git push, `gh` writes, package or image publish, HTTP upload, ssh/scp/sftp/rsync, mail | `:33`, `:88`, `:329` | Things that cannot be taken back | None | Limit. ssh to the user's own machine is friction |
| Shell command over 32,000 characters | `:25` | PPM cannot scan it | None | Limit, rare |
| Tool of the user's own MCP server whose name does not start with a reading word (get, list, search, read, fetch, find, describe, view, show, lookup, status, whoami, count, browse) | `:114`, `:136` | Posting or sending as the user | None | Limit, but by name only: `slack_search` asks because its first word is `slack` |
| Read, search or edit tool on a private folder, or on a path PPM cannot resolve | `tool_policy.rs:448`, `shell_decision.rs:332` | As the first row | None | Limit |

Not asked: other shell commands (background ones too), file edits, web search and fetch, reads.

**Refused with no card, in every chat:**

| Trigger | Where | Off switch |
|---|---|---|
| Machine guard: Rust builds on this PC, opening PPM's database | `machine_guard/mod.rs:394` | `ai.machine_guard.*` (changing it is always a card) |
| Heavy command while memory is short, or while another heavy one runs | `memory_guard/heavy_gate.rs:883` | `ai.memory_block_free_gb` = 0 for the memory limit |

### A2. The AI's own tools on Codex

Codex is not asked call by call. PPM starts it with a sandbox: files writable in the registered projects, no network (`shell_decision.rs:341`, `tool_policy.rs:337`). Commands that fit run without PPM hearing of them. The rest come back as requests (`shell_decision.rs:502-552`):

| Trigger | Protects | Off switch | Verdict |
|---|---|---|---|
| File change outside the sandbox | Files outside projects | None | Limit |
| Request for network, or for extra permissions | Sending data out | None | Limit for uploads. Friction for downloads: Claude may fetch without asking |
| Command that needs to leave the sandbox and is not plainly read-only | Same | `auto_readonly_commands` covers the read-only ones | Mixed |
| Shell wrapper PPM does not recognise, for example the full path of Git's `bash.exe` | Nothing by itself | None | Friction |

Full mode does not answer these: the Assistant's Codex requests always go to the user (`chat/socket.rs:9567-9615`). So **on Codex, Full mode is stricter than on Claude**.

Gap to know about: PPM sets "ask before each call" on the user's own Codex MCP servers for project chats but skips it for the Assistant (`chat/socket.rs:9057`, `:9204`). What Codex then does with those servers was not tested.

### A3. PPM's own tools in Full mode

Decided in `assistant/full_mode.rs:211-297`. With only `act_on_own`, **every** action in this section asks, including the "runs without asking" list.

**Runs without asking in Full mode:** `create_session`; messages to non-manager chats; schedules (create, edit, delete, run now); git except push and publish; project add, change, remove; manager assign and unassign; closing tabs; PPM's own commands; stopping a port forward; turning the public link off; adding a database connection.

| Still asks | Where | Protects | Off switch | Verdict |
|---|---|---|---|---|
| More than 10 actions in a turn, or 30 in an hour, all Assistant chats together | `full_mode.rs:21`, `:23` | Runaway loops | None (fixed numbers) | Limit; the numbers are friction on busy days |
| Another chat's urgent message joins the turn: it no longer counts as the user's | `claim_on_arrive` | Another AI borrowing the user's authority | None | Limit |
| Git push or publish | `git_remote_tools.rs:106` | Cannot be taken back | None | Limit |
| Database write | `db_tools.rs:281-300` | User's data | `assistant.db_write_connections`, per connection | Limit. A read-only connection is refused outright |
| Editing a database connection on that list | `full_mode.rs` `hard_limit` | Same | Take it off the list | Limit |
| Answering another chat's approval card | `hub_tools.rs:829` | The user's approvals | None | Limit |
| Opening a port to the internet (not Tailscale) | `tunnel_tools.rs:274`, `:636` | Exposure | None; Tailscale does not ask | Limit |
| Turning the public link **on** | `tunnel_tools.rs` | Exposure | Refused outright (user's decision, 12/12/2026) | Limit |
| Switching which Claude/Codex account a chat uses | `chat_account.rs:46` | Which subscription pays | None | Friction |
| Sending media to a Codex chat | `chat_media.rs:14` | File contents go to a model | None | Friction |
| Closing or retrying a request for a card reply | `card_reply_tools.rs:87` | Another chat's question to the user | None | Friction |
| Installing or removing tools | `settings_install_tools.rs:574` | Software on the PC | None | Limit |
| Approving or reverting a held rules change | `rules_change_tool.rs:206` | Rules all chats follow | `rule_changes_need_approval` off = nothing is held | Limit |
| Remote desktop unlock, passkeys, showing the desktop | `remote_desktop_*.rs` | Control of the PC | None | Limit |
| Clear the query log, use a limit reset or credit, remove a design app | `settings_actions.rs:162-182` | Cannot be undone | None | Limit |
| Running an extension's command | `full_mode.rs` `hard_limit` | Unknown code | None | Friction for extensions the user trusts |
| Reading a tab that shows private content | `full_mode.rs` `touches_private` | Private content | None | Limit |
| Chat tools' pair limit, escalation and schedule cards | `collab/approvals.rs:149` | Loops between chats | `collab.*` limits | Limit |
| A message that looks as if it holds a secret | `collab/send.rs` | Secrets | None | Limit |
| Vault: secure item (password), sealed item (card every time), proposing an item | `vault/tools.rs`, `vault/broker.rs` | Passwords | None; public items do not ask | Limit |

`terminal_type` shows no card: it types one line and the user presses Enter.
A schedule *script* shows its code for approval inside PPM; that path was not read further.

### A4. Settings changed by the Assistant in Full mode

Each setting has a level (`settings_catalog.rs:101-111`).

- **Runs without asking:** everything not named below.
- **Always a card:** login on/off; Telegram on/off; account choice, on/off and credits; Codex version and media; machine guard rules; wake-up timers; a provider's system prompt; design instructions; and the Assistant's own instructions, name, character, forms of address and manager template.
- **Card only when it loosens something:** higher spending or usage caps, lower memory guard, looser permission modes, Full mode or `act_on_own` on, new report folders, new database write permission, wider chat-to-chat limits, notifications off, shorter logs, a PPM tool switched on, a removed approval rule put back.
- **Refused, open Settings instead** (`settings_refused.rs:55-110`): every secret and key, password, port and host, tunnel, MCP servers, vault, a provider's CLI path, remembered approvals, sign-in, hard limits in Bypass.
- `assistant.settings_tools` off refuses all of it.

Verdict: limits, with one friction group: the Assistant's own name, character, forms of address and manager template ask even for a small wording change.

Small mismatch: the refusal text says turning the public link off "asks every time"; in Full mode the code lets it through.

### A5. Pure friction, if the user wants fewer cards

Not proposed for now, only listed: `..` inside a project; ssh to the user's own machines; MCP tool names that do not start with a verb; the 10 and 30 action counts; account switching; the Assistant's own persona texts; Codex shell wrappers; Codex downloads.

## B. Making the Assistant hand work to the manager

### Why another prompt rule is not enough

The rule is already there. `assistant/instructions/read-tools.md:72` tells it to send work beyond its read-only tools to the project's manager: "Do not run it yourself, and do not ask the user to approve a command for it". The `act_on_own` text repeats it (`persona.rs:67`), and on 22/12 it still tried a command.

That command was only a read. With the shell-check fix (task 435) it runs with no card, and none of the options below would stop it. They act on calls that change something or that PPM cannot prove to be reads.

### Option 1 (recommended): PPM answers the call

When all of these hold, PPM refuses the call and tells the Assistant whom to message:

1. the setting is on;
2. the call is not already allowed as a read;
3. it is a shell, edit or file tool, aimed at a registered project;
4. that project has a manager chat.

Example answer: *"Project nxsys has a manager chat (id …). Send it the goal and what you know with send_to_session. It is working now and will read your message at its next step. If the user told you to do this yourself, call `work_here_myself` with their words."*

- **Feasible:** both places that decide a Claude tool call can already refuse with a message the AI reads (`chat/socket.rs:7772`, `:7880`). It is one more outcome in `AssistantDecision`, checked after the read-only check and before "ask" or "allow".
- **Quick reads:** unchanged. Read, search and read-only shell commands are allowed first.
- **No manager:** today's behaviour. The Assistant already may offer to create one.
- **Busy manager:** same answer. A running chat reads a message at its next step, so nobody waits. If the pair of chats is paused, `send_to_session` says so as today.
- **Which project:** file tools give a path. For shell commands PPM looks for a project folder in the text (longest match) or the working folder. A script or relative path can slip through and then gets today's behaviour. It is a nudge, not a safety barrier.
- **User said "do it yourself":** a small tool, `work_here_myself`, takes the user's words as a quote. PPM checks the quote against the user's last message, which it already keeps (`chat/smart.rs:28`), and opens that project for that turn only, noted in the trace. The check proves the user wrote the words, not that they mean permission. Simpler but weaker: let the same call through when repeated in the same turn; an AI may just repeat it.
- **Turns PPM starts itself:** same answer. Messages to managers are allowed there within the budget (6 an hour, 20 a day).

### Option 2: take the tools away

With the setting on, the Assistant gets no shell or edit tools; it reads with file tools and delegates the rest.

- Simplest and most predictable, about a third of option 1.
- Loses read-only shell commands, work in projects with no manager, and work outside projects. "Do it yourself" needs a settings change.

### Option 3: a small allowance

Up to N non-read calls per project and turn, then option 1's answer.

- Allows small jobs.
- Work can stop half done, with files changed and the manager starting in the middle. Hard to explain to a user.

| | 1. Answer the call | 2. No tools | 3. Allowance |
|---|---|---|---|
| Quick reads | Yes | File tools only | Yes |
| Project with no manager | As today | Blocked | As today |
| "Do it yourself" | That turn | Change a setting | N calls, then as 1 |
| Predictable | Yes | Most | Least |
| Size | Medium | Small | Medium and a counter |

Rejected: PPM forwarding the call to the manager by itself. PPM has the command, not the goal behind it.

### Codex

With `act_on_own`, Codex runs commands inside project folders without telling PPM, so there is nothing to answer. The way in is the sandbox: with the setting on, leave projects that have a manager out of the writable folders. Reads still run; a write makes Codex ask; PPM declines and sends the same text as a follow-up, as the machine guard already does (`chat/socket.rs:9550-9562`). Without `act_on_own` the existing request can be answered directly.

**Not tested:** whether Codex's sandbox on Windows really blocks those writes. That needs a short trial before any promise about Codex.

### Rough size of option 1

| Piece | Size |
|---|---|
| Claude: the decision, finding the project and its manager, the answer text | about 200 lines and tests |
| `work_here_myself`, its quote check and its chat card | about 150 lines and tests |
| The setting (server, settings page, the Assistant's own settings tools, one prompt line) | about 8 files, small edits |
| Codex, after the sandbox trial | about 100 lines and tests |

These are estimates from reading, not from a prototype.

### Recommendation

Option 1, for Claude first, with `work_here_myself`, as a setting **off by default**. The user turns it on together with Full mode. Codex second, after the sandbox trial.

## Questions for the user

1. Option 1, 2 or 3?
2. "Do it yourself": the quote check, or simply letting a repeated call through?
3. Should the setting also cover PPM's own git, schedule and project tools when they target a project with a manager? Option 1 leaves them out.
4. Turn on Full mode now? It needs no code and removes most cards. `act_on_own` alone does not.
5. Should any friction item in A5 become its own task?

## Not checked

- Nothing was run for this report except the shell check of task 435; no live Assistant session was used.
- Codex: its Windows sandbox, and the user's own MCP servers on a Codex Assistant.
- The approval path of schedule scripts.
- Whether calls made by the Assistant's subagents reach the same two decision points.
