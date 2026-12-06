# SDK host: step 8 (packaging, the host found from the binary, Windows leftovers)

Branch `sdk-host-step8` from main `074824d3` (796628c2 plus the p2-chat-mode suite fix). Plan row: `sdk-host.md` §6,
step 8. The switch `ai.claude_sdk_host` stays off by default; step 9 turns it on.

## Where the host script is found

`app_files::sdk_host_script()`, from the binary's own location only (review of step 3: Bun would run whatever
`scripts/sdk-host/main.ts` the working directory holds, a foreign repository's included). In order:

1. `<exe dir>/app/scripts/sdk-host/main.js`: an npm install, or a release folder laid out by `npm-packages.ts`.
2. `<exe dir>/scripts/sdk-host/main.ts`: a binary placed in a checkout-shaped folder. The paired suites bind the host
   there (`/tools/scripts/sdk-host` beside `/tools/ppm-server`, the pinned SDK at `/tools/node_modules`), and no longer
   in their working directory.
3. Debug builds only: the checkout the binary was built from (`env!("CARGO_MANIFEST_DIR")`), for `cargo run`.

Nothing found: every Claude read or turn answers `Claude is unavailable: the SDK host is not installed beside this ppm
(no app/scripts/sdk-host/main.js next to <dir>); reinstall ppm`, logged as `[sdk-host] …` at server start. From the
CLI, `ppm chat list` prints `[WARN] listSessions failed dir=(all): Claude is unavailable: …` and lists no Claude chat,
as TS's `log.warn` and empty fallback do.

The CLI now gets the switch in p15-cli-chat (`baseEnv`), so every Rust CLI command there runs through the host when
it is on (memory m-508d9c4f's blocker, removed).

## Bun floor

`hello` carries the host's `Bun.version`; Rust refuses a Bun older than 1.3.11 (1.4.4 on Windows), the floor of
`sdk-host.md` §4: `Claude is unavailable: Bun X is older than 1.3.11, which the SDK host needs; upgrade Bun (`bun
upgrade`)`. A missing `bun` already said to install it; it now names the same floor. Unit test in `host.rs`, end to
end in `host_life.rs` (a floor of 99.0.0 against the real host).

## Packaging

- `scripts/npm-packages.ts` bundles `scripts/sdk-host/main.ts` and its Worker `session-worker.ts` into each platform
  package's `app/scripts/sdk-host/` (`--external @anthropic-ai/claude-agent-sdk`; the host already resolves it at run
  time from `node_modules` up its own folder).
- The main package depends on the SDK at the exact pin. The pin is read from the checkout's `package.json` and must
  equal `SDK_VERSION` in `ppm-sdk-host/src/host.rs`, or packaging stops: an install can never carry an SDK the
  server refuses in `hello`.
- npm nests the platform package and the SDK under the main package (a global install) or hoists both (a project
  install); either way the host's walk up the tree finds the SDK. The SDK's own optional platform package (the
  native `claude`, ~320 MB) comes with it, as for TS's npm package; the CLI that runs is still the one Rust resolves.
- README: Bun 1.3.11+ (1.4.4+ on Windows) is needed for Claude chats too.
- `scripts/locked-cargo.sh`: `LOCKED_CARGO_ORDINARY=1` builds without `contract-tests` (recorded `features=none`), the
  binary the packaging script accepts.

Tests:
- `tests/packaging/npm-packages-dry-run.sh`: the host's two files in both platform packages, nothing of the SDK packed,
  the bundle names the SDK it resolves, the main package's `dependencies` is exactly the pin.
- `tests/packaging/npm-install-runtime.sh`: now one `npm install -g ppm-rs`, as a user types it, against a loopback
  registry (`fake-npm-registry.mjs`) holding the packed packages and the SDK packed from the checkout. The installed
  server, started with the switch on from an unrelated folder, runs its host from the installed `app/` (and that host
  passed `hello`, so it loaded the npm-installed SDK), and `ppm chat list` from that folder lists a transcript through
  a host of its own. The SDK's peer packages are not in the fake registry (`--legacy-peer-deps`); the host loads none
  of them (`sdk.mjs` imports only Node built-ins).

