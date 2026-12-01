// Waiting for memory, end to end, against a disposable API server
// (tests/e2e/fixtures/memory-wait-server.ts) whose Claude provider is scripted and calls the real
// `memory_wait` tool on `/api/sessions-mcp`, and whose memory guard takes its readings from the
// test instead of the machine. Covers: a chat recording a wait and ending its turn (a), its CLI
// released on the next reading although memory is above the warn threshold (b), the oldest waiting
// chat woken with PPM's message once enough is free, its note handed back, while the second
// waiter is held back by the wake spacing (c), a woken chat not released again by the next reading
// (d), a wait asked for memory that is already free (e), and cancelling a wait (f). No browser,
// no live credentials, no real PPM data.
//
// Run it in the capped e2e image (Bun for the fixture, Node 20 for this script; see tests/e2e/docker/):
//
//   docker run --rm --cpus=4 --memory=6g --ulimit core=0 -v <repo>:/app:ro -v ppm-e2e-nm:/app/node_modules \
//     -v <out>:/out -w /app -e IS_SANDBOX=1 -e PPM_MW_ARTIFACTS=/out -e NODE_OPTIONS=--max-old-space-size=4096 \
//     ppm-e2e-chromium:latest sh -c 'bun install --frozen-lockfile && node tests/e2e/memory-wait-e2e.mjs'
//
// PPM_MW_ARTIFACTS=<dir> keeps the fixture's log and the results.
import { spawn } from "node:child_process";
import { mkdtemp, mkdir, writeFile } from "node:fs/promises";
import { tmpdir, homedir } from "node:os";
import { join, resolve } from "node:path";
import { createServer } from "node:net";

const sandbox = await mkdtemp(join(tmpdir(), "ppm-mw-e2e-"));
const artifacts = process.env.PPM_MW_ARTIFACTS ? resolve(process.env.PPM_MW_ARTIFACTS) : join(sandbox, "artifacts");
const ppm = join(sandbox, "ppm"), home = join(sandbox, "home"), projects = join(sandbox, "projects");
await Promise.all([artifacts, ppm, home, projects].map((p) => mkdir(p, { recursive: true })));

const listener = createServer(); await new Promise((r) => listener.listen(0, "127.0.0.1", r));
const port = listener.address().port; await new Promise((r) => listener.close(r));
const web = `http://127.0.0.1:${port}`;
const env = {
  ...process.env, PPM_HOME: ppm, HOME: home, USERPROFILE: home, PPM_HTML_TEST_REAL_HOME: homedir(),
  PPM_HTML_TEST_PORT: String(port), PPM_MW_PROJECTS: projects,
};
delete env.PPM_ALLOW_PROD_DB;

let serverLog = "";
const fixture = spawn("bun", ["tests/e2e/fixtures/memory-wait-server.ts"], { env, cwd: process.cwd(), stdio: ["ignore", "pipe", "pipe"] });
fixture.stdout.on("data", (s) => serverLog += s); fixture.stderr.on("data", (s) => serverLog += s);
console.log(`fixture server started, pid ${fixture.pid}, port ${port}`);

const results = [];
const started = Date.now();
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
async function api(path, init) {
  const res = await fetch(`${web}${path}`, { ...init, headers: { "Content-Type": "application/json", Connection: "close", ...(init?.headers ?? {}) } });
  const text = await res.text();
  let body; try { body = JSON.parse(text); } catch { body = text; }
  if (!res.ok) throw new Error(`${init?.method ?? "GET"} ${path} → ${res.status}: ${text.slice(0, 300)}`);
  return body;
}
const post = (path, body) => api(path, { method: "POST", body: JSON.stringify(body) });
async function until(what, probe, timeout = 20000, every = 150) {
  const end = Date.now() + timeout;
  let last;
  for (;;) {
    try { last = await probe(); if (last) return last; } catch (e) { last = e; }
    if (Date.now() > end) throw new Error(`timed out waiting for ${what}${last instanceof Error ? `: ${last.message}` : ""}`);
    await sleep(every);
  }
}
function check(name, ok, detail = "") {
  results.push({ name, passed: !!ok, detail });
  console.log(`${ok ? "PASS" : "FAIL"} ${name}${detail ? ` — ${detail}` : ""}`);
}
const state = (id) => api(`/__mw-test/state?sessionId=${encodeURIComponent(id)}`);
const pulse = (freeGB) => post("/__mw-test/pulse", { freeGB });
const plan = (key, ...steps) => post("/__mw-test/plan", { key, plans: steps.map((s) => ({ steps: s })) });
async function newChat(title) {
  const created = await post("/api/project/alpha/chat/sessions", { providerId: "claude", title });
  return created.data.id;
}
/** The chat's `n`-th turn has ended, with its memory_wait calls answered. */
const turnsEnded = (id, n) => until(`${n} turn(s) of ${id} ended`, async () => {
  const s = await state(id);
  return s.turns.length >= n && s.live?.phase === "idle" && s.calls.every((c) => c.text !== undefined) ? s : null;
});
const answerOf = (call) => { try { return JSON.parse(call.text); } catch { return null; } };

