# ppm518 part 1: review fixes (H1-H3, M1-M4)

Base e335a8b83, branch feat/ppm518-ai-shell-token. Nothing built or run on HIEN-PC (no cargo/bun/tsc); every change re-read for type, borrow and visibility errors. Tests to run on the Mac.

## TL;DR
- H1: a shell marked `PPM_AI_CHAT=1` with no chat token now gets no credential at all (never reads `auth`). The guard also catches dropping/overriding `PPM_CHAT_TOKEN`, and `env -i ppm <anything>`.
- H2: Cursor chats and Cursor schedules open a chat token like Claude/Codex/agy. Folder schedules get none and now fail closed (accepted).
- H3: scheduled Codex runs get `ppm-sessions` in the thread config (header token), as interactive Codex and scheduled agy do.
- M1 (reworked): the gate is inside the tools, not in Claude's pre-approval. `git_worktree add` and `design_create` now ask on the tool's own card outside Bypass (refused in an unattended turn), like remove/prune/tag; `list` stays direct. All seven CLI-replacement tools stay pre-approved, so Claude and Codex both show exactly one card.
- M2: the chat-token 403 names the replacement tools; feature hint fixed.
- M3: guard refusal points at Settings → AI Provider → Hold heavy commands under (GB); skill + gotcha text fixed.
- M4: guard-only Bypass schedules accept the user's MCP tool approvals instead of declining.

## Per finding

### H1 — CLI fails closed without the chat token
- `ppm-server/src/cli/ai_chat_shell.rs`: `credential_for(ctx, chat_token, ai_chat)`; with `ai_chat` and no token returns `NO_CHAT_TOKEN_REFUSAL` ("This chat has no PPM chat token, so the `ppm` CLI does not work from it … Use the PPM tools, or ask the user."). New `ai_chat_mark_from_env()` (false in test builds, like `chat_token_from_env`). Comments keep it labelled advisory.
- `cli/client.rs`: `CliClient::with_marks(ctx, chat_token, ai_chat)`; `new` reads both marks; `with_chat_token` now `#[cfg(test)]`.
- `cli/slice_c/project_ctx.rs` (`api_download`): passes the mark.
- `machine_guard/memory_bypass.rs`: every tamper pattern now covers `ppm_(ai_chat|chat_token)` (`env -u`, `--unset=`, `unset [-v]`, `export -n`, `VAR=`, `$env:VAR=`, `set VAR=`, `Remove-Item/del Env:`, `SetEnvironmentVariable`). `cleared_ppm_re`: `env -i` / `env -` / `Start-Process -UseNewEnvironment` + `ppm <any subcommand>`; `sudo/runas/su…` stays limited to `ppm config|ai` (another user's `ppm` reads that user's own PPM, e.g. `sudo -u ppmsvc ppm …` on the Linux test box).
- `machine_guard/mod.rs`: refusal text names `PPM_CHAT_TOKEN` and the cleared environment.
- Tests: `cli::ai_chat_shell::tests::cli_marked_ai_chat_without_token_never_reads_auth`, updated `a_chat_cli_never_opens_the_database`; `machine_guard::memory_bypass::tests::dropping_or_replacing_the_chat_token_is_caught`; `machine_guard::tests::getting_past_the_memory_guard_from_a_chat_shell_is_refused` (two token cases added).
- Side effects (intended): Claude one-shots/MCP probes (`sdk_host.rs:323,410`) and L2's no-project terminal carry the mark without a token, so their `ppm` now refuses instead of using the main token.

### H2 — Cursor gets a chat token
- New `ppm-server/src/cursor_chat_env.rs` (mounted as `cursor::chat_env`): `configure(cmd, env, chat_token)` sets the mark, strips inherited spec/chat tokens, adds the chat token. Used by both spawn sites.
- `chat/socket.rs` `execute_cursor`: opens `chat_cli_tokens.open(id, project)`, held until the function returns (it waits for the child).
- `schedules/providers.rs` `drive_cursor`: opens for `target.project_name`; held for the function.
- Folder-targeted schedules (Codex `run.rs`, agy `providers.rs`, Cursor): no project, no token → fail closed via H1. Stated in comments. Accepted by the coordinator; no placeholder project.
- Tests: `cursor::chat_env::tests::cursor_chat_process_carries_its_chat_token_and_the_mark`, `cursor_chat_process_without_a_project_gets_the_mark_but_no_token`.

### H3 — scheduled Codex gets `ppm-sessions`
- `schedules/run.rs` `drive_codex`: for a project schedule (not minimal mode) `specs::mcp::Access::new_scoped(s, project, session, false, true)`; `params["config"]["mcp_servers.ppm_sessions"] = access.sessions_config()` (token in `http_headers`). Access held until after the app-server is closed, then dropped. A failure logs and runs without tools (as the agy driver does).
- Specs/db/tabs servers not added (not asked; agy attaches them). Say if wanted.
- `specs/mcp.rs`: test-only `Tokens::contains_test`.
- Test: `schedules::run::tests::scheduled_codex_run_gets_session_tools_in_thread_config_and_no_mcp_token_env` (fake Codex logs frames + token env names: sessions server with Bearer header and the CLI-replacement tools; no `*_MCP_TOKEN` in env; `PPM_CHAT_TOKEN` present; both tokens revoked after the run).

