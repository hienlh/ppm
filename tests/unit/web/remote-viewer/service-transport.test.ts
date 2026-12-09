/**
 * `ServiceTransport` end to end against the TypeScript console host, over an in-memory socket
 * pair: enrolment with a code, a passkey scan, view-only until control is turned on, the relay's
 * limits, resume without a scan, a replaced key, and a wrong code.
 */
import { afterEach, describe, expect, test } from "bun:test";
import { ServiceTransport, type SocketLike, type TransportState } from "../../../../src/web/remote-viewer/transport/service-transport";
import { memoryPinStore } from "../../../../src/web/remote-viewer/transport/service-key-pins";
import type { EnrollCodeChallengeMsg } from "../../../../src/web/remote-viewer/transport/service-protocol";
import type { Bytes, Path, ServiceMsg, SessionMsg } from "../../../../src/web/remote-viewer/transport/sealed-channel-format";
import { MockConsoleHost } from "../../../e2e/fixtures/console-host-viewer-mock/mock-console-host";
import { SoftwareAuthenticator } from "../../../e2e/fixtures/console-host-viewer-mock/software-authenticator";

const DIRECT_ORIGIN = "https://mock-pc.tail0000.ts.net:8444";
const RELAY_ORIGIN = "https://ppm.example.com";
const TUNNEL_ORIGIN = "https://pc.owner.example";
const tick = (ms = 0) => new Promise((r) => setTimeout(r, ms));

async function until(cond: () => boolean, ms = 3000): Promise<void> {
  const end = Date.now() + ms;
  while (!cond()) {
    if (Date.now() > end) throw new Error("timed out");
    await tick(5);
  }
}

/** A socket factory wiring the viewer straight into the mock host's door for `path`. */
function wire(host: MockConsoleHost, path: Path) {
  const sockets: SocketLike[] = [];
  const factory = () => {
    let peer: { receive: (d: Bytes) => void; dropped: () => void } | null = null;
    const client: SocketLike = {
      binaryType: "arraybuffer", readyState: 0,
      send: (data) => { const copy = data.slice(); queueMicrotask(() => peer?.receive(copy)); },
      close: () => { if (client.readyState === 3) return; client.readyState = 3; peer?.dropped(); queueMicrotask(() => client.onclose?.({})); },
      onopen: null, onmessage: null, onclose: null, onerror: null,
    };
    peer = host.accept({
      send: (data) => { const buf = data.slice().buffer; queueMicrotask(() => client.onmessage?.({ data: buf })); },
      close: () => { if (client.readyState !== 3) { client.readyState = 3; queueMicrotask(() => client.onclose?.({})); } },
    }, path);
    queueMicrotask(() => { client.readyState = 1; client.onopen?.({}); });
    sockets.push(client);
    return client;
  };
  return { factory, sockets };
}

let transports: ServiceTransport[] = [];
afterEach(() => { for (const t of transports) t.close(); transports = []; });

async function setup(path: Path, opts: { code?: string; relayConfirm?: boolean; cursor?: boolean; tunnelFull?: boolean; audio?: boolean } = {}) {
  const host = await new MockConsoleHost({
    directRpId: "mock-pc.tail0000.ts.net", directOrigin: DIRECT_ORIGIN,
    enrollCodes: { [path]: opts.code ?? "7K3M-9QXR-2ABP" },
    pictures: [{ codec: "jpeg", key: true, data: new Uint8Array([0xff, 0xd8, 0xff, 0xd9]) }],
    width: 640, height: 360, fps: 50, relayConfirm: opts.relayConfirm, cursor: opts.cursor,
    tunnelRpId: new URL(TUNNEL_ORIGIN).hostname, tunnelOrigin: TUNNEL_ORIGIN, tunnelFull: opts.tunnelFull, audio: opts.audio,
  }).init();
  const pageOrigin = path === "direct" ? DIRECT_ORIGIN : path === "tunnel" ? TUNNEL_ORIGIN : RELAY_ORIGIN;
  const auth = await new SoftwareAuthenticator(pageOrigin).init();
  const pins = memoryPinStore();
  const states: TransportState[] = [];
  const messages: ServiceMsg[] = [];
  let session: SessionMsg | null = null;
  let videos = 0;
  let closedWith: string | null = null;
  const rtts: number[] = [];
  const { factory, sockets } = wire(host, path);
  const make = () => {
    const t = new ServiceTransport(
      { url: "mock://", path, pageOrigin, pins, socketFactory: factory, signer: auth.sign, creator: auth.create },
      {
        onState: (s) => states.push(s), onSession: (s) => { session = s; }, onMessage: (m) => messages.push(m),
        onVideo: () => { videos++; }, onClose: (r) => { closedWith = r; }, onRtt: (ms) => rtts.push(ms),
      },
    );
    transports.push(t);
    return t;
  };
  return { host, auth, pins, states, messages, rtts, make, sockets, session: () => session, videos: () => videos, closedWith: () => closedWith };
}