try {
  await until("fixture healthy", async () => (await fetch(`${web}/api/health`, { headers: { Connection: "close" } })).ok, 90000, 300);
  const { alpha } = await api("/__mw-test/project");
  await post("/api/projects", { name: "alpha", path: alpha });

  // (a) Two chats need more memory than there is, record a wait each and end their turn.
  const A = await newChat("Release build");
  const B = await newChat("Nightly e2e");
  await plan(A, [{ call: "memory_wait", args: { free_gb: 400, note: "run the e2e suite" } }, { say: "Waiting for memory; ending my turn." }],
    [{ say: "Memory is back; running the suite now." }]);
  await plan(B, [{ call: "memory_wait", args: { free_gb: 400 } }, { say: "Waiting too." }],
    [{ call: "memory_wait", args: { free_gb: 0 } }, { say: "Not waiting any more." }]);
  await post("/__mw-test/send", { sessionId: A, text: "Run the heavy e2e suite once memory allows." });
  const a1 = await turnsEnded(A, 1);
  await sleep(50); // B's wait is the younger one.
  await post("/__mw-test/send", { sessionId: B, text: "Run the nightly e2e." });
  const b1 = await turnsEnded(B, 1);
  const aCall = answerOf(a1.calls.find((c) => c.tool === "memory_wait"));
  check("(a) memory_wait answers waiting and tells the chat to end its turn",
    aCall?.status === "waiting" && aCall?.free_gb === 400 && /End your turn now/.test(aCall?.message ?? ""), JSON.stringify(aCall));
  check("(a) the wait is recorded for the calling chat, with its note, and kept on disk",
    a1.wait?.freeGB === 400 && a1.wait?.note === "run the e2e suite" && a1.waitsFile && b1.wait?.freeGB === 400,
    JSON.stringify({ a: a1.wait, b: b1.wait, file: a1.waitsFile }));
  check("(a) both chats still hold their process before any reading", a1.hasProcess && b1.hasProcess);

  // (b) A reading above the warn threshold (no pressure): a waiting chat is released all the same.
  await pulse(30);
  const released = await until("both waiting chats released", async () => {
    const [sa, sb] = await Promise.all([state(A), state(B)]);
    return !sa.hasProcess && !sb.hasProcess ? { sa, sb } : null;
  }, 10000);
  check("(b) a waiting chat's process is released on the next reading, whatever the pressure",
    !released.sa.hasProcess && !released.sb.hasProcess);
  check("(b) releasing does not end the wait or start a turn",
    released.sa.wait?.freeGB === 400 && released.sb.wait?.freeGB === 400 && released.sa.turns.length === 1 && released.sb.turns.length === 1);
  const logged = await until("the release in the log", async () => /released subprocess \(memory_wait\)/.test(serverLog), 5000).catch(() => false);
  check("(b) the release is logged with its own reason", logged);

  // (c) Enough memory: the oldest waiter is woken with PPM's message; the other one waits its turn.
  await pulse(450);
  const a2 = await turnsEnded(A, 2);
  const wake = a2.turns[1]?.content ?? "";
  check("(c) the oldest waiting chat is woken with PPM's message", wake.startsWith("[PPM] Memory is back"), wake.slice(0, 160));
  check("(c) the wake message names the amount and hands the note back",
    /wake you at 400 GB free/.test(wake) && /Your note: run the e2e suite/.test(wake));
  check("(c) the woken chat's wait is gone and it has a process again", a2.wait === null && a2.hasProcess);
  await pulse(450);
  await sleep(1500);
  const b2 = await state(B);
  check("(c) the second waiter is not woken inside the wake spacing", b2.turns.length === 1 && b2.wait?.freeGB === 400,
    JSON.stringify({ turns: b2.turns.length, wait: b2.wait }));

  // (d) The chat just woken is not released by the readings that follow it.
  await pulse(12);
  await sleep(1000);
  check("(d) a chat woken a moment ago keeps its process through the next readings", (await state(A)).hasProcess);

  // (e) Asking for memory that is already free sets no wait.
  const C = await newChat("Quick check");
  await plan(C, [{ call: "memory_wait", args: { free_gb: 1 } }, { say: "Going on." }]);
  await post("/__mw-test/send", { sessionId: C, text: "Run the unit tests." });
  const c1 = await turnsEnded(C, 1);
  const cCall = answerOf(c1.calls.find((c) => c.tool === "memory_wait"));
  check("(e) memory already free answers free_now and records nothing", cCall?.status === "free_now" && c1.wait === null, JSON.stringify(cCall));

  // (f) A message to a waiting chat starts a turn; the chat cancels its wait.
  await post("/__mw-test/send", { sessionId: B, text: "Skip the e2e tonight." });
  const b3 = await turnsEnded(B, 2);
  const cancel = answerOf(b3.calls.filter((c) => c.tool === "memory_wait").at(-1));
  check("(f) free_gb 0 cancels the chat's wait", cancel?.status === "cancelled" && b3.wait === null, JSON.stringify(cancel));
  await pulse(450);
  await sleep(1000);
  check("(f) a cancelled wait is never woken", (await state(B)).turns.length === 2);
} catch (error) {
  check("run", false, String(error?.stack ?? error));
} finally {
  if (fixture.exitCode === null) {
    const exited = new Promise((r) => fixture.once("exit", r));
    fixture.kill("SIGTERM");
    await Promise.race([exited, sleep(10000)]);
    if (fixture.exitCode === null) fixture.kill("SIGKILL");
  }
  console.log(`fixture server pid ${fixture.pid} stopped (exit ${fixture.exitCode ?? fixture.signalCode})`);
  await writeFile(join(artifacts, "server.log"), serverLog);
  await writeFile(join(artifacts, "results.json"), JSON.stringify(results, null, 2));
  const failed = results.filter((r) => !r.passed);
  if (failed.length) process.exitCode = 1;
  console.log(`${results.length - failed.length} passed, ${failed.length} failed in ${Math.round((Date.now() - started) / 1000)} s; artifacts in ${artifacts}`);
}
