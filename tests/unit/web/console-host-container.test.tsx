/**
 * PPM's Remote Desktop box against a stub server: the old viewer only while the service is not
 * there, the service's frame only once it says `ready` from the right origin and window, and a
 * plain explanation when neither of the service's paths can be used from this page.
 */
import { afterAll, afterEach, beforeEach, describe, expect, it } from "bun:test";
import { mount, uninstallDom, type Mounted } from "../../helpers/react-dom.tsx";

afterAll(uninstallDom);

const { act } = await import("react");
const { ConsoleHostContainer } = await import("../../../src/web/components/console-host/console-host-container");
const { isFrameReady, fitMessage, embedUrl } = await import("../../../src/web/components/console-host/console-host-frame-messages");

const ORIGIN = "https://hien-pc.tail1.ts.net:8444";
const PATHS = { counts: { direct: 0, "direct-window": 0, relay: 0, legacy: 0, blocked: 0 }, fallbacks: 0 };

const realFetch = globalThis.fetch;
let statusBody: unknown;
let reports: unknown[] = [];

beforeEach(() => {
  reports = [];
  globalThis.fetch = (async (input: RequestInfo | URL, init?: RequestInit) => {
    const url = String(input);
    if (url === "/api/console-host/status") return Response.json({ ok: true, data: statusBody });
    if (url === "/api/console-host/path-used") {
      reports.push(JSON.parse(String(init?.body)));
      return Response.json({ ok: true, data: PATHS });
    }
    return Response.json({ ok: false, error: "no stub" }, { status: 599 });
  }) as typeof fetch;
});

let view: Mounted | null = null;
afterEach(async () => {
  await view?.unmount();
  view = null;
  globalThis.fetch = realFetch;
});

async function settle(ms = 0): Promise<void> {
  for (let i = 0; i < 6; i++) await act(async () => { await new Promise((r) => setTimeout(r, ms)); });
}
const $ = (sel: string) => document.body.querySelector<HTMLElement>(sel);
const LEGACY = <div data-testid="legacy-viewer">old viewer</div>;

describe("frame messages", () => {
  const win = {};
  const ready = { type: "ppm-console-host", event: "ready" };
  it("accepts ready only from the frame's window at the service's origin", () => {
    expect(isFrameReady({ origin: ORIGIN, source: win, data: ready }, ORIGIN, win)).toBe(true);
    expect(isFrameReady({ origin: "https://evil.example", source: win, data: ready }, ORIGIN, win)).toBe(false);
    expect(isFrameReady({ origin: ORIGIN, source: {}, data: ready }, ORIGIN, win)).toBe(false);
    expect(isFrameReady({ origin: ORIGIN, source: win, data: ready }, ORIGIN, null)).toBe(false);
    expect(isFrameReady({ origin: ORIGIN, source: win, data: { type: "ppm-console-host", event: "fit" } }, ORIGIN, win)).toBe(false);
    expect(isFrameReady({ origin: ORIGIN, source: win, data: "ready" }, ORIGIN, win)).toBe(false);
  });
  it("fit carries whole, non-negative pixels; the frame lives at /embed", () => {
    expect(fitMessage(390.6, -2)).toEqual({ type: "ppm-console-host", event: "fit", width: 391, height: 0 });
    expect(embedUrl(ORIGIN)).toBe(`${ORIGIN}/embed`);
  });
});

describe("file requests from the frame", () => {
  it("are taken only from the frame PPM made, at the service's origin", async () => {
    const { parseFrameFileMessage } = await import("../../../src/web/components/console-host/console-host-file-actions");
    const win = {};
    const file = new File(["x"], "a.txt");
    expect(parseFrameFileMessage({ origin: ORIGIN, source: win, data: { type: "ppm-file-drop", files: [file] } }, ORIGIN, win)).toEqual({ kind: "drop", files: [file] });
    expect(parseFrameFileMessage({ origin: ORIGIN, source: win, data: { type: "ppm-file-pull" } }, ORIGIN, win)).toEqual({ kind: "pull" });
    expect(parseFrameFileMessage({ origin: "https://evil.example", source: win, data: { type: "ppm-file-pull" } }, ORIGIN, win)).toBeNull();
    expect(parseFrameFileMessage({ origin: ORIGIN, source: {}, data: { type: "ppm-file-drop", files: [file] } }, ORIGIN, win)).toBeNull();
    expect(parseFrameFileMessage({ origin: ORIGIN, source: win, data: { type: "ppm-file-drop", files: ["not a file"] } }, ORIGIN, win)).toBeNull();
    expect(parseFrameFileMessage({ origin: ORIGIN, source: win, data: { type: "ppm-file-drop" } }, ORIGIN, win)).toBeNull();
  });
});