/** The service's side of the newest socket goes away, as when it drops an unanswered challenge. */
function serviceDrops(sockets: SocketLike[]): void {
  const sock = sockets[sockets.length - 1]!;
  sock.readyState = 3;
  sock.onclose?.({});
}

describe("waiting at the gate outlasts the service's challenge", () => {
  test("a code typed after the service dropped the idle handshake opens a fresh one and enrols", async () => {
    const s = await setup("relay");
    const t = s.make();
    await t.connect();
    await until(() => t.currentState === "needs-enroll");
    const statesBefore = s.states.length;
    serviceDrops(s.sockets);
    await tick(20);
    expect(t.currentState).toBe("needs-enroll");
    expect(s.closedWith()).toBeNull();
    expect(s.states.slice(statesBefore)).not.toContain("closed");
    await t.enroll("7K3M-9QXR-2ABP", "Phone");
    expect(t.currentState).toBe("session");
    expect(s.sockets.length).toBe(2);
  });

  test("a scan after the drop waits for the fresh challenge and opens the session in one tap", async () => {
    const s = await setup("direct");
    const t = s.make();
    await t.connect();
    await until(() => t.currentState === "needs-enroll");
    await t.enroll("7K3M-9QXR-2ABP");
    t.close();
    const t2 = s.make();
    await t2.connect();
    await until(() => t2.currentState === "ready-to-scan");
    serviceDrops(s.sockets);
    await tick(20);
    expect(t2.currentState).toBe("ready-to-scan");
    const socketsBefore = s.sockets.length;
    await t2.scan();
    await until(() => t2.currentState === "session");
    expect(s.sockets.length).toBe(socketsBefore + 1);
    expect(s.host.events.filter((e) => e.kind === "auth").length).toBe(1);
  });

  test("a scan whose fresh challenge never comes asks for another tap", async () => {
    const s = await setup("direct");
    const t = s.make();
    await t.connect();
    await until(() => t.currentState === "needs-enroll");
    await t.enroll("7K3M-9QXR-2ABP");
    t.close();
    // The next connection is opened but the service never answers its hello.
    let silent = false;
    const { factory, sockets } = wire(s.host, "direct");
    const t2 = new ServiceTransport({
      url: "mock://", path: "direct", pageOrigin: DIRECT_ORIGIN, pins: s.pins, signer: s.auth.sign, creator: s.auth.create,
      socketFactory: (u) => {
        if (!silent) return factory(u);
        const mute: SocketLike = { binaryType: "arraybuffer", readyState: 1, send: () => {}, close: () => {}, onopen: null, onmessage: null, onclose: null, onerror: null };
        return mute;
      },
    });
    transports.push(t2);
    await t2.connect();
    await until(() => t2.currentState === "ready-to-scan");
    silent = true;
    serviceDrops(sockets);
    await tick(20);
    const started = Date.now();
    await expect(t2.scan()).rejects.toThrow(/Tap again/);
    expect(Date.now() - started).toBeLessThan(6_000);
  }, 10_000);

  test("the viewer's own close at the enrol screen is a close: state closed, onClose called", async () => {
    const s = await setup("relay");
    const t = s.make();
    await t.connect();
    await until(() => t.currentState === "needs-enroll");
    t.close();
    expect(t.currentState).toBe("closed");
    expect(s.closedWith()).toBe("closed");
  });

  test("the viewer's own close after an idle drop still closes", async () => {
    const s = await setup("relay");
    const t = s.make();
    await t.connect();
    await until(() => t.currentState === "ready-to-scan" || t.currentState === "needs-enroll");
    serviceDrops(s.sockets);
    await tick(20);
    expect(t.currentState).toBe("needs-enroll");
    t.close();
    expect(t.currentState).toBe("closed");
    expect(s.closedWith()).toBe("closed");
  });

  test("a drop in the middle of enrolling is still reported", async () => {
    const s = await setup("relay");
    // Hold the passkey creation, so the service goes away while enrolment is under way.
    let release!: () => void;
    const held = new Promise<void>((r) => { release = r; });
    const { factory, sockets } = wire(s.host, "relay");
    const t = new ServiceTransport({
      url: "mock://", path: "relay", pageOrigin: RELAY_ORIGIN, pins: s.pins, socketFactory: factory,
      signer: s.auth.sign, creator: async (o) => { await held; return s.auth.create(o); },
    });
    transports.push(t);
    await t.connect();
    await until(() => t.currentState === "needs-enroll");
    const enrolling = t.enroll("7K3M-9QXR-2ABP");
    await until(() => t.currentState === "authenticating");
    serviceDrops(sockets);
    await expect(enrolling).rejects.toThrow(/closed the connection/);
    expect(t.currentState).toBe("closed");
    release();
  });
});

