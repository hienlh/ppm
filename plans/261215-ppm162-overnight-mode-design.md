# ppm/162 — Overnight mode: design (for approval, no code yet)

AI agents keep developing a project while the user sleeps, on what is left of the subscriptions' windows —
what SleepyToken does, built into PPM (user's choice 2026-12-15: "Chỉ xây vào PPM"). First project: **nesku**.
Research behind it: `~/Projects/ppm/plans/reports/research-261215-sleepytoken-overnight-mode.md`.
ppm-rs only; the TS PPM is not changed (routes go into `docs/deviations.md` as ppm-rs-only).

**Three rules above everything** (at the default autonomy level, *Off*; §5.4 lets the user loosen 1 and 2
per project, never 3).
1. **Nothing runs that the user did not tick** on the evening card. No card answered = no night.
2. **Nothing leaves the machine and nothing lands on a shared branch.** Work happens on local branches in
   worktrees; no push, PR, merge, deploy, migration, production database, secret or outbound message — enforced
   by PPM (hard limits, tool lists, worktree cwd), not only by prompt lines.
3. **The night never spends what the user will need in the morning, and never spends money.** Budget, stop
   and hand-off live in server code (a governor), never in a prompt; a limit means stop, never overage.

**Decided 2026-12-15 (user, via the PM):** design approved with the defaults in §12; build P1 now, P2/P3 after the
user has tried P1; add the autonomy ("yolo") levels of §5.4 to P1.

## 0. SleepyToken vs this design

| | SleepyToken | PPM Overnight |
|---|---|---|
| Who picks | an agent over mined snippets of every project on the machine | the project's **manager chat**, over that project's tasks, chats, specs and journal only |
| Approval | none ("no questions asked") | an evening card with one tick per item (PPM + Telegram) |
| Spec | self-answered *grill* → `GRILL.md` + `SPEC.md` | Spec mode (Quick Spec, Thorough TDD) + an **Assumptions** section in the grill format; approved by the manager, undoable |
| Where code goes | worktree off `HEAD` for fixes, empty folder otherwise | one worktree per item off a chosen base, branch `overnight/<date>/<slug>`; never the main checkout |
| Quota | % for Codex/agy, none for Claude; reserve only where readable | % for every account of every provider (already polled); a night budget per account and window |
| Limit | regex on output tail → wait for reset or another agent | PPM's `retry::classify` + account rotation first; then cross-provider hand-off; never overage |
| Safety | prompt rules; Claude Bash unrestricted but 4 prefixes; env inherited | unattended turn (cards refused), Smart approvals + hard limits, deny list, no PPM DB/vault/send tools, API-key env neutralised |
| Resources | none | memory guard, heavy-command gate, per-chat memory cap, max 2 children |
| Report | `REPORT.md` (guesses first, keep/continue/discard commands) | Overnight report view + one card + Telegram + Journal section + digest line; guesses first; Review / Merge locally / Continue / Discard buttons |

## 1. The night, end to end (nesku)

```
21:30  Planner (server) gathers candidates for nesku ──► nesku manager proposes ≤ N items
22:00  Evening card "Tonight on nesku" (PPM + Telegram): tick items, see budget, Start / Skip tonight
 …     user ticks, presses Start (or nothing → no night)
23:30  Night starts (or at Start if later):
         per item: worktree → Quick Spec (+Assumptions) → manager approves → tasks in waves (≤ 2 children)
         governor checks budget every 60 s; checkpoint commit every run / 15 min / near the cap
         limit → next Claude account → Codex → Antigravity, hand-off through NOTES.md
07:30  Wake time: stop starting new runs; running children get 10 min to checkpoint, then stopped
07:45  Report written: card + Telegram + Journal; children marked "do not resume"
08:05  Host auto-update reboot (unconditional) — nothing left to cut
```

## 2. Where ideas come from

Only nesku's own data. Nothing from other projects; mined text never goes to another provider than the one
already working on nesku.

| Source | What is taken | Weight |
|---|---|---|
| **Pinned** | nesku PPM tasks tagged `overnight` (the user's "do this tonight") | always offered first |
| PPM Tasks | open tasks `not_started` / `active` with a next step, not waiting on a person, not snoozed | high |
| Specs | nesku specs with approved tasks still open (`specs/<slug>/tasks.md`), or a spec stopped by a failure | high |
| Chats | turn index of nesku (`search-index-v3.db`): first prompt of each session + later prompts with idea words, and the session's last answer as `ended_with` (SleepyToken's method, one project only, 21 days) | medium |
| Journal | nesku `blocker` and `note` entries of the last 14 days | medium |
| Repo notes | `TODO.md` / `ROADMAP.md` / `BACKLOG.md` in nesku, read-only | low |

The miner is deterministic Rust (no model): idea-word weight × recency (half-life 14 days), merge by word
overlap, drop anything matching a closed task or a past overnight item (history), redact secrets. It hands the
**top 20** to the manager as fenced data.

The **manager** picks (its rules apply; it knows the project): up to `max_items` (default 3) items that are
unfinished, doable alone in ≤ 3 h, need no person, account, deploy or migration. Each item: `title`, `kind`
(`fix` / `feature` / `research` / `tests`), `why` (citing sources), `brief`, `estimate` (runs), `risk` (low/med),
`base` branch. It may refuse an item with a reason (shown greyed on the card).

Excluded by PPM before the manager sees them: anything touching a path or word in the project's overnight
deny list (§5), tasks assigned to someone else, tasks with a due date today (a person should do those).

## 3. The evening card (approval before bed)

One card kind `overnight_plan`, built by the server (the manager only supplies the items). Sent at
`overnight.plan_at` (22:00) inside quiet hours on purpose — it is the one card the user expects at night.

Desktop (card in the Assistant window and in nesku's manager chat):

```
┌ Tonight on nesku ───────────────────────────────── 23:30 → 07:30 ┐
│ [x] Fix invoice rounding in export (fix · ~4 runs · low risk)    │
│     why: task #31, came up in 3 chats this week                  │
│ [x] Tests for the sync retry path (tests · ~2 runs · low)        │
│ [ ] Research: replace the PDF lib (research · ~2 runs)           │
│ ── Budget ─────────────────────────────────────────────────────  │
│ Claude  A  weekly 41% used · resets Thu 09:00 · night may use 25% │
│ Claude  B  weekly 88% used · kept for the morning                 │
│ Codex      weekly 30% used · night may use 20% (fallback)         │
│ Antigravity  fallback only                                        │
│ Stops at 07:30 · max 2 chats at once · nothing is pushed          │
│ [ Start tonight ]  [ Edit list ]  [ Skip tonight ]                │
└───────────────────────────────────────────────────────────────────┘
```

Phone / Telegram: the same card as a message with one toggle button per item (`✅ Fix invoice rounding`),
a budget line per provider, and `Start tonight` / `Skip`. `Edit list` opens PPM.

Rules:
- No answer by `overnight.answer_by` (00:30) = skipped, and the manager is told so. Never "silence means yes".
- The card shows what would run with the boxes as ticked; untick all = Skip.
- Pressing Start is the user's approval of **direction** for each ticked item; it is recorded with the item
  list hash (a later change to the list needs a new press).
- `Start now` is offered after 23:00 when the user wants it to begin at once.

## 4. Spec per item (reuse Spec mode)

Each ticked item becomes a **Quick Spec** in the item's worktree (`specs/overnight-<date>-<slug>/`), written by
one child chat in one go, with two additions to the templates:

1. **Assumptions** section in `requirements.md`, in the grill format: every decision the spec makes on its own
   is a numbered question + answer + `Source:` (task, chat turn link, file, URL) or
   **`Source: guess — <what would settle it>`**. Guesses are capped at 5; more = the spec stops and the item is
   reported as *needs you* instead of being built on guesses.
2. **Checks: Thorough** for `fix` / `feature` / `tests` (task_red → task_green → suite_check), so the morning
   sees tests, not claims. `research` writes `docs/overnight/<slug>.md` only.

Approval: the spec is approved by the **nesku manager** (`manager_spec_review`, already undoable from the Spec
pane), under a manager rule added for the night: approve only if the spec stays inside the ticked item's
brief, touches no denied path, and has ≤ 5 guesses. A manager refusal stops the item (reported).

Running: `spec_run_sessions` in the item's worktree (§6), waves, at most `overnight.max_children` (2) child
chats for the whole night across items.

## 5. Safety

### 5.1 What every overnight chat is (spec writer, task children)
- **Turn origin `Unattended`**: every approval card is refused without asking (`refuse_unattended_card`); the
  refusal tells the AI to log the decision in `NOTES.md` and choose a path that needs no approval.
- **Permission mode Smart** (never Bypass), with `hard_limits_in_bypass` semantics forced on: `message`,
  `production`, `destructive`, `money`, `secrets`, `permissions` always refused (no card at night = refused).
- **cwd = the item's worktree.** File tools outside it are refused by a PreToolUse check (new, small:
  `overnight_path_guard`), not just told.
- **Tools removed**: `ppm-db` (all), `vault_*`, `send_to_session` except to the night's own chats and the
  manager, `report_to_assistant`, Telegram, `open_url`, browser tools, `session_set_mode`, schedules.
- **Command deny list** (PreToolUse, fail closed): `git push`, `git remote`, `gh`, `git -c … push`, any
  `merge`/`rebase` onto a branch that is not the item's, `npm/cargo/bun publish`, `docker push`, `ssh`, `scp`,
  `rsync` to a host, `kubectl`, `terraform`, `psql`/`mysql` with a non-localhost host, plus the project's own
  list (§5.2).
- **Env**: API-key variables neutralised (already the provider's rule), so only subscription logins are used.
- **Network**: allowed (package installs, docs). Listed as a risk; a stricter egress profile is a later option.

### 5.2 nesku's own rules
- nesku's org/manager rules reach the children through the existing layers — unchanged.
- New per-project setting `overnight.deny` (paths and command words), filled by the user or proposed by the
  manager on a `rules_change` card: e.g. `migrations/`, `deploy/`, `.env*`, `infra/`, `scripts/deploy*`,
  `prisma migrate`, `db:migrate`. Files under a denied path cannot be written; commands with a denied word are
  refused.
- nesku's database connections: none reachable (no `ppm-db`), and any command naming a non-local DB host is
  refused (above).

### 5.3 Git
- One worktree per item, **outside the project folder**: `<PPM home>/overnight/<project>/<date>/<slug>`, so
  the project's file index, watchers and search never walk it (a nesku worktree with its own `node_modules`
  inside the project would). The child chat is still registered to the project (new: a session cwd override,
  the piece `create_session { worktree }` needs anyway). Branch `overnight/<date>/<slug>` off `base` (the
  manager names it; default the branch checked out in the main checkout at plan time, recorded by SHA).
- Before creating one: refuse when `/home` free space or btrfs unallocated is low (the 12-01 and 12-14
  btrfs incidents); worktrees of discarded or merged items are removed after 7 days.
- Checkpoint commit by PPM (not the agent): after every child run, every 15 min, before a hand-off and at
  stop. `git add` respects `.gitignore`; files over 5 MB or matching the secret patterns are left out and
  reported; **hooks run** (no `--no-verify`); a failing hook is reported, the commit retried with only the
  agent's own files.
- Never touches the main checkout, never fetches, never moves another branch.

### 5.4 Autonomy level ("yolo mode"), per project, default Off

A per-project setting `overnight.autonomy`, shown in Settings → Overnight as three choices. **Default Off.
Only a person can raise it**: the route refuses the PPM Assistant's in-process route calls, every AI tool
(`settings_*`, session tools, manager tools) and every server default; a new project, a migration, an import or
a feature intro never sets it above Off. Lowering it is allowed from anywhere (an AI may make a night safer).

| Level | Who picks the night's work | Deny list | Git and outside world |
|---|---|---|---|
| **Off** (default) | the user ticks the evening card; silence = skip | proposed by the manager, **approved by the user** on a `rules_change`-style card | worktree branches only; the base deny list (push, merge, deploy, publish, migrations, remote DB hosts, ssh…) always on |
| **Manager decides** (recommended once the user turns autonomy on) | the manager's list runs without a card at `start_at`; the evening card becomes an FYI ("Tonight the manager will run…", with **Stop tonight**) | the **dangerous list** below (user-editable) + anything the manager adds (it may only add) | the AI decides everything else itself; an action on the dangerous list is **not done**: PPM refuses it, keeps the work prepared up to that point (committed on the item's branch), and queues it as a **"Waiting for you"** entry on the morning card |
| **No limits** | as Manager decides | none of Overnight's own | the manager and its children **may merge, push, deploy, run migrations and touch the production database**. Only PPM's own **hard limits** still apply (Smart approvals: force/deleting pushes and pushes to protected branches, `deploy`-class commands that hit `production` markers, destructive SQL, money, messages, secrets, permissions) — and at night a hard limit means **refused**, because an unattended turn never shows a card. Vault/secret rules unchanged. |