Release folders: a folder laid out by `npm-packages.ts` (as the live one is) now has the host in `app/`, but it has no
`node_modules`, so with the switch on its host would answer "could not load @anthropic-ai/claude-agent-sdk". The
staging that makes it must add `node_modules/@anthropic-ai/claude-agent-sdk` (the pin) beside `app/`: since
step9-prep, `bun scripts/npm-packages.ts --stage --out DIR` copies it there and starts the staged host once, failing
unless its `hello` names the pin, and `cutover.sh precheck` refuses a release folder without it
(`sdk-host-step9-prep.md`).

## Windows: what a CLI started

Measured on the Windows VM (Bun 1.4.4, claude.exe of SDK 0.3.280, SDK 0.3.322, the real host), a stdio MCP server
configured as `cmd /c <bun> <stub>` that does not exit when its stdin closes; descendants of the CLI still running
5 s later:

| How the CLI ended | Left running |
|---|---|
| `query.close` of an idle CLI (it exits on its own in ~0.6 s) | 0 of 4 |
| TerminateProcess of the CLI (what the SDK's SIGTERM and the host's grace kill are on Windows) | 2 of 4: the MCP server and its conhost |
| TerminateProcess of the host (Bun ends the CLI with it) | 2 of 4: the same |

Bun ends a process's direct children with it, not their children, so `cmd` died and what `cmd` started did not.

The fix is TS's `cli-leftover-reaper.ts`, in the supervisor crate (`ppm-sdk-host`, no chat-turn code touched):

- `proc::leftovers(pid, start)`: TS `cliDescendants`, every subtree under a direct child of the CLI that is not a shell
  (`bash`, `sh`, `zsh`, `powershell`, `pwsh`, `conhost`, `git`), a child counted only when it started no earlier than
  its parent. `proc::reap`: ends those still the same process, checked and ended through one handle.
- `SdkHost::request("query.close")` reads the CLI's leftovers before sending the close, and 3 s after the answer
  (TS's grace) ends what still runs. TS does this only when it releases a subprocess (`abortAndReap`); here it is every
  close, which covers a Stop and the grace kill too.
- Host death: the CLIs die with the host before anything can be read, and their MCP servers no longer name a live
  parent, so the supervisor records the live CLIs' leftovers at every ping (10 s) and ends those 3 s after the death.
  TS has no counterpart (its server's death leaves them); `sdk-host.md` §3 asked for the dead host's CLI trees to be
  ended.
- Off Windows both are no-ops: the CLI's process group is signalled, as before.
- A server stopped or upgraded within that 3 s grace (the supervisor always hard-kills on Windows) used to leave them
  for good. Since step9-prep the server's host hands each list to `track_leftovers` before the grace, the server
  writes it to `sdk-host-leftovers.json`, and the reap of tracked descendants (supervisor stop, upgrade, health kill,
  `ppm stop`, next server start) ends them (`sdk-host-step9-prep.md`).
- Gap: the death path knows only what the last ping snapshot saw, so an MCP server a CLI started less than 10 s
  (one ping) before the host died is not in it and runs on. The server's own 30 s snapshot of its descendants does not
  close this either (the MCP server's parent, the CLI, is already dead). Accepted: a host death is a crash, and the
  window is one ping; shortening the ping would cost a process-table read every few seconds.

Tests (Windows, run on the VM from a cross-compiled `x86_64-pc-windows-gnu` build): `tests/win_leftovers.rs`, a
`cmd → cmd → ping` tree whose root is killed and whose leftovers are reaped, and two end-to-end runs with the real
host, SDK and claude.exe (skipped unless `PPM_WIN_E2E_*` name them): a close that TerminateProcesses the CLI, and a
host killed under its CLI, each leaving no MCP server. With the reap disabled both end-to-end tests fail (checked).
Tree selection is unit-tested on every platform (`proc::leftover_tests`).

Not done here: sizes on all five platforms and the full Windows VM run of steps 1, 4 and 6 of the plan row; both
done in step9-prep (`sdk-host-step9-prep.md`).
