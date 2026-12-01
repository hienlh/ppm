/**
 * PPM's reading of the Console Host control pipe and its record of how openings went, against
 * a stand-in service on a real local pipe.
 */
import { afterEach, describe, expect, test } from "bun:test";
import net from "node:net";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { controlRequest } from "../../../src/services/console-host/console-host-control-client.ts";
import {
  getConsoleHostStatus,
  reduceStatus,
  safeDirectOrigin,
  turnConsoleHostOff,
} from "../../../src/services/console-host/console-host-status.ts";
import { readPathStats, recordPathUsed } from "../../../src/services/console-host/console-host-path-stats.ts";
import { consoleHostPipes, isConsoleHostTestRun } from "../../../src/services/console-host/console-host-pipes.ts";

let seq = 0;
const pipePath = () => {
  const id = `${process.pid}-${Date.now()}-${seq++}`;
  return process.platform === "win32" ? String.raw`\\.\pipe\ppm-test-console-host-control-` + id : join(tmpdir(), `ppm-chc-${id}.sock`);
};

const cleanups: Array<() => void> = [];
afterEach(() => { while (cleanups.length) cleanups.pop()!(); });

/** A control pipe that answers each command from a table; records what it was asked. */
async function fakeControl(answers: Record<string, string | null>): Promise<{ path: string; asked: string[] }> {
  const path = pipePath();
  const asked: string[] = [];
  const server = net.createServer((c) => {
    let buf = "";
    c.on("data", (d) => {
      buf += d.toString();
      const nl = buf.indexOf("\n");
      if (nl < 0) return;
      const req = JSON.parse(buf.slice(0, nl)) as { cmd: string };
      asked.push(req.cmd);
      const a = answers[req.cmd];
      if (a === null) return; // never answers
      c.end(`${a ?? "{\"error\":\"unknown\"}"}\n`);
    });
    c.on("error", () => {});
  });
  await new Promise<void>((r) => server.listen(path, r));
  cleanups.push(() => server.close());
  return { path, asked };
}

describe("control client", () => {
  test("sends one JSON line and returns the answer", async () => {
    const svc = await fakeControl({ hello: "{\"ok\":true,\"coreVersion\":\"1.0.0\"}" });
    const r = await controlRequest("hello", {}, { pipePath: svc.path });
    expect(r).toEqual({ ok: true, answer: { ok: true, coreVersion: "1.0.0" } });
    expect(svc.asked).toEqual(["hello"]);
  });
  test("no pipe means the service is absent", async () => {
    expect(await controlRequest("hello", {}, { pipePath: pipePath() })).toEqual({ ok: false, reason: "absent" });
  });
  test("a service that never answers times out", async () => {
    const svc = await fakeControl({ hello: null });
    const r = await controlRequest("hello", {}, { pipePath: svc.path, timeoutMs: 200 });
    expect(r).toEqual({ ok: false, reason: "timeout" });
  });
  test("an answer that is not a JSON object is rejected", async () => {
    const svc = await fakeControl({ hello: "[1,2]" });
    const r = await controlRequest("hello", {}, { pipePath: svc.path });
    expect(r.ok).toBe(false);
  });
});

