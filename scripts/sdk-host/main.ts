// The SDK host (docs/design/sdk-host.md): one Bun process per ppm-rs server holding the Claude Agent SDK. Rust
// starts it as `bun --config=<ppm dir>/sdk-host/bunfig.toml --no-env-file --no-install <this file>` with a cleared
// env, and they talk JSON Lines over stdin/stdout (frames.ts). Every decision stays in Rust; this process moves
// frames and callbacks.
//
// Step 1: hello, ping, shutdown, fragments, the session Worker's plumbing and the callback binding. Steps 2–3:
// `session.*` in the Worker. Step 4: `query.*`, the chat turns (queries.ts).
import { readdirSync, readFileSync, unlinkSync } from "node:fs";
import { dirname, join } from "node:path";
import type { ChildProcess } from "node:child_process";

import { Callbacks, type Reply } from "./callbacks.ts";
import { endProcessGroup, GROUP_KILL_GRACE_MS, spawnInOwnGroup, startTime } from "./cli-group.ts";
import { FrameWriter, LineReader, ProtocolError, Reassembler, streamKey } from "./frames.ts";
import { Queries, QueryError } from "./queries.ts";
import { silenceShadowedCanUseTool } from "./warnings.ts";

const PROTOCOL = 1;
const GEN = Number(process.env.PPM_SDK_HOST_GEN ?? "0");
const HOME = process.env.PPM_RS_HOME ?? "";
const TEST_OPS = process.env.PPM_SDK_HOST_TEST_OPS === "1";

const log = (line: string) => process.stderr.write(`${line}\n`);

// The SDK's CLAUDE_SDK_CAN_USE_TOOL_SHADOWED warning on every query open: PPM hands `canUseTool` on purpose (warnings.ts).
silenceShadowedCanUseTool(process);

class OpError extends Error {
  constructor(readonly code: string, message: string) {
    super(message);
  }
}

// ---- output ----------------------------------------------------------------------------------------------------

process.stdout.on("error", () => process.exit(0));
const writer = new FrameWriter(
  (line) => new Promise((done, fail) => process.stdout.write(line, (error) => (error ? fail(error) : done()))),
);

function send(frame: Record<string, unknown>): void {
  if (writer.send(frame, streamKey(frame))) return;
  if (frame.t === "res") {
    writer.send({ t: "res", id: frame.id, ok: false, error: { code: "too_large", message: "answer over 1 GiB" } }, streamKey(frame));
  } else log(`${String(frame.t)} frame over 1 GiB not sent`);
}

const callbacks = new Callbacks(GEN, send, log);
let sdkModule: Promise<any> | null = null;
const queries = new Queries(send, callbacks, log, HOME, () => (sdkModule ??= import(Bun.resolveSync("@anthropic-ai/claude-agent-sdk", import.meta.dir))));

// ---- session Worker --------------------------------------------------------------------------------------------

// An install ships the scripts bundled to `.js` at the same relative place (scripts/npm-packages.ts, step 8).
const workerFile = import.meta.url.endsWith(".js") ? "session-worker.js" : "session-worker.ts";
const worker = new Worker(new URL(`./${workerFile}`, import.meta.url).href);
worker.onerror = (event) => {
  log(`session worker failed: ${(event as ErrorEvent).message}`);
  process.exit(1);
};
const afterAnswer = new Map<number, () => void>();
worker.onmessage = (event: MessageEvent<{ id: number; bytes: ArrayBuffer }>) => {
  const { id, bytes } = event.data;
  if (!writer.sendBytes(new Uint8Array(bytes), `id:${id}`)) {
    send({ t: "res", id, ok: false, error: { code: "too_large", message: "answer over 1 GiB" } });
  }
  afterAnswer.get(id)?.();
  afterAnswer.delete(id);
};

// ---- queries (test-only stand-ins until step 4) ----------------------------------------------------------------

type Query = { child: ChildProcess; timer?: ReturnType<typeof setInterval>; exited: Promise<{ code: number | null; signal: string | null }> };
const fakes = new Map<string, Query>();