**The rule behind *Manager decides*** (user, 2026-12-15): *only what is truly dangerous waits for the morning for a
human to decide; everything else the AI decides itself.*

**The dangerous list** — Settings → Overnight → "Waits for you in the morning", per project, one switch per
category plus extra command words and paths. Visible at every level; at *Off* and *Manager decides* a match is
refused and queued for the morning; at *No limits* it is ignored (hard limits still apply). Only a person can
switch a category off or remove an entry; the manager may add entries (recorded with its reason). Default, all on:

| Category | Matches (PreToolUse, on the parsed command / tool call) |
|---|---|
| `push` | any `git push`, `git remote add/set-url` |
| `merge_shared` | `git merge` / `rebase` / `cherry-pick` / `reset` / `checkout -B` that writes a branch the night did not create (base, `main`, `master`, `develop`, `release/*`) |
| `deploy` | the Smart approvals deploy class (`fly`, `firebase`, `wrangler`, `cdk`, `gcloud deploy`, `kubectl apply/delete`, `helm`, `terraform apply/destroy`…), `npm/cargo/bun/gem publish`, `docker/podman push`, project scripts named `deploy*`/`release*` |
| `migration` | running a migration: `migrate`, `db:migrate`, `prisma migrate`, `alembic upgrade`, `flyway`, `liquibase`, `sqlx migrate run`, `diesel migration run`, `rails db:*`, `knex migrate`, `sequelize db:migrate` (writing a migration file is allowed: that is preparing) |
| `prod_data` | a DB client or URL with a non-local host, any Smart approvals `production` marker, every `ppm-db` tool |
| `data_delete` | destructive SQL (`DROP`, `TRUNCATE`, `DELETE`/`UPDATE` without `WHERE`), `rm -r` outside the worktree |
| `secrets` | reading `.env*`, key files, the vault, `printenv`/`env` dumps |
| `outbound` | messages, email, issues and PRs (`gh pr|issue|release create`, Slack/mail MCP tools, `report_to_assistant` to people), `curl`/`wget` with a body to a non-local host |
| `remote_shell` | `ssh`, `scp`, `rsync host:`, `sftp` |
| `spend` | anything past the night budget (§6) and the Smart approvals `money` class |

