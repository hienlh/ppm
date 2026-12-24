/**
 * "Tool calls in chat" (`shellCommandStyle`) moved from this device's storage to the server's UI prefs, so every
 * device and the PPM Assistant read one value: the server's value is applied, a device that chose a look before the
 * server had one carries it up once, and a new choice is pushed to the server.
 */
import { afterAll, beforeEach, describe, expect, it } from "bun:test";
import { installDom, installGlobal, uninstallDom } from "./helpers/react-dom";

installDom();
const memStore: Record<string, string> = {};
installGlobal("localStorage", {
  getItem: (k: string) => memStore[k] ?? null,
  setItem: (k: string, v: string) => { memStore[k] = v; },
  removeItem: (k: string) => { delete memStore[k]; },
  clear: () => { for (const k of Object.keys(memStore)) delete memStore[k]; },
});
const puts: Record<string, unknown>[] = [];
let serverPrefs: Record<string, unknown> = {};
installGlobal("fetch", (input: RequestInfo | URL, init?: RequestInit) => {
  const url = String(input);
  if (url.includes("/api/settings/ui-prefs") && init?.method === "PUT") puts.push(JSON.parse(String(init.body)));
  const data = url.includes("/api/settings/ui-prefs") ? serverPrefs : url.includes("/api/settings/theme") ? {} : {};
  return Promise.resolve(new Response(JSON.stringify({ ok: true, data }), { headers: { "Content-Type": "application/json" } }));
});
afterAll(uninstallDom);

const { useSettingsStore, toolCallLookFromServer } = await import("../../src/web/stores/settings-store");
const settle = () => new Promise((r) => setTimeout(r, 450)); // the ui-prefs push is debounced 400 ms
const stored = () => JSON.parse(memStore["ppm-settings"] ?? Object.values(memStore)[0] ?? "{}") as Record<string, unknown>;

describe("the look of tool calls is a UI pref", () => {
  beforeEach(() => { puts.length = 0; serverPrefs = {}; });

  it("server wins, a local choice is carried up only when the server has none", () => {
    expect(toolCallLookFromServer("terminal", "card")).toEqual({ apply: "terminal" });
    expect(toolCallLookFromServer(undefined, "terminal")).toEqual({ carryUp: "terminal" });
    expect(toolCallLookFromServer("rows", "card")).toEqual({ carryUp: "card" });
    expect(toolCallLookFromServer(undefined, undefined)).toEqual({});
  });

  it("choosing a look pushes it to the server", async () => {
    useSettingsStore.getState().setShellCommandStyle("terminal");
    await settle();
    expect(puts.some((p) => p.shellCommandStyle === "terminal")).toBe(true);
    expect(useSettingsStore.getState().shellCommandStyle).toBe("terminal");
  });

  it("the server's look is applied on load, and a device's earlier look is kept by carrying it up", async () => {
    serverPrefs = { shellCommandStyle: "card" };
    await useSettingsStore.getState().fetchServerInfo();
    expect(useSettingsStore.getState().shellCommandStyle).toBe("card");
    expect(stored().shellCommandStyle).toBe("card");
    await settle();
    expect(puts.some((p) => "shellCommandStyle" in p)).toBe(false);

    // A device that chose the Claude Code look while it was stored only here; the server has none yet.
    useSettingsStore.setState({ shellCommandStyle: "terminal" });
    memStore["ppm-settings"] = JSON.stringify({ ...stored(), shellCommandStyle: "terminal" });
    serverPrefs = {};
    puts.length = 0;
    await useSettingsStore.getState().fetchServerInfo();
    await settle();
    expect(puts.some((p) => p.shellCommandStyle === "terminal")).toBe(true);
    expect(useSettingsStore.getState().shellCommandStyle).toBe("terminal");
  });
});
