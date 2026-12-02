/**
 * PPM's relay against the real Console Host, in its developer mode (no service, no SYSTEM,
 * input printed instead of injected; see the service's PROTOCOL.md, "Developer mode"). Windows
 * only, because the service is.
 *
 * A real PPM server (`fixtures/console-host-ppm-server.ts`, isolated PPM_HOME and home, auth on
 * with a throwaway token) is pointed at the service's relay pipe, and a WebSocket client takes
 * the browser's place:
 *   1. a relay `hello` with a real P-256 key reaches the service through PPM and its `challenge`
 *      comes back unchanged (a 32-byte nonce, the service's keys, no rpId on the relay);
 *   2. a `hello` claiming the direct door is refused by the service itself, through PPM;
 *   3. without PPM's token there is no relay at all.
 * The passkey and sealed-channel half of a session needs the shared viewer's transport and runs
 * once that is merged.
 *
 *   PPM_CONSOLE_HOST_DEV_BIN=<path to ppm-console-host-spike.exe> bun tests/e2e/console-host-relay-dev-binary-e2e.ts
 */
import { mkdtempSync, mkdirSync } from "node:fs";
import { createServer } from "node:net";
import { homedir, tmpdir } from "node:os";
import { join } from "node:path";
import { randomBytes } from "node:crypto";

const bin = process.env.PPM_CONSOLE_HOST_DEV_BIN;
if (process.platform !== "win32" || !bin) throw new Error("Windows only; set PPM_CONSOLE_HOST_DEV_BIN to the service binary");

const freePort = () => new Promise<number>((done) => {
  const s = createServer();
  s.listen(0, "127.0.0.1", () => { const p = (s.address() as { port: number }).port; s.close(() => done(p)); });
});
const results: string[] = [];
const pass = (name: string) => { results.push(name); console.log(`PASS ${name}`); };
function check(cond: unknown, what: string): asserts cond { if (!cond) throw new Error(`check failed: ${what}`); }

const sandbox = mkdtempSync(join(tmpdir(), "ppm-ch-dev-"));
const ppmHome = join(sandbox, "ppm"), home = join(sandbox, "home"), state = join(sandbox, "state");
for (const d of [ppmHome, home, state]) mkdirSync(d);
const pipePrefix = String.raw`\\.\pipe\ppm-e2e-ch-` + `${process.pid}`;
const devPort = await freePort(), apiPort = await freePort();
const token = randomBytes(24).toString("hex");

// ---- The service, developer mode --------------------------------------------------------
const service = Bun.spawn([bin, "dev", "--state", state, "--port", String(devPort), "--pipe", `${pipePrefix}-relay`], {
  stdin: "pipe", stdout: "pipe", stderr: "pipe", windowsHide: true,
});
const serviceEvents: Array<Record<string, unknown>> = [];
let firstEvent!: (e: Record<string, unknown>) => void;
const ready = new Promise<Record<string, unknown>>((r) => { firstEvent = r; });
void (async () => {
  let buf = "";
  const dec = new TextDecoder();
  for await (const chunk of service.stdout) {
    buf += dec.decode(chunk);
    let nl: number;
    while ((nl = buf.indexOf("\n")) >= 0) {
      const line = buf.slice(0, nl).trim();
      buf = buf.slice(nl + 1);
      if (!line) continue;
      try {
        const e = JSON.parse(line) as Record<string, unknown>;
        serviceEvents.push(e);
        if (e.event === "ready") firstEvent(e);
      } catch { /* a non-JSON line */ }
    }
  }
})();

// ---- PPM ---------------------------------------------------------------------------------
const ppm = Bun.spawn(["bun", "tests/e2e/fixtures/console-host-ppm-server.ts"], {
  cwd: join(import.meta.dir, "../.."),
  env: {
    ...process.env, PPM_HOME: ppmHome, HOME: home, USERPROFILE: home, PPM_HTML_TEST_REAL_HOME: homedir(),
    PPM_HTML_TEST_PORT: String(apiPort), PPM_CH_TEST_TOKEN: token, PPM_CH_EXTERNAL_PIPES: pipePrefix,
    PPM_ALLOW_PROD_DB: "",
  },
  stdout: "pipe", stderr: "pipe", windowsHide: true,
});
console.log(`service pid ${service.pid}, PPM pid ${ppm.pid}`);