A "Waiting for you" entry holds: the item, the chat, the exact command or call, its cwd and branch, why it
matched, and what was prepared. Buttons: **Do it** (sends the chat an attended message "the user approved: …"
so it runs with the user present and normal approvals), **Open chat**, **Dismiss**.

Shown everywhere a night is visible:
- **Settings**: the three levels as radio cards; *No limits* in red with: "**No limits**: overnight agents may
  merge, push, deploy and run migrations against **real production data** while you sleep. Only PPM's hard limits
  stop them. Use only on a project you can restore." Choosing it needs a confirm dialog that repeats the text
  and the project name typed back, and then a **card** (review H1 round 2): the request saves nothing; PPM raises a
  `needs_decision` card ("Overnight: allow No limits for nesku?", Allow / Keep the current settings) and applies the
  change only when a person presses Allow on it in PPM or on Telegram, the doors remembered approvals count as a
  person. Switching a dangerous category off goes the same way, and so does **every change that lets nights do
  more** (review M2 round 3, `settings::loosenings`): turning Overnight on, any higher level (Off → Manager decides
  too), a bigger budget or a smaller morning reserve, more items or chats, a longer night, an entry taken off the
  dangerous list, and an entry written in the manager's name. A request that only tightens is saved at once; an AI
  chat asking to loosen is refused and told to ask the user. A press in PPM counts only from a browser tab that has
  a `/ws/global` socket open at that moment (review H1 round 3): the route drops a `clientId` that names no live
  tab, refuses the press with 403, and the stored answer keeps the tab's id, which `raise.rs` requires. The card carries the settings it would apply and
  the settings they replace; a press applies them only while those are still the project's settings
  (`overnight/raise.rs`). `levelSet.by` is `user` (with `via`: `ppm` or `telegram`) only after such a press; a
  request with no AI header is recorded as `request` and shown as "a request to Settings or the API", never "you".
