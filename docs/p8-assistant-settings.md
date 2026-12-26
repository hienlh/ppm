# P8 Assistant settings

The Assistant settings group: `PUT /api/assistant/settings`, `GET /api/assistant/settings-changes`, `POST /api/assistant/settings-changes/:id/undo`, and the settings tools' catalog and apply core that the Assistant's MCP endpoint will call. Reference: TypeScript pin `b22b8718` (`assistant-settings.service.ts`, `shared/assistant-settings.ts`, `routes/assistant-settings*.ts`, `assistant-settings-tools/`).

## Routes

### Assistant manager-rule proposals (Rust, ppm/318)

`manager_rules_propose` accepts `scope: global | project`, `project` (registered name for project
scope), `mode: append | replace`, `text`, and `reason`. It uses the existing org rules proposal,
hash, diff, card and Telegram decision flow. The global layer is `global/*`, inherited across
projects; this is distinct from the manager template used for new manager chats.

| Entry point | Protection |
|---|---|
| Assistant `manager_rules_propose` | Approvals/permissions: entire change held, even in Full mode and with automatic AI rule changes enabled. |
| `settings_get`, key `manager_rules.global` or area `manager-rules` | Read-only accepted text and pending proposal; no writable catalog entry. |
| Assistant `rules_change_decide` | Approvals/permissions: always asks on a card, then rechecks the hash and baseline. |
| Assistant `settings_undo` for a rules change | Approvals/permissions: mandatory card; refuses changed text or another pending proposal. |
| Web / paired Telegram Approve, Revert or Undo | User press; shared decision core and history. Revert discards a pending proposal; Undo restores an approved change. |
| User's direct Rules editor | Existing user-edit behavior, unchanged. |

Approved Assistant proposals are recorded in `assistant_setting_changes` under `manager_rules.*` keys, plus
the existing org rule history. Undo is transactional and records a linked undo entry. Ordinary
project/agent `org_rules_propose` still cannot propose global changes. No provider-specific branch
grants access: the new tool is on the authenticated Assistant MCP endpoint.

| Route | Behaviour |
|---|---|
| `PUT /api/assistant/settings` | Body must be JSON (400 `Body must be JSON`). Every validation problem is listed in the reference's order and joined with `; ` into one 400. Answers the same payload as GET. |
| `GET /api/assistant/settings` | Now reads the stored row through the same validator as PUT, so a stored row is normalised exactly as the reference does (persona, quiet hours, digest, time zone, report folders, connection ids). |
| `GET /api/assistant/settings-changes?limit=` | `{enabled, changes[]}`, newest first. `enabled` is `settings_tools === true`. Each row carries `undo`: `null`, `{reason:"undone"}`, `{reason:"moved",current}` or `{reason:"not_undoable",detail}`. Limit is `Number(limit)` when a whole number, else 200, held to 1..500. |
| `POST /api/assistant/settings-changes/:id/undo` | The user's own press (approval `user`, no card). 404 `Unknown change` for an id that is not a whole number from 1; 409 when the change cannot be undone as things stand; 404 when there is no such change; 200 `{change, undone}`. |

### Secrets and origin binding

- GET and PUT answer every MCP server's `env` and `headers` values blank. The keys stay.
- A blank value on PUT means "keep the saved value", found by the server's `id`, so a rename keeps its secrets. A blank for a key with nothing saved is an error, never an empty secret.
- A server whose transport changed takes nothing saved. An http server whose URL changed **origin** (scheme, host or port) does not reuse saved headers: the error says the URL now points at a different server. Typing the value again is the only way.
- A save that names no `main_session`, `timezone`, `permission_mode`, `settings_tools`, digest, quiet hours, persona or the other switches keeps the saved value. Naming `null` un-chooses `permission_mode`, `settings_tools` and `timezone`.
- Naming `permission_mode` broadcasts `assistant:permission-mode` on `/ws/global`; naming it or `settings_tools` settles the "PPM has new features" questions the switch already answers (`feature-intros:changed`, `change:"settings"`).

## Change log

Table `assistant_setting_changes` (migration 79 in the reference) is in `assistant/schema.sql`, created with the rest. 90-day retention, pruned on each write. `settings_log.rs` holds record, list, and the compare-and-set claim, release and mark that make a second Undo press do nothing; `on_change` is the listener bus Telegram posts its card from; `announce` sends `assistant:settings_changes_changed`.

