// Rust-only contract for the SDK host's life (docs/design/sdk-host.md §3, plan step 1). TS has no SDK host, so there
// is no paired side: this drives the Rust supervisor (ppm-sdk-host) and the real host (scripts/sdk-host/main.ts)
// through the harness `cargo build -p ppm-sdk-host --example sdk_host_harness` builds. No chat is wired to the host
// yet, so a "turn" is the host's test.fakeQuery stand-in: a CLI-like child in its own process group.
//
// 1. kill -9 the host mid-turn → the turn is cut with "Claude host stopped, signal 9; this turn was cut", the host
//    restarts (next generation), and MCP config files the dead host left are deleted.
// 2. Sweep: a polite CLI of the dead host gets SIGTERM at once; one that ignores it outlives the 20 s grace window
//    until its session is resumed, which kills it first — two CLIs never run one session.
// 3. Resume: the cut session opens again on the new host.
// 4. Crash loop: five crashes in two minutes → "Claude is unavailable: the SDK host keeps failing"; retry restarts.
// 5. Rust dies (kill -9 of the harness) → the host sees stdin EOF, closes its queries and exits.
//
// Run: PPM_SDK_HOST_HARNESS=<binary> node tests/contracts/p16-sdk-host-life.mjs   (bun on PATH; Linux)
import { spawn } from "node:child_process";
import { existsSync, mkdirSync, mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join } from "node:path";
import { createInterface } from "node:readline";
import { fileURLToPath } from "node:url";

const HARNESS = process.env.PPM_SDK_HOST_HARNESS;
if (!HARNESS || !existsSync(HARNESS)) {
  console.error("set PPM_SDK_HOST_HARNESS to the sdk_host_harness binary");
  process.exit(2);
}
const SCRIPT = join(dirname(fileURLToPath(import.meta.url)), "../../scripts/sdk-host/main.ts");

let passed = 0;
let failed = 0;
function check(name, ok, detail = "") {
  if (ok) {
    passed++;
    console.log(`PASS ${name}`);
  } else {
    failed++;
    console.error(`FAIL ${name}${detail ? ` — ${detail}` : ""}`);
  }
}

const alive = (pid) => {
  try {
    process.kill(pid, 0);
    return true;
  } catch {
    return false;
  }
};
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
async function goneWithin(pid, ms) {
  const end = Date.now() + ms;
  while (Date.now() < end) {
    if (!alive(pid)) return true;
    await sleep(25);
  }
  return !alive(pid);
}

class Harness {
  constructor(home) {
    this.events = [];
    this.waiters = [];
    this.child = spawn(HARNESS, [], { stdio: ["pipe", "pipe", "pipe"] });
    this.stderr = [];
    createInterface({ input: this.child.stderr }).on("line", (l) => this.stderr.push(l));
    createInterface({ input: this.child.stdout }).on("line", (line) => {
      const event = JSON.parse(line);
      this.events.push(event);
      for (const w of [...this.waiters]) if (w.pred(event)) w.done(event);
    });
    this.home = home;
  }
  send(cmd) {
    this.child.stdin.write(`${JSON.stringify(cmd)}\n`);
  }
  /** The first event matching pred, at or after index `from` of the event log. */
  wait(pred, label, ms = 20_000, from = 0) {
    const seen = this.events.slice(from).find(pred);
    if (seen) return Promise.resolve(seen);
    return new Promise((resolve, reject) => {
      const w = { pred, done: (e) => (clearTimeout(timer), this.waiters.splice(this.waiters.indexOf(w), 1), resolve(e)) };
      const timer = setTimeout(() => {
        this.waiters.splice(this.waiters.indexOf(w), 1);
        reject(new Error(`timed out waiting for ${label}; last events: ${JSON.stringify(this.events.slice(-5))}`));
      }, ms);
      this.waiters.push(w);
    });
  }
  ready(gen) {
    return this.wait((e) => e.ev === "state" && e.state === "ready" && e.gen === gen, `ready gen ${gen}`);
  }
}