describe("a viewer closed while it is still connecting", () => {
  // The socket is made only after the key pair is, which is async: a close() in between (the
  // viewer unmounted, or moved to another window) must not leave a socket nobody owns.
  test("opens no socket at all", async () => {
    let made = 0;
    const t = new ServiceTransport({
      url: "mock://", path: "relay", pageOrigin: RELAY_ORIGIN, pins: memoryPinStore(),
      socketFactory: () => { made++; throw new Error("no socket may be opened after close()"); },
    });
    const connecting = t.connect();
    t.close();
    await connecting;
    expect(made).toBe(0);
    expect(t.currentState).toBe("closed");
  });

  test("a second connect() wins over the first one still making its key", async () => {
    let made = 0;
    const socket = { readyState: 0, binaryType: "", send() {}, close() {}, onopen: null, onmessage: null, onclose: null, onerror: null } as unknown as SocketLike;
    const t = new ServiceTransport({
      url: "mock://", path: "relay", pageOrigin: RELAY_ORIGIN, pins: memoryPinStore(),
      socketFactory: () => { made++; return socket; },
    });
    transports.push(t);
    await Promise.all([t.connect(), t.connect()]);
    expect(made).toBe(1);
  });
});

describe("service transport against the mock console host", () => {
  for (const path of ["direct", "relay", "tunnel"] as const) {
    test(`${path}: enrol with a code, then a later connection opens with a scan`, async () => {
      const s = await setup(path);
      const t = s.make();
      await t.connect();
      await until(() => t.currentState === "needs-enroll");
      await t.enroll("7k3m 9qxr 2abp", "Test phone");
      expect(t.currentState).toBe("session");
      expect(s.session()!.path).toBe(path);
      // The relay has the machine's full rights; only the tunnel door is capped by default.
      expect(s.session()!.capped).toBe(path === "tunnel");
      expect(s.host.events.some((e) => e.kind === "enrolled")).toBe(true);
      await until(() => s.videos() > 2);
      t.close();

      const t2 = s.make();
      await t2.connect();
      await until(() => t2.currentState === "ready-to-scan");
      await t2.scan();
      await until(() => t2.currentState === "session");
      expect(s.host.events.filter((e) => e.kind === "auth").length).toBe(1);
    });
  }

  test("input is dropped while view-only, and passes once control is on", async () => {
    const s = await setup("direct");
    const t = s.make();
    await t.connect();
    await until(() => t.currentState === "needs-enroll");
    await t.enroll("7K3M-9QXR-2ABP");
    await t.send({ t: "input", e: { k: "key", code: "KeyA", down: true } });
    await until(() => s.messages.some((m) => m.t === "blocked"));
    expect(s.messages.find((m) => m.t === "blocked")).toMatchObject({ reason: "view-only" });
    await t.send({ t: "control", enabled: true });
    await until(() => s.messages.some((m) => m.t === "control" && m.enabled));
    await t.send({ t: "input", e: { k: "key", code: "KeyA", down: true } });
    await until(() => s.host.events.some((e) => e.kind === "input"));
  });

  test("the relay confirms each sensitive action with the session's passkey", async () => {
    const s = await setup("relay", { relayConfirm: true });
    const t = s.make();
    await t.connect();
    await until(() => t.currentState === "needs-enroll");
    await t.enroll("7K3M-9QXR-2ABP");
    await t.send({ t: "control", enabled: true });
    s.host.setSurface("uac");
    await until(() => s.messages.some((m) => m.t === "surface" && m.kind === "uac"));
    await t.send({ t: "input", e: { k: "pointer", x: 0.5, y: 0.5, button: "left", down: true } });
    await until(() => s.messages.some((m) => m.t === "blocked" && (m.reason as string) === "needs-confirm"));
    expect(s.host.events.some((e) => e.kind === "input")).toBe(false);
    const ok = await t.confirm();
    expect(ok.surface).toBe("uac");
    await t.send({ t: "input", e: { k: "pointer", x: 0.5, y: 0.5, button: "left", down: true } });
    await t.send({ t: "sas" });
    await until(() => s.host.events.some((e) => e.kind === "input") && s.host.events.some((e) => e.kind === "sas"));
    // A new surface needs its own confirmation.
    s.host.setSurface("lock");
    await until(() => s.messages.some((m) => m.t === "surface" && m.kind === "lock"));
    const inputs = s.host.events.filter((e) => e.kind === "input").length;
    await t.send({ t: "input", e: { k: "key", code: "KeyA", down: true } });
    await until(() => s.messages.filter((m) => m.t === "blocked" && (m.reason as string) === "needs-confirm").length >= 2);
    expect(s.host.events.filter((e) => e.kind === "input").length).toBe(inputs);
  });

  test("the challenge names the admin program before the fingerprint", async () => {
    const s = await setup("relay", { relayConfirm: true });
    const t = s.make();
    await t.connect();
    await until(() => t.currentState === "needs-enroll");
    await t.enroll("7K3M-9QXR-2ABP");
    s.host.setSurface("elevated");
    await until(() => s.messages.some((m) => m.t === "surface" && m.kind === "elevated"));
    const challenge = await t.beginConfirm();
    expect(challenge.process).toBe("taskmgr.exe");
    const ok = await t.finishConfirm(challenge);
    expect(ok.surface).toBe("elevated");
  });

  test("the relay uses sensitive surfaces with the machine's full rights, no confirmation", async () => {
    const s = await setup("relay");
    const t = s.make();
    await t.connect();
    await until(() => t.currentState === "needs-enroll");
    await t.enroll("7K3M-9QXR-2ABP");
    expect((s.session()!.caps as { confirm?: boolean }).confirm).toBe(false);
    await t.send({ t: "control", enabled: true });
    s.host.setSurface("uac");
    await until(() => s.messages.some((m) => m.t === "surface" && m.kind === "uac"));
    await t.send({ t: "input", e: { k: "pointer", x: 0.5, y: 0.5, button: "left", down: true } });
    await t.send({ t: "sas" });
    await until(() => s.host.events.some((e) => e.kind === "input") && s.host.events.some((e) => e.kind === "sas"));
    expect(s.messages.some((m) => m.t === "blocked")).toBe(false);
  });

  test("the tunnel door with user rights watches a sensitive surface but cannot use it", async () => {
    const s = await setup("tunnel");
    const t = s.make();
    await t.connect();
    await until(() => t.currentState === "needs-enroll");
    await t.enroll("7K3M-9QXR-2ABP");
    await t.send({ t: "control", enabled: true });
    s.host.setSurface("uac");
    await until(() => s.messages.some((m) => m.t === "surface" && m.kind === "uac"));
    await t.send({ t: "input", e: { k: "pointer", x: 0.5, y: 0.5, button: "left", down: true } });
    await until(() => s.messages.some((m) => m.t === "blocked" && m.reason === "needs-direct"));
    expect(s.host.events.some((e) => e.kind === "input")).toBe(false);
    const before = s.videos();
    await until(() => s.videos() > before + 2);
  });

  test("cursor{on} is answered with the state applied, or refused when the host cannot draw it", async () => {
    for (const cursor of [true, false]) {
      const s = await setup("direct", { cursor });
      const t = s.make();
      await t.connect();
      await until(() => t.currentState === "needs-enroll");
      await t.enroll("7K3M-9QXR-2ABP");
      expect((s.session()!.caps as { cursor?: boolean }).cursor).toBe(cursor);
      await t.send({ t: "cursor", on: false } as never);
      if (cursor) await until(() => s.messages.some((m) => m.t === ("cursor" as never) && (m as { on?: boolean }).on === false));
      else await until(() => s.messages.some((m) => m.t === "blocked" && m.reason === "unsupported"));
      t.close();
    }
  });

  test("the direct path never asks for a confirmation", async () => {
    const s = await setup("direct");
    const t = s.make();
    await t.connect();
    await until(() => t.currentState === "needs-enroll");
    await t.enroll("7K3M-9QXR-2ABP");
    await t.send({ t: "control", enabled: true });
    s.host.setSurface("uac");
    await until(() => s.messages.some((m) => m.t === "surface" && m.kind === "uac"));
    await t.send({ t: "input", e: { k: "pointer", x: 0.5, y: 0.5, button: "left", down: true } });
    await until(() => s.host.events.some((e) => e.kind === "input"));
    expect(s.messages.some((m) => m.t === "blocked")).toBe(false);
  });

  test("the relay can use the desktop without a confirmation", async () => {
    const s = await setup("relay");
    const t = s.make();
    await t.connect();
    await until(() => t.currentState === "needs-enroll");
    await t.enroll("7K3M-9QXR-2ABP");
    await t.send({ t: "control", enabled: true });
    await until(() => s.messages.some((m) => m.t === "control" && m.enabled));
    await t.send({ t: "input", e: { k: "pointer", x: 0.5, y: 0.5, button: "left", down: true } });
    await until(() => s.host.events.some((e) => e.kind === "input"));
    expect(s.messages.some((m) => m.t === "blocked")).toBe(false);
    await t.send({ t: "sas" });
    await until(() => s.host.events.some((e) => e.kind === "sas"));
    expect(s.messages.some((m) => m.t === "blocked")).toBe(false);
  });

  test("a dropped connection resumes with its ticket, without a scan", async () => {
    const s = await setup("direct");
    const t = s.make();
    await t.connect();
    await until(() => t.currentState === "needs-enroll");
    await t.enroll("7K3M-9QXR-2ABP");
    await until(() => t.canResume);
    await t.connect(); // the old socket goes away, as on a network change
    await until(() => t.currentState === "session");
    expect(s.host.events.some((e) => e.kind === "resumed")).toBe(true);
    expect(s.host.events.filter((e) => e.kind === "auth").length).toBe(0);
  });

  test("a service whose key changed is not trusted: the device must enrol again", async () => {
    const s = await setup("direct");
    const t = s.make();
    await t.connect();
    await until(() => t.currentState === "needs-enroll");
    await t.enroll("7K3M-9QXR-2ABP");
    t.close();
    await s.host.rotateStaticKey();
    const t2 = s.make();
    await t2.connect();
    await until(() => t2.currentState === "key-changed");
  });

  test("a wrong code never pins the service and ends the connection", async () => {
    const s = await setup("relay");
    const t = s.make();
    await t.connect();
    await until(() => t.currentState === "needs-enroll");
    await expect(t.enroll("0000-0000-0000")).rejects.toThrow();
    expect(s.pins.get("relay", RELAY_ORIGIN)).toBeNull();
  });

  test("a code that is not 12 Crockford characters is refused before anything is sent", async () => {
    const s = await setup("direct");
    const t = s.make();
    await expect(t.enroll("7K3M-9QXR-2AB")).rejects.toThrow("not a valid code");
  });

  test("a passkey without user verification does not open the session", async () => {
    const s = await setup("direct");
    const t = s.make();
    await t.connect();
    await until(() => t.currentState === "needs-enroll");
    await t.enroll("7K3M-9QXR-2ABP");
    t.close();
    s.auth.verifyUser = false;
    const t2 = s.make();
    await t2.connect();
    await until(() => t2.currentState === "ready-to-scan");
    await t2.scan();
    await until(() => t2.currentState === "closed");
    expect(s.closedWith()).toBe("auth-failed");
  });

  test("bye{version} marks the viewer out of date, so nothing reconnects by itself", async () => {
    const s = await setup("direct");
    const t = s.make();
    // A service that refuses this viewer's version answers hello with a plain bye.
    const socket: SocketLike = {
      binaryType: "arraybuffer", readyState: 0, onopen: null, onmessage: null, onclose: null, onerror: null,
      send: () => {
        const bye = new TextEncoder().encode(JSON.stringify({ t: "bye", reason: "version" }));
        const frame = new Uint8Array(bye.length + 1);
        frame[0] = 0x01;
        frame.set(bye, 1);
        queueMicrotask(() => socket.onmessage?.({ data: frame.buffer }));
      },
      close: () => { socket.readyState = 3; },
    };
    const outdated = new ServiceTransport(
      { url: "mock://", path: "direct", pageOrigin: DIRECT_ORIGIN, pins: s.pins, socketFactory: () => { queueMicrotask(() => { socket.readyState = 1; socket.onopen?.({}); }); return socket; } },
      {},
    );
    transports.push(outdated);
    await outdated.connect();
    await until(() => outdated.currentState === "closed");
    expect(outdated.outdated).toBe(true);
    expect(t.outdated).toBe(false);
  });

  test("a page with no pin of its own scans with a passkey enrolled elsewhere", async () => {
    // Enrol in one page (its own storage), then open another whose storage is empty — a frame
    // inside PPM, which the browser gives a separate partition.
    const s = await setup("direct");
    const t = s.make();
    await t.connect();
    await until(() => t.currentState === "needs-enroll");
    await t.enroll("7K3M-9QXR-2ABP");
    t.close();
    s.pins.clear("direct", DIRECT_ORIGIN);
    const t2 = s.make();
    await t2.connect();
    await until(() => t2.currentState === "needs-enroll");
    await t2.scan();
    await until(() => t2.currentState === "session");
    expect(s.pins.get("direct", DIRECT_ORIGIN)?.serviceStatic).toBe(s.host.serviceStatic);
  });

  test("without a pin, a passkey enrolled with another key is refused before anything is sent", async () => {
    const s = await setup("direct");
    const t = s.make();
    await t.connect();
    await until(() => t.currentState === "needs-enroll");
    await t.enroll("7K3M-9QXR-2ABP");
    t.close();
    s.pins.clear("direct", DIRECT_ORIGIN);
    await s.host.rotateStaticKey(); // the machine now holds another key: its user handle differs
    const t2 = s.make();
    await t2.connect();
    await until(() => t2.currentState === "needs-enroll");
    await expect(t2.scan()).rejects.toThrow("not enrolled with this machine's key");
    expect(t2.currentState).toBe("needs-enroll");
    expect(s.host.events.some((e) => e.kind === "auth")).toBe(false);
    expect(s.pins.get("direct", DIRECT_ORIGIN)).toBeNull();
  });

  test("tunnel: the passkey is made for the owner's hostname, which the service names itself", async () => {
    const s = await setup("tunnel");
    const t = s.make();
    await t.connect();
    await until(() => t.currentState === "needs-enroll");
    await t.enroll("7K3M-9QXR-2ABP");
    expect(s.host.credentials[0]!.rpId).toBe(new URL(TUNNEL_ORIGIN).hostname);
  });

  test("tunnel with user rights: privacy mode and Ctrl+Alt+Del need the machine's full rights", async () => {
    const s = await setup("tunnel");
    const t = s.make();
    await t.connect();
    await until(() => t.currentState === "needs-enroll");
    await t.enroll("7K3M-9QXR-2ABP");
    await t.send({ t: "control", enabled: true });
    await until(() => s.messages.some((m) => m.t === "control" && m.enabled));
    await t.send({ t: "privacy", on: true });
    await t.send({ t: "sas" });
    await until(() => s.messages.filter((m) => m.t === "blocked" && m.reason === "needs-direct").length === 2);
    expect(s.messages.some((m) => m.t === "privacy" && m.on)).toBe(false);
  });

  test("tunnel given full rights by an administrator acts like the direct path", async () => {
    const s = await setup("tunnel", { tunnelFull: true });
    const t = s.make();
    await t.connect();
    await until(() => t.currentState === "needs-enroll");
    await t.enroll("7K3M-9QXR-2ABP");
    expect(s.session()!.capped).toBe(false);
    await t.send({ t: "control", enabled: true });
    await t.send({ t: "privacy", on: true });
    await until(() => s.messages.some((m) => m.t === "privacy" && m.on));
  });

  test("sound, privacy and clipboard refusals come back as blocked with their reason", async () => {
    const s = await setup("direct", { audio: false });
    const t = s.make();
    await t.connect();
    await until(() => t.currentState === "needs-enroll");
    await t.enroll("7K3M-9QXR-2ABP");
    await t.send({ t: "audio", on: true });
    await until(() => s.messages.some((m) => m.t === "blocked" && m.reason === "unsupported"));
    await t.send({ t: "clipboard", text: "x" });
    await until(() => s.messages.some((m) => m.t === "blocked" && m.reason === "view-only"));
    await t.send({ t: "control", enabled: true });
    s.host.setSurface("lock");
    await t.send({ t: "clipboard", text: "x" });
    await t.send({ t: "privacy", on: true });
    await until(() => s.messages.filter((m) => m.t === "blocked" && m.reason === "not-desktop").length === 2);
  });

  test("the service's stats arrive as messages and the round trip is measured from ping/pong", async () => {
    const s = await setup("direct");
    const t = s.make();
    await t.connect();
    await until(() => t.currentState === "needs-enroll");
    await t.enroll("7K3M-9QXR-2ABP");
    await until(() => s.messages.some((m) => m.t === "stats"), 3_000);
    expect(s.messages.find((m) => m.t === "stats")).toMatchObject({ fps: 50, queueMs: 3, dropped: 0 });
    await until(() => s.rtts.length > 0, 7_000);
    expect(s.rtts[0]!).toBeGreaterThanOrEqual(0);
  }, 10_000);

  test("a direct session gets a one-time relay code when it asks", async () => {
    const s = await setup("direct");
    const t = s.make();
    await t.connect();
    await until(() => t.currentState === "needs-enroll");
    await t.enroll("7K3M-9QXR-2ABP");
    expect(s.session()!.caps.enrollCode).toBe(true);
    await t.send({ t: "enroll-code-request" });
    await until(() => s.messages.some((m) => m.t === "enroll-code"));
    const m = s.messages.find((x) => x.t === "enroll-code") as { code: string; path: string; expiresAt: number };
    expect(m.path).toBe("relay");
    expect(m.code).toMatch(/^[0-9A-Z]{12}$/);
    expect(m.expiresAt).toBeGreaterThan(Date.now());
  });

  test("a relay session gets a code only after a fresh scan, three at most", async () => {
    const s = await setup("relay");
    const t = s.make();
    await t.connect();
    await until(() => t.currentState === "needs-enroll");
    await t.enroll("7K3M-9QXR-2ABP");
    expect(s.session()!.caps.enrollCode).toBe(true);
    for (let i = 1; i <= 3; i++) {
      await t.send({ t: "enroll-code-request" });
      await until(() => s.messages.filter((m) => m.t === "enroll-code-challenge").length === i);
      // The request alone gives nothing.
      expect(s.messages.filter((m) => m.t === "enroll-code").length).toBe(i - 1);
      const challenge = s.messages.filter((m) => m.t === "enroll-code-challenge").at(-1) as EnrollCodeChallengeMsg;
      await t.scanForRelayCode(challenge);
      await until(() => s.messages.filter((m) => m.t === "enroll-code").length === i);
    }
    await t.send({ t: "enroll-code-request" });
    await until(() => s.messages.some((m) => m.t === "blocked"));
    expect(s.messages.find((m) => m.t === "blocked")).toMatchObject({ reason: "rate-limited" });
  });

  test("a scan answers its challenge once: replayed, it ends the session", async () => {
    const s = await setup("relay");
    const t = s.make();
    await t.connect();
    await until(() => t.currentState === "needs-enroll");
    await t.enroll("7K3M-9QXR-2ABP");
    await t.send({ t: "enroll-code-request" });
    await until(() => s.messages.some((m) => m.t === "enroll-code-challenge"));
    const challenge = s.messages.find((m) => m.t === "enroll-code-challenge") as EnrollCodeChallengeMsg;
    await t.scanForRelayCode(challenge);
    await until(() => s.messages.some((m) => m.t === "enroll-code"));
    await t.scanForRelayCode(challenge);
    await until(() => t.currentState === "closed");
    expect(s.messages.filter((m) => m.t === "enroll-code").length).toBe(1);
  });

  test("the tunnel door is not told it may ask for one", async () => {
    const s = await setup("tunnel");
    const t = s.make();
    await t.connect();
    await until(() => t.currentState === "needs-enroll");
    await t.enroll("7K3M-9QXR-2ABP");
    expect(s.session()!.caps.enrollCode).toBe(false);
  });

  test("Lock is offered by the service and reaches it", async () => {
    const s = await setup("relay");
    const t = s.make();
    await t.connect();
    await until(() => t.currentState === "needs-enroll");
    await t.enroll("7K3M-9QXR-2ABP");
    expect((s.session()!.caps as { lock?: boolean }).lock).toBe(true);
    await t.send({ t: "lock" } as never);
    await until(() => s.host.events.some((e) => e.kind === "lock"));
  });

  test("the connection knows which passkey opened it", async () => {
    const s = await setup("direct");
    const t = s.make();
    await t.connect();
    await until(() => t.currentState === "needs-enroll");
    await t.enroll("7K3M-9QXR-2ABP");
    expect(t.sessionCredential).toBe(s.host.credentials[0]!.id);
  });

  test("no-console-user ends the session with that reason", async () => {
    const s = await setup("relay");
    const t = s.make();
    await t.connect();
    await until(() => t.currentState === "needs-enroll");
    await t.enroll("7K3M-9QXR-2ABP");
    s.host.byeAll("no-console-user");
    await until(() => s.closedWith() === "no-console-user");
  });
});

