// Chat turns on the SDK host (docs/design/sdk-host.md §2 "Ops", step 4): `query.open/send/endInput/interrupt/
// close/control`. Each is the SDK call the TS reference (d9655127) makes, with the options Rust built as TS's
// `buildQueryOptions` builds them. Functions cannot cross the pipe, so `hooks`, `canUseTool` and `stderr` arrive as
// names and flags and become functions here that send `call`/`ev` frames. Every decision stays in Rust.
import { spawn, type ChildProcess } from "node:child_process";
import { randomUUID } from "node:crypto";
import { chmodSync, mkdirSync, readdirSync, statSync, unlinkSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { StringDecoder } from "node:string_decoder";

import type { Callbacks } from "./callbacks.ts";
import { endProcessGroup, GROUP_KILL_GRACE_MS, startTime } from "./cli-group.ts";

export class QueryError extends Error {
  constructor(readonly code: string, message: string) {
    super(message);
  }
}

type Send = (frame: Record<string, unknown>) => void;
type Exit = { code: number | null; signal: string | null };

/** TS `createMessageChannel` (claude-agent-sdk.ts:185-225): the streaming-input prompt of a persistent query. */
function createMessageChannel() {
  const queue: unknown[] = [];
  let resolve: ((msg: unknown) => void) | null = null;
  let isDone = false;
  async function* gen(): AsyncGenerator<any, void, undefined> {
    while (!isDone) {
      if (queue.length > 0) yield queue.shift()!;
      else {
        const msg = await new Promise<unknown>((r) => {
          resolve = r;
        });
        if (!isDone) yield msg;
      }
    }
  }
  return {
    generator: gen(),
    push(msg: unknown) {
      if (isDone) return;
      if (resolve) {
        const r = resolve;
        resolve = null;
        r(msg);
      } else queue.push(msg);
    },
    done() {
      isDone = true;
      if (resolve) {
        const r = resolve;
        resolve = null;
        r(null);
      }
    },
  };
}

// ---- MCP servers through a file (TS `moveMcpServersToConfigFile`, claude-agent-sdk-query-options.ts:426) ----------

const MCP_CONFIG_FILE_MAX_AGE_MS = 10 * 60_000;

function sweepStaleMcpConfigFiles(dir: string): void {
  const cutoff = Date.now() - MCP_CONFIG_FILE_MAX_AGE_MS;
  let names: string[];
  try {
    names = readdirSync(dir);
  } catch {
    return;
  }
  for (const name of names) {
    if (!name.endsWith(".json")) continue;
    const path = join(dir, name);
    try {
      if (statSync(path).mtimeMs < cutoff) unlinkSync(path);
    } catch {}
  }
}

export function moveMcpServersToConfigFile(options: Record<string, any>, dir: string): { options: Record<string, any>; release: () => void } {
  const servers = options.mcpServers as Record<string, { type?: string }> | undefined;
  const external: Record<string, unknown> = {};
  for (const [name, server] of Object.entries(servers ?? {})) {
    // In-process (`sdk`) servers cannot cross the pipe, so Rust never sends one.
    if (server?.type !== "sdk") external[name] = server;
  }
  if (Object.keys(external).length === 0) return { options, release: () => {} };
  mkdirSync(dir, { recursive: true, mode: 0o700 });
  if (process.platform !== "win32") chmodSync(dir, 0o700);
  sweepStaleMcpConfigFiles(dir);
  const path = join(dir, `${randomUUID()}.json`);
  writeFileSync(path, JSON.stringify({ mcpServers: external }), { mode: 0o600, flag: "wx" });
  let timer: ReturnType<typeof setTimeout> | null = null;
  const release = () => {
    if (timer) {
      clearTimeout(timer);
      timer = null;
    }
    try {
      unlinkSync(path);
    } catch {}
  };
  timer = setTimeout(release, MCP_CONFIG_FILE_MAX_AGE_MS);
  timer.unref?.();
  const { mcpServers: _moved, ...rest } = options;
  return { options: { ...rest, extraArgs: { ...(rest.extraArgs ?? {}), "mcp-config": path } }, release };
}

// ---- the CLI in a process group of its own (TS `spawnCliInOwnGroup`, claude-cli-process-group.ts:86) ---------------

const STDERR_DRAIN_MS = 200;
const EXIT_AFTER_STDERR = "ppm:exit-after-stderr";

type SpawnOptions = { command: string; args: string[]; cwd?: string; env: Record<string, string | undefined>; signal: AbortSignal };

function spawnCliInOwnGroup(options: SpawnOptions, onStderr: ((chunk: string) => void) | undefined, onChild: (child: ChildProcess) => void) {
  const child = spawn(options.command, options.args, {
    cwd: options.cwd,
    env: options.env,
    signal: options.signal,
    stdio: ["pipe", "pipe", "pipe"],
    detached: true,
  });
  onChild(child);
  child.once("exit", () => {
    const pid = child.pid;
    if (!pid) return;
    try {
      process.kill(-pid, 0);
    } catch {
      return;
    }
    endProcessGroup(pid);
  });
  const decoder = new StringDecoder("utf8");
  let delivered = false;
  let exited = false;
  let stderrClosed = false;
  let drain: ReturnType<typeof setTimeout> | undefined;
  const deliverExit = () => {
    if (delivered) return;
    delivered = true;
    clearTimeout(drain);
    child.emit(EXIT_AFTER_STDERR, child.exitCode, child.signalCode);
  };
  const forward = (text: string) => {
    if (text && !delivered) onStderr?.(text);
  };
  child.stderr!.on("data", (chunk: Buffer) => forward(decoder.write(chunk)));
  child.stderr!.on("error", () => {});
  child.stderr!.once("close", () => {
    forward(decoder.end());
    stderrClosed = true;
    if (exited) deliverExit();
  });
  child.once("exit", () => {
    exited = true;
    if (stderrClosed) deliverExit();
    else drain = setTimeout(deliverExit, STDERR_DRAIN_MS);
  });
  const eventName = (name: string) => (name === "exit" ? EXIT_AFTER_STDERR : name);
  return {
    stdin: child.stdin,
    stdout: child.stdout,
    get killed() {
      return child.killed;
    },
    get exitCode() {
      return child.exitCode;
    },
    get signalCode() {
      return child.signalCode;
    },
    kill: (signal: NodeJS.Signals) => child.kill(signal),
    on: (name: string, listener: (...args: any[]) => void) => {
      child.on(eventName(name), listener);
    },
    once: (name: string, listener: (...args: any[]) => void) => {
      child.once(eventName(name), listener);
    },
    off: (name: string, listener: (...args: any[]) => void) => {
      child.off(eventName(name), listener);
    },
  };
}

// ---- queries --------------------------------------------------------------------------------------------------------

/** The SDK methods `query.control` may call (§2). A method the pinned SDK lacks answers `unsupported`. */
const CONTROL_METHODS = new Set([
  "initializationResult",
  "getSettings",
  "getContextUsage",
  "askSideQuestion",
  "supportedCommands",
  "mcpServerStatus",
  "reconnectMcpServer",
  "mcpAuthenticate",
  "mcpSubmitOAuthCallbackUrl",
  "backgroundTasks",
  "stopTask",
  "cancelAsyncMessage",
  "setPermissionMode",
]);

type Open = {
  q: string;
  sdkQuery: any;
  channel: ReturnType<typeof createMessageChannel>;
  pid: number | null;
  exited: Promise<Exit>;
  settleExit: (exit: Exit) => void;
  hasExited: boolean;
  closing?: Promise<{ exited: boolean; code: number | null; signal: string | null }>;
  /** While a close waits out its grace: brings the group kill forward to `ms` from now, never later. */
  shortenGrace?: (ms: number) => void;
};

type HookSpec = { matcher?: string; callbacks?: string[]; timeout?: number };

export class Queries {
  private open = new Map<string, Open>();
  /** The signals of `query.control` calls Rust may give up on, by `q` and `abortId` (`query.abortControl`). */
  private aborts = new Map<string, AbortController>();

  constructor(
    private send: Send,
    private callbacks: Callbacks,
    private log: (line: string) => void,
    private home: string,
    private loadSdk: () => Promise<any>,
    private spawnTimeoutMs = 60_000,
  ) {}

  get size(): number {
    return this.open.size;
  }

  has(q: string): boolean {
    return this.open.has(q);
  }

  /** `query.open {q, options, prompt?, hooks, canUseTool, stderr, groupGraceMs}` → `{pid, startTime}` once the CLI is spawned. */
  async openQuery(args: any): Promise<Record<string, unknown>> {
    const q = String(args?.q ?? "");
    if (!q) throw new QueryError("bad_args", "q is required");
    if (this.open.has(q)) throw new QueryError("exists", `query ${q} is open`);
    const options = (args?.options ?? {}) as Record<string, any>;
    if (typeof options !== "object" || Array.isArray(options)) throw new QueryError("bad_args", "options must be an object");
    const { query } = await this.loadSdk();

    const channel = createMessageChannel();
    let settleExit!: (exit: Exit) => void;
    const exited = new Promise<Exit>((done) => (settleExit = done));
    const entry: Open = { q, sdkQuery: null, channel, pid: null, exited, settleExit, hasExited: false };
    let spawned!: (child: { pid: number | null }) => void;
    const spawnedOnce = new Promise<{ pid: number | null }>((done) => (spawned = done));

    const reportSpawn = (pid: number | undefined) => {
      entry.pid = pid ?? null;
      if (pid) this.send({ t: "ev", q, kind: "spawned", pid, startTime: startTime(pid) });
      spawned({ pid: pid ?? null });
    };
    const reportExit = (code: number | null, signal: string | null) => {
      if (entry.hasExited) return;
      entry.hasExited = true;
      this.send({ t: "ev", q, kind: "exit", code, signal });
      settleExit({ code, signal });
    };

    const handed: Record<string, any> = { ...options };
    if (args?.stderr) {
      let partial = "";
      handed.stderr = (chunk: string) => {
        partial += chunk;
        let at: number;
        while ((at = partial.indexOf("\n")) >= 0) {
          this.send({ t: "ev", q, kind: "stderr", line: partial.slice(0, at) });
          partial = partial.slice(at + 1);
        }
      };
    }
    if (args?.canUseTool) {
      handed.canUseTool = (tool: string, input: unknown, ctx: Record<string, unknown> & { signal?: AbortSignal }) => {
        const { signal, ...rest } = ctx ?? {};
        return this.callbacks.call(q, { kind: "canUseTool", tool, input, ctx: rest }, signal);
      };
    }
    const hooks = args?.hooks as Record<string, HookSpec[]> | undefined;
    if (hooks && typeof hooks === "object") {
      handed.hooks = Object.fromEntries(
        Object.entries(hooks).map(([event, specs]) => [
          event,
          (Array.isArray(specs) ? specs : []).map((spec) => ({
            ...(spec.matcher !== undefined && { matcher: spec.matcher }),
            ...(spec.timeout !== undefined && { timeout: spec.timeout }),
            hooks: (spec.callbacks ?? []).map(
              (name) =>
                (input: unknown, toolUseID: string | undefined, opts: { signal?: AbortSignal }) =>
                  this.callbacks.call(q, { kind: "hook", event, name, input, toolUseID: toolUseID ?? null }, opts?.signal),
            ),
          })),
        ]),
      );
    }
    if (process.platform === "win32") {
      // TS runs the SDK's own spawn on Windows (claude-cli-process-group.ts:158); its pid is reported from there.
      handed.onProcessSpawned = (pid: number) => reportSpawn(pid);
    } else {
      const stderr = handed.stderr;
      handed.spawnClaudeCodeProcess = (o: SpawnOptions) => {
        const spawnedProcess = spawnCliInOwnGroup(o, stderr, (child) => {
          child.once("error", () => {
            if (!child.pid) spawned({ pid: null });
          });
          reportSpawn(child.pid);
        });
        spawnedProcess.once("exit", (code: number | null, signal: string | null) => reportExit(code, signal));
        return spawnedProcess;
      };
    }

    const { options: moved, release } = moveMcpServersToConfigFile(handed, join(this.home, "claude-mcp-config"));
    let sdkQuery: any;
    try {
      // A one-shot or a proxy turn passes its prompt as a string (`claude-complete-once.ts`, `proxy-sdk-bridge.ts`):
      // the SDK writes it as the one user message itself, and the channel stays unused.
      const prompt = typeof args?.prompt === "string" ? args.prompt : channel.generator;
      sdkQuery = query({ prompt, options: moved });
    } catch (error) {
      release();
      throw error;
    }
    entry.sdkQuery = sdkQuery;
    this.open.set(q, entry);
    const initialized = sdkQuery.initializationResult;
    if (typeof initialized === "function") initialized.call(sdkQuery).then(release, release);

    void this.pump(entry);
    // The CLI is spawned while `query()` starts its transport, or not at all (a missing executable).
    // Rust cannot enter its timed initialization handshake until this op answers.
    // In particular, a missing Windows onProcessSpawned callback used to leave
    // the actor in Initializing with every later delivery stuck in its inbox.
    let timer: ReturnType<typeof setTimeout> | undefined;
    try {
      const deadline = new Promise<never>((_, reject) => {
        timer = setTimeout(() => reject(new QueryError("startup_timeout",
          "Claude did not report a process start. The queued messages are waiting; retry this turn or choose another account.")), this.spawnTimeoutMs);
      });
      const child = await Promise.race([spawnedOnce, entry.exited.then(() => ({ pid: entry.pid })), deadline]);
      return { pid: child.pid, startTime: child.pid ? startTime(child.pid) : null };
    } catch (error) {
      try { await this.closeQuery({ q }); }
      catch { this.log(`query ${q} startup cleanup failed`); }
      throw error;
    } finally {
      clearTimeout(timer);
    }
  }

  private async pump(entry: Open): Promise<void> {
    const { q, sdkQuery } = entry;
    let error: string | null = null;
    try {
      for await (const msg of sdkQuery) this.send({ t: "ev", q, kind: "message", msg });
    } catch (e) {
      error = (e as Error)?.message ?? String(e);
    }
    this.send({ t: "ev", q, kind: "end", error });
    if (process.platform === "win32" || entry.pid === null) {
      // No exit event of our own: the SDK's iterator ending is the end of the process as far as it reports.
      if (!entry.hasExited) {
        entry.hasExited = true;
        this.send({ t: "ev", q, kind: "exit", code: null, signal: null });
        entry.settleExit({ code: null, signal: null });
      }
    }
    await entry.exited;
    this.callbacks.closeQuery(q);
    if (this.open.get(q) === entry) this.open.delete(q);
  }

  private get(q: unknown): Open {
    const entry = this.open.get(String(q ?? ""));
    if (!entry) throw new QueryError("no_query", `query ${String(q)} is not open`);
    return entry;
  }

  /** `query.send {q, message, priority}`: TS pushes the SDKUserMessage onto the channel, `priority` included. */
  sendMessage(args: any): Record<string, unknown> {
    const entry = this.get(args?.q);
    const message = args?.message;
    if (!message || typeof message !== "object") throw new QueryError("bad_args", "message must be an object");
    entry.channel.push(args?.priority !== undefined && args?.priority !== null ? { ...message, priority: args.priority } : message);
    return {};
  }

  endInput(args: any): Record<string, unknown> {
    this.get(args?.q).channel.done();
    return {};
  }

  async interrupt(args: any): Promise<unknown> {
    return (await this.get(args?.q).sdkQuery.interrupt()) ?? {};
  }

  async control(args: any): Promise<unknown> {
    const entry = this.get(args?.q);
    const method = String(args?.method ?? "");
    if (!CONTROL_METHODS.has(method)) throw new QueryError("not_allowed", `${method} is not an allowed control`);
    const fn = entry.sdkQuery[method];
    if (typeof fn !== "function") throw new QueryError("unsupported", `${method} is not in this SDK`);
    const list = Array.isArray(args?.args) ? [...args.args] : [];
    // TS's `askSideQuestion(question, { signal })`: the SDK sends `control_cancel_request` when it aborts.
    const abortId = method === "askSideQuestion" && typeof args?.abortId === "string" ? `${entry.q}\n${args.abortId}` : null;
    const stop = abortId ? new AbortController() : null;
    if (abortId && stop) {
      this.aborts.set(abortId, stop);
      list[1] = { ...(list[1] ?? {}), signal: stop.signal };
    }
    try {
      const result = await fn.apply(entry.sdkQuery, list);
      return { value: result === undefined ? null : result };
    } finally {
      if (abortId) this.aborts.delete(abortId);
    }
  }

  /** `query.abortControl {q, abortId}`: abort a `query.control` call Rust gave up on. */
  abortControl(args: any): { aborted: boolean } {
    const key = `${String(args?.q ?? "")}\n${String(args?.abortId ?? "")}`;
    const stop = this.aborts.get(key);
    stop?.abort();
    return { aborted: !!stop };
  }

  /**
   * `query.close {q, groupGraceMs?, sigtermAfterMs?}`: `q.close()`, answered only after the CLI has exited (its group
   * SIGKILLed after the grace). With `sigtermAfterMs` (Rust's Stop and dropped link: 100) a CLI still running then is
   * sent SIGTERM itself, where the SDK would wait 2 s (`sdk.mjs`, `jXe = 2000`): measured with the real CLI, the
   * transcript it leaves is the same (docs/design/sdk-host-stop-measure.md). Not on Windows, where SIGTERM is
   * TerminateProcess.
   */
  closeQuery(args: any): Promise<{ exited: boolean; code: number | null; signal: string | null }> {
    const q = String(args?.q ?? "");
    const entry = this.open.get(q);
    if (!entry) return Promise.resolve({ exited: true, code: null, signal: null });
    const graceMs = Math.max(0, Number(args?.groupGraceMs ?? GROUP_KILL_GRACE_MS));
    const sigtermMs = typeof args?.sigtermAfterMs === "number" ? Math.max(0, args.sigtermAfterMs) : null;
    // A second close (a Stop after a dropped link's close) may only bring the kill forward.
    if (entry.closing) entry.shortenGrace?.(graceMs);
    else entry.closing = this.close(entry, graceMs, sigtermMs);
    return entry.closing;
  }

  private async close(entry: Open, graceMs: number, sigtermMs: number | null = null) {
    entry.channel.done();
    try {
      entry.sdkQuery.close();
    } catch {}
    const pid = entry.pid;
    if (pid && sigtermMs !== null && process.platform !== "win32" && !entry.hasExited) {
      const timer = setTimeout(() => {
        if (entry.hasExited) return;
        try {
          process.kill(pid, "SIGTERM");
        } catch {}
      }, sigtermMs);
      void entry.exited.then(() => clearTimeout(timer));
    }
    if (pid && !entry.hasExited) {
      const late = await Promise.race([entry.exited.then(() => false), this.graceElapsed(entry, graceMs)]);
      if (late) {
        try {
          if (process.platform === "win32") process.kill(pid, "SIGKILL");
          else process.kill(-pid, "SIGKILL");
        } catch {}
      }
    }
    const end = await Promise.race([entry.exited, Bun.sleep(1000).then(() => null)]);
    this.callbacks.closeQuery(entry.q);
    if (this.open.get(entry.q) === entry) this.open.delete(entry.q);
    return { exited: end !== null, code: end?.code ?? null, signal: end?.signal ?? null };
  }

  /** Resolves once `graceMs` has passed, or the shorter grace a later close asked for (`shortenGrace`). */
  private graceElapsed(entry: Open, graceMs: number): Promise<true> {
    return new Promise((resolve) => {
      let timer: ReturnType<typeof setTimeout> | undefined;
      let killAt = Infinity;
      const arm = (ms: number) => {
        if (Date.now() + ms >= killAt) return;
        clearTimeout(timer);
        killAt = Date.now() + ms;
        timer = setTimeout(() => resolve(true), ms);
      };
      entry.shortenGrace = arm;
      arm(graceMs);
      void entry.exited.then(() => clearTimeout(timer));
    });
  }

  async closeAll(graceMs: number): Promise<void> {
    await Promise.all([...this.open.keys()].map((q) => this.closeQuery({ q, groupGraceMs: graceMs })));
  }
}