- **Evening and morning cards, the Overnight view, Telegram**: a level badge (`Off` grey, `Manager decides`
  amber, `No limits` red) on the card's first line.
- **Every run's card and journal line** carries the level (`[No limits]` prefix).
- **Outbound log**: every push, merge into a non-overnight branch, deploy-class command and migration command
  run by an overnight chat is recorded in `overnight_events` (kind `outbound`, command, exit code, branch/remote)
  from the PostToolUse side, listed first in the morning report under **"What reached outside"**, and written to
  the project's journal as its own line. At *Off* and *Manager decides* such a command is refused before it
  runs, and the refusal is logged the same way.
- The level in force is copied onto the night when it starts (`overnight_nights.autonomy`); changing the setting
  mid-night lowers at once (a lower level applies to the next tool call) but never raises a running night.

### 5.5 The fence below No limits, and what it does not see (review, 2026-12-15)

At *Off* and *Manager decides* every tool call of a night's chat goes through `overnight/hook.rs` before anything
else, in this order:

1. **MCP tools** (`policy.rs`, `NIGHT_MCP_TOOLS`): only reading memory, tasks and session history and the item's
   journal. Everything else is refused, PPM's own included (`send_to_session`, `create_session`, schedules,
   `run_in_terminal`, `open_url`, browser tools), because each hands the work to something the hook never sees.
2. **Built-in tools** (`policy.rs`, `NIGHT_TOOLS`, review H2 round 2): an allowlist. Read, Grep, Glob, LS, Edit,
   Write, MultiEdit, NotebookEdit/Read, Bash and its output/kill tools, the to-do tools, ToolSearch, and Agent/Task
   with no `isolation`. Everything else is refused, including any tool a later CLI adds (RemoteTrigger,
   PushNotification, WebFetch, WebSearch, EnterWorktree, TeamCreate, SendMessage, Monitor, Skill).
3. **Scope** (`scope.rs`): no `cd`/`pushd` out of the worktree; no word or redirect target naming a path elsewhere
   (absolute, `~`, `..`, `$HOME`, `--opt=/path`, `NAME=/path`, a glob under `/`, `/` itself) except system folders,
   `/tmp` and build caches; nothing under the repository's common git dir or main checkout; not the worktree's
   `.git`; no `git config` writes; no `ln -s` to a target outside the worktree; no `/dev/tcp`/`/dev/udp`. Paths
   resolve as the kernel does (symlinks followed), for file tools too, and a relative path is judged from every
   folder the command may be in (each literal `cd` adds one). Review H3 round 2: **anything the shell would expand
   is refused**, since the hook cannot know its value: `$(…)`, backticks, `$VAR`, `${…}`, `$1`, `$@`, and an
   unquoted here-doc or here-string that expands. The exceptions are a leading `$HOME`/`$PWD` and the literal
   `$(cat <<'EOF' … EOF)` agents use for commit messages. A shell reading commands from stdin (`… | sh`) is refused,
   and so is `xargs`/`parallel` running anything but a reader (grep, cat, ls…). Review M1: a word that sets (or,
   after `export`/`read`/`declare`, names) a variable of `NIGHT_ENV`, any `GIT_CONFIG*`/`GH_*`, `GIT_SSH`,
   `GIT_PROXY_COMMAND` or `GIT_EXEC_PATH` is refused, and so is `git -c` with any key outside a short list
   (`user.*`, `color.*`, `advice.*`, `core.quotepath`…) and `git --config-env`. Review M1 round 3: so is clearing
   one (`unset`, `env -u`/`--unset`), and `env -i`/`env -`, `env -S` and `exec -c`, which drop or hide them all.
   Review H3 round 3, where the hook's reading of a command could differ from bash's, it refuses instead of parsing:
   `$'…'` and `$"…"`, brace expansion (`{a,b}`, `{a..z}`), a control character or unusual space anywhere in the
   command, and the literal `$(cat <<'EOF' …)` anywhere but as a `git … -m`/`--message` value. A here-doc ends only
   at a line that is exactly its delimiter (`<<-` strips tabs only), as in bash, and a comment's quote opens nothing.
   Review H1 round 3 and M1 round 4, **reading**: Read, Grep, Glob, LS and NotebookRead may reach only what a
   command may name: the worktree, system folders and named build caches (no longer all of `~/.cache`, where
   browsers and Playwright keep profiles), and below `/tmp` but not `/tmp` itself. Neither they nor a shell word may
   reach PPM's own folder (where its token is), a credential store under the home folder (`~/.ssh`, `~/.gnupg`,
   `~/.aws`, `~/.config/gh`, `~/.git-credentials`, `~/.netrc`, `~/.npmrc`, `~/.cargo/credentials.toml`,
   `~/.gradle/gradle.properties`, `~/.claude.json`, `~/.claude/settings.json`, keyrings, every PPM folder…) or a
   browser profile, wherever it is (`Local Storage`, `IndexedDB`, `playwright_*`): PPM's web app keeps its token in
   localStorage, which browsers write to disk as text. Paths are checked as given, Glob's pattern by its literal
   prefix. `/proc` is closed except
   `cpuinfo`, `meminfo`, `loadavg`, `version`, `stat` and `uptime`, since another process's `environ` and `cmdline`
   hold its secrets. The night's own worktree, which lives in PPM's folder, stays open.