describe("status", () => {
  test("hello + status become what Settings shows", async () => {
    const svc = await fakeControl({
      // The control pipe's documented answers.
      hello: JSON.stringify({ ok: true, coreVersion: "1.0.0", uiVersion: "1.0.3", protocolVersion: 1, minProtocol: 1, relay: true }),
      status: JSON.stringify({
        ok: true, mode: "test", expiresAt: 1764633600000, runEndsAt: null,
        direct: { listening: true, url: "https://hien-pc.tail1.ts.net:8444" },
        relay: { enabled: true, pipe: "\\\\.\\pipe\\ProtectedPrefix\\Administrators\\ppm-console-host-relay" },
        session: { path: "relay", since: 1764572400000 }, lockout: { direct: false, relay: false },
      }),
    });
    expect(await getConsoleHostStatus({ pipePath: svc.path })).toEqual({
      supported: true, service: "on", coreVersion: "1.0.0", uiVersion: "1.0.3", protocolVersion: 1, relayEnabled: true,
      directOrigin: "https://hien-pc.tail1.ts.net:8444", directListening: true, mode: "test", expiresAt: 1764633600000,
      session: { path: "relay", since: 1764572400000 }, lockout: { direct: false, relay: false },
    });
  });
  test("a refusal from the service is an error, without its words", async () => {
    const svc = await fakeControl({ hello: JSON.stringify({ ok: false, error: "<b>anything</b>" }) });
    const s = await getConsoleHostStatus({ pipePath: svc.path });
    expect(s.service).toBe("error");
    expect(s.error).not.toContain("anything");
  });
  test("the service's own address and its lockout are passed on, read-only", () => {
    const s = reduceStatus({}, { tunnel: { hostname: "PC.Example.com", rights: "user" }, lockout: { direct: false, relay: false, tunnel: true } });
    expect(s.tunnel).toEqual({ hostname: "pc.example.com", rights: "user" });
    expect(s.lockout).toEqual({ direct: false, relay: false, tunnel: true });
    expect(reduceStatus({}, { tunnel: null }).tunnel).toBeUndefined();
    expect(reduceStatus({}, { tunnel: { hostname: "evil.com/x", rights: "user" } }).tunnel).toBeUndefined();
    expect(reduceStatus({}, { tunnel: { hostname: "pc.example.com", rights: "admin" } }).tunnel).toBeUndefined();
    // An older service has no tunnel door: its lockout carries two doors only.
    expect(reduceStatus({}, { lockout: { direct: true, relay: false } }).lockout).toEqual({ direct: true, relay: false });
  });
  test("a null uiVersion and no session are simply absent", () => {
    const s = reduceStatus({ ok: true, coreVersion: "1.0.0", uiVersion: null }, { ok: true, session: null, direct: { listening: false, url: null } });
    expect(s.uiVersion).toBeUndefined();
    expect(s.session).toBeUndefined();
    expect(s.directOrigin).toBeUndefined();
    expect(s.directListening).toBe(false);
  });
  test("no pipe reports absent; a silent service reports an error", async () => {
    expect((await getConsoleHostStatus({ pipePath: pipePath() })).service).toBe("absent");
    const svc = await fakeControl({ hello: null });
    expect((await getConsoleHostStatus({ pipePath: svc.path, timeoutMs: 200 })).service).toBe("error");
  });
  test("fields of the wrong type or size are dropped, not passed on", () => {
    const s = reduceStatus(
      { coreVersion: 7, uiVersion: "x".repeat(65), protocolVersion: 1.5, relay: "yes" },
      { mode: "forever", relay: { enabled: "yes" }, session: { path: "elsewhere", since: 1 }, lockout: { direct: 1, relay: true }, expiresAt: -5 },
    );
    expect(s.coreVersion).toBeUndefined();
    expect(s.uiVersion).toBeUndefined();
    expect(s.protocolVersion).toBeUndefined();
    expect(s.relayEnabled).toBeUndefined();
    expect(s.mode).toBeUndefined();
    expect(s.session).toBeUndefined();
    expect(s.lockout).toBeUndefined();
    expect(s.expiresAt).toBeUndefined();
  });
  test("only a bare https origin is accepted as the service's address", () => {
    expect(safeDirectOrigin("https://hien-pc.tail1.ts.net:8444")).toBe("https://hien-pc.tail1.ts.net:8444");
    expect(safeDirectOrigin("https://hien-pc.tail1.ts.net:8444/")).toBe("https://hien-pc.tail1.ts.net:8444");
    expect(safeDirectOrigin("http://hien-pc.tail1.ts.net:8444")).toBeUndefined();
    expect(safeDirectOrigin("https://evil.example/path")).toBeUndefined();
    expect(safeDirectOrigin("https://u:p@host:8444")).toBeUndefined();
    expect(safeDirectOrigin("javascript:alert(1)")).toBeUndefined();
  });
  test("off is sent to the service and reported", async () => {
    const svc = await fakeControl({ off: "{\"ok\":true}" });
    expect(await turnConsoleHostOff({ pipePath: svc.path })).toEqual({ ok: true });
    expect(svc.asked).toEqual(["off"]);
    expect((await turnConsoleHostOff({ pipePath: pipePath() })).ok).toBe(false);
  });
});

describe("pipe locations", () => {
  test("only Windows has a service unless a stand-in is named", () => {
    expect(consoleHostPipes({}, "linux", false).supported).toBe(false);
    expect(consoleHostPipes({}, "win32")).toEqual({
      supported: true,
      relay: String.raw`\\.\pipe\ProtectedPrefix\Administrators\ppm-console-host-relay`,
      control: String.raw`\\.\pipe\ProtectedPrefix\Administrators\ppm-console-host-control`,
    });
    expect(consoleHostPipes({ PPM_CONSOLE_HOST_TEST_PIPES: "/tmp/x" }, "linux", true)).toEqual({ supported: true, relay: "/tmp/x-relay", control: "/tmp/x-control" });
  });
  test("outside a test run the stand-in pipes are ignored: the protected names are used", () => {
    const real = consoleHostPipes({ PPM_CONSOLE_HOST_TEST_PIPES: String.raw`\\.\pipe\anyone-can-make-this` }, "win32", false);
    expect(real.relay).toBe(String.raw`\\.\pipe\ProtectedPrefix\Administrators\ppm-console-host-relay`);
    expect(real.control).toBe(String.raw`\\.\pipe\ProtectedPrefix\Administrators\ppm-console-host-control`);
    // Nor does it make a Linux or macOS machine look like it has a service.
    expect(consoleHostPipes({ PPM_CONSOLE_HOST_TEST_PIPES: "/tmp/x" }, "linux", false).supported).toBe(false);
  });
  test("a test run is NODE_ENV=test from source, never a release binary", () => {
    expect(isConsoleHostTestRun({ NODE_ENV: "test" }, false)).toBe(true);
    expect(isConsoleHostTestRun({ NODE_ENV: "test" }, true)).toBe(false);
    expect(isConsoleHostTestRun({}, false)).toBe(false);
    expect(isConsoleHostTestRun({ NODE_ENV: "production" }, false)).toBe(false);
  });
});

describe("path counter", () => {
  test("counts each opening and the fallbacks to the old path", () => {
    const before = readPathStats();
    recordPathUsed("relay", undefined, false);
    const after = recordPathUsed("legacy", "service not installed", true, new Date("2026-12-01T08:00:00Z"));
    expect(after.counts.relay).toBe(before.counts.relay + 1);
    expect(after.counts.legacy).toBe(before.counts.legacy + 1);
    expect(after.fallbacks).toBe(before.fallbacks + 1);
    expect(after.last).toEqual({ path: "legacy", at: "2026-12-01T08:00:00.000Z", reason: "service not installed" });
    expect(readPathStats()).toEqual(after);
  });
});
