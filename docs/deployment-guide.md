# PPM Deployment Guide

## Prerequisites

### System Requirements
- **OS:** macOS, Linux or Windows (all three are supported targets)
- **RAM:** 512 MB minimum, 2 GB recommended
- **Disk:** ~500 MB for the binary, plus ~15 MB for the cloudflared binary PPM downloads on first start
- **Network:** localhost is enough; internet access is needed for the tunnel and for AI providers

### Remote Desktop on Windows

If FFmpeg is missing, click **Install ffmpeg** in Remote Desktop. PPM installs the fixed
`Gyan.FFmpeg` package through WinGet in the background, displays installation status or
errors, and checks for FFmpeg again without restarting. Closing the panel does not cancel
the installation. Windows App Installer (WinGet) and internet access are required.

### Web Browser

Settings → Web Browser runs a Chrome or Microsoft Edge that is already installed on the host (Windows
always has Edge); nothing is downloaded. Each open page costs roughly 100–500 MB of RAM on the host,
so the browser keeps at most `maxTabs` tabs and stops itself after `idleStopMinutes` unused. Its data
lives in `<ppm dir>/web-browser` (`web-browser.dev` for the dev database); "Clear browsing data"
deletes it. `WEB_BROWSER_ENABLED=0` turns the feature off for the whole host.