## Catalog and apply: interface for the Assistant MCP

The MCP endpoint owns the card. It calls the `plan_*` functions, asks with the plan's `summary` and `always_ask`, and only after an Allow calls the `apply_*` functions. Nothing in `settings_tools.rs` asks and nothing writes before `apply_*`.

```rust
use crate::assistant::{settings_tools as tools, settings_route::in_process};

tools::tools_on(&db) -> bool                       // settings_tools switch; OFF text when false
tools::get(&db, &args)     -> Result<Value, String>   // settings_get   (Err = the tool's error text)
tools::history(&db, &args) -> Result<Value, String>   // settings_history
tools::plan_set(&db, &args) -> Result<SetPlan, String> // SetPlan::{Unchanged, Ready(Plan{planned, summary, always_ask})}
tools::apply_set(&server, &in_process(server.clone()), &ctx, &plan, auto).await -> Result<Value, String>
tools::plan_undo(&db, &args) -> Result<UndoPlan, String>
tools::apply_undo(&server, &route, &ctx, &undo_plan, auto).await -> Result<Value, String>
tools::unchanged_answer() -> Value
```

- `ToolContext { session_id, origin }`, origin `ppm` or `telegram`. `auto` is true when Full mode allowed it with no card (approval `full`), false after a card (`card`).
- `summary` is the card: `{headline, facts[{label,value,tone?}], body?, warning?}`, built from the catalog and the values read, never from the agent's words. `always_ask` is the reason a card is shown even in Full mode, or `None` when every change is `direct`.
- `apply_set` reads every value again after the card; one that moved answers `{outcome:"stale"}` and nothing is written. A write that fails returns `Err` naming what was already changed.
- Answers use the reference's `SettingsToolResult` shape (`outcome`, `approval`, `changes[{changeId,key,label,before,after}]`, `note`); fields are only ever added.
- `settings_apply::undo_setting_change(&server, &route, id, UndoOpts)` is the one undo, shared by the route, the tool and Telegram.
- Writes go through `settings_route::in_process`, which calls the real pane routers in-process with no auth layer. **The allowlist (`SETTINGS_ROUTES`) is the boundary**: exact method and path, a body that is a JSON object of at most 1 MiB, and `config-key` limited to `log_level` and `auth.enabled`. Anything else, the password, access token, vault, MCP servers, keybindings, UI preferences included, is a 403 `route_not_allowed`. A listed route this build does not serve answers 501.
- Tool names, definitions and the card readers belong to the MCP endpoint's owner (`settings_get`, `settings_set`, `settings_history`, `settings_undo`).

### Rule: every new setting gets a catalog row

A setting added to PPM gets `settings_get`/`settings_set` rows here in the same change, each with its protection level: a change that loosens a limit (raising a number, shortening a window, switching a check off) asks with a card even in Full mode; one that tightens it is direct in Full mode; every change is in the change log and can be undone. Only what `settings_refused.rs` lists is left out. `every_session_collab_setting_has_a_catalog_row` (`settings_collab.rs`) enforces it for `ai.session_collab`.

### What a tool may not touch

`settings_refused.rs` is the reference's refused list: the password, tokens, ports, hosts, bot tokens, ntfy server, Firebase, provider API keys and commands, MCP servers, the settings switch itself, tunnels, the vault, remembered approvals, account sign-ins. A refused key wins over any entry. A secret is answered as `{secret:true,set:bool}` plus a link to its pane, never its value.

### Automatic messages between chats, and remembered approvals (Rust only)

The TypeScript catalog has neither; they were added on Rust for the Assistant (ppm/261 T1).

| Key | Value | Writes | Card |
|---|---|---|---|
| `collab.pair_limit_on` | on/off | `PUT /api/settings/ai` `session_collab.pairLimitOn` | Off always asks; on needs no card in Full mode. |
| `collab.max_auto_messages_per_pair` | 1..200 | `session_collab.maxAutoMessagesPerPair` | Raising always asks; lowering needs no card in Full mode. |
| `collab.pair_limit_window_minutes` | 5..1440 | `session_collab.pairLimitWindowMinutes` | Shortening always asks (more messages get through); lengthening needs no card in Full mode. |
| `collab.ask_before_manager_create` | on/off | `session_collab.askBeforeManagerCreate` | Off always asks; on needs no card in Full mode. Off: a project's manager chat creates chats without asking, unless the new chat would get more rights than the manager. |
| `collab.projects.<project>.max_auto_messages_per_pair` | 0..200 or `null` | `session_collab.projectPairLimits` | Asks whenever what applies afterwards is looser. |
| `collab.pairs.<id>\|<id>.max_auto_messages_per_pair` | 0..200 or `null` | `session_collab.pairLimits` | As above, measured against the pair's project. |
| `approvals.rules.<rule id>` | on while the rule exists | `DELETE /api/approval-rules/:id`, `POST /api/approval-rules/:id/restore` | Removing needs no card in Full mode; putting one back always asks. |