4. **The dangerous list** (§5.4): refused and queued for the morning.
5. **PPM's hard limits**: refused at every level.

The chat's CLI is also started with no way to authenticate to a remote (`hook.rs`, `NIGHT_ENV`): empty
`SSH_AUTH_SOCK`, `GH_TOKEN`, `GITHUB_TOKEN`; `GIT_SSH_COMMAND=false`, `GIT_ASKPASS=false`, `SSH_ASKPASS=false`,
`GIT_TERMINAL_PROMPT=0`; git's credential helpers cleared through `GIT_CONFIG_*`. *No limits* keeps all of it.

**What this does not catch** — the classifier reads a command's words, so a command it does not know, or one that
does its work out of sight, goes through. Known misses:
- deploy CLIs it does not list: `npx vercel`, `wrangler`, `firebase`, `fly`, `gcloud`, `aws s3 sync`, `heroku`,
  `railway`, `eas`; `glab mr merge`;
- `make release` and any make/just target that deploys under another name;
- a script file the chat writes and then runs (`./x.sh`, `python x.py`), and any program that picks its own paths;
- a key without a passphrase, a stored `gh auth login` or a keyring login: the environment hides the agent and
  tokens, not the files.

- an interpreter's own code (`python3 -c`, `node -e`, `perl -e`) that opens a path it builds;
- **known limits, by design (best effort, no sandbox):** reading files through an interpreter or a script, which the
  hook never reads; and reading a folder the fence does not know holds a secret (a credential file or a copy of
  PPM's token somewhere not on its lists). These are not chased further;
- **settings outside a card**: a press needs a live tab, and the read fence keeps a night's chat from the places the
  token is known to be (PPM's folder, browser profiles); but a copy elsewhere, or one a script finds, still lets a
  program open a `/ws/global` socket and press. Still open: a program that already holds the token and keeps a
  `/ws/global` socket open as a tab would, and any process that can write `~/.ppm-rs/ppm-rs.db`
  (`python3 -c 'import sqlite3…'`): an interpreter's code is not read by the hook, so it can reach the token and the
  database by paths it builds. Both are shared by every PPM setting; only the sandbox closes them.

- **the evening card's own window**: an earlier `answerBy` or a later `cardAt` leaves less time to answer the card
  but is not treated as loosening (review n2): with no answer the night does not run at *Off*, so a shorter window
  only makes a night less likely.

**The fence is text-based.** It reads each call's words; below *No limits* it stops an agent's common mistakes,
not a determined bypass through a script or an interpreter. Settings → Overnight says so under the dangerous list,
and nothing in PPM promises more. The user chose no sandbox for now (2026-12-15, card 2d4a99d5); the estimate below
stays as future work.

#### Sandbox estimate (future work; not built, the user chose none for now)

**What**: run a night item's whole Claude CLI under bubblewrap, so its Bash commands, file tools and subagents are
all inside, not only Bash. Linux only (bwrap 0.13 and unprivileged user namespaces are on this host); macOS and
Windows keep the hook fence alone.

- **Filesystem**: `/` read-only; `$HOME` a tmpfs with only the toolchains bound back read-only (`~/.cargo/bin`,
  `~/.rustup`, `~/.bun/bin`, `~/.nvm`, the Claude CLI's install). Read-write: the worktree, the build caches
  (`~/.cargo/registry`, `~/.cargo/git`, `~/.cache`, `~/.bun/install/cache`, the target dir), a private `/tmp`, and
  the CLI's transcript folder under `~/.claude/projects/<worktree>`. The repository's git dir is read-only except
  `objects/`, `worktrees/<item>/` and the night's own `refs/heads/overnight/<night>/` and their logs (`gc.auto=0`, so
  nothing repacks `packed-refs`). Hidden: `~/.ssh`, `~/.config/gh`, keyrings, `~/.ppm-rs` (so no PPM token and no
  `ppm-rs.db`), the user's other projects. `--die-with-parent --new-session --unshare-pid --unshare-ipc`.
- **Network**: `--unshare-net`, so nothing reaches a git remote, GitHub, ssh or `/dev/tcp`. Outside, PPM runs a
  CONNECT proxy on a unix socket bound into the sandbox. It allows only `api.anthropic.com` (with
  `CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC=1`, `DISABLE_AUTOUPDATER=1`) and PPM's own MCP paths on loopback.
  Inside, a forwarder (a mode of the ppm-rs binary, bound in read-only) listens on 127.0.0.1, and the CLI gets
  `HTTPS_PROXY`. Package registries (crates.io, npm) are a choice. Off: builds run offline on the caches, and an
  item that needs a new dependency stops and says so. On: allowlisted hosts, with no tokens in the sandbox.
- **What breaks**:
  1. **cargo** works offline on the cache. `scripts/locked-cargo-12g.sh`, and anything else that calls
     `systemd-run --user`, needs the user bus. The bus must *not* be in the sandbox (it would start anything
     outside it), so the memory scope moves outside: PPM starts `systemd-run --scope … bwrap …`, and the CLI's
     `CLAUDE_CODE_SHELL_PREFIX` shim (`chat_session_processes.rs`) is replaced for night chats. The 12G lock file is
     bound in.
  2. **bun** installs offline from its cache; `bunx` of anything not cached fails.
  3. **The Claude CLI** needs its install read-only and its transcripts where PPM reads them. MCP goes through the
     forwarder (PPM rewrites the MCP URLs to the forwarder's port), and OAuth stays an env token, as it already is.
     The PreToolUse hook rides stdio and is unchanged.
  4. **git**: commits on the night's branch work; `git fetch`/`push` fail by design. A hook in the repository still
     runs, but inside the sandbox, where it can do no harm.
  5. PPM's leftover-process sweep sees one bwrap per item (its scope), not the commands inside.
- **Effort**:
  - bind list and git-dir split: 6–8 h;
  - network proxy and in-sandbox forwarder: 6–8 h;
  - wiring into the night chat's spawn (MCP URLs, transcripts, env, scope): 4–6 h;
  - tests: 6–8 h. A fake CLI tries `~/.bashrc`, the repo's hooks, a TCP remote and `ppm-rs.db`, and the real CLI
    runs against the fake Anthropic API through the proxy;
  - fixing what a real nesku night breaks: 4–6 h.
  
  **About 26–36 h (3–4.5 focused days).**
- **Cheaper partial**: Claude Code's own Bash sandbox (its `sandbox` settings: bubblewrap and a domain proxy) for
  night chats, with the hook refusing `dangerouslyDisableSandbox`. About 6–10 h, including a spike to confirm its
  settings against the bundled CLI. It covers Bash only: file tools stay on `scope.rs`, and the CLI process itself
  (with the user's home) is not sandboxed.

## 6. Budget governor (server code)

Per account, from data PPM already polls (`managed_usage`: Claude `five_hour` / `seven_day`
`utilization` + `resetsAt`; Codex `account/rateLimits/read`; agy `remainingFraction`).

**What may be spent tonight on one account** (`allow` in weekly %):

```
lost_if_unused = weekly headroom that will expire unused before the weekly reset
               = max(0, (1 − weekly_used) − daytime_need × days_until_reset)
daytime_need   = this account's median daytime weekly % per day over the last 14 days (usage-history)
allow          = min(lost_if_unused, overnight.weekly_cap)          default cap 25 %
               and never below the floor:  weekly_used + allow ≤ 1 − overnight.morning_reserve (20 %)
```

The 5-hour window resets every 5 h, so at night it is nearly free; the **weekly** window is the real cost, and
the formula only spends what would otherwise be lost. An account whose weekly reset is days away and whose
daytime use is high gets `allow = 0` and is shown "kept for the morning".

**Stops**, checked every minute while a child runs (a turn that crosses one is cancelled at once, then checkpointed)
and before every new run. There is no dollar cap: subscriptions are not billed per turn, and the weekly allowance is
the brake. The stops:
- weekly used ≥ start + `allow` → account done for the night;
- 5-hour used ≥ `overnight.five_hour_stop` (90 %) → wait for that window's reset if it comes before wake;
- any limit frame (`retry::classify` → `Limit`) → account parked until reset (`retry::park`), never continued;
- API-key / pay-as-you-go accounts are never used at night (`managed_accounts` type), and an account flagged
  with extra/overage usage is excluded (PPM cannot read overage state today: until it can, a limit always
  means stop).

**Failover order** for a run that cannot continue:
1. another account of the same provider with `allow` left (existing `retry::switch`, same session);
2. the next provider in `overnight.providers` (default Claude → Codex → Antigravity): PPM checkpoints,
   appends a hand-off block to the item's `NOTES.md` (stop reason, last output line, what is next), and starts
   a **new child chat** on that provider in the same worktree with the "another agent stopped, read NOTES.md,
   continue, do not start over" prompt;
3. nobody left → the item waits; if no window opens before wake, it is reported *in progress*.

Codex's daily guard (`codex_daily_guard.rs`) still applies: overnight never raises Codex's daily cap.

**First release: Claude only.** `overnight.providers` accepts `claude` alone (review, 2026-12-15): the fence of
§5.5 is Claude's PreToolUse hook, and Codex and Antigravity have no hook PPM can refuse a call from yet. Step 2 of
the failover waits for one.

## 7. Resources and the host

- Children are ordinary chats: memory guard, `heavy_gate` (one heavy job at a time, machine-wide), per-chat
  `MemoryMax`, idle CLI release, `memory_wait` all apply as by day.
- `overnight.max_children` = 2 for the whole night; a new child starts only when free commit is above the
  warn threshold (15 GB).
- ppm-rs builds go through `scripts/locked-cargo.sh` (the "12G gate") as today; nesku builds under the
  hard-limit scope rule from memory (`CPUQuota=800%`, `MemoryMax=8G`, no swap).
- **Nightly poweroff (01:25)**: the host watcher (`/usr/local/bin/ppm-idle-poweroff`) powers off after two
  idle checks. A night waiting for a 5-hour reset is idle to it. New `GET /api/overnight/status`
  `{active, until, reason}`; the watcher treats `active` as busy until `until` (one function, root-owned file —
  needs the user's OK, see questions). When a night ends early (everything done, budget gone), `active`
  turns false and the normal poweroff happens.
- **08:05 auto-update reboot**: wake time is capped at 07:30 (setting max 07:45); the report is written by
  07:45. Every overnight child is marked `resume: never` so restart news / the auto-retrigger does not wake it
  after the reboot.
- Respects `"Cho chạy xuyên đêm"` practice (memory m-2358bfdd): Overnight is the formal version — the
  manager no longer has to stop timers and hand out tasks by hand.

### Deploy steps (before the first night)

1. **The 01:25/01:30 poweroff must read `/api/overnight/status`**, or every night dies at 01:30. The watcher
   (`/usr/local/bin/ppm-idle-poweroff`, root-owned, on the host) gets one check: `GET
   http://127.0.0.1:<port>/api/overnight/status`; while it answers `{"active": true, "until": <ms>}` the machine
   is busy until `until`, and a failed or slow request counts as busy (a night must not be cut by a timeout). The
   route is behind PPM's login like every `/api` route, so the watcher sends the instance's token. This branch does
   not change the host script: the user changes it, or allows the change, at deploy.
2. Ship with or after ppm/154 B and C (schema 7 and 8): this branch is schema 9 (§10).
3. Overnight stays off for every project until a person turns it on in Settings (§5.4).

## 8. The manager's part (PPM drives it, does not bypass it)

| Step | Who |
|---|---|
| Candidates, ranking, budget, clock, worktrees, checkpoints, failover, stop, report | **PPM (server)** |
| Choosing the night's items, writing `why`/`brief`, refusing items | **nesku manager** (one turn at 21:30, `overnight_propose` tool) |
| Approving each spec against the ticked brief | **nesku manager** (`manager_spec_review`, existing) |
| Answering a stuck child's question at night | **nesku manager**, through `send_to_session` (children may message it) — it answers from its rules or tells the child to log a guess; it never asks the user at night |
| Morning summary words | **nesku manager** writes 3–5 lines; PPM adds the facts |

The manager's wake budget (6/h, 20/day) gets a separate overnight lane (max 12 messages a night) so the night
cannot starve the day. The manager runs unattended at night too (its cards refused).

## 9. Morning report

Written at the end (and rewritten after every checkpoint, so an early stop still leaves one).

**Card** `overnight_report` (Assistant window, nesku manager chat, Telegram, outside quiet hours at
`digest.time` or 07:45):

```
Overnight on nesku · 23:30–07:21 · 2 done, 1 needs you
Guesses to check (3)  ← first, always
 1. Rounding mode: banker's? Source: guess — ask finance which rule invoices use
✓ Fix invoice rounding   overnight/1215/invoice-rounding · 6 files · tests 14/14 · suite clean
   [Review] [Merge locally] [Continue tonight] [Discard]
✓ Tests for sync retry   … [Review] [Merge locally] [Discard]
! Research: PDF lib      stopped: 4 guesses + 2 unknowns — needs you   [Open notes]
Used: Claude A weekly 41→63% (allow 25) · Codex 30→34% · 0 limits hit · $18 equivalent
```

Buttons:
- **Review** → `open_branch_review(base, branch)` (existing Branch Review tab).
- **Merge locally** → a confirm card naming the target branch (the `base`), then a local merge in the main
  checkout only if it is clean (no uncommitted changes) and fast-forward or conflict-free; otherwise "open a
  chat to merge". Never pushes. A person's press only (never an AI), like Allow & remember.
- **Continue tonight** → tags the item for tomorrow's plan (keeps the worktree).
- **Discard** → confirm, then `git worktree remove` + `branch -D` (refuses if the branch has commits
  reachable from another branch it did not create).

Also: a `## Overnight` section in nesku's Journal page (`journal_write_section`), one line in the morning
digest pointing to the card, and each item's task (if it came from one) gets a note + link to its branch.

**Overnight view** (desktop window `overnight`, phone tab), opened from the card or the rail:

```
Desktop                                            Phone
┌ Overnight · nesku · Dec 15 ───────────────────┐  ┌ Overnight · nesku ─────┐
│ Nights ▸ Dec 15 · Dec 14 · …                   │  │ Dec 15 · 2 done · 1 !  │
│ ┌ Guesses (3) ───────────────────────────────┐ │  │ Guesses (3)        ▸   │
│ │ 1 Rounding mode … Source: guess — ask …    │ │  │ ✓ Invoice rounding ▸   │
│ └────────────────────────────────────────────┘ │  │ ✓ Sync retry tests ▸   │
│ Items              │ Invoice rounding          │  │ ! PDF research     ▸   │
│ ✓ Invoice rounding │ spec · tests 14/14 · diff │  │ Budget used        ▸   │
│ ✓ Sync retry tests │ timeline (runs, hand-offs)│  │ [Review] [Merge] [⋯]   │
│ ! PDF research     │ [Review][Merge][Cont][Del]│  └────────────────────────┘
│ Budget · Timeline  │                           │
└────────────────────────────────────────────────┘
```

## 10. Data and settings

Schema **9** (`SCHEMA_VERSION`, ppm-rs only). 7 is ppm/154 B (`learn_*`) and 8 is ppm/154 C (`learn_effects`,
`run_outcomes.in_force_json`); both ship before this branch, so it skips them. Every table here is
`CREATE TABLE IF NOT EXISTS` and a database below 9 runs the full DDL at its next open, so the tables arrive from 6
(main today), from 7 (after B) and from 8 (after C) alike, and the tables B and C made are left as they are; an older
binary opening a database at 9 takes the fast path and ignores the overnight tables. The test
`overnight_tables_reach_a_database_at_versions_6_7_and_8` in `storage.rs` covers all three.

- `overnight_nights(id, project, date, state planned|armed|running|done|skipped|stopped, starts_at, wake_at,
  plan_hash, approved_by, approved_at, budget_json, report_card_id, created_at)`
- `overnight_items(id, night_id, slug, kind, title, why, brief, source_refs_json, ticked, base_sha, branch,
  worktree, spec_slug, state, guesses, runs, agents_json, result_json)`
- `overnight_events(night_id, at, item_id, kind, account_id, detail)` — the timeline (start, run, limit,
  hand-off, checkpoint, stop); runs also land in ppm/154 `run_outcomes` with origin `overnight`.
- Settings `overnight.*` per project: `enabled` (off), `plan_at` 21:30, `card_at` 22:00, `answer_by` 00:30,
  `start_at` 23:30, `wake_at` 07:30, `max_items` 3, `max_children` 2, `providers` [claude] (Codex and Antigravity once they have a hook, §6),
  `weekly_cap` 25, `morning_reserve` 20, `five_hour_stop` 90, `autonomy` off, `dangerous` (categories on/off + extra commands/paths, §5.4).
- Routes `/api/overnight/{status,nights,nights/:id,plan,plan/decision,items/:id/{merge,discard,continue}}`.
- Tools: `overnight_propose` (manager only), `overnight_status` (manager + Assistant). Both get cards per the
  "Every PPM tool gets a card" rule.
- Feature intro `overnight-2026-12`, recommended **off** (spends the account with nobody watching).

## 11. Phases and estimates (focused days)

| Phase | What | Days |
|---|---|---|
| **1. MVP on nesku** | settings + tables, **autonomy levels (§5.4) with person-only raise, badges, outbound log**; governor (Claude only, existing rotation); worktree-backed `spec_run_sessions` + `create_session { worktree }` for Claude; checkpoint commits; unattended Smart mode + deny list + path guard; evening card from **pinned + open PPM tasks only**, manager proposes; stop at wake; `/api/overnight/status` + watcher hold; simple report card + Journal section | 8–10 |
| **2. Hand-off and report** | Codex + Antigravity worktree children; cross-provider hand-off through NOTES.md; Assumptions section + guess cap; Overnight view (desktop + phone), Review / Merge locally / Continue / Discard; Telegram toggles; digest line; manager overnight wake lane | 6–8 |
| **3. Ideas and learning** | deterministic miner over chats, specs, journal, repo notes; history; ppm/154 scorecard tie-in (`origin=overnight`, rough-rate per night); other projects | 4–6 |
| Pilot | 3 real nights on nesku after Phase 1, fixes from them | 2 |

Total **20–26 days**. Phase 1 alone gives a useful, safe night.

Tests: governor formula table tests (resets, reserve, cap, no history); deny list + path guard corpus
(`git -c`, aliases, `cd ..`); worktree create/discard refusing a foreign branch; a scripted-provider e2e of a
full night with a fake clock (limit → switch account → hand-off to Codex → wake → report), desktop + 390 px
phone; restart in the middle of a night (resume before wake, never after).

## 12. Defaults I would pick

- Off by default; on for nesku only; 3 items, 2 chats at once, 23:30 → 07:30.
- Approval required every night; silence = skip; Start records the list hash.
- Spend only weekly headroom that would expire unused, capped at 25 % of a week, keeping 20 % for the morning;
  5-hour stop at 90 %; $40 equivalent brake; never an API-key account; limit = stop.
- Claude first (all Claude accounts via rotation), then Codex, then Antigravity.
- Thorough TDD for code items; ≤ 5 guesses or the item stops as *needs you*.
- Merge only by the user's press, locally, into the recorded base; never push.

## 13. Questions

Settled 2026-12-15: approval every night at level *Off* (silence = skip); budget defaults as in §12;
autonomy levels per §5.4.

Still open (P1 uses the default in brackets until the user answers):
1. **Poweroff**: may the root-owned watcher `/usr/local/bin/ppm-idle-poweroff` check `/api/overnight/status`?
   [P1 ships the endpoint only; the watcher is not touched.]
2. **Merge button** at *Off*: "Merge locally into base", or only Review + Discard? [P1: Review + Discard only.]
3. **nesku deny list** at *Off*: which paths/commands? [P1: the base list; the manager proposes more on a card.]