async function closeQuery(q: string, graceMs: number): Promise<{ exited: boolean; code: number | null; signal: string | null }> {
  callbacks.closeQuery(q);
  const query = fakes.get(q);
  if (!query) return { exited: true, code: null, signal: null };
  clearInterval(query.timer);
  const pid = query.child.pid;
  if (pid && query.child.exitCode === null && query.child.signalCode === null) {
    if (process.platform === "win32") query.child.kill();
    else endProcessGroup(pid, graceMs);
    const late = await Promise.race([query.exited.then(() => false), Bun.sleep(graceMs).then(() => true)]);
    if (late && process.platform !== "win32") {
      try {
        process.kill(-pid, "SIGKILL");
      } catch {}
    }
  }
  const end = await Promise.race([query.exited, Bun.sleep(1000).then(() => null)]);
  return { exited: end !== null, code: end?.code ?? null, signal: end?.signal ?? null };
}

async function closeAll(graceMs: number): Promise<void> {
  await Promise.all([...[...fakes.keys()].map((q) => closeQuery(q, graceMs)), queries.closeAll(graceMs)]);
}

async function fakeQuery(args: { q: string; ignoreTerm?: boolean; intervalMs?: number }): Promise<Record<string, unknown>> {
  const q = String(args.q);
  if (fakes.has(q) || queries.has(q)) throw new OpError("exists", `query ${q} is open`);
  // The child says `ready` once its trap is set, so a SIGTERM sent right after `spawned` cannot beat it.
  const script = args.ignoreTerm ? 'trap "" TERM; echo ready; while :; do sleep 1; done' : "echo ready; exec sleep 3600";
  const child = spawnInOwnGroup("sh", ["-c", script], { PATH: process.env.PATH ?? "/usr/bin:/bin" });
  const exited = new Promise<{ code: number | null; signal: string | null }>((done) =>
    child.once("exit", (code, signal) => done({ code, signal })),
  );
  const query: Query = { child, exited };
  fakes.set(q, query);
  await new Promise((ready) => child.stdout!.once("data", ready));
  send({ t: "ev", q, kind: "spawned", pid: child.pid, startTime: startTime(child.pid!) });
  let n = 0;
  query.timer = setInterval(() => send({ t: "ev", q, kind: "message", msg: { type: "ppm_test", n: ++n } }), Math.max(10, args.intervalMs ?? 100));
  exited.then(({ code, signal }) => {
    clearInterval(query.timer);
    fakes.delete(q);
    send({ t: "ev", q, kind: "end", error: null });
    send({ t: "ev", q, kind: "exit", code, signal });
  });
  return { pid: child.pid };
}

// ---- ops -------------------------------------------------------------------------------------------------------

const held: Buffer[] = [];
let stopping = false;

async function stop(code: number, graceMs: number): Promise<never> {
  stopping = true;
  await closeAll(graceMs);
  await writer.flushed();
  process.exit(code);
}

async function op(id: number, name: string, args: any): Promise<unknown> {
  switch (name) {
    case "host.ping": {
      const memory = process.memoryUsage();
      return { rss: memory.rss, heapUsed: memory.heapUsed, queries: fakes.size + queries.size };
    }
    case "host.shutdown":
      setTimeout(() => void stop(0, Math.max(0, Number(args?.graceMs ?? 5000))), 0);
      return {};
  }
  switch (name) {
    case "query.open":
      return await queries.openQuery(args);
    case "query.send":
      return queries.sendMessage(args);
    case "query.endInput":
      return queries.endInput(args);
    case "query.interrupt":
      return await queries.interrupt(args);
    case "query.close":
      return await queries.closeQuery(args);
    case "query.control":
      return await queries.control(args);
    case "query.abortControl":
      return queries.abortControl(args);
  }
  if (!TEST_OPS) throw new OpError("unknown_op", `unknown op ${name}`);
  switch (name) {
    case "test.env": {
      const keys = Object.keys(process.env).sort();
      return { keys, poisoned: keys.filter((key) => String(process.env[key]).includes("POISON")) };
    }
    case "test.echo":
      return { payload: args.payload ?? null };
    case "test.call":
      return { reply: await callbacks.call(String(args.q), { kind: args.kind ?? "canUseTool", tool: "Test", input: {} }) };
    case "test.fakeQuery":
      return await fakeQuery(args);
    case "test.closeQuery":
      return await closeQuery(String(args.q), Number(args.graceMs ?? GROUP_KILL_GRACE_MS));
    case "test.burst": {
      // A big Worker answer, then `before` events, one call and `after` events of query `q` behind it.
      const q = String(args.q);
      afterAnswer.set(id, () => {
        let n = 0;
        for (let i = 0; i < Number(args.before ?? 0); i++) send({ t: "ev", q, kind: "message", msg: { n: ++n } });
        callbacks.call(q, { kind: "canUseTool", tool: "Burst", input: { n: ++n } }).catch(() => {});
        for (let i = 0; i < Number(args.after ?? 0); i++) send({ t: "ev", q, kind: "message", msg: { n: ++n } });
      });
      worker.postMessage({ id, op: "test.big", args });
      return NO_ANSWER;
    }
    case "test.hang": {
      const end = Date.now() + Number(args.ms ?? 0);
      while (Date.now() < end) {}
      return {};
    }
    case "test.alloc":
      held.push(Buffer.alloc(Number(args.mb ?? 1) * 1024 * 1024, 1));
      return { rss: process.memoryUsage().rss };
    case "test.stderr":
      log(String(args.line ?? ""));
      return {};
    case "test.exit":
      process.exit(Number(args.code ?? 1));
  }
  throw new OpError("unknown_op", `unknown op ${name}`);
}

