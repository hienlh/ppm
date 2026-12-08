import { describe, expect, test } from "bun:test";
import {
  ASSISTANT_DOCK_KEY,
  DOCK_WIDTH,
  clampDockWidth,
  decideAssistantToggle,
  findAssistantDockWindow,
  isAssistantDockWindow,
  migrateAssistantWindows,
  parsePlacement,
} from "../../../src/web/lib/assistant-dock-window";

describe("isAssistantDockWindow", () => {
  test("only a tab-host window marked assistantDock is the side panel", () => {
    expect(isAssistantDockWindow({ kind: "tab-host", payload: { [ASSISTANT_DOCK_KEY]: true } })).toBe(true);
    expect(isAssistantDockWindow({ kind: "tab-host", payload: { title: "PPM Assistant" } })).toBe(false);
    expect(isAssistantDockWindow({ kind: "tab-host", payload: { [ASSISTANT_DOCK_KEY]: false } })).toBe(false);
    expect(isAssistantDockWindow({ kind: "settings", payload: { [ASSISTANT_DOCK_KEY]: true } })).toBe(false);
    expect(isAssistantDockWindow(undefined)).toBe(false);
  });

  test("finds the side panel among the windows", () => {
    const windows = {
      a: { id: "a", kind: "tab-host", payload: { title: "notes.md" } },
      b: { id: "b", kind: "tab-host", payload: { [ASSISTANT_DOCK_KEY]: true } },
    };
    expect(findAssistantDockWindow(windows)?.id).toBe("b");
    expect(findAssistantDockWindow({ a: windows.a })).toBeUndefined();
  });
});

describe("clampDockWidth", () => {
  test("a missing or unreadable width is the initial one", () => {
    expect(clampDockWidth(undefined)).toBe(DOCK_WIDTH.initial);
    expect(clampDockWidth("wide")).toBe(DOCK_WIDTH.initial);
    expect(clampDockWidth(Number.NaN)).toBe(DOCK_WIDTH.initial);
  });

  test("kept between the bounds", () => {
    expect(clampDockWidth(100)).toBe(DOCK_WIDTH.min);
    expect(clampDockWidth(5000)).toBe(DOCK_WIDTH.max);
    expect(clampDockWidth(512.6)).toBe(513);
  });

  test("the editor keeps its minimum beside the panel", () => {
    // 1280 viewport, 300 sidebar: the editor area and the panel share 980.
    expect(clampDockWidth(720, 980)).toBe(980 - DOCK_WIDTH.editorMin);
    expect(clampDockWidth(440, 980)).toBe(440);
  });

  test("never below the minimum, even when the row is too narrow for both", () => {
    expect(clampDockWidth(440, 600)).toBe(DOCK_WIDTH.min);
  });
});

describe("decideAssistantToggle", () => {
  const base = { mobile: false, dock: "none" as const, inGrid: false, placement: "side" as const };

  test("a phone opens the tab, whatever else is true", () => {
    expect(decideAssistantToggle({ ...base, mobile: true, dock: "shown" })).toBe("open");
  });

  test("the side panel hides when shown and shows when hidden", () => {
    expect(decideAssistantToggle({ ...base, dock: "shown" })).toBe("hide");
    expect(decideAssistantToggle({ ...base, dock: "hidden" })).toBe("show");
  });

  test("a grid tab comes forward if the user keeps it there, else moves into the panel", () => {
    expect(decideAssistantToggle({ ...base, inGrid: true, placement: "grid" })).toBe("focus-tab");
    expect(decideAssistantToggle({ ...base, inGrid: true, placement: "side" })).toBe("to-side");
  });

  test("closed: opens", () => {
    expect(decideAssistantToggle(base)).toBe("open");
    expect(decideAssistantToggle({ ...base, placement: "grid" })).toBe("open");
  });
});

describe("migrateAssistantWindows", () => {
  const saved = [
    { id: "w1", kind: "tab-host", payload: { title: "PPM Assistant" } },
    { id: "w2", kind: "tab-host", payload: { title: "notes.md" } },
    { id: "w3", kind: "settings" },
  ];

  test("the Assistant's old floating window becomes the side panel; others are untouched", () => {
    const out = migrateAssistantWindows(saved, new Set(["w1"]), "side");
    expect(out[0]!.payload).toEqual({ title: "PPM Assistant", [ASSISTANT_DOCK_KEY]: true });
    expect(out[1]).toBe(saved[1]);
    expect(out[2]).toBe(saved[2]);
  });

  test("a window already marked either way is left as it is", () => {
    const marked = [{ id: "w1", kind: "tab-host", payload: { [ASSISTANT_DOCK_KEY]: false } }];
    expect(migrateAssistantWindows(marked, new Set(["w1"]), "side")[0]).toBe(marked[0]);
  });

  test("a user who keeps the Assistant in the grid gets no side panel", () => {
    expect(migrateAssistantWindows(saved, new Set(["w1"]), "grid")).toBe(saved);
  });
});

describe("parsePlacement", () => {
  test("anything but 'grid' is the side panel (the default)", () => {
    expect(parsePlacement("grid")).toBe("grid");
    expect(parsePlacement("side")).toBe("side");
    expect(parsePlacement(null)).toBe("side");
    expect(parsePlacement("left")).toBe("side");
  });
});
