# SDK host: step 1 (skeleton), what was built and measured

Plan: `sdk-host.md` §6, steps 0 and 1. Step 0 is `sdk-host-inventory.md`. Nothing here is wired into chats:
`ppm-server` is unchanged, so no behaviour changes, and `ai.claude_sdk_host` does not exist yet, which is the same
as off. The flag and the start at server boot arrive with the first consumer (step 2/4).

## Layout

| Path | What |
|---|---|
| `scripts/sdk-host/main.ts` | The host: `hello`, `host.ping`, `host.shutdown`, stdin EOF → close queries and exit, MCP-config leftovers swept at start, requests read only after `hello`. `query.*` and `session.*` answer `unsupported` until steps 2–4. `test.*` ops only with `PPM_SDK_HOST_TEST_OPS=1`. |
| `scripts/sdk-host/frames.ts` | Lines, fragments (byte-level base64, 3 MiB pieces, 8 MiB line cap, 1 GiB frame cap), the per-key interleaving writer. |
| `scripts/sdk-host/callbacks.ts` | `call`/`reply`/`cancel`: a reply settles a call only when `gen`, `q` and `id` all match; closed queries reject. |
| `scripts/sdk-host/session-worker.ts` | The Worker for `session.*`: answers come back as the `res` frame's bytes, transferred. |
| `scripts/sdk-host/cli-group.ts` | Port of `claude-cli-process-group.ts` (own group, SIGTERM → SIGKILL after 20 s). The SDK spawn hook is step 4. |
| `ppm-sdk-host/` | The Rust side, its own workspace crate like `ppm-walk`, so its tests build and run under the 8G scope that `ppm-server`'s no longer fit. `frames.rs` (same rules as `frames.ts`), `host.rs` (spawn, hello check, health, restart backoff, crash loop, host death, RSS recycle, shutdown, callback binding), `clis.rs` (no-overlap rule, sweep), `proc.rs` (start times, group kill, Windows lineage kill and Job object). |
| `ppm-sdk-host/examples/sdk_host_harness.rs` | JSON-lines driver of the supervisor for `p16`. |
| `tests/contracts/p16-sdk-host-life.mjs` | Rust-only contract (TS has no host). |
| `scripts/locked-cargo.sh pkg …` | New mode: one small crate on its own, same guards and lock. |