const home = mkdtempSync(join(tmpdir(), "p16-sdk-host-"));
const h = new Harness(home);
try {
  h.send({ cmd: "start", home, script: SCRIPT, backoffMs: [200], crashLimit: 5 });
  const r1 = await h.ready(1);
  check("host starts: hello checked (protocol, generation, SDK 0.3.322)", r1.sdk === "0.3.322", JSON.stringify(r1));

  // 1. A turn on session s1 whose CLI ignores SIGTERM, and a one-shot whose CLI does not.
  h.send({ cmd: "turn", q: "q1", session: "s1", ignoreTerm: true });
  const cli1 = (await h.wait((e) => e.ev === "spawned" && e.q === "q1", "q1 spawned")).pid;
  h.send({ cmd: "turn", q: "q2" });
  const cli2 = (await h.wait((e) => e.ev === "spawned" && e.q === "q2", "q2 spawned")).pid;
  mkdirSync(join(home, "claude-mcp-config"), { recursive: true });
  writeFileSync(join(home, "claude-mcp-config", "left-by-gen-1.json"), "{}");

  process.kill(r1.pid, "SIGKILL");
  const cut = await h.wait((e) => e.ev === "turnError" && e.q === "q1", "q1 cut");
  check("kill -9 mid-turn: the turn is cut with the host's exit", cut.message === "Claude host stopped, signal 9; this turn was cut" && cut.gen === 1, JSON.stringify(cut));
  const r2 = await h.ready(2);
  check("the host restarts as the next generation", r2.pid !== r1.pid);
  check("MCP config files of the dead generation are deleted", !existsSync(join(home, "claude-mcp-config", "left-by-gen-1.json")));

  // 2. Sweep.
  check("sweep: the polite CLI got SIGTERM at once", await goneWithin(cli2, 2000));
  check("sweep: the CLI ignoring SIGTERM still waits out its grace", alive(cli1));

  // 3. Resume s1: its old CLI is killed before the new one opens.
  const from = h.events.length;
  h.send({ cmd: "turn", q: "q1-resumed", session: "s1" });
  const resumed = await h.wait((e) => e.ev === "spawned" && e.q === "q1-resumed", "resumed spawned", 20_000, from);
  check("resume kills the session's previous CLI first, then opens on the new host", !alive(cli1) && alive(resumed.pid), `old ${cli1} alive=${alive(cli1)}`);

  // 4. Crash loop: this host is the second generation, one crash already counted.
  let gen = 2;
  for (; gen <= 5; gen++) {
    const pid = (await h.ready(gen)).pid;
    process.kill(pid, "SIGKILL");
  }
  const down = await h.wait((e) => e.ev === "state" && e.state === "unavailable", "unavailable");
  check("five crashes in two minutes: Claude is unavailable", down.reason.startsWith("Claude is unavailable: the SDK host keeps failing"), down.reason);
  h.send({ cmd: "request", op: "host.ping", id: "after-down" });
  const refused = await h.wait((e) => e.ev === "result" && e.id === "after-down", "ping refused");
  check("…and every request answers that reason", !refused.ok && refused.error === down.reason);
  h.send({ cmd: "retry" });
  const r6 = await h.ready(6);
  check("retry starts it again", Boolean(r6.pid));

  // 5. Rust dies.
  h.send({ cmd: "turn", q: "q-last" });
  const cliLast = (await h.wait((e) => e.ev === "spawned" && e.q === "q-last", "q-last spawned")).pid;
  h.child.kill("SIGKILL");
  check("Rust gone: the host exits on stdin EOF", await goneWithin(r6.pid, 8000));
  check("…after closing its queries (CLI group ended)", await goneWithin(cliLast, 2000));
} catch (error) {
  failed++;
  console.error(`FAIL ${error.message}`);
  if (h.stderr.length) console.error(h.stderr.slice(-10).join("\n"));
} finally {
  h.child.kill("SIGKILL");
  rmSync(home, { recursive: true, force: true });
}
console.log(`p16-sdk-host-life: ${passed} passed, ${failed} failed`);
process.exit(failed ? 1 : 0);