- A pair's limit is its own number, else its project's, else the global one; 0 means no limit, and with the switch off nothing is limited (`collab::pair_limit::resolve`). Messages are still counted while unlimited.
- The count runs per window (`pairLimitWindowMinutes`, default 60): it starts with a pair's first message and starts again once the window has passed (`roll_window`). Until ppm/270 it counted over the pair's whole life. Two kinds of message never wait on it: one message a chat sends after the user's OK or option on a decision card reached it, when the limit would otherwise hold it (within 30 minutes, `note_card_answer`), and every message of a pair the user allowed "until the task closes" on the limit card (`collab_pair_task_grants`, offered when an open task worked by the non-manager chat of the two links them).
- The same numbers are set by hand in Settings → Tools → Session collaboration (`GET /api/sessions-collab/pair-limits` lists them) and by `ppm ai set session_collab.pairLimits.<id>|<id> <n|null>`, `…projectPairLimits.<project> <n|null>` and `…pairLimitWindowMinutes <n>`. The PPM Assistant's own messages to managers keep their separate budget, and the Tasks wake budget still reads the global number only.
- Pair rows list every pair with a number set plus the 100 pairs that talked most recently. `null` ("Same as …") drops a project's or pair's number; an undo back to `null` is allowed (`Spec::OptionalInt`).
- A removed rule is copied to `approval_rules_removed` for 90 days, whoever removed it, so an undo can put it back with its use count. Restoring never overwrites a rule made since for the same request (409). No tool makes a rule: `remembered_approvals` (the switch, new rules) and `hard_limits_in_bypass` stay refused.
- The route allowlist takes exactly those two rule routes, with a rule id of 36 hex digits and dashes.

### The rest of Settings (Rust only, ppm/261 T2)

A full audit of the Settings window is in `plans/reports/explore-261212-1615-rust-settings-assistant-control-audit.md`. Each area's rows live in their own file. The rule everywhere: a change that loosens (lets chats run, spend, reach or send more unasked) asks with a card even in Full mode; a change that tightens is direct. A value only the user may set is refused by `Entry::never` in `settings_set` and in `settings_undo`.

| File | Covers |
|---|---|
| `settings_collab.rs` | The whole Session collaboration block, the automatic-message limits included. |
| `settings_ai_more.rs` | New chat provider, resume recovery, Claude's built-in cron, the memory guard, next-message suggestions, and per provider the turn limit, budget, thinking budget, agent teams, 1M context, inherited MCP servers, additional instructions (always a card), Codex's context window settings. |
| `settings_voice.rs` | The read-only `whisper` block of `settings_get area=voice`, the self-learning switches, Vietnamese fixes, project words, and reading answers aloud. |
| `settings_accounts.rs` | Retries and cooldown parking, each account's name, its on/off switch and its `priority` (which Claude account is tried first; both a card), Codex's and Antigravity's rotation (a card), Codex's daily guard (a card when switched off), each account's usage caps (`cap_session`, `cap_weekly`, Claude's `cap_fable` once the account reports Fable; lowering is direct, raising is a card), and each account's read-only `usage_status` (when usage was last read and from where — a 1-year token's comes from a message's rate-limit headers — why the last read failed, and any cap the last reading has no figure for), and each account's read-only `running_chats` (the chats running on it now, as the chip in Settings → Accounts counts them; writes refused). Every field an account's PATCH route reads (`PATCH_FIELDS` beside each handler) must have a row: `every_accounts_patch_field_has_a_catalog_row` fails otherwise. |
| `settings_assistant_more.rs` | The provider new Assistant sessions start on, the main session, the folders managers may attach files from (a card when one is added), and per manager chat its Telegram detail (a card toward whole messages), its digest, and revoking its spec approvals (granting is `never`). |
| `settings_misc.rs` | The PPM memory switch and where its search by meaning runs (a card toward an API), and the interface preferences kept on the server, sent through `PUT /api/settings/ui-prefs` with only `UI_PREF_WRITES`. |

