# SDK host: before step 9 (the checklist from the step 8 review)

Branch `sdk-host-step9-prep` from main `ed3224a3`. Plan: `sdk-host.md` §6. The switch `ai.claude_sdk_host` stays off and
no old path is removed: both are step 9.

## 1. The SDK beside `app/` in a release folder

A release folder (`~/.local/share/ppm-rs-release/<sha>`) is laid out by `scripts/npm-packages.ts` but never installed
by npm, so nothing put the SDK the host imports beside it.

- `npm-packages.ts --stage --out DIR` makes each platform folder a release folder: it copies the checkout's
  `node_modules/@anthropic-ai/claude-agent-sdk` (which must be the pin) to `<folder>/node_modules/` and starts the staged
  host once, as the server does (an empty bunfig, no env file, no auto-install, a cleared env); its `hello` must name
  the pin or staging fails with `the staged SDK host in DIR could not load @anthropic-ai/claude-agent-sdk 0.3.322`.
  `--stage` with `--dry-run` is refused: packages never carry the SDK (npm installs it as the main package's
  dependency).
- `npm-packages.ts --check-staged DIR` runs the same check on a folder staged earlier.
- `cutover.sh precheck` refuses a release folder without `app/scripts/sdk-host/main.js` or without the SDK beside it,
  naming the staging command.
- Only the SDK package is copied (5.2 MB): the host loads `sdk.mjs`, which imports Node built-ins only, and the CLI it
  runs is the one Rust resolves, never the SDK's native platform package.

Test: `tests/packaging/npm-packages-stage.sh` (red before: `unknown argument --stage`). A staged folder moved out of
the checkout still passes the check; with its `node_modules` removed the check fails, naming what is missing.

## 2. Windows: MCP servers left when the server stops within the 3 s grace

The Rust supervisor already kills by lineage as TS's `killTreeByLineage` does: `kill_windows_tree_lineage_safe` and
`reap_tracked_descendants` on stop, upgrade and the health kill, `ppm stop` and every server start reap
`tracked-descendants.json`, which the server snapshots every 30 s and the supervisor every tick. What it could not see
were a CLI's leftovers once that CLI had ended: `query.close` (or the host's death) leaves them for `reap_later`'s 3 s
grace, and a CLI ended is no longer the ancestor any lineage walk goes through.

- `ppm_sdk_host::Config::track_leftovers`: `clis::reap_later` hands each list to it before the grace starts.
- The server's host (`chat::sdk_host::start`, Windows, not a CLI command's host, which runs no queries) records them
  with `win_proc_tree::lineage::track_sdk_host_leftovers` in `<PPM dir>/sdk-host-leftovers.json`: prior entries still the
  same process (pid and creation time) kept, the new ones added; when the process list cannot be read, every prior
  entry is kept as it was, since the reap verifies each one again. A file of its own, written by the server alone, so the
  supervisor's snapshot of `tracked-descendants.json` cannot overwrite an entry between its read and its write; one
  in-process lock covers every read-modify-write of both files.
- `reap_tracked_descendants` reads both files and removes both, so every door that reaps tracked descendants now ends
  these too, each verified by its creation time first.

Tests: `clis::reap_later_tests` (the hook is called before the grace, not for an empty list; red while the hook was
ignored), `lineage::tests::sdk_host_leftovers_are_added_to_what_is_still_running` (with no process list every prior
entry is kept; red while a failed list dropped them), and on the Windows VM
`lineage::windows_tests::a_recorded_sdk_host_leftover_is_reaped_with_its_children` (a real `cmd → cmd → ping` whose
outer `cmd` stands for the CLI; the leftovers taken from `proc::leftovers`, as `reap_later` gets them, each creation time
checked equal to `list_processes_win`'s and to `proc::start_time`; recorded, still running after the CLI ends, reaped,
the file gone) and both end-to-end tests of `tests/win_leftovers.rs`, which now also check the
stub MCP server reached the hook.

## 3. The 10 s snapshot gap

Written in `sdk-host-step8.md` → Windows: an MCP server started less than one ping (10 s) before the host dies is not in
the last snapshot and runs on. Accepted.

## 4. Bun canaries

`bun_too_old` ordered `1.4.4-canary.3` as 1.4.4. It now orders as TS's `Bun.semver.order`: a prerelease of the floor is
older than the floor (`1.4.4-canary.3+…` and `1.3.11-canary.1` refused), build metadata is ignored (`1.4.4+abc`, `1.3.11+abc`
accepted), a prerelease of a later version is newer (`1.4.5-canary.1` accepted). Test
`host::bun_floor_tests::a_prerelease_of_the_floor_is_older_than_the_floor`.

## 5. Sizes and the Windows VM run

Sizes, from `npm-packages.ts --dry-run` (the release step; nothing published) and, for the SDK, the npm registry:

| | linux-x64 | linux-arm64 | darwin-arm64 | darwin-x64 | win32-x64 |
|---|---|---|---|---|---|
| ppm platform package, packed | 86.1 MiB | not built | not built | not built | 63.6 MiB |
| the same, unpacked | 249.1 MB | | | | 159.2 MB |
| of which `ppm` + `ppm-walk` | 189.2 MB + 2.7 MB | | | | 99.8 MB + 2.2 MB |
| of which `app/` (the SDK host bundle: 40 KB) + `web/` | 1.7 MB + 55.4 MB | same | same | same | same |
| SDK `@anthropic-ai/claude-agent-sdk` 0.3.322 (every platform) | 5.2 MB unpacked, 1.5 MB packed | | | | |
| SDK native package `-<platform>` 0.3.322, unpacked | 341.9 MB | 341.5 MB | 323.7 MB | 338.4 MB | 346.5 MB |
| the same, packed | 159.3 MB | 160.3 MB | 147.7 MB | 154.1 MB | 161.3 MB |

- linux-x64 used the live release binaries (50eac1a8, the release profile, not stripped), win32-x64 a release build of
  this branch (`x86_64-pc-windows-gnu`, 13 min at 12G). linux-arm64 and the two darwin binaries cannot be built on this machine (no aarch64 or
  Apple linker); everything in a platform package but its two binaries is the same files on every platform.
- An npm install brings the SDK and one native package with it, as TS's npm package does: about 350 MB on disk on any
  platform, beside the ppm package. A staged release folder carries the SDK package only (5.2 MB).

The Windows VM (Windows 11, Bun 1.4.4, SDK 0.3.322; `x86_64-pc-windows-gnu` test binaries):

| What | Result |
|---|---|
| `ppm-sdk-host` unit tests | 15/15 |
| `tests/win_steps.rs` step 1: hello (SDK pin, Bun over the floor), ping, empty bunfig; a host that exits, one that hangs (three missed pings) and one killed from outside each restarted at the next generation; shutdown | pass |
| `tests/win_steps.rs` step 4: a turn whose fake CLI asks `canUseTool` and a PreToolUse hook through the host's calls; MCP servers handed over in a file under `claude-mcp-config/`, deleted after initialize, no token on argv; the close answered once the CLI has exited | pass |
| `tests/win_steps.rs` step 6: `mcpServerStatus`, `supportedCommands`, `mcpAuthenticate`, `reconnectMcpServer` through `query.control` | pass |
| `tests/win_leftovers.rs` (real claude.exe; close and host death; the hook sees the MCP server) | 3/3 |
| `ppm-server` `win_proc_tree` tests | 17/17 |

The fake CLI (`fake-claude-cli.ts`) is run by the SDK with Bun (`executable: "bun"`), as the Unix tests run it through a
shell launcher.

## 6. Step 7 doc nits

`proxy/agent.rs` (`sdk_bridge_options`) and `sdk-host-step7.md` (D-c) still said the bridge env carries "the account's
OAuth token, no API key", which the step 7 review fix made untrue: the credential goes in by its kind.

## Also fixed: the Windows build

`ppm-server` did not compile for Windows since step 4 (b4fee570: `HashMap` imported for Linux only in
`chat_session_processes.rs`, `tree` not `mut` in `claude.rs`), nor its tests since ppm/25 (`chat/internal.rs`, a Unix
symlink) and f33dfdb6 (`claude.rs` `one_shot_fake`, Unix permission bits). Windows clippy (`--all-targets`) now has no
lint on a line this branch changed; the three deny-level lints it reports are older (`chat/socket.rs:2451`,
`cli/lifecycle.rs:1995`, `:2174`).

## Gate

Linux, `cargo test` at 12G: `ppm-sdk-host` all pass; `ppm-server` 2341 + 2 pass, 0 fail, 1 ignored.
`tests/packaging/npm-packages-stage.sh` and `npm-packages-dry-run.sh` pass. The `locked-cargo.sh build` suite binary
(debug, `contract-tests`) builds at 8G with the standard flags (`LOCKED_CARGO_JOBS=1`, `CARGO_INCREMENTAL=0`,
`RUST_MIN_STACK=16777216`, the local `codegen-units = 256`, `debug = 1` profile for `ppm-server`): `ppm-server` rebuilt
in 1m48s on 8cc61999 and 1m45s on main `ed3224a3`, each scope reaching the 8G cap (`memory.peak` counts page cache,
reclaimed at the cap) with no OOM kill. With `-j 8` or `-j 2` it is OOM-killed at 8G (12G: 11.6 GB peak).
Paired suites on that 8cc61999 binary, off / on: p5-chat 19/19 both, p8-schedules pass both, p10-proxy 79/79 both;
p15-cli-lifecycle 80/80 and p15-supervisor-core 20/20 (no switch).
