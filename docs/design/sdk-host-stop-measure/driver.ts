// Stop mid-turn with the real Claude CLI against a fake API, three ways, then the transcript each leaves.
//  i   "rust2s":  close() (stdin ends; the SDK's SIGTERM comes at 2 s), wait for the CLI to exit, then resume.
//                 = ppm-rs with ai.claude_sdk_host on: host `query.close`, Rust's `wait_for_close` before the next open.
//  ii  "rust100": as i, plus SIGTERM to the CLI 100 ms after close(): the proposal.
//  iii "ts":      close() and resume at once, the old CLI still alive: TS d9655127 `abortQuery` then a new
//                 streaming query for the next message, with no wait.
// usage: env -i PATH=… HOME=<scratch> STOPM_TMP=<scratch> STOPM_SDK=<sdk.mjs> STOPM_CLI=<claude> bun driver.ts <case> <stream|tool> <out.json>
// (env -i: a CLI started from a Claude session's shell inherits that session's ids.) The fake API listens on 8433.
import { spawn } from "node:child_process";
import { mkdtempSync, mkdirSync, readdirSync, readFileSync, writeFileSync, existsSync } from "node:fs";
import { join } from "node:path";
import { tmpdir } from "node:os";
import { startFake, type Scenario } from "./fake-api.ts";

// The SDK and its bundled CLI of the TS reference (0.3.322 at d9655127), by path: a bare import would make Bun install one.
const SDK = process.env.STOPM_SDK ?? join(import.meta.dir, "../../../node_modules/@anthropic-ai/claude-agent-sdk/sdk.mjs");
const CLI = process.env.STOPM_CLI ?? join(import.meta.dir, "../../../node_modules/@anthropic-ai/claude-agent-sdk-linux-x64/claude");
const { query } = await import(SDK);

const [kase, scenario, outPath] = process.argv.slice(2) as ["rust2s" | "rust100" | "ts", Scenario, string];
const fake = startFake(8433);
fake.scenario = scenario;

const root = mkdtempSync(join(process.env.STOPM_TMP ?? tmpdir(), "stopm-"));
const home = join(root, "home");
const cwd = join(root, "proj");
mkdirSync(home, { recursive: true });
mkdirSync(cwd, { recursive: true });
const env: Record<string, string> = {
  PATH: "/usr/bin:/bin",
  HOME: home,
  CLAUDE_CONFIG_DIR: join(home, ".claude"),
  ANTHROPIC_API_KEY: "sk-ant-api03-fake-stopmeasure",
  ANTHROPIC_BASE_URL: fake.url,
  CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC: "1",
  DISABLE_AUTOUPDATER: "1",
};

const t0 = Date.now();
const ms = () => Date.now() - t0;
const events: { at: number; what: string }[] = [];
const mark = (what: string) => events.push({ at: ms(), what });

class Input {
  private q: any[] = [];
  private wake: (() => void) | null = null;
  private ended = false;
  push(text: string) {
    this.q.push({ type: "user", message: { role: "user", content: text }, parent_tool_use_id: null, session_id: "" });
    this.wake?.();
  }
  end() { this.ended = true; this.wake?.(); }
  async *[Symbol.asyncIterator]() {
    for (;;) {
      if (this.q.length) { yield this.q.shift(); continue; }
      if (this.ended) return;
      await new Promise<void>((r) => (this.wake = r));
      this.wake = null;
    }
  }
}

interface Run { input: Input; q: any; pid: Promise<number>; exited: Promise<{ code: number | null; signal: string | null; at: number }>; result: Promise<void>; sessionId: Promise<string> }