The host is started as `bun --config=<ppm dir>/sdk-host/bunfig.toml --no-env-file --no-install <script>`, with
`env_clear()` plus `PATH`, `HOME` (Windows: `USERPROFILE`, `SystemRoot`, `TEMP`, `TMP`), `LANG`, `PPM_RS_HOME`,
`PPM_SDK_HOST_GEN`. `--no-install` is added to the design's flags: without it Bun may auto-install a different SDK
version when `node_modules` is missing (the trap noted in PPM's CLAUDE.md).

## Tests (all green on 2026-12-05)

- `bun test` of `scripts/sdk-host/frames.test.ts` (from a scratch copy): 12 pass. Cuts inside an emoji and inside
  a 3-byte character, line cap, frame cap on both sides, interleaving (a small frame waits behind ≤ 1 fragment),
  one key's order, callback binding (stale gen, wrong q, unknown id, settled twice, closed query, abort → cancel).
- `scripts/locked-cargo.sh pkg test ppm-sdk-host --lib`: 12 pass. Includes a 1 GiB − 1 frame through the
  interleaver and reassembler and parsed, 1 GiB refused by the writer and `too_large` (once, naming the key) at the
  reader, a 200 MB answer interleaved with a query's `ev`/`call` frames, group kills, the no-overlap rule, the sweep.
- `… pkg test ppm-sdk-host --test host_life`: 10 pass, against the real host: hello/ping/unsupported/shutdown;
  bunfig + `.env` + server env (a control run shows plain `bun` *does* load the poisoned `.env` and bunfig there);
  kill -9 mid-turn (turn cut with `Claude host stopped, signal 9; this turn was cut`, pending request fails, the
  dead generation's reply refused, MCP leftovers deleted, generation 2 started, resume kills the old CLI first);
  polite CLIs swept at once; five crashes → `Unavailable` with the last stderr lines, `retry`; a hang killed after
  three missed pings; RSS recycle only with no query live; reply binding end to end; a 200 MB Worker answer with
  the query's seven frames all arriving, in order, before it completes.
- `p16-sdk-host-life.mjs` with the harness: 12 pass (kill -9 mid-turn, restart, MCP sweep, SIGTERM sweep, grace
  for a CLI ignoring SIGTERM, resume kills it first, crash loop and retry, Rust killed → host exits on stdin EOF and
  ends its queries' CLI groups).
- `clippy -D warnings` clean for Linux and `x86_64-pc-windows-gnu` (the Windows code compiles; it was not run).

## Measurements (Linux, Bun 1.3.11, debug Rust build)

- Host RSS, SDK imported, idle: **83.6 MB** (about 50 MB before the SDK import). With 10 open stand-in queries:
  83.5 MB. The figure with 10 real SDK queries needs step 4.
- Round trip Rust → host → Rust (`host.ping` / `test.echo`): ping p50 0.14 ms, p99 1.4 ms (1000 runs); 1 KB p50
  0.10 ms, p99 1.3 ms; 1 MB p50 18 ms, p99 24 ms (50 runs, 1 MB each way); 10 MB p50 304 ms, p99 328 ms. Debug
  Rust; release is faster. The `p5-chat` p50/p99 the design asks for needs chat turns (step 4).

## Windows inheritance (measured on the test VM, Windows 11, Bun 1.3.12 and 1.4.4)

Probe: `sdk-host-windows-probe/`. A PowerShell parent (CreateProcess with inheritable pipe ends, as Rust's
`std::process` does) starts a Bun stand-in host that spawns `cmd /c ping …` with piped stdio, then the host exits or
is killed (TerminateProcess). 12 runs, every combination:

| Child spawned by | Host exits / killed | stdout EOF after host gone | Child outlives host |
|---|---|---|---|
| `node:child_process.spawn` (what the SDK uses) | both | 1 ms | no: Bun ends it |
| same, `detached: true` | both | 1 ms | yes |
| `Bun.spawn` | both | 1 ms | no |

Same on 1.3.12 and 1.4.4. So the host's std handles do not leak into its children: Rust sees EOF the moment the
host is gone, even when a child lives on. No `HANDLE_FLAG_INHERIT` FFI is needed (§7 rule: FFI only on a leak). A
non-detached child dies with Bun, so after a host crash on Windows the CLIs normally go with it; the lineage kill
stays as the sweep for anything detached. Sockets were not probed (the host opens none).

## Pending (later steps or review)

- Wiring into `ppm-server` (`ai.claude_sdk_host`, start at boot, `ppm.log` routing): with the first consumer.
- The Linux chat-slice sweep after a host death: the `on_host_death` hook is in place, filled in step 4.
- A Windows run of the Rust supervisor (Job object, lineage kill): step 8's Windows VM run.
- macOS start times use `ps -o lstart=`; untested on a Mac.
- `sdk-host-inventory.md` lists five review questions; answered in review a35c4c05, below.

## Review a35c4c05 (approved `11cbb5de`): carry into steps 2/4

Not blocking; each is to be done in the step that first needs it.

- **a) Big frames parse on the reader task.** `host.rs:533` hands a reassembled frame to `frames.rs:132`, which
  `serde_json`-parses it on the connection's read loop, so a 200 MB answer stalls pings and query events while it
  parses. Parse a frame that arrived in fragments under `spawn_blocking`; unfragmented frames stay inline.
- **b) Round-robin is per frame, not per round.** The interleaver takes one line per key per turn, so the Nth
  queued unfragmented frame of one key waits N fragments of a big frame. Put all of a key's queued unfragmented
  frames in one round, and assert that a small frame waits behind at most one fragment.
- **c) No-overlap and recycle belong to `query.open`.** `ensure_session_free` should run inside
  `request("query.open")` rather than be left to the caller, and an RSS recycle in progress must hold new
  `query.open` requests until the new generation is ready.
- **d) Small ones.**
  - `shutdown()` while the supervisor waits for `hello` waits up to the 20 s hello timeout; it should end the wait.
  - `Callbacks.closed` (`callbacks.ts`) keeps every closed query id for the host's life; bound it or drop ids once
    no call of theirs can still be answered.
  - Windows: the host is put in the Job object after spawn, so a child it starts first escapes the Job. Spawn with
    `CREATE_SUSPENDED`, assign, then resume.

Inventory answers (`sdk-host-inventory.md` questions):

- **Q1 usage:** as TS does, the usage read is HTTP, not the CLI; no host op.
- **Q2 string prompts:** `query.open` takes a string `prompt` as well as the message stream (one-shots, the proxy).
- **Q3 control calls:** add `cancelAsyncMessage` and `stopTask` to the host's query-control allowlist now;
  `getSettings` at step 4.
- **Q4 group chat router and agent proxy:** yes, they run as chat turns through the host.
- **Q5 rename:** `renameSession` comes with step 3; then recheck `docs/deviations.md:129` (`ppm chat rename` for a
  chat with no transcript: TS fails, Rust accepts).