describe("relay address", () => {
  it("is the page's own PPM, wss on HTTPS, with PPM's token", async () => {
    const { consoleHostRelayUrl } = await import("../../../src/web/components/console-host/console-host-relay-url");
    localStorage.setItem("ppm-auth-token", "tok en");
    try {
      expect(consoleHostRelayUrl({ protocol: "https:", host: "ppm.example.com" })).toBe("wss://ppm.example.com/ws/console-host-relay?token=tok%20en");
      expect(consoleHostRelayUrl({ protocol: "http:", host: "127.0.0.1:3210" })).toBe("ws://127.0.0.1:3210/ws/console-host-relay?token=tok%20en");
    } finally {
      localStorage.removeItem("ppm-auth-token");
    }
  });
});

describe("the page's mark while a frame is on screen", () => {
  it("is set while any box shows the frame, and cleared when the last one stops", async () => {
    const { useConsoleHostFrameMark, CONSOLE_HOST_FRAME_ATTR } = await import("../../../src/web/components/console-host/console-host-frame-presence");
    function Shown({ on }: { on: boolean }) { useConsoleHostFrameMark(on); return null; }
    const marked = () => document.documentElement.hasAttribute(CONSOLE_HOST_FRAME_ATTR);
    const hidden = await mount(<Shown on={false} />);
    expect(marked()).toBe(false);
    const a = await mount(<Shown on />);
    const b = await mount(<Shown on />);
    expect(marked()).toBe(true);
    await a.unmount();
    expect(marked()).toBe(true);
    await b.unmount();
    expect(marked()).toBe(false);
    await hidden.unmount();
  });
});

describe("Remote Desktop box", () => {
  it("no service installed: the old viewer, counted as a fallback", async () => {
    statusBody = { supported: true, service: "absent", paths: PATHS };
    view = await mount(<ConsoleHostContainer legacy={LEGACY} />);
    await settle();
    expect($('[data-testid="legacy-viewer"]')).not.toBeNull();
    expect($('[data-testid="console-host-frame"]')).toBeNull();
    expect(reports).toEqual([{ path: "legacy", reason: "not-installed", fallback: true }]);
  });

  it("a platform with no service: the old viewer, not a fallback", async () => {
    statusBody = { supported: false, service: "absent", paths: PATHS };
    view = await mount(<ConsoleHostContainer legacy={LEGACY} />);
    await settle();
    expect($('[data-testid="legacy-viewer"]')).not.toBeNull();
    expect(reports).toEqual([{ path: "legacy", reason: "no-service-here", fallback: false }]);
  });

  it("the service's frame is tried hidden, and never shown when it does not say ready", async () => {
    statusBody = { supported: true, service: "on", directOrigin: ORIGIN, directListening: true, relayEnabled: true, paths: PATHS };
    view = await mount(<ConsoleHostContainer legacy={LEGACY} />);
    await settle();
    const frame = $('[data-testid="console-host-frame"]') as HTMLIFrameElement | null;
    expect(frame?.getAttribute("src")).toBe(`${ORIGIN}/embed`);
    expect(frame?.className).toContain("opacity-0");
    expect(frame?.getAttribute("sandbox")).toBe("allow-scripts allow-same-origin allow-downloads allow-popups");
    expect(frame?.getAttribute("allow")).toContain("publickey-credentials-get");
    // A look-alike from another window does not count.
    await act(async () => {
      window.dispatchEvent(new MessageEvent("message", { origin: ORIGIN, data: { type: "ppm-console-host", event: "ready" } }));
    });
    expect($('[data-testid="console-host-container"]')?.dataset.path).toBe("checking");
    // After three seconds with no ready: this test page is plain HTTP on localhost, so the relay
    // cannot be used either, and the box explains instead of opening the old viewer.
    await settle(600);
    await act(async () => { await new Promise((r) => setTimeout(r, 3_000)); });
    await settle();
    expect($('[data-testid="console-host-frame"]')).toBeNull();
    expect($('[data-testid="legacy-viewer"]')).toBeNull();
    expect($('[data-testid="console-host-blocked"]')?.textContent).toContain("plain HTTP");
    expect(reports).toEqual([{ path: "blocked", reason: "insecure-page", fallback: false }]);
  }, 10_000);

  it("a service that is on never falls back to the old viewer", async () => {
    statusBody = { supported: true, service: "on", relayEnabled: false, paths: PATHS };
    view = await mount(<ConsoleHostContainer legacy={LEGACY} />);
    await settle();
    expect($('[data-testid="legacy-viewer"]')).toBeNull();
    expect($('[data-testid="console-host-blocked"]')?.textContent).toContain("Tailscale only");
  });

  it("a status PPM cannot read keeps the person in through the old viewer", async () => {
    globalThis.fetch = (async () => Response.json({ ok: false, error: "down" }, { status: 500 })) as unknown as typeof fetch;
    view = await mount(<ConsoleHostContainer legacy={LEGACY} />);
    await settle();
    expect($('[data-testid="legacy-viewer"]')).not.toBeNull();
  });
});
