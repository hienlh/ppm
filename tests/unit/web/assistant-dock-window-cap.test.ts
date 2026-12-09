// The Assistant's side panel and the floating window cap: the panel is drawn by the app shell,
// outside the window layer, so it must neither use up one of the cap's slots nor be the window
// `open()` raises at the cap. And an Assistant the user pops out on purpose stays floating after a
// reload, where a window saved by an older version becomes the panel.
import { afterAll, beforeEach, describe, expect, it } from "bun:test";
import { installGlobal, uninstallDom } from "../../helpers/react-dom.tsx";

// Installed through the helper so it is put back afterwards: a stub left on globalThis would
// stand in for localStorage in every test file that runs after this one.
const memStore: Record<string, string> = {};
installGlobal("localStorage", {
  getItem: (k: string) => memStore[k] ?? null,
  setItem: (k: string, v: string) => { memStore[k] = v; },
  removeItem: (k: string) => { delete memStore[k]; },
  clear: () => { for (const k of Object.keys(memStore)) delete memStore[k]; },
});
afterAll(uninstallDom);

const { MAX_WINDOWS } = await import("../../../src/web/components/floating-window/window-geometry");
const { useWindowStore } = await import("../../../src/web/components/floating-window/window-store");
const { ASSISTANT_DOCK_KEY, floatingWindowCount, migrateAssistantWindows } = await import("../../../src/web/lib/assistant-dock-window");

const BOUNDS = { w: 1600, h: 900 };

beforeEach(() => {
  for (const k of Object.keys(memStore)) delete memStore[k];
  useWindowStore.setState({ windows: {}, bounds: BOUNDS, restored: true });
});

describe("the floating window cap", () => {
  it("does not count the side panel", () => {
    const windows = {
      a: { kind: "tab-host", payload: { title: "notes.md" } },
      dock: { kind: "tab-host", payload: { [ASSISTANT_DOCK_KEY]: true } },
      s: { kind: "settings" },
    };
    expect(floatingWindowCount(windows)).toBe(2);
  });

  it("opens an eighth floating window beside a hidden side panel instead of raising the panel", () => {
    const store = useWindowStore.getState();
    const dock = store.open("tab-host", { [ASSISTANT_DOCK_KEY]: true });
    store.setState(dock, "minimized");
    for (let i = 0; i < MAX_WINDOWS - 1; i++) store.open("settings", { n: i });
    const eighth = useWindowStore.getState().open("settings", { n: "eighth" });
    expect(eighth).not.toBe(dock);
    expect(useWindowStore.getState().windows[dock]!.state).toBe("minimized");
    expect(floatingWindowCount(useWindowStore.getState().windows)).toBe(MAX_WINDOWS);
  });

  it("at the cap raises the oldest floating window, never the side panel", () => {
    const store = useWindowStore.getState();
    const dock = store.open("tab-host", { [ASSISTANT_DOCK_KEY]: true });
    store.setState(dock, "minimized");
    const first = store.open("settings", { n: 0 });
    for (let i = 1; i < MAX_WINDOWS; i++) store.open("settings", { n: i });
    const raised = useWindowStore.getState().open("settings", { n: "one too many" });
    expect(raised).toBe(first);
    expect(useWindowStore.getState().windows[dock]!.state).toBe("minimized");
  });

  it("still opens the side panel when eight floating windows are open", () => {
    const store = useWindowStore.getState();
    for (let i = 0; i < MAX_WINDOWS; i++) store.open("settings", { n: i });
    const dock = useWindowStore.getState().open("tab-host", { [ASSISTANT_DOCK_KEY]: true });
    expect(useWindowStore.getState().windows[dock]!.payload?.[ASSISTANT_DOCK_KEY]).toBe(true);
    expect(Object.keys(useWindowStore.getState().windows)).toHaveLength(MAX_WINDOWS + 1);
  });

  it("leaves the side panel alone when every window is minimized", () => {
    const store = useWindowStore.getState();
    const dock = store.open("tab-host", { [ASSISTANT_DOCK_KEY]: true });
    const other = store.open("settings");
    useWindowStore.getState().minimizeAll();
    expect(useWindowStore.getState().windows[dock]!.state).toBe("normal");
    expect(useWindowStore.getState().windows[other]!.state).toBe("minimized");
  });
});

describe("an Assistant popped out on purpose", () => {
  it("stays a floating window through the migration, marked false", () => {
    const saved = [{ id: "w1", kind: "tab-host", payload: { title: "PPM Assistant", [ASSISTANT_DOCK_KEY]: false } }];
    expect(migrateAssistantWindows(saved, new Set(["w1"]), "side")).toEqual(saved);
  });
});