### Required Software
- **Bun** v1.3.6+ (https://bun.sh) — **only** for the `bunx`/`bun add -g`/from-source paths. The
  released binary bundles its own runtime and needs nothing installed.
- **Git** v2.0+ — for the git features
- **Claude Code** (`claude` CLI, logged in) — for AI chat via the Claude Agent SDK

### Optional
- `@openai/codex` or `cursor-agent` on PATH — each registers an extra AI provider when present
- `ffmpeg` — on-the-fly transcoding for video formats the browser cannot play
- `psql` / a PostgreSQL server — for the Postgres side of the database viewer

---

## Installation

### Option 1: Installer script (recommended)

**macOS / Linux:**
```bash
curl -fsSL https://ppm.sh/install | sh
```

**Windows (PowerShell):**
```powershell
irm https://ppm.sh/install.ps1 | iex
```

Downloads the matching release archive, unpacks it to `~/.ppm/bin` (override with `PPM_INSTALL_DIR`)
and adds it to PATH. Re-run to upgrade, or use `ppm upgrade`.

### Option 2: Via Bun

```bash
bunx @hienlh/ppm start        # run without installing
bun add -g @hienlh/ppm        # or install globally
```

### Option 3: Build from source (development)

```bash
git clone https://github.com/hienlh/ppm.git
cd ppm
bun install
bun run build          # frontend + compiled binary → dist/ppm
./dist/ppm start
```

---

## Configuration

### Initial Setup

```bash
ppm init          # interactive wizard
ppm init -y       # non-interactive: defaults + auto-generated password
```

Writes `~/.ppm/ppm.db` (SQLite) and generates an auth token. `ppm start` runs the wizard
automatically if no config exists.

### Add a Codex account

In Settings → Accounts → Codex → Add account, choose one of three methods:

- **Browser login:** Open the ChatGPT sign-in link. On the same computer, completion can be automatic. On a phone or another computer, copy the full `http://localhost:1455/auth/callback?...` URL from the address bar after sign-in, even if the page cannot load, and paste it into **Callback URL** in PPM. Submit it and keep the dialog open until the account appears. This method does not require enabling device-code login.
- **Device code:** Open the verification link and enter the displayed code. Enable device-code login in ChatGPT first when required.
- **API key:** Paste an OpenAI API key; this uses API billing rather than the ChatGPT subscription.

Browser login expires after ten minutes. Closing the dialog cancels a pending login. Only one browser login can run at a time; if its callback port is busy, finish the other login or use device code. Callback URLs contain temporary credentials: paste them only into the login dialog.

### Dev vs Production Config

| Profile | Database | Conventional port |
|---|---|---|
| Production | `~/.ppm/ppm.db` | 3210 (what `ppm init` writes) |
| Development | `~/.ppm/ppm.dev.db` | 8081 |

`bun dev:server` selects the dev database via the `dev` profile; `ppm start --profile dev` does the
same for a compiled binary. On a new machine run `ppm init`, then `ppm config set port 8081` for dev.

> Both databases live in the same directory, and so does `.server-port`. Running `dev:server` while
> production is up can therefore steal the tunnel's route — stop one before starting the other.

### Config Structure (SQLite)

Config lives in the `config` table as dotted key/value pairs. The shape is defined by
`DEFAULT_CONFIG` in `src/types/config.ts` — that struct is the source of truth:

```
port                              8080   ← struct default; `ppm init` writes 3210
host                              0.0.0.0
theme.style / theme.mode          aurora / system
auth.enabled / auth.token         true / auto-generated
ai.default_provider               claude
ai.providers.claude.model         claude-opus-5
ai.providers.claude.effort        high
ai.providers.claude.permission_mode   bypassPermissions
```

Projects, accounts, sessions, schedules, usage and audit logs each live in their own table.

Never build a `~/.ppm` path by hand in service code — import `getPpmDir()` from
`src/services/ppm-dir.ts` so `PPM_HOME` can redirect it in tests.

### Customize Configuration

```bash
# Port
ppm config set port 3000
ppm start -p 3000                  # or per-start

# Projects (writes go through the running PPM, like `config set` below)
ppm projects add /path/to/my-project -n my-project
ppm projects list
ppm projects rename my-project app
ppm projects move app /new/path/to/app
ppm projects color app "#3b82f6"     # or: none
ppm projects remove app             # files stay on disk

# Chats and tags (writes go through the running PPM too; open screens update at once)
ppm chat create -p app -t "Refactor"
ppm chat rename <session-id> "New title"   # the start of an id, as `chat list` prints it, is enough
ppm chat pin <session-id>
ppm tags add work -p app
ppm chat tag <session-id> work
ppm chat stop <session-id>          # the same stop as the Stop button
ppm chat mode <session-id> plan     # stricter at once; more rights wait for the user's card (PPM, Telegram)
ppm projects settings set app defaultPermissionMode bypassPermissions   # new chats in app start in Bypass; null resets
ppm chat delete <session-id>        # stops a running turn first; deletes nothing if it will not stop
ppm chat cleanup --older-than 30 -p app   # keeps pinned, manager, branched and running chats

# Reviewing the files a chat changed (the Review tab's answers)
ppm chat changes list <session-id>          # lines, open blocks, reviewed
ppm chat changes diff <session-id> src/a.ts # the blocks, with the keys --block takes
ppm chat changes keep <session-id> [paths...] [--block <key>...]
ppm chat changes revert <session-id> src/a.ts   # prints the undo command
ppm chat changes undo <session-id> <undo-id>
ppm chat turns <session-id>                 # the newest 20 turns, numbered as the chat numbers them
ppm chat revert-turn <session-id> 3         # preview only; add --yes to write it

# Git (through the project's git routes: Source Control, Review and Git Graph refresh at once)
ppm git status -p app                       # --repo <path> for a repository inside the project
ppm git stage src/a.ts -p app && ppm git commit -m "Fix" -p app
ppm git discard src/a.ts -p app             # prints the undo command (ppm git undo discard <id>)
ppm git branch merge feature -p app         # refs that look like options are refused
ppm git stash pop 0 --expect <hash> -p app  # refused if stash 0 is no longer that stash
# Staging single blocks of a file stays in Source Control

# AI provider / model (through the running PPM; an open Settings pane refreshes at once)
ppm ai get                                      # secrets show as [REDACTED]
ppm ai set default_provider claude              # claude | codex | cursor
ppm ai set providers.claude.effort high
ppm ai providers                                # which providers chat can use now, and why not
# A provider's API key is never set on a command line: Settings → AI Provider

# Appearance, shortcuts, proxy and storage limits (same routes as Settings)
ppm theme set slate --mode dark                 # every open PPM re-themes
ppm theme import ./my-theme.json                # or a URL to a JSON or .vsix theme
ppm keybindings set open-chat Mod+Shift+L
ppm proxy get                                   # the auth key only as its first characters; --reveal for all of it
ppm settings query-audit set --retention-days 30
# From an AI chat, `ppm ai set` refuses the settings that decide what PPM runs (a provider's
# command, base URL, key variable, permission mode; the tool switches), and keybindings, the
# proxy, `--reveal`, clearing the audit log and the trace limits are refused too. That check is
# advisory: the chat's shell card is the real control.

# Notifications, Telegram, the Assistant on Telegram, MCP servers, accounts
ppm notify get                                  # events, delay, Telegram / ntfy / push at a glance
ppm notify set done off                         # an event, or the telegram / ntfy channel
ppm notify ntfy set --server https://ntfy.sh --topic my-ppm --token-prompt
ppm telegram-bot set --token-prompt             # the notification bot; Telegram checks the token first
ppm notify telegram connect                     # a one-time link for the chat that should get alerts
ppm ppmbot set debounce 1500                    # the Assistant's bridge (needs the running PPM)
ppm ppmbot connect                              # a one-time link that lets a chat use the Assistant
ppm mcp add files --command npx --arg -y --arg @scope/server-files --env API_TOKEN
ppm mcp list                                    # env and header values are never shown, only names
ppm accounts list                               # no token is ever printed; sign in from Settings → Accounts
# Tokens and env/header values are typed at the terminal (hidden), never passed as arguments; with
# no terminal the command refuses. A new ntfy server drops the old server's token in the route,
# for every caller. From an AI chat these are refused (advisory): switching a notification off or
# removing a channel or chat, any connect link, `ppmbot set enabled true`, any token, an MCP
# server's command, arguments or address, and `mcp import`. Signing in to an MCP server or an
# account, and subscribing a browser to push, stay in PPM's screens.

# Extensions, language servers, speech to text, database drivers (installed by the running PPM,
# so it uses them at once; an install may take minutes and prints "still working" lines)
ppm ext install <npm-name>                      # or: ext dev <folder>, enable/disable/remove <id>
ppm ext disable <id>                            # its commands leave every open palette
ppm lsp list                                    # then: lsp install <id> [-p <project>], lsp remove <id>
ppm speech install --model <id>                 # waits for the download; `ppm speech status` shows progress
ppm db driver install mysql
# A command gives up waiting after ten minutes; PPM keeps installing, and the list command shows it.

# Jira (the Jira panel refreshes at once)
ppm jira config set <project> --url https://site.atlassian.net --email you@example.com --token-prompt
ppm jira watch add --config <id> --name bugs --jql "project = BUG"
# The API token is typed at the terminal, never passed as an argument, never from an AI chat.
# A new site or email saved without a new token clears the saved token, for every caller (the
# panel, the CLI, the Assistant): enter it again. `jira watch pull` needs the running PPM.

# Designs (the Designs sidebar refreshes at once, on every open PPM)
ppm design list -p <project>
ppm design create "Landing page" -p <project> --kind page
ppm design delete <slug> -p <project>          # only says what would go; add --yes to delete
ppm design export <slug> -p <project> --zip -o landing.zip     # or --html -o landing.html

# Schedules (an open Settings → Schedules refreshes at once)
ppm schedule add --name Morning --cron "0 7 * * *" --project <project> --prompt "…"
ppm schedule edit <id> --cron "0 8 * * *"      # only the options given change
# add, edit and enable are refused from an AI chat (advisory): a schedule runs turns nobody
# started, so the Assistant uses its schedule_save tool, which shows the user a card.

# Port forwards (need the running PPM: a forward is a child of the server that starts it)
ppm forward list                               # every tunnel on the machine; "this PPM" marks what stop takes
ppm forward start 3000 --via tailscale         # or a public quick tunnel by default
ppm forward stop <pid>                         # only a forward this PPM started, never another program's
# forward start is refused from an AI chat; the Assistant's port_forward_start shows a card.

# Group chats and agent teams
ppm group-chat create Crew --leader Lead --member Dev -p <project>
ppm group-chat show <id>                       # members and their ids
ppm group-chat message <id> "Plan the release" # needs the running PPM, where the agents reply
ppm teams list                                 # then: teams delete <name>
# create, members add, message and resume are refused from an AI chat: they start AI-to-AI turns.

# PPM Cloud link and alias (through the running PPM, which starts its heartbeat at once)
ppm cloud link                                 # after `ppm cloud login`; then: cloud unlink
ppm cloud alias set macbook                    # or: cloud alias remove
# link and alias set are refused from an AI chat: each makes a lasting public address.

# Backups: `ppm restore` (with or without --force) is refused from an AI chat; `restore --list` is not.

# `config set` goes through the running PPM that holds the database; with none running it
# writes the database directly and says so. Pick a dev profile (ppm.dev.db), or one server
# when several share a database:
ppm --profile dev config set log_level debug   # or PPM_PROFILE=dev
ppm --instance <pid> config set log_level info

# Auth
ppm config set auth.enabled true
```

---

## Running the Server

`ppm start` always runs as a **background daemon under a supervisor**, and always brings up a
Cloudflare Quick Tunnel. There is no foreground mode.

```bash
ppm start                  # daemon + tunnel; blocks until the URL is known, then exits 0
ppm start -p 4000          # custom port
ppm start --profile dev    # use ppm.dev.db

ppm status                 # human-readable
ppm status --json          # machine-readable — `.shareUrl` is the public URL
ppm logs -f                # follow ~/.ppm/ppm.log
ppm restart                # reload, keeping the tunnel URL
```

Startup prints `➜  Local`, `➜  Share` and a QR code for the share URL. It waits up to 35s for the
tunnel; if the URL has not appeared it warns and tells you to check `ppm status`.

### Stopping: `stop` vs `down`

| Command | Server | Supervisor | Tunnel / Cloud link |
|---|---|---|---|
| `ppm stop` | stopped | **stays alive** (`stopped` state) | **stays up** |
| `ppm down` (= `ppm stop --kill`) | stopped | stopped | stopped |
| `ppm stop --all` | stopped | stopped | kills every PPM + cloudflared process, tracked or not |

The split exists so a restart does not rotate the public URL. Use `down` for a real shutdown; use
`stop --all` only when something is wedged — it kills by scan, not by tracked PID.

To find out who ran a restart, stop or upgrade nobody remembers, search `ppm.log` for
`[restart-caller]`: each `ppm restart`, `ppm stop` and `ppm upgrade` writes the processes above it
(command lines with secrets taken out), the folder it ran in, the AI-chat mark and chat session it
carried, and its `--reason`. The supervisor's own line then ends `(requested by …)`, or
`(no caller recorded …)` when the command did not come from a `ppm` command that records one.

### Logs

The daemon writes to `~/.ppm/ppm.log` (inside `getPpmDir()`), one line per event:

```
[2026-10-06T03:06:13.123Z] [WARN] [http] POST /api/project/ppm/git/branch 409 12ms — branch already exists
```

Every line has a level:

| Level | Meaning |
|---|---|
| `FATAL` | the process is about to exit, or a core part cannot run (database will not open, port will not bind) |
| `ERROR` | something that was asked for did not happen (a request failed, a job failed, a child process died) |
| `WARN` | unexpected but recovered — a fallback, a retry, a refusal, a timeout |
| `INFO` | lifecycle and changes: started, stopped, created, deleted, a setting changed, a request that changed something |
| `DEBUG` | per-event detail: every read request, stream events, protocol chatter |

`info` is the default: `DEBUG` lines are not written at all until asked for.

```bash
ppm logs -n 200              # last 200 lines
ppm logs -f                  # follow
ppm logs --level warn        # only WARN, ERROR and FATAL (works with -n and -f)
ppm config set log_level debug   # write DEBUG lines too; a running server picks it up within 10s
ppm config set log_level info    # back to the default
PPM_LOG_LEVEL=debug bun dev:server   # pins the level for that process, over the config
ppm logs --clear

# The Logs window's Issues tab, from the running PPM
ppm logs issues                    # --dismissed shows hidden ones, --json for scripts
ppm logs issues analyze            # sort what no issue covers yet, and wait for the result
ppm logs issues auto off           # or on
ppm logs issues dismiss <id>       # undismiss <id>, or undismiss --all
ppm logs report draft <id> [<id>…] # prints an AI draft of a bug report; you post it on GitHub
```

Every HTTP request is logged once (`[http]`, with method, path, status and duration — a change at
`INFO`, a read at `DEBUG`, a failure with the error message it returned), and so is every
WebSocket opening and closing (`[ws]`). Secrets are redacted before a line is written, and file
contents, chat text and tool output are never logged. The file rotates at 20 MB, keeping
`ppm.log.1` … `ppm.log.3`. `GET /api/logs/recent`, the old bug report's log tail, needs signing in
and returns only `INFO` and above. A CLI command (`ppm db query`, `ppm config set`, …) does not write to `ppm.log`: its log
lines go to stderr, so what it prints on stdout stays parseable.

---

## Start at Boot

Use the built-in command rather than hand-writing a service file:

```bash
ppm autostart enable
ppm autostart status
ppm autostart disable
```

It generates the right artifact per OS:

| OS | Artifact |
|---|---|
| macOS | `~/Library/LaunchAgents/com.hienlh.ppm.plist` |
| Linux | `~/.config/systemd/user/ppm.service` (`Type=notify`) |
| Windows | Task Scheduler task `PPM`, registered from an XML task definition at logon |

`ppm start` enables autostart on first run and migrates a stale systemd unit, so in most cases you
never call this directly. On Windows the task is created from XML rather than plain `schtasks
/SC ONLOGON` — that flag cannot target a single user's logon without an all-users change, and it
would otherwise impose a 72-hour run limit.

---

## Public URL Sharing via Cloudflare Tunnel

1. `ppm start` spawns the supervisor and server
2. cloudflared is downloaded to `~/.ppm/bin/` on first use (~15 MB, cached)
3. The tunnel runs as a child process; its URL is parsed from stderr
4. The URL is written to `~/.ppm/status.json` and printed with a QR code

**The quick-tunnel URL rotates on every fresh tunnel.** For a stable address, either link the machine
to PPM Cloud (`ppm cloud login`) for a permanent alias, or set up a named tunnel on a domain you
already have on Cloudflare — see the next section.

**Security:** if `auth.enabled` is false while the tunnel is up, PPM warns that the IDE is publicly
reachable. Always keep auth on when sharing. The session token is required on the WebSocket
handshake too, not just on HTTP.

Per-port forwarding for local dev servers is separate: the sidebar's Port Forwarding panel drives
`/api/tunnels`, which forwards each port over Cloudflare (one quick tunnel per port, no sign-in) or over
Tailscale. Its Set up buttons open Settings → Remote Access, where Tailscale and Cloudflare are signed
in to. A forwarded page opens in a PPM tab even when it sends `X-Frame-Options` or a CSP
`frame-ancestors`: the tab tells the server the address PPM is open at, and the forward lets that
address frame the page while every other site is still refused.

---

## Stable Public URL with Your Own Domain

A named tunnel pins PPM to `https://<prefix>.<your-zone>` — the same hostname across restarts,
hibernate, and crashes, unlike the quick tunnel's rotating `*.trycloudflare.com` URL. It requires:

- A domain already added as a zone in your Cloudflare account.
- `auth.enabled` set to `true` — a stable, guessable hostname must never be reachable by an
  unauthenticated request, so the setup popup stays hidden and every mutating endpoint 403s while
  auth is off.

### Setup flow

A first-run popup asks whether you have a domain on Cloudflare. Answering yes opens a Cloudflare
login link — copy it to a phone or another browser if this machine has no browser of its own. The
login stays open while you finish it: after 60 seconds idle you get a "still logging in?" prompt
(the login keeps running), and after 5 minutes with no login it times out and lets you retry with a
fresh link. Once logged in, PPM reads the zone from the new credential and proposes a hostname
(`ppm.<zone>` by default) — you can pick a different prefix, but it must be exactly one label under
the zone (no apex record, no `www`; Cloudflare's free certificate only covers one subdomain level,
and anything deeper would serve a TLS error).

Settings → Remote Access → Public link (beside the public link's on/off switch) is where the flow
lives permanently — the popup only covers first-run:

- **Switch**, on the Temporary address row, goes back to the quick tunnel. The named-tunnel
  configuration is kept (not deleted) so re-enabling doesn't require logging in again.
- **Sign in again** takes the place of the address choices whenever PPM reports the Cloudflare
  credential looks stale (wrong account, unreadable file), and is offered when a setup fails; it is
  also what to use when the domain's zone changes. It moves the existing credential aside
  (`cert.pem` → `cert.pem.bak-<timestamp>`) rather than deleting it, then starts a fresh login — never edit or delete `~/.cloudflared/cert.pem` by hand.

### Troubleshooting

**"Hostname unreachable" warning** — shown when the DNS record for your named tunnel stops
resolving (for example, the CNAME was deleted in the Cloudflare dashboard outside PPM). PPM restarts
the tunnel connector once to rule out a transient failure; if the hostname is still unreachable after
that it stops retrying and leaves the warning up rather than restarting forever. Recreate the DNS
record in Cloudflare (or use Re-login if the whole zone changed) to clear it.

**Setup finishes but says "pending" / asks you to run `ppm restart`** — the setup call always
succeeds once cloudflared provisions the tunnel; picking it up without a full restart needs a
supervisor version that understands the `retunnel` command. On an older supervisor (from before a
PPM upgrade), run `ppm restart` once to finish applying it.

---

## Environment Variables

Only these are read by PPM:

| Variable | Read by | Purpose |
|---|---|---|
| `PPM_HOME` | `src/services/ppm-dir.ts` | Override the `~/.ppm` directory. Used for test isolation. |
| `PPM_CLAUDE_CLI` | Claude provider / CLI resolver | Explicit path to the `claude` binary when discovery fails |
| `PPM_SKILLS_DIR` | `slash-discovery` | Extra directory to discover skills from |
| `PPM_TERMINAL` | `ppm cloud` | Set to `1` to force terminal-mode output |
| `PPM_INSTALL_DIR` | `scripts/install.sh` / `install.ps1` | Install location (default `~/.ppm/bin`) |
| `PPM_DEV_API` | `vite.config.ts` | Dev-server proxy target (default `http://localhost:8081`) |
| `WEB_BROWSER_ENABLED` | `web-browser-flag.ts` | `0` removes PPM's web browser on this host |
| `PPM_WEB_BROWSER_CDP` | `chrome-launch-args.ts` | `pipe` or `port`: force how PPM talks to its Chrome |

There is **no** `PPM_PORT`, `PPM_HOST`, `PPM_DB_PATH` or `PPM_DEFAULT_PROVIDER` — all of those are
config keys, set with `ppm config set`.

### AI provider environment

The SDK authenticates through the logged-in `claude` CLI; an `ANTHROPIC_API_KEY` is not required.
Note that a *project's* `.env` containing `ANTHROPIC_API_KEY` can break SDK tool execution, so the
provider neutralizes those variables for spawned tools. See `lessons-learned.md`.

---

## Build & Deployment Commands

```bash
bun install
bun run typecheck        # bunx tsc --noEmit
bun run build:web        # frontend only
bun run build            # frontend + compiled binary → dist/ppm
bun test
```

### Output Artifacts

```
dist/
├── ppm                    # compiled binary (embeds the runtime)
└── web/                   # frontend assets served by the binary
    ├── index.html
    ├── assets/            # JS/CSS chunks
    └── manifest.json      # PWA manifest
```

Typical sizes: frontend ~400–500 KB gzipped; binary ~80–120 MB (the runtime dominates).

---

## Releasing (Maintainers)

Releases publish to **npm** (`@hienlh/ppm`) and attach **platform binaries** to a matching **GitHub Release**. GitHub Actions release is disabled (billing), so binaries are built and uploaded **locally** by `scripts/release.sh`. The npm version and the GitHub binary tag always share the same version, so `bunx @hienlh/ppm` and the `curl … | sh` installers stay in sync.

### Channels: beta and stable

Since 0.27.0 PPM ships on two channels (policy: `plans/261201-0757-release-channels/policy.md`):

| | Version | npm dist-tag | GitHub | Release notes |
|---|---|---|---|---|
| **Beta** | `X.Y.Z-beta.N` (N from 1) | `next`, never `latest` | pre-release | one line in `CHANGELOG.md`, shown only to beta machines |
| **Stable** | `X.Y.Z` | `latest` | release, marked Latest | full section in `CHANGELOG.md` |

- New features go out as betas of the next minor (`0.27.0-beta.1`, `-beta.2`, …); the stable
  `0.27.0` follows once a beta has run cleanly for three days and the user has approved it.
- A **hotfix on stable** is a patch on the stable line (`0.26.52`) holding only that fix, released
  from a `release/*` branch cut from the last stable tag once `main` carries beta work. The same
  fix also goes into the next beta.
- A beta's CHANGELOG section is a heading and one line, e.g.
  `## [0.27.0-beta.2] - 2026-12-04` then `- **Phone Remote Desktop** takes touch and the keyboard.`
  The app hides these sections from stable machines and shows them as a single line on beta ones.
- The script picks the channel from the version: anything other than `X.Y.Z` or `X.Y.Z-beta.N`
  is refused, and so is a version older than what its dist-tag names now (it would offer every
  machine on that channel a downgrade).
- Binary installs from `scripts/install.sh` / `install.ps1` read GitHub's `/releases/latest`,
  which never names a pre-release, so a fresh install is always a stable.

### Prerequisites (one-time)

- `bun`, `git`, `gh`, `zip`, `tar` on PATH (Git Bash provides these on Windows).
- `gh auth login` (repo write access) and `npm login` (publish access to `@hienlh`).

### Step 1 — commit your changes (manual)

The release script does **not** commit source. Do this yourself first:

```bash
# 1. Commit your feature/fix work
git add <files> && git commit -m "fix: …"

# 2. Update CHANGELOG.md — read every commit since the last version bump
#    and document ALL user-facing changes, not just this session's.
git log --oneline <last-version-tag>..HEAD

# 3. Bump package.json version: the next beta (0.27.0-beta.1 → 0.27.0-beta.2),
#    or a stable patch for a hotfix (0.26.51 → 0.26.52). The stable that promotes a
#    beta line drops the suffix (0.27.0-beta.4 → 0.27.0).

# 4. Commit the bump and push — the script refuses to run if local is
#    ahead of or behind its origin branch.
git add CHANGELOG.md package.json && git commit -m "chore: bump version to X.Y.Z"
git push origin main            # or the release/* branch for a stable hotfix
```

> **Multi-device note:** PPM is released from multiple machines. Another device may have already bumped/published while you worked. Always `git fetch origin` and rebase before bumping so you don't reuse a version. The release script's preflight enforces this (aborts if on the wrong branch, tree dirty, or out of sync with the origin branch).

### Step 2 — dry run, then release

```bash
bash scripts/release.sh --dry-run            # what would happen, for package.json's version
bash scripts/release.sh --dry-run 0.27.0-beta.2
bash scripts/release.sh                      # the real release, version from package.json
bash scripts/release.sh 0.27.0-beta.2        # or explicit (must match package.json)
```

`--dry-run` builds, publishes, tags and pushes nothing. It reads (`git fetch`, `npm view`), prints
the channel, the dist-tag and the GitHub release kind, lists every preflight problem rather than
stopping at the first, and prints each command a real run would execute. It works on any branch
and for a version package.json does not hold yet, so it can check a planned release in advance.

A real run performs, in order:

1. **Channel** — `X.Y.Z` is stable (`latest`), `X.Y.Z-beta.N` is beta (`next`); anything else stops.
2. **Preflight** — package.json version matches; the dist-tag would not move backwards; a beta is on `main`, a stable on `main` or `release/*`; clean tracked tree; in sync with the origin branch; Bun not a leaking version.
3. **Regenerate skill assets + build frontend** (`generate:skill` + `build:web`). If `assets/skills/**` changed, it commits `chore: regenerate skill assets for vX` and pushes.
4. **npm publish** with `--tag next` (beta) or `--tag latest` (stable) — idempotent; skipped if that version is already on npm. The tag is always named, so a beta can never land on `latest`. npm's debug log of the publish is kept in `~/.ppm-release-logs/<version>/<time>/` (`PPM_RELEASE_LOG_DIR` to move it) and its path is printed. A 409 "Cannot publish over previously staged version" means npm already holds the version under review: the script says so and does not retry.
5. **Compile binaries** for all targets.
6. **Package** each binary with `dist/web` (`.tar.gz` for Unix, `.zip` for Windows). Names match the installers.
7. **Wait for npm** to show the version: `npm view <pkg>@<version> --prefer-online` every 30 s for at most 30 min (`PPM_RELEASE_NPM_WAIT_MIN`, `PPM_RELEASE_NPM_WAIT_INTERVAL_S`).
8. **Tag + push** `vX`, then **create/update the GitHub Release** — `--prerelease` for a beta, `--latest` for a stable — and upload the archives.

Every step is idempotent — safe to re-run if it fails partway (e.g. npm already published but binaries not yet uploaded); a re-run also corrects the GitHub release's kind.

#### When npm says "Validating"

npm reviews a version after accepting it. Until the review ends (about 17 minutes for 0.27.0),
`npm view` answers E404, the dist-tags do not move, and publishing again is refused with 409
"previously staged". None of that is a failed publish. The tag and the GitHub release are made only
after npm shows the version, because binary installs and `ppm upgrade` read them: making them first
would offer binary users a version npm users may never get, and a tag cannot be taken back.

If the wait runs out, the script prints `npm đang duyệt (Validating)`, points at the package's
Version History on npmjs.com, keeps the archives in `dist/` and exits **75** without tagging.
Do not publish again and do not bump. Once npmjs.com shows the version, finish from the same
checkout:

```bash
bash scripts/release.sh --resume-from=npm            # or with the version
```

`--resume-from=npm` compiles nothing and never re-uploads binaries: a GitHub release that already
exists must have every archive and `SHA256SUMS` and not be a draft, and keeps them; otherwise it
uploads the ones in `dist/`, which must be for this version and this commit
(`dist/ppm-release-archives.env`) and match `SHA256SUMS`. It publishes only if npm has nothing yet,
never commits, and stops if rebuilding the assets changes a file. When the tag already exists,
check it out first (`git checkout vX.Y.Z`) so npm ships what the tag names.

npm records no commit for a version, so the script keeps its own: each accepted upload writes
`~/.ppm-release-logs/<version>/npm-submitted.env`. When a publish later gets the 409, the run goes
on only if that record names HEAD; a different commit stops it with the `git checkout` to run, and
no record (another machine, or a release made before this) stops it until you check out the
published commit and confirm it with `PPM_RELEASE_NPM_COMMIT=<full sha>`.

Exit codes: **75** npm still does not show the version, **69** the last registry check could not
reach npm (the publish may be fine). Both leave no tag and no GitHub release, and both are
finished with `--resume-from=npm`.

To check a change to `release.sh` without releasing anything, run
`bun test tests/integration/release-script-harness.test.ts` (about 30 s; needs Git Bash on
Windows). It runs the real script in a scratch repository whose `origin` is a scratch bare
repository, with stand-ins for npm, gh, the build steps, minisign and zip
(`tests/fixtures/release-harness/fake-bin/`), through the four cases above: visible at once,
visible after a few checks, still validating at the deadline, and a 409 on the same or another
commit.

### Binary targets & artifact names

| bun `--target` | Artifact | Installer archive |
|---|---|---|
| `bun-darwin-arm64` | `ppm-darwin-arm64` | `ppm-darwin-arm64.tar.gz` |
| `bun-darwin-x64-baseline` | `ppm-darwin-x64` | `ppm-darwin-x64.tar.gz` |
| `bun-linux-x64-baseline` | `ppm-linux-x64` | `ppm-linux-x64.tar.gz` |
| `bun-linux-arm64` | `ppm-linux-arm64` | `ppm-linux-arm64.tar.gz` |
| `bun-windows-x64-baseline` | `ppm-windows-x64.exe` | `ppm-windows-x64.zip` |

`scripts/install.sh` downloads `ppm-{os}-{arch}.tar.gz`; `scripts/install.ps1` downloads `ppm-windows-x64.zip`. If you change target/artifact names, update both installers.

---

## Upgrading

```bash
ppm upgrade --check     # see whether a newer version exists
ppm upgrade             # download, verify and swap the binary in place
```

The supervisor also polls for new versions and surfaces a one-click upgrade banner in the UI. For
Bun installs, `bun update -g @hienlh/ppm` works as well (stable only; use `@hienlh/ppm@next` for a
beta); for installer-script installs, re-running the installer is equivalent (it installs the newest
stable).

**Update channel.** Each machine follows `stable` (the default) or `beta`:

```bash
ppm config set update_channel beta     # or Settings → General → Update channel
ppm config set update_channel stable
```

- `stable` follows npm's `latest` and is never offered a prerelease — not by `ppm upgrade`, the
  status-bar chip, the supervisor's check, nor a beta section in the release notes.
- `beta` follows npm's `next` while it is newer than `latest`, else `latest`, so a beta machine
  moves on to each stable as it ships. Betas are announced in one line; stables keep full notes.
- Switching back to `stable` never downgrades: a machine on `0.27.0-beta.3` stays there until a
  stable passes it. The setting is per machine (stored in `ppm.db`) and cannot be changed from an
  AI chat's `ppm config set`.

**Dev channel (a build of a local checkout).** On a machine with a Bun install (`bun install -g
@hienlh/ppm`), a fix committed in a local checkout can run without waiting for a release:

```bash
ppm upgrade --from-local <checkout>   # build that checkout, install it, restart PPM into it
ppm upgrade --rollback                # back to the release it replaced
ppm upgrade --rollback 0.27.0-beta.4  # or to a version you name
```

- `--from-local` refuses a checkout with uncommitted changes to tracked files, so the build is
  exactly one commit. It builds the web app there (`build:web`, Monaco, precompression), packs the
  checkout with a `dev-build.json` marker into `<ppm dir>/dev-builds/`, runs `bun install -g` on
  that tarball and asks the supervisor to restart, as `ppm upgrade` does. It never touches the
  database: the restarted server migrates it itself, after the usual pre-migration snapshot.
- The status-bar version chip then reads `v<version> · dev <commit>`, and its popover names the
  branch, build time and the rollback command. `/api/upgrade` carries the same as `devBuild`.
- The release to return to is recorded in `<ppm dir>/dev-channel.json` before the first dev
  build goes in, and kept across later ones. `--rollback` reinstalls it with `--force` (a dev
  build carries its base version, so a plain install would leave its files).
- The database never goes back down. The highest schema any dev build reached is recorded, and
  both a later dev build and `--rollback` say when the database is past what they know: they still
  start, but a later release skips any migration under those numbers. Unless those migrations are
  on main and will ship unchanged, `ppm restore` the snapshot taken before them.
- One dev-channel command runs at a time (`<ppm dir>/dev-builds/.lock`). `release.sh` refuses a
  checkout that still holds a `dev-build.json`, which an interrupted pack could leave behind.
- A release that predates this command cannot run it: start the first dev build with the
  checkout's own CLI, `bun <checkout>/src/index.ts upgrade --from-local <checkout>`. The target is
  always the Bun global install (`$BUN_INSTALL_GLOBAL_DIR`, else `~/.bun/install/global`).
- On Windows it refuses a Bun older than 1.4.4, which leaks memory in every long-lived process.

Config carries over — `~/.ppm/ppm.db` is untouched by an upgrade. Back it up first if you want a
guaranteed rollback point:

```bash
cp ~/.ppm/ppm.db ~/.ppm/ppm.db.backup
```

---

## First-Time Setup Checklist

```bash
# 1. Install
curl -fsSL https://ppm.sh/install | sh

# 2. Initialize (interactive: port, password, scan dir, AI settings)
ppm init

# 3. Start — prints Local + Share URLs and a QR code
ppm start

# 4. Open the printed URL, enter the access password

# 5. Verify: browse files, open a terminal, run a git status, send a chat message
```

---

## Troubleshooting

### Port already in use
```bash
ppm status                 # is PPM itself already running?
lsof -i :3210              # macOS/Linux
netstat -ano | findstr :3210   # Windows
ppm start -p 4000          # or just move
```
If PPM was killed uncleanly the port can stay wedged by an orphaned child. `ppm stop --all` clears
tracked and untracked PPM/cloudflared processes; on Windows a zombie-port reaper also runs at start.

### Server won't start
```bash
ppm status --json
ppm logs -n 200            # the daemon logs to ~/.ppm/ppm.log
ppm config get port
ppm down && ppm start      # full restart, including the supervisor
```

### Tunnel URL missing or unreachable
```bash
ppm status                 # shareUrl present?
ls ~/.ppm/bin/cloudflared  # binary downloaded?
ppm down && ppm start      # re-establish; the URL will change
```
A resolver that filters `*.trycloudflare.com` (some VPN/DNS setups) will make a *valid* URL look
dead — test the same URL from another network before assuming the tunnel failed.

### Chat not responding
```bash
claude --version           # is Claude Code installed and logged in?
ppm logs -f                # provider errors are logged here
```
If the CLI cannot be found, set `PPM_CLAUDE_CLI=/path/to/claude`. If the project has an `.env` with
`ANTHROPIC_API_KEY`, see the SDK note above.

### A server or unit an AI chat started stopped by itself
With **Settings → AI Provider → Stop leftover processes after** set above 0, PPM stops what a
chat's commands left running once the chat has been idle that long, and everything the chat
started when it is deleted; `ppm.log` names each stop (`[chat-procs]`). Raise the limit or set it
back to 0 (the default: nothing is stopped, only logged), or give a unit that must outlive the
chat a slice of its own: `systemd-run --user --slice=app.slice …`. A restart of PPM also stops
what chats' commands left running, at any setting, as stopping PPM's service always did; a unit
started with `systemd-run --user` survives it. See `docs/architecture/ai-chat-and-providers.md` →
Processes a chat leaves running.

### Terminal not working
```bash
which bash zsh             # macOS/Linux
```
Windows uses ConPTY via `@skitee3000/bun-pty`; macOS and Linux use Bun's native PTY. Both are behind
one `PtyHandle` interface in `terminal.service.ts`.

### Git commands failing
```bash
git --version
cd /path/to/project && git status    # is it actually a repo?
```

### Permission denied on file operations
Confirm the PPM process user can read/write the project directory. PPM refuses paths outside its
allowed scope by design — protected system roots and the PPM directory itself are shielded, so a
403 on `~/.ppm` is expected behaviour, not a bug.

---

## Security Checklist

- [ ] Keep `auth.enabled` true — mandatory whenever the tunnel is up
- [ ] Rotate the token if it leaks: `ppm config set auth.token "$(openssl rand -hex 32)"`
- [ ] Restrict the config DB: `chmod 600 ~/.ppm/ppm.db` (it holds account credentials)
- [ ] Review which projects are registered: `ppm projects list`
- [ ] Keep the proxy auth key secret if the API proxy is enabled
- [ ] Keep Bun and PPM updated: `bun upgrade`, `ppm upgrade`
- [ ] Prefer the tunnel over opening a firewall port

### Direct network exposure (not recommended)

The tunnel is the supported path. If you must expose the port directly, terminate TLS in front:

```nginx
upstream ppm { server localhost:3210; }

server {
    listen 443 ssl http2;
    server_name ppm.example.com;

    ssl_certificate     /etc/letsencrypt/live/ppm.example.com/fullchain.pem;
    ssl_certificate_key /etc/letsencrypt/live/ppm.example.com/privkey.pem;

    location / {
        proxy_pass http://ppm;
        proxy_http_version 1.1;
        proxy_set_header Upgrade $http_upgrade;   # WebSocket
        proxy_set_header Connection "upgrade";
        proxy_set_header Host $host;
        proxy_set_header X-Real-IP $remote_addr;
    }
}
```

---

## Monitoring

### Health check (no auth)
```bash
curl http://localhost:3210/api/health
# {"ok":true,"data":{"status":"running"}}

curl http://localhost:3210/api/info
# version, device_name, tunnel_active — used by the login screen
```

### Host metrics
`/api/system/resources*` streams CPU, memory, disk, network, GPU and per-process data over SSE, in a
light and a full tier with leases. It is the backend for the System Monitor window and is behind
PPM auth. On Windows a single long-lived PowerShell collector serves every tick — never spawn one
per tick.

The full tier also carries the per-device rows the Performance page draws (one entry per disk, NIC
and GPU) plus the static hardware inventory those pages label themselves with — DIMM slots, disk
models and serials, link speeds, driver and API versions. On Linux all of it comes from `/proc`,
`/sys`, `/run/udev/data`, DRM fdinfo, RAPL and hwmon, so nothing here needs root or a helper
daemon; a field the host cannot measure is omitted rather than sent as `0`, and the UI renders an
omitted field as an em dash.

On macOS the same rows come from the kernel over `bun:ffi` (`host_statistics64`,
`proc_pid_rusage`, the SMC, IOReport, CoreWLAN) plus one `ioreg`/`netstat`/`ifconfig` read a tick
that every collector shares — again no root and no helper binary. The sensor reads are synchronous
and hold the event loop while they run, so they are budgeted to about 10 ms a tick (SMC ≤ 4.7 ms,
IOReport ~4 ms, the SSD's NAND sensor once every 10 s); `/api/health` measured p99 18 ms beside a
full tier every 2 s.

`/api/system/services*` is the Services page: `systemctl list-units` + one bulk `systemctl show`
per scope (two spawns, not one per unit), with `journalctl -o json` behind the per-unit log. Unit
actions (start/stop/restart/enable/disable) are separate authenticated routes and are confirmed in
the UI before they run. `/api/system/app-icon/:id` serves an application's own desktop-entry icon;
it accepts `?token=` because an `<img>` cannot send an `Authorization` header, and it is safe to
widen to because it takes an app id, never a path.

On macOS the same routes talk to launchd instead: `launchctl print system`, `gui/<uid>` and
`user/<uid>` (one spawn per domain — the user's jobs live in two, the GUI session's and the
background one's), with the job's own stdout/stderr files — or, for a job that has none, the
unified log since its process started (since boot when it is not running) — behind the per-job
log. PPM's own job, every `com.apple.*` job and the whole system domain (which needs root) refuse
the actions that would hurt, through the same function that greys out the buttons, and an app's
own per-launch `application.*` job refuses every action. An app there is an application
bundle, and its icon is the bundle's `.icns` converted by `sips` into a 64 px PNG under
`<ppm dir>/app-icons/` — once per icon file, since the PNG is named after the icon's mtime.

Each Linux process row also carries its swapped memory (`VmSwap` from `/proc/<pid>/status`) and a
`unitKey` of `"<scope>:<unit>"` read from `/proc/<pid>/cgroup` — about 4.5 ms per full tick for 560
processes, beside the 1.7 ms `/proc/<pid>/io` already costs. The Services page's per-unit CPU,
memory, swap, drive and GPU are summed from those rows **in the browser**, not in the services
route: the route has no counter state and computing rates there would give the same process two
different figures on two pages of one window. The scope is part of the key because a unit name
alone is ambiguous — `dbus-broker.service` commonly exists in both scopes — and a user unit
belonging to another uid is deliberately dropped, since it is not on this page at all.

The same pages from a terminal, through the running PPM's routes (there is no fallback without a
server):
```bash
ppm system resources                      # CPU, memory, swap (light tier; measures CPU over two ticks)
ppm system processes --sort mem -n 20     # --sort cpu waits for a second sample, so CPU means something
ppm system process 4242                   # command line, folder, user, state (not on Windows yet)
ppm system kill 4242 --expect-name node   # TERM, then KILL; --force sends KILL at once; --tree
ppm system signal 4242 STOP --expect-name node
ppm system services --user --filter docker
ppm system service docker.service --log   # details; `ppm system service restart docker.service`
```
Each command subscribes to the metrics stream only for as long as it reads one sample, and ends
that subscription on the server before it prints. `kill` and `signal` send the start time they just
read, so a pid reused since is refused (409). `--expect-name` is compared with the live name (case
and `.exe` ignored) for every caller, and a mismatch ends nothing; from an AI chat the CLI requires
it, so the approved command line says what it ends. A request from an AI chat (`X-PPM-AI-Chat: 1`)
may not end or signal a chat's AI provider process — the Claude CLI or `codex app-server` — and is
told to use `chat_stop`. That refusal is advisory (the header is the chat's own claim) and does not
apply to the Task Manager. On Windows the SDK starts the Claude CLI itself and never hands PPM its
pid, so there a provider is recognised as a direct child of the server named `claude`/`codex` or
running the SDK's `cli.js`; one found by neither rule is not protected.

### Daemon state
```bash
ppm status --json      # pid, port, host, shareUrl, tunnel state
cat ~/.ppm/status.json # same file the supervisor writes
ppm logs -f
```

---

## Performance Tuning

### File descriptor limit (Linux)
```bash
ulimit -n                  # check
ulimit -n 4096             # raise for this shell
# permanent: /etc/security/limits.conf → * soft nofile 4096 / * hard nofile 4096
```

### File watching
PPM never registers a recursive watch on a project root — on Linux that is one inotify watch per
subdirectory, `node_modules` included. Ignored directories are pruned at registration time in
`src/services/file-watcher/watch-tree.ts`. If you add watch surfaces, keep that invariant or you
will exhaust the inotify limit.

### Memory
Long chat sessions are the usual growth source; the transcript is windowed rather than fully
materialized. If memory climbs, check for orphaned transcode or tunnel children with the System
Monitor, filtered to PPM's own processes.

Watch **private bytes**, not RSS. A server that runs the machine out of memory can read 1–2 GB
resident while holding 30 GB of committed memory (Windows trims the working set and pages the
rest out); new child processes then die at start, Claude CLI with exit code 9. On Windows the
System event log says which process it was: provider `Microsoft-Windows-Resource-Exhaustion-Detector`
names the pid and its bytes.

Without any setting, `ppm.log` already answers "who is using the memory" (scope `[mem]`, also in
the Logs window). The server, the supervisor and the edge forwarder each write a `summary` line a
minute after start and every 30 minutes after: their own private bytes, JS heap and handles, every
process below them — totalled by program and by direct child, a Claude/Codex child named by the chat
session it serves — the busiest HTTP routes since the last summary, and the gauges. The line is a
WARN when private bytes grew by 1 GB or more since the previous one, and a separate WARN marks the
first crossing of 2, 4, 8, 16 and 32 GB (for the server, also its children's total crossing 8, 16, 24
and 32 GB). A Claude or Codex subprocess starting or exiting is logged with its pid and session, and
on exit with what it last held. Read it as: private far above heap is native memory inside that
process; a large `children` total is the chats themselves (~650 MB per open Claude session).

To find the cause, run PPM with `PPM_MEM_DIAG=1` (optionally `PPM_MEM_DIAG_INTERVAL_MS`, default
30000). Every interval the server appends a line to `~/.ppm/mem-diag.log`, the supervisor to
`~/.ppm/mem-diag-supervisor.log` and the edge forwarder to `~/.ppm/mem-diag-edge.log` (rotated at
50 MB to `.1`): RSS, private bytes and their change, the memory of every child process (`children`),
the HTTP routes served with the bytes each sent (`requests`),
kernel handles (open fds on Linux), the JS heap, the child processes started since the previous
line by command (`git status`, `claude`, `powershell get-ciminstance` — never their arguments),
the children still alive, counts of objects that own native memory, and gauges for long-lived
state (chat sessions, Claude/Codex sessions, terminals, LSP servers). The first time private bytes
cross 2, 4, 8, 16, 24 and 32 GB it also writes an `alert` line with the oldest live children and
all-time spawn totals. Then:

```bash
bun scripts/mem-diag-report.ts                # growth rate per run, MB per spawn by command, gauges
bun scripts/mem-diag-report.ts --supervisor   # the supervisor's log
bun scripts/mem-diag-report.ts --edge         # the edge forwarder's log
```

The report's slope is a correlation, not proof: two commands that always run together get the
same share, and growth no command explains points at the gauges and native-object trends instead.
Private bytes are measured on Windows and Linux; on macOS those fields are absent.

---

## Support

1. **Bug report:** `ppm report` pre-fills a GitHub issue with environment info and recent logs
2. **Issues:** https://github.com/hienlh/ppm/issues
3. **Logs:** `ppm logs -f` (`~/.ppm/ppm.log`)
4. **Status:** `ppm status --json`
5. **Known traps:** [`lessons-learned.md`](lessons-learned.md)

## Minimal startup

`ppm start --minimal` serves chat, file explorer, editor and Settings to every browser. It keeps projects,
chat providers/accounts, uploads, authentication and remote access; skips extension hosts,
scheduled agents, Jira watchers, PPMBot and database startup work. Non-chat WebSocket and
workspace API endpoints return 403. Saved workspace tabs are retained for full mode.

The supervisor preserves the mode across crashes and `ppm restart`. Changing a running
instance requires `ppm down` followed by `ppm start --minimal` (or `ppm start` for full
mode). This is a process option, not a saved global setting or browser toggle.