function open(label: string, resume?: string): Run {
  const input = new Input();
  let setPid!: (p: number) => void;
  const pid = new Promise<number>((r) => (setPid = r));
  let setExit!: (e: { code: number | null; signal: string | null; at: number }) => void;
  const exited = new Promise<{ code: number | null; signal: string | null; at: number }>((r) => (setExit = r));
  const q = query({
    prompt: input,
    options: {
      pathToClaudeCodeExecutable: CLI, cwd, env, model: "claude-sonnet-4-5",
      permissionMode: "bypassPermissions", allowDangerouslySkipPermissions: true,
      settingSources: [], includePartialMessages: true, resume,
      stderr: () => {},
      spawnClaudeCodeProcess: (o: any) => {
        const child = spawn(o.command, o.args, { cwd: o.cwd, env: o.env, stdio: ["pipe", "pipe", "pipe"], signal: o.signal, detached: true });
        child.on("error", () => {});
        setPid(child.pid!);
        mark(`${label} spawned`);
        child.once("exit", (code, signal) => { mark(`${label} exited ${signal ?? code}`); setExit({ code, signal, at: ms() }); });
        return child;
      },
    },
  });
  let setSid!: (s: string) => void;
  const sessionId = new Promise<string>((r) => (setSid = r));
  let setResult!: () => void;
  const result = new Promise<void>((r) => (setResult = r));
  (async () => {
    try {
      for await (const m of q) {
        if (m.type === "system" && m.subtype === "init") setSid(m.session_id);
        if (m.type === "result") { mark(`${label} result ${m.subtype}`); setResult(); }
      }
    } catch (e) {
      mark(`${label} iterator threw ${(e as Error).message.slice(0, 60)}`);
    }
    mark(`${label} iterator ended`);
  })();
  return { input, q, pid, exited, result, sessionId };
}

const until = async (f: () => boolean, limit = 20000) => {
  const end = Date.now() + limit;
  while (!f()) { if (Date.now() > end) throw new Error("timed out"); await Bun.sleep(10); }
};

const r1 = open("first");
r1.input.push("FIRST: please answer slowly");
const sid = await r1.sessionId;
if (scenario === "stream") await until(() => fake.firstDeltaAt !== null);
else await until(() => fake.toolSentAt !== null);
await Bun.sleep(1000); // mid-stream, or with `sleep 8` running
const stopAt = ms();
mark("stop");
r1.input.end();
r1.q.close();
const pid1 = await r1.pid;
if (kase === "rust100") setTimeout(() => { try { process.kill(pid1, "SIGTERM"); mark("sigterm sent"); } catch {} }, 100);
if (kase !== "ts") await r1.exited;
const openAt = ms();
const r2 = open("second", sid);
r2.input.push("SECOND: go on");
await until(() => fake.log.some((l) => l.kind === "second"), 30000);
const secondReqAt = fake.log.find((l) => l.kind === "second")!.at - t0;
await r2.result;
r2.input.end();
r2.q.close();
const e1 = await r1.exited;
await r2.exited;
await Bun.sleep(300);

const dir = join(home, ".claude", "projects");
const files = readdirSync(dir).flatMap((d) => readdirSync(join(dir, d)).map((f) => join(dir, d, f))).filter((f) => f.endsWith(".jsonl"));
const raw = files.map((f) => ({ file: f.slice(dir.length + 1).replace(/^[^/]+\//, ""), lines: readFileSync(f, "utf8").split("\n").filter(Boolean).map((l) => JSON.parse(l)) }));
fake.stop();
writeFileSync(outPath, JSON.stringify({
  kase, scenario, sid, stopAt, openAt, secondReqAt, firstExit: e1, waitBeforeOpen: openAt - stopAt, stopToSecondRequest: secondReqAt - stopAt,
  events, requests: fake.log.map((l) => ({ at: l.at - t0, kind: l.kind })), transcripts: raw, root,
}, null, 1));
console.log(`${kase} ${scenario} wait=${openAt - stopAt}ms stop->2nd request=${secondReqAt - stopAt}ms first exit=${e1.signal ?? e1.code}@${e1.at - stopAt}ms files=${raw.length}`);
process.exit(0);