const NO_ANSWER = Symbol("no answer");

async function request(frame: { id?: unknown; op?: unknown; args?: unknown }): Promise<void> {
  const id = Number(frame.id);
  const name = String(frame.op ?? "");
  if (name.startsWith("session.")) {
    worker.postMessage({ id, op: name, args: frame.args ?? {} });
    return;
  }
  try {
    const result = await op(id, name, frame.args ?? {});
    if (result !== NO_ANSWER) send({ t: "res", id, ok: true, result: result ?? {} });
  } catch (error) {
    const code = error instanceof OpError || error instanceof QueryError ? error.code : "error";
    send({ t: "res", id, ok: false, error: { code, message: (error as Error)?.message ?? String(error) } });
  }
}

// ---- input -----------------------------------------------------------------------------------------------------

const lines = new LineReader();
const frames = new Reassembler();

function listen(): void {
  process.stdin.on("data", (chunk: Buffer) => {
    try {
      for (const line of lines.push(chunk)) {
        const got = frames.push(line);
        if (!got) continue;
        if ("tooLarge" in got) {
          log(`frame over 1 GiB from Rust dropped (${got.tooLarge})`);
          continue;
        }
        const frame = got.frame;
        if (frame?.t === "req") void request(frame);
        else if (frame?.t === "reply") callbacks.settle(frame as Reply);
        else log(`unexpected frame ${String(frame?.t)}`);
      }
    } catch (error) {
      log(`protocol error: ${error instanceof ProtocolError ? error.message : "unreadable frame"}`);
      process.exit(3);
    }
  });
  // Rust is gone (or closed our stdin to stop us): close every query, so its CLI group gets SIGTERM, then exit.
  process.stdin.on("end", () => {
    if (!stopping) void stop(0, 5000);
  });
}

// ---- start -----------------------------------------------------------------------------------------------------

/** MCP config files a dead generation left (§2: they are written 0600 here and deleted once read). */
function sweepMcpConfig(): void {
  if (!HOME) return;
  const dir = join(HOME, "claude-mcp-config");
  let names: string[] = [];
  try {
    names = readdirSync(dir);
  } catch {
    return;
  }
  for (const name of names) {
    if (!name.endsWith(".json")) continue;
    try {
      unlinkSync(join(dir, name));
    } catch {}
  }
}

async function loadSdk(): Promise<string | null> {
  try {
    const entry = Bun.resolveSync("@anthropic-ai/claude-agent-sdk", import.meta.dir);
    await import(entry);
    return JSON.parse(readFileSync(join(dirname(entry), "package.json"), "utf8")).version ?? null;
  } catch (error) {
    log(`Claude Agent SDK not loaded: ${(error as Error)?.message ?? error}`);
    return null;
  }
}

sweepMcpConfig();
const sdk = await loadSdk();
send({ t: "hello", protocol: PROTOCOL, gen: GEN, sdk, bun: Bun.version, pid: process.pid });
// Requests are read only after `hello`, so nothing is answered before Rust has checked it.
listen();
