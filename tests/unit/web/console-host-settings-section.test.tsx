/**
 * Settings → Remote Desktop → the Console Host service, against a stub server: what it shows
 * for each service state, the counts, and that Switch off asks before it sends anything.
 */
import { afterAll, afterEach, beforeEach, describe, expect, it } from "bun:test";
import { click, mount, uninstallDom, type Mounted } from "../../helpers/react-dom.tsx";

afterAll(uninstallDom);

const { act } = await import("react");
const { ConsoleHostSettingsSection } = await import("../../../src/web/components/settings/console-host-settings-section");

const realFetch = globalThis.fetch;
let requests: Array<{ method: string; url: string }> = [];
let statusBody: unknown;

const PATHS = { counts: { direct: 2, "direct-window": 1, relay: 4, legacy: 1, blocked: 0 }, fallbacks: 1 };
const RUNNING = {
  supported: true, service: "on", coreVersion: "1.0.0", uiVersion: "1.0.3", relayEnabled: true,
  directOrigin: "https://hien-pc.tail1.ts.net:8444", paths: PATHS,
};

beforeEach(() => {
  requests = [];
  statusBody = RUNNING;
  globalThis.fetch = (async (input: RequestInfo | URL, init?: RequestInit) => {
    const req = { method: (init?.method ?? "GET").toUpperCase(), url: String(input) };
    requests.push(req);
    const body = req.url === "/api/console-host/status" ? { ok: true, data: statusBody }
      : req.url === "/api/console-host/off" ? { ok: true, data: { off: true } }
      : { ok: false, error: "no stub" };
    return new Response(JSON.stringify(body), { status: 200, headers: { "Content-Type": "application/json" } });
  }) as typeof fetch;
});

let view: Mounted | null = null;
afterEach(async () => {
  await view?.unmount();
  view = null;
  globalThis.fetch = realFetch;
});

async function settle(): Promise<void> {
  for (let i = 0; i < 6; i++) await act(async () => { await new Promise((r) => setTimeout(r, 0)); });
}
const text = () => document.body.textContent ?? "";
const button = (label: string) => {
  const b = [...document.body.querySelectorAll("button")].find((x) => x.textContent?.trim() === label);
  if (!b) throw new Error(`no button "${label}"`);
  return b;
};

describe("Console Host settings", () => {
  it("a running service shows its versions, address and how openings went", async () => {
    view = await mount(<ConsoleHostSettingsSection />);
    await settle();
    expect(text()).toContain("Running");
    expect(text()).toContain("core 1.0.0 · viewer 1.0.3");
    expect(text()).toContain("https://hien-pc.tail1.ts.net:8444");
    expect(text()).toContain("Tailscale 3 · through PPM 4 · old path 1");
    expect(document.querySelector('[data-testid="console-host-fallbacks"]')?.textContent).toBe("1 time");
  });

  it("Switch off asks first, and only the confirmation sends it", async () => {
    view = await mount(<ConsoleHostSettingsSection />);
    await settle();
    await click(button("Switch off"));
    expect(requests.some((r) => r.url === "/api/console-host/off")).toBe(false);
    expect(text()).toContain("Switch it off now?");
    await click(button("Cancel"));
    expect(requests.some((r) => r.url === "/api/console-host/off")).toBe(false);
    await click(button("Switch off"));
    // The confirming button is the destructive one beside "Cancel".
    await click(button("Switch off"));
    await settle();
    expect(requests.filter((r) => r.method === "POST" && r.url === "/api/console-host/off").length).toBe(1);
  });

  it("a service that is not installed offers no switch, only the administrator's commands", async () => {
    statusBody = { supported: true, service: "absent", paths: PATHS };
    view = await mount(<ConsoleHostSettingsSection />);
    await settle();
    expect(text()).toContain("Not installed or switched off");
    expect(text()).toContain(".\\install.ps1");
    // The section's own buttons: a full run can leave other tests' DOM in the shared body.
    const section = document.body.querySelector('[data-testid="console-host-settings"]');
    expect(section).not.toBeNull();
    expect(section!.querySelectorAll("button").length).toBe(0);
  });

  it("a platform with no service says so and shows no install commands", async () => {
    statusBody = { supported: false, service: "absent", paths: PATHS };
    view = await mount(<ConsoleHostSettingsSection />);
    await settle();
    expect(text()).toContain("Not available on this platform yet");
    expect(text()).not.toContain("install.ps1");
  });

  it("the session in progress, a test install and a locked door are shown", async () => {
    statusBody = { ...RUNNING, mode: "test", expiresAt: Date.now() + 3_600_000, session: { path: "relay", since: Date.now() - 60_000 }, lockout: { direct: false, relay: true } };
    view = await mount(<ConsoleHostSettingsSection />);
    await settle();
    expect(text()).toContain("Through PPM, since");
    expect(text()).toContain("Test, stops working");
    expect(text()).toContain("through PPM after too many failed attempts");
  });

  it("the service's own address is shown with its rights, read-only", async () => {
    statusBody = { ...RUNNING, tunnel: { hostname: "pc.example.com", rights: "full" }, lockout: { direct: false, relay: false, tunnel: true } };
    view = await mount(<ConsoleHostSettingsSection />);
    await settle();
    expect(document.querySelector('[data-testid="console-host-tunnel"]')?.textContent).toBe("https://pc.example.com · full rights");
    expect(text()).toContain("own address after too many failed attempts");
  });

  it("relay switched off at install is shown, read-only", async () => {
    statusBody = { ...RUNNING, relayEnabled: false };
    view = await mount(<ConsoleHostSettingsSection />);
    await settle();
    expect(text()).toContain("Switched off at install");
  });
});
