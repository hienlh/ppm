/**
 * Windows only, run with bun. The viewer's own transport (the code in src/web/remote-viewer, built from this branch)
 * against the REAL Console Host core in developer mode (phase 2, loopback, synthetic screen, no input injected):
 *   - `auth-tailscale` is accepted when the service offers it (ceiling and preference on, owner peer) and opens a full
 *     rights, passkey-less session that cannot ask for enrollment codes;
 *   - lowering the preference ends that session, and a new connection is not offered it again, nor does its resume
 *     ticket bring it back;
 *   - when it is NOT offered (preference passkey, a peer that is not the owner's, a passkey ceiling) the same message,
 *     sent by force, gets `bye{protocol}`.
 *   PPM_CONSOLE_HOST_EXE=<ppm-console-host.exe> bun tests/e2e/admin-unlock-real-service-protocol.ts <out>
 */
import assert from "node:assert/strict";
import { mkdtempSync, mkdirSync } from "node:fs";
import { join, resolve } from "node:path";
import { createServer } from "node:net";
import { ServiceTransport, type TransportState } from "../../src/web/remote-viewer/transport/service-transport";
import { memoryPinStore } from "../../src/web/remote-viewer/transport/service-key-pins";
import { startRealConsoleHost } from "./fixtures/real-console-host.mjs";

assert.equal(process.platform, "win32");
const exe = process.env.PPM_CONSOLE_HOST_EXE || assert.fail("PPM_CONSOLE_HOST_EXE required");
const out = resolve(process.argv[2] || assert.fail("out folder required"));
assert.match(out, /^D:[/\\]/i);
mkdirSync(out, { recursive: true });
const root = mkdtempSync(join(out, "real-"));
const freePort = () => new Promise<number>((r) => { const s = createServer(); s.listen(0, "127.0.0.1", () => { const p = (s.address() as any).port; s.close(() => r(p)); }); });
const sleep = (ms: number) => new Promise((r) => setTimeout(r, ms));
const check = (ok: unknown, label: string) => { assert.ok(ok, label); console.log("PASS " + label); };
const until = async (label: string, fn: () => unknown, ms = 15000) => { const end = Date.now() + ms; while (Date.now() < end) { if (await fn()) return; await sleep(50); } throw Error("Timed out: " + label); };

const hosts: Awaited<ReturnType<typeof startRealConsoleHost>>[] = [];
const viewers: ServiceTransport[] = [];
async function start(label: string, opts: { ceiling?: string; peer?: string }) {
  const port = await freePort();
  const h = await startRealConsoleHost({ exe, stateRoot: join(root, label), port, pipePrefix: `\\\\.\\pipe\\ppm382p3-${process.pid}-${label}`, ...opts });
  hosts.push(h);
  return { h, port };
}
function viewer(origin: string) {
  const log: { state: TransportState; detail: string | null }[] = [];
  let state: TransportState = "closed", detail: string | null = null, session: any = null;
  const t = new ServiceTransport(
    { path: "direct", pageOrigin: origin, url: origin.replace("http:", "ws:") + "/ws", pins: memoryPinStore(), socketFactory: (url) => new WebSocket(url, { headers: { Origin: origin } }) as any },
    { onState: (s, d) => { state = s; detail = d ?? null; log.push({ state: s, detail }); }, onSession: (s) => { session = s; } },
  );
  viewers.push(t);
  return { t, get state() { return state; }, get detail() { return detail; }, get session() { return session; }, log };
}
const waitIdle = (v: ReturnType<typeof viewer>) => until("the handshake", () => v.state === "needs-enroll" || v.state === "ready-to-scan");

try {
  // ---- offered ------------------------------------------------------------------------------------------------------
  const { h } = await start("owner", {});
  check(h.ready.adminUnlock?.ceiling === "tailscale-device", "the real core starts with the administrator's ceiling on and the preference on passkey");
  let v = viewer(h.origin);
  await v.t.connect(); await waitIdle(v);
  check(!v.t.deviceSignInOffered, "preference passkey: the challenge does not offer the passkey-less sign-in");
  v.t.close();

  const set = await h.control({ cmd: "admin-unlock", mode: "tailscale-device" });
  check(set.ok === true && set.adminUnlock?.effective === "tailscale-device", "the control pipe's admin-unlock answers with the setting in force");
  v = viewer(h.origin);
  await v.t.connect(); await waitIdle(v);
  check(v.t.deviceSignInOffered, "both switches on, owner peer: the challenge offers auth-tailscale");
  await v.t.signInAsDevice();
  await until("the session", () => v.state === "session");
  const s = v.session;
  check(s.auth === "tailscale-device" && s.passkeyId === null && s.capped === false, "auth-tailscale opens a full-rights session with no passkey id");
  check(s.caps.enrollCode === false, "a device session cannot ask for enrollment codes (no Add a device)");
  check(typeof s.device === "string" || s.device === null, "the session names the device or says none");
  await sleep(500); // the service sends a resume ticket right after the session

  // ---- lowering ends it; nothing brings it back ------------------------------------------------------------------------
  const low = await h.control({ cmd: "admin-unlock", mode: "passkey" });
  check(low.ok === true && low.endedSession === true && low.adminUnlock?.effective === "passkey", "lowering the preference answers endedSession:true");
  await until("the session ends", () => v.state === "closed");
  check(v.detail === "replaced" || v.log.some((e) => e.detail === "replaced"), "the viewer is told bye{replaced}");
  await v.t.connect(); // the viewer's own next attempt: a resume with its ticket, else a fresh handshake
  await sleep(1500);
  check(v.state !== "session", "after lowering, reconnecting (resume ticket included) does not open a session");
  check(!v.t.deviceSignInOffered, "after lowering, a new challenge no longer offers it");
  v.t.close();

  // ---- forced when not offered -------------------------------------------------------------------------------------
  const forced = async (label: string, host: { origin: string }) => {
    const x = viewer(host.origin);
    await x.t.connect(); await waitIdle(x);
    check(!x.t.deviceSignInOffered, `${label}: not offered`);
    await (x.t as any).sendPre({ t: "auth-tailscale" });
    await until(`${label}: closed`, () => x.state === "closed");
    check(x.detail === "protocol" || x.log.some((e) => e.detail === "protocol"), `${label}: auth-tailscale sent anyway is answered bye{protocol}`);
    x.t.close();
  };
  await forced("preference passkey", h);
  const other = (await start("other", { peer: "other" })).h;
  await other.control({ cmd: "admin-unlock", mode: "tailscale-device" });
  await forced("a peer that is not the owner's", other);
  const low2 = (await start("lowceiling", { ceiling: "passkey" })).h;
  const above = await low2.control({ cmd: "admin-unlock", mode: "tailscale-device" });
  check(above.ok === false && /administrator must first run update\.ps1 -AdminUnlock/.test(String(above.error)), "under a passkey ceiling the service refuses to store a preference above it");
  await forced("a passkey ceiling", low2);
  console.log("done");
} finally {
  for (const t of viewers) try { t.close(); } catch { /* closed */ }
  for (const h of hosts) h.stop();
  await sleep(1800);
}