The user's decisions of 12/12/2026 (card 31960288):
- Tool switches and execution modes ask only when they loosen.
- Switching notifications to Telegram or ntfy off asks.
- `auth.enabled` is never switched off by the Assistant.
- `public_link_set` never switches the public link on.

Refused besides the earlier list: `ai.providers.*.base_url`, `memory.embedding.url`, `memory.embedding.model`.

#### When the Assistant is refused: hand the user the exact field

The user decided on 12/12/2026 (card e4233e96) that the refused groups stay refused, and that every refusal must give the user a one-tap way to do it themselves.
- Every refusal names the field: a refused key in `settings_set`, a `never` value in `settings_set` or `settings_undo`, a refused key in `settings_get`, and `public_link_set` switching the link on. `offer_user` writes the text. It tells the agent not to try another way, and gives it two things to offer:
  - `openInPpm`: the link `/?openSettings=<pane>&settingsField=<key>`.
  - `openOnScreen`: `ui_open_tab` with `target {section, field}`.
- The MCP endpoint puts PPM's public address in front of the link (`absolute_settings_links`): the tunnel, else the Tailscale Service, else localhost, never the LAN address. This is the same choice notifications make, so the link also opens from Telegram.
- In the browser, `settings-deep-link.ts` reads `settingsField`, and `settings-field-focus.ts` scrolls to the element whose `data-settings-field` lists that key and rings it. The key is the catalog key with `*` segments dropped, lower-cased.
- `tests/web/settings-field-link.test.ts` fails when a refused key has no field to land on and is not on its short pane-only list. `tests/e2e/settings-field-link-e2e.mjs` checks the landing in a browser, on desktop and at 390px.

Still out of reach, by kind:
- **One-off actions, not values:** sync memory now, send a test notification, clear the query log, check the GPU, spend a Claude limit reset or a Codex reset credit.
- **Records rather than settings:** design apps, persona forms of address, manager rules (they have their own approval flow), Telegram pairing.

## Deviations and gaps

- **Entries exist only while their pane's route is part of this build.** Not in the Rust catalog yet, each a data entry plus its route: `voice.*` (no `/api/speech/voice-settings`), `voice.learned.*` and `voice.learning.*`, `query_audit.*` (no `/api/settings/query-audit`), `accounts.strategy` (no `/api/accounts/settings`), `ai.ppm_tools.*` (the per-tool switches and the feature-intro semantics of `ppmToolOn` are not ported). `SETTINGS_ROUTES` already lists those routes, so adding the pane makes the entry reachable.
- **Installers are out of scope** (`settings_install`, `settings_install_status`, install and uninstall rows): speech, language servers, database drivers and the relay are other groups' routes. The change log keeps `install` and `uninstall` kinds so those rows are accepted and shown.
- `design.instructions` is limited to the route's 8 KB here, not the reference's 16,000 characters.
- `serde_json` now has `preserve_order` (one added line in `ppm-server/Cargo.toml`, `indexmap` in `Cargo.lock`), so object keys keep insertion order like the reference; the validation errors for `providers` and `env`/`headers` list in the order the body names them, which the contract's "many errors" step checks. `Map::remove` is a swap-remove under that feature, so do not rely on order after a remove.
- `tower` (feature `util`) is a new dependency, for the in-process `oneshot` route calls.
- A save that fails in the database answers 400 with the error text, not 500.
- Saving does not notify listeners (the digest timer and the open-chat restart in the reference's `onAssistantSettingsSaved`): the Rust digest, restart news and wake code read the row afresh each time.
- `?limit=0x10` and similar JavaScript number spellings answer the default (200) rather than being parsed.

## Verifying

`scripts/locked-cargo.sh test assistant::` for the unit tests. The paired contract compares Rust (8343) with the pinned TypeScript server (8345) in a network namespace, from a private binary whose sha256 and source tree are checked against its build record:

```
scripts/locked-cargo.sh build <dir>
PPM_RS_BINARY=<dir>/ppm-server tests/contracts/run-h2-assistant-settings.sh
```

The change-log rows are seeded straight into each database (the tools that write them are reached through the MCP endpoint, not HTTP); an undo then writes through the real pane routes on both sides.
