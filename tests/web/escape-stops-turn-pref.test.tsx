/**
 * "Escape stops the AI" is a server pref now (it was this browser's localStorage only): one value on every
 * device, changeable by the PPM Assistant. A machine that had it off keeps it off, and the Escape key reads
 * whatever the store holds at the moment of the press, which follows the server.
 */
import { afterAll, afterEach, beforeEach, describe, expect, it } from "bun:test";
import { act } from "react";
import { installDom, uninstallDom, mount, type Mounted } from "./helpers/react-dom";

installDom();
afterAll(() => uninstallDom());

const { carryLocalEscapeOff } = await import("../../src/web/lib/escape-stop-pref");
const { useEscapeStopsTurn, CHAT_COMPOSER_ATTR } = await import("../../src/web/lib/chat-escape-stop");
const { useSettingsStore } = await import("../../src/web/stores/settings-store");
const { usePanelStore } = await import("../../src/web/stores/panel-store");
const { SETTINGS_EVENT_SECTIONS, isSettingsSection } = await import("../../src/shared/settings-events");
const { refreshAppWideSettings } = await import("../../src/web/lib/settings-live-refresh");
const { useRef } = await import("react");

type Call = { url: string; method: string; body: unknown };
let calls: Call[] = [];
let serverPrefs: Record<string, unknown> = {};
const realFetch = globalThis.fetch;

function fakeFetch(input: RequestInfo | URL, init?: RequestInit): Promise<Response> {
  const url = String(input);
  const method = init?.method ?? "GET";
  calls.push({ url, method, body: init?.body ? JSON.parse(String(init.body)) : undefined });
  const data =
    url.includes("/api/settings/ui-prefs") ? serverPrefs
    : url.includes("/api/settings/theme") ? { theme: null }
    : url.includes("/api/info") ? { device_name: "t", version: "0", tunnel_active: false, minimal_mode: false }
    : {};
  return Promise.resolve(new Response(JSON.stringify({ ok: true, data }), { headers: { "Content-Type": "application/json" } }));
}

beforeEach(() => {
  calls = [];
  serverPrefs = {};
  localStorage.clear();
  useSettingsStore.setState({ escapeStopsTurn: true });
  globalThis.fetch = fakeFetch as typeof fetch;
});
afterEach(() => {
  globalThis.fetch = realFetch;
});

const puts = () => calls.filter((c) => c.method === "PUT" && c.url.includes("/api/settings/ui-prefs"));
const wait = (ms: number) => new Promise((r) => setTimeout(r, ms));

describe("carryLocalEscapeOff", () => {
  it("carries an explicit local off up only while the server has no value", () => {
    expect(carryLocalEscapeOff(false, undefined)).toBe(false);
    expect(carryLocalEscapeOff(false, null)).toBe(false);
  });
  it("never lets the local value win over a server one", () => {
    expect(carryLocalEscapeOff(false, true)).toBeNull();
    expect(carryLocalEscapeOff(false, false)).toBeNull();
  });
  it("sends nothing for the default: unset or on", () => {
    expect(carryLocalEscapeOff(undefined, undefined)).toBeNull();
    expect(carryLocalEscapeOff(true, undefined)).toBeNull();
    expect(carryLocalEscapeOff("false", undefined)).toBeNull();
  });
});

describe("the switch is kept on the server", () => {
  it("setEscapeStopsTurn saves it locally and sends it to /api/settings/ui-prefs", async () => {
    useSettingsStore.getState().setEscapeStopsTurn(false);
    expect(useSettingsStore.getState().escapeStopsTurn).toBe(false);
    expect(JSON.parse(localStorage.getItem("ppm-settings")!).escapeStopsTurn).toBe(false);
    await wait(450); // the push is debounced by 400 ms
    expect(puts().map((c) => c.body)).toEqual([{ escapeStopsTurn: false }]);
  });

  it("a first read with the server's value applies it, whatever this browser held", async () => {
    localStorage.setItem("ppm-settings", JSON.stringify({ escapeStopsTurn: false }));
    serverPrefs = { escapeStopsTurn: true };
    await useSettingsStore.getState().fetchServerInfo();
    expect(useSettingsStore.getState().escapeStopsTurn).toBe(true);
    await wait(450);
    expect(puts()).toEqual([]); // the server's answer is not echoed back
  });

  it("a machine that had it off keeps it off: the first read with no server value carries the off up", async () => {
    localStorage.setItem("ppm-settings", JSON.stringify({ escapeStopsTurn: false }));
    useSettingsStore.setState({ escapeStopsTurn: false });
    serverPrefs = {}; // nothing saved yet
    await useSettingsStore.getState().fetchServerInfo();
    expect(useSettingsStore.getState().escapeStopsTurn).toBe(false); // not overwritten to on
    await wait(450);
    expect(puts().map((c) => c.body)).toEqual([{ escapeStopsTurn: false }]);
  });

  it("a machine that never touched it sends nothing and stays on", async () => {
    serverPrefs = {};
    await useSettingsStore.getState().fetchServerInfo();
    expect(useSettingsStore.getState().escapeStopsTurn).toBe(true);
    await wait(450);
    expect(puts()).toEqual([]);
  });

  it("the server announcing `ui-prefs` makes every page read the value again", async () => {
    expect(isSettingsSection("ui-prefs")).toBe(true);
    expect(SETTINGS_EVENT_SECTIONS).toContain("ui-prefs");
    serverPrefs = { escapeStopsTurn: false }; // the PPM Assistant switched it off
    await refreshAppWideSettings("ui-prefs");
    expect(useSettingsStore.getState().escapeStopsTurn).toBe(false);
    serverPrefs = { escapeStopsTurn: true };
    await refreshAppWideSettings("ui-prefs");
    expect(useSettingsStore.getState().escapeStopsTurn).toBe(true);
  });
});

let stops = 0;
function Chat() {
  const root = useRef<HTMLDivElement>(null);
  useEscapeStopsTurn(root, true, () => { stops += 1; });
  return (
    <div data-tab-pool-id="t1">
      <div ref={root}>
        <textarea aria-label="Message" {...{ [CHAT_COMPOSER_ATTR]: "" }} />
      </div>
    </div>
  );
}

describe("Escape reads the server's value at the key press", () => {
  let view: Mounted | null = null;
  beforeEach(async () => {
    stops = 0;
    usePanelStore.setState({ panels: { p1: { activeTabId: "t1", tabs: [] } } as never, focusedPanelId: "p1" } as never);
    view = await mount(<Chat />);
  });
  afterEach(async () => {
    await view?.unmount();
    view = null;
  });
  const press = () => {
    const e = new KeyboardEvent("keydown", { key: "Escape", bubbles: true, cancelable: true });
    act(() => { document.body.dispatchEvent(e); });
  };

  it("stops while on, ignores the press once the server turned it off, stops again when it is back on", async () => {
    press();
    expect(stops).toBe(1);
    serverPrefs = { escapeStopsTurn: false };
    await refreshAppWideSettings("ui-prefs");
    press();
    expect(stops).toBe(1);
    serverPrefs = { escapeStopsTurn: true };
    await refreshAppWideSettings("ui-prefs");
    press();
    expect(stops).toBe(2);
  });
});
