/**
 * Settings → Web Browser → "Chats may use PPM's browser without asking" (ppm/541): off unless the user turns it on,
 * saved through its own route (the whole-object save leaves it as stored), locked on a public link and while AI chats may not drive the
 * browser at all, and reachable by the deep link the PPM Assistant hands out.
 */
import { afterAll, describe, expect, it } from "bun:test";
import { installDom, installGlobal, mount, uninstallDom } from "./helpers/react-dom";

installDom();
installGlobal("MutationObserver", (window as unknown as { MutationObserver: unknown }).MutationObserver);
installGlobal("DocumentFragment", (window as unknown as { DocumentFragment: unknown }).DocumentFragment);
const { act } = await import("react");
const { WebBrowserSettingsSection } = await import("../../src/web/components/settings/web-browser-settings-section");
const { DEFAULT_WEB_BROWSER_SETTINGS, parseWebBrowserSettings } = await import("../../src/shared/web-browser-settings");
const { settingsLinkFromSearch } = await import("../../src/web/lib/settings-deep-link");
const { focusSettingsField } = await import("../../src/web/lib/settings-field-focus");

afterAll(uninstallDom);

const FIELD = "web_browser.ai_without_asking";
const envelope = (data: unknown) => new Response(JSON.stringify({ ok: true, data }), { headers: { "Content-Type": "application/json" } });
const settle = (ms = 30) => act(async () => { await new Promise((r) => setTimeout(r, ms)); });

function mockServer(opts: { stored?: Record<string, unknown>; publicRequest?: boolean } = {}) {
  let settings: Record<string, unknown> = { ...DEFAULT_WEB_BROWSER_SETTINGS, enabled: true, ...opts.stored };
  const puts: Array<Record<string, unknown>> = [];
  const switchPuts: Array<Record<string, unknown>> = [];
  installGlobal("fetch", async (input: RequestInfo | URL, init?: RequestInit) => {
    const url = new URL(String(input), "http://localhost");
    if (url.pathname === "/api/web-browser/capabilities") {
      return envelope({
        available: true,
        browsers: [{ path: "/usr/bin/chrome", name: "Chrome", version: "1" }],
        installHint: null,
        publicRequest: opts.publicRequest === true,
        state: "stopped",
        settings,
      });
    }
    if (url.pathname === "/api/web-browser/settings" && init?.method === "PUT") {
      const body = JSON.parse(String(init.body)) as Record<string, unknown>;
      puts.push(body);
      // Like the server: the whole-object save keeps the switch as stored.
      settings = { ...parseWebBrowserSettings(body), aiWithoutAsking: settings.aiWithoutAsking } as unknown as Record<string, unknown>;
      return envelope(settings);
    }
    if (url.pathname === "/api/web-browser/ai-without-asking" && init?.method === "PUT") {
      const body = JSON.parse(String(init.body)) as Record<string, unknown>;
      switchPuts.push(body);
      settings = { ...settings, aiWithoutAsking: body.enabled === true };
      return envelope(settings);
    }
    return new Response("not found", { status: 404 });
  });
  return { puts, switchPuts };
}

const switchOf = (container: HTMLElement) =>
  container.querySelector(`[data-settings-field="${FIELD}"] button[role="switch"]`) as HTMLButtonElement | null;

describe("the browser settings value", () => {
  it("is off by default, whatever an older row holds, and keeps an explicit true", () => {
    expect(DEFAULT_WEB_BROWSER_SETTINGS.aiWithoutAsking).toBe(false);
    expect(parseWebBrowserSettings({}).aiWithoutAsking).toBe(false);
    expect(parseWebBrowserSettings({ aiControl: true }).aiWithoutAsking).toBe(false);
    expect(parseWebBrowserSettings({ aiWithoutAsking: "yes" }).aiWithoutAsking).toBe(false);
    expect(parseWebBrowserSettings({ aiWithoutAsking: true }).aiWithoutAsking).toBe(true);
  });
});

describe("Settings → Web Browser: chats may use the browser without asking", () => {
  it("shows it off, and turning it on or off saves only that switch through its own route", async () => {
    const srv = mockServer();
    const view = await mount(<WebBrowserSettingsSection />);
    try {
      await settle();
      const toggle = switchOf(view.container)!;
      expect(toggle).not.toBeNull();
      expect(toggle.getAttribute("aria-checked")).toBe("false");
      expect(toggle.disabled).toBe(false);
      expect(view.container.textContent).toContain("Chats may use PPM's browser without asking");

      await act(async () => { toggle.click(); });
      await settle();
      expect(srv.switchPuts).toEqual([{ enabled: true }]);
      expect(srv.puts).toEqual([]);
      expect(switchOf(view.container)!.getAttribute("aria-checked")).toBe("true");
      expect(view.container.textContent).toContain("No chat asks before using this browser");

      await act(async () => { switchOf(view.container)!.click(); });
      await settle();
      expect(srv.switchPuts[1]).toEqual({ enabled: false });
      expect(switchOf(view.container)!.getAttribute("aria-checked")).toBe("false");
    } finally {
      await view.unmount();
    }
  });

  it("is locked on a public link and while AI chats may not drive the browser", async () => {
    for (const opts of [{ publicRequest: true }, { stored: { aiControl: false } }]) {
      mockServer(opts);
      const view = await mount(<WebBrowserSettingsSection />);
      try {
        await settle();
        expect(switchOf(view.container)!.disabled).toBe(true);
      } finally {
        await view.unmount();
      }
    }
  });

  it("is the field the Assistant's link opens", async () => {
    expect(settingsLinkFromSearch(`?openSettings=web-browser&settingsField=${FIELD}`)).toEqual({ category: "web-browser", assistantTab: null, field: FIELD });
    mockServer();
    const view = await mount(<WebBrowserSettingsSection />);
    try {
      await settle();
      expect(await focusSettingsField(FIELD, 100)).toBe(true);
      expect(view.container.querySelector(`[data-settings-field="${FIELD}"]`)!.hasAttribute("data-settings-field-focused")).toBe(true);
    } finally {
      await view.unmount();
    }
  });
});