type Frame = { kind: number; json: Record<string, unknown> | null; bytes: number };
function relay(q: string): Promise<{ ws: WebSocket; frames: Frame[]; opened: boolean; closed: Promise<number> }> {
  return new Promise((resolve) => {
    const ws = new WebSocket(`ws://127.0.0.1:${apiPort}/ws/console-host-relay${q}`);
    ws.binaryType = "arraybuffer";
    const frames: Frame[] = [];
    let closedResolve!: (code: number) => void;
    const closed = new Promise<number>((r) => { closedResolve = r; });
    ws.onmessage = (e) => {
      const b = new Uint8Array(e.data as ArrayBuffer);
      let json: Record<string, unknown> | null = null;
      if (b[0] === 0x01) { try { json = JSON.parse(new TextDecoder().decode(b.subarray(1))); } catch { /* not JSON */ } }
      frames.push({ kind: b[0]!, json, bytes: b.length });
    };
    ws.onclose = (e) => closedResolve(e.code);
    ws.onopen = () => resolve({ ws, frames, opened: true, closed });
    ws.onerror = () => resolve({ ws, frames, opened: false, closed });
  });
}
const b64url = (b: Uint8Array) => Buffer.from(b).toString("base64url");
async function hello(path: "relay" | "direct"): Promise<Uint8Array> {
  const kp = await crypto.subtle.generateKey({ name: "ECDH", namedCurve: "P-256" }, true, ["deriveBits"]);
  const raw = new Uint8Array(await crypto.subtle.exportKey("raw", kp.publicKey));
  const body = new TextEncoder().encode(JSON.stringify({ t: "hello", v: 1, path, clientEph: b64url(raw) }));
  const frame = new Uint8Array(1 + body.length);
  frame[0] = 0x01;
  frame.set(body, 1);
  return frame;
}
const until = async (cond: () => boolean, ms: number) => {
  for (const t = Date.now(); !cond(); await Bun.sleep(20)) if (Date.now() - t > ms) return false;
  return true;
};

let failed = false;
try {
  const r = await Promise.race([ready, Bun.sleep(15_000).then(() => null)]);
  check(r, "the service printed its ready line");
  check(r.pipe === `${pipePrefix}-relay`, `service relay pipe ${String(r.pipe)}`);
  pass(`service up in developer mode: rpId ${String(r.rpId)}, relay pipe ${String(r.pipe)}`);
  for (let i = 0; i < 120; i++) {
    try { if ((await fetch(`http://127.0.0.1:${apiPort}/api/health`)).ok) break; } catch { /* not yet */ }
    await Bun.sleep(250);
  }

  const noToken = await relay("");
  check(!noToken.opened, "no token, no relay");
  pass("without PPM's token the relay does not open");

  const a = await relay(`?token=${token}`);
  check(a.opened, "relay opened with the token");
  a.ws.send(await hello("relay"));
  check(await until(() => a.frames.length > 0, 5_000), "an answer through the relay");
  const ch = a.frames[0]!;
  check(ch.kind === 0x01 && ch.json?.t === "challenge", `first answer ${JSON.stringify(ch.json)}`);
  const nonce = Buffer.from(String(ch.json.nonce), "base64url");
  check(nonce.length === 32, `nonce ${nonce.length} bytes`);
  // On the relay the service names no rpId or origin: each relay passkey keeps its own.
  check(ch.json.rpId === null && ch.json.origin === null, `rpId ${String(ch.json.rpId)}, origin ${String(ch.json.origin)}`);
  check(typeof ch.json.serviceStatic === "string" && typeof ch.json.serviceEph === "string" && typeof ch.json.staticSig === "string", "keys and signature present");
  pass(`relay hello → the service's challenge, unchanged through PPM (${ch.bytes} bytes, 32-byte nonce, no rpId/origin as the relay requires)`);
  a.ws.close();
  await a.closed;

  const d = await relay(`?token=${token}`);
  d.ws.send(await hello("direct"));
  const code = await Promise.race([d.closed, Bun.sleep(8_000).then(() => -1)]);
  const bye = d.frames.find((f) => f.json?.t === "bye");
  check(code !== -1, "the service ended a hello claiming the other door");
  check(!d.frames.some((f) => f.json?.t === "challenge"), "no challenge for the wrong door");
  pass(`a hello claiming the direct door is refused by the service through PPM (${bye ? `bye ${String(bye.json?.reason)}` : "closed"}, close ${code})`);

  const errors = serviceEvents.filter((e) => e.event === "error");
  console.log(`service events: ${serviceEvents.length} (${errors.length} error)`);
  for (const e of errors) console.log(`  service error: ${String(e.line)}`);
} catch (e) {
  failed = true;
  console.error("FAIL", e);
} finally {
  try { service.stdin.write("quit\n"); service.stdin.end(); } catch { /* gone */ }
  try { await fetch(`http://127.0.0.1:${apiPort}/__html-test/shutdown`, { method: "POST" }); } catch { /* gone */ }
  await Promise.race([Promise.all([service.exited, ppm.exited]), Bun.sleep(5_000)]);
  for (const p of [service, ppm]) if (p.exitCode === null) { p.kill(); console.log(`killed pid ${p.pid}`); }
  console.log(`service exit ${service.exitCode}, PPM exit ${ppm.exitCode}`);
  if (failed) console.log(`PPM log tail:\n${(await new Response(ppm.stderr).text()).slice(-2000)}`);
  console.log(`${results.length} checks passed`);
  process.exit(failed ? 1 : 0);
}