### M1 — writes gated inside the tools (reworked)
- First pass (`3e810024e`) took four tools out of Claude's pre-approval. Rejected by the coordinator: two cards for one call, and Codex not covered. Reworked as below.
- `chat/allowed_tools.rs`: back to the original 54 entries. All seven CLI-replacement tools are pre-approved; the comment says why (each gates itself, the same for Claude and Codex, and asking here would add a second card).
- `collab/git_worktree_tools.rs`: `add` now goes through `ask_first`, the same rule as remove/prune/tag. Bypass runs at once; any other mode asks on the tool's own `tool_action` card; an unattended turn outside Bypass is refused. The card reads "Add the worktree …" with worktree, new branch and branch. The Full-mode command line is `ppm git worktree add <path> [-b …] [--branch …] -p <project>`. `list` stays direct in every mode.
- `collab/design_create_tool.rs`: same gate. Card "Create the design "…"" with project, kind and app; command line `ppm design create "<title>" --kind … [--system …] -p <project>`. `cli_tools.rs` passes the caller in; module docs updated.
- `collab/tools.json`: the `git_worktree` and `design_create` descriptions say they ask outside Bypass. The Assistant's `instructions/approval.md` and `ops.md` say the same (its Full mode now judges those command lines).
- Web `collab-approval-card.tsx`: heading "The AI wants to create a design" for a `design_create` card.
- `session_stop` / `session_delete` stay direct: they only reach the caller's own descendants.
- Tests (`collab/cli_tools_tests.rs`):
  - `git_worktree_list_never_asks` (every mode, and an unattended turn)
  - `git_worktree_add_in_default_mode_asks` (deny adds nothing, allow adds, unattended refused)
  - `git_worktree_add_in_bypass_runs_without_a_card` (unattended too)
  - `design_create_in_plan_mode_asks` (deny, allow, unattended)
  - adjusted: `git_worktree_remove_and_tag_…` (allows the add's card), `design_create_makes_a_design_…` (runs in Bypass)
  - `chat/allowed_tools.rs`: every `cli_tools::TOOLS` entry is pre-approved.
- e2e `tests/e2e/ppm-tool-cards-e2e.mjs`: add + design_create moved out of the direct turn into a new step 1b, which allows one card each and checks only one card waits at a time. `node --check` passes; not run (needs the Mac).

### M2 — 403 names the replacements
- `chat_cli_token_routes.rs`: `ROUTE_REFUSAL` = "This needs the user, or a PPM tool: send_to_session / create_session for chats, ext_list / ext_run / ext_install, git_worktree, design_create, session_stop / session_delete. A chat's PPM token cannot do it from the shell."
- `collab/feature-hints.json` `ext_list`: says the refusal names it and the other replacement tools.
- Tests: `chat_token_allowlist_shrank_to_what_tools_do_not_cover` (exact text + every `cli_tools::TOOLS` name present); `cli/ai_chat_shell_tests.rs` uses the const.

### M3 — stale instructions
- `machine_guard/mod.rs` refusal: "Only the user changes the memory floor, in Settings → AI Provider → Hold heavy commands under (GB): ask them to lower it there, or wait for memory (call memory_wait …)". Test asserts that wording and no `ppm config set`.
- `docs/known-gotchas.md` (~56): a chat cannot change the floor or the heavy limit at all; Settings path; both marks guarded.
- `ppm-server/assets/skills/ppm/SKILL.md`: *(terminal)* marker + intro line; in-chat alternatives for chat create/send, git status, config set, port conflict, `ppm init`, `ext list`.
- `assets/skills/ppm/references/common-tasks.md` Task 11: in-chat note (create_session / send_to_session).
- Skill assets are hand-maintained and embedded with `include_str!` (`cli/export.rs`); no generator or golden found in this tree. The release step "regenerate skill assets" only restamps the version footer, as far as I can see.

### M4 — guard-only Bypass schedules accept the user's MCP approvals
- `schedules/codex_guard.rs`: `accepts_mcp_calls(policy) = policy.guard_only`.
- `schedules/run.rs`: elicitation / requestUserInput approvals answered `approval.response(accepts_mcp_calls(guard), false)`. Other modes still decline.
- Tests: `codex_guard::tests::bypass_schedule_accepts_user_mcp_calls_only_when_the_guard_alone_made_it_ask`; `run::tests::codex_prompt_schedule_sets_user_mcp_servers_to_ask_and_declines_their_calls` step 3 (Bypass) now asserts accept / "Allow" / form still -32601.

## Decisions for the coordinator
1. **M1**: settled by the rework (one card per call, Claude and Codex alike).
2. **Folder schedules fail closed** (accepted).
3. **`PPM_AI_CHAT=1 ppm db list`** (SKILL.md top task 7, meant for outside PPM) is caught by the guard's `ppm_ai_chat=` pattern if a chat runs it. Already true before this change. The regex crate has no lookahead, so "=1 allowed" needs a separate check; left as is.

## Low findings left as is
- L1 (any chat token reads file-changes of every chat in the project): read-only, and the shell can mostly read the same files.
- L2 (no-project terminal): now fails closed via H1.
- L3 (Cursor `PPM_SPEC_TOKEN` in env): by design; Cursor has no header channel.
- L4 (MCP config file on disk while a Claude CLI starts): needs `--mcp-config -` support to close; out of scope.
- L5 (auth disabled + no header passes `protect`): existing behaviour; only the module doc wording.
- L6 (`ext_run` Full-mode text without args): Assistant-only rule nuance; out of scope.

## Unresolved questions
- Decision 3 above.
- S1 (agy/Codex schedule `ask_first` falling back to a non-Bypass stored mode) now also applies to scheduled Codex calling `ext_run`, `design_create` or `git_worktree add|remove`: worth a check on the Mac.

**Status:** DONE
**Summary:** All seven findings fixed with scenario tests; M1 reworked so writes are gated inside the tools (one card, Claude and Codex alike). Nothing compiled or run here: cargo tests and the tool-cards e2e run on the Mac.