describe("bringing the session back to the machine's screen (relay, ppm/204)", () => {
  async function enrolledRelay() {
    const s = await setup("relay");
    const t = s.make();
    await t.connect();
    await until(() => t.currentState === "needs-enroll");
    await t.enroll("7K3M-9QXR-2ABP");
    expect(t.currentState).toBe("session");
    return { s, t };
  }

  test("nobody at the console: the refusal carries what the user could bring back", async () => {
    const { s, t } = await enrolledRelay();
    s.host.console = "disconnected";
    await t.connect();
    await until(() => t.currentState === "closed");
    expect(s.closedWith()).toBe("no-console-user");
    expect(t.reclaimOffer).toBe("disconnected");
    expect(s.host.events.filter((e) => e.kind === "no-console-user").at(-1)?.detail).toEqual({ offer: "disconnected", reclaim: false });
  });

  test("reclaim announces itself in hello, scans fresh and sends a sealed reclaim; then the session opens", async () => {
    const { s, t } = await enrolledRelay();
    s.host.console = "disconnected";
    await t.connect();
    await until(() => t.currentState === "closed");
    const authsBefore = s.host.events.filter((e) => e.kind === "auth").length;
    await t.reclaim();
    await until(() => t.currentState === "session");
    expect(s.host.events.filter((e) => e.kind === "reclaimed")).toHaveLength(1);
    expect(s.host.events.filter((e) => e.kind === "auth")).toHaveLength(authsBefore + 1);
    expect(s.host.console).toBe("present");
    expect(t.isReclaiming).toBe(false);
    expect(t.reclaimOffer).toBeNull();
  });

  test("a resume ticket is never used for a reclaim", async () => {
    const { s, t } = await enrolledRelay();
    // The ticket follows `session`.
    await until(() => t.canResume);
    s.host.console = "remote";
    serviceDrops(s.sockets);
    await t.connect();
    await until(() => t.currentState === "closed");
    await t.reclaim();
    await until(() => t.currentState === "session");
    expect(s.host.events.filter((e) => e.kind === "resumed")).toHaveLength(0);
    expect(s.host.events.filter((e) => e.kind === "reclaimed")).toHaveLength(1);
  });

  test("a failed reclaim closes with reclaim-failed and the next connection is an ordinary one", async () => {
    const { s, t } = await enrolledRelay();
    s.host.console = "disconnected";
    s.host.reclaimFails = true;
    await t.connect();
    await until(() => t.currentState === "closed");
    await t.reclaim();
    await until(() => t.currentState === "closed" && s.closedWith() === "reclaim-failed");
    expect(t.isReclaiming).toBe(false);
    expect(t.reclaimOffer).toBeNull();
    await t.connect();
    await until(() => t.currentState === "closed" && s.closedWith() === "no-console-user");
    expect(s.host.events.filter((e) => e.kind === "no-console-user").at(-1)?.detail).toEqual({ offer: "disconnected", reclaim: false });
  });

  test("only the relay brings a session back", async () => {
    const s = await setup("direct");
    const t = s.make();
    await expect(t.reclaim()).rejects.toThrow("Only Remote Desktop through PPM");
  });
});
