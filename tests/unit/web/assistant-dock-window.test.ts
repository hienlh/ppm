import { describe, expect, test } from "bun:test";
import {
  ASSISTANT_DOCK_KEY,
  DOCK_WIDTH,
  clampDockWidth,
  decideAssistantToggle,
  defaultDockWidth,
  dockMaxWidth,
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

// The editor area and the panel share the window less the rail and an open sidebar; 348 here
// (48 rail + 300 sidebar), which is what the clamp's editor minimum is measured against.
const CHROME = 348;
const row = (viewport: number) => viewport - CHROME;

describe("a panel never dragged takes a third of the window", () => {
  test("1366: a third, 455", () => {
    expect(defaultDockWidth(1366)).toBe(455);
    expect(clampDockWidth(undefined, row(1366), 1366)).toBe(455);
  });

  test("1920: a third, 640", () => {
    expect(clampDockWidth(undefined, row(1920), 1920)).toBe(640);
  });

  test("2560: a third, 853, which the old fixed 720 cap could not reach", () => {
    expect(clampDockWidth(undefined, row(2560), 2560)).toBe(853);
    expect(853).toBeGreaterThan(DOCK_WIDTH.max);
  });

  test("a window so narrow that a third is under the minimum gets the minimum", () => {
    // 900 / 3 = 300 < 320.
    expect(clampDockWidth(undefined, 0, 900)).toBe(DOCK_WIDTH.min);
    // And the editor minimum cannot push it under the minimum either.
    expect(clampDockWidth(undefined, row(900), 900)).toBe(DOCK_WIDTH.min);
  });

  test("the editor's minimum wins over the third when the sidebar takes the room", () => {
    // 1100 / 3 = 367, but 1100 - 348 - 480 leaves 272: the panel shrinks to the floor, 320.
    expect(clampDockWidth(undefined, row(1100), 1100)).toBe(DOCK_WIDTH.min);
    // Sidebar closed (rail only): 1100 - 48 - 480 = 572, so the third fits.
    expect(clampDockWidth(undefined, 1100 - 48, 1100)).toBe(367);
  });

  test("the window unknown falls back to the fixed initial width", () => {
    expect(defaultDockWidth(0)).toBe(DOCK_WIDTH.initial);
    expect(clampDockWidth(undefined, 0, 0)).toBe(DOCK_WIDTH.initial);
  });

  test("follows the window as it resizes, since nothing was saved", () => {
    expect(clampDockWidth(undefined, row(2560), 2560)).toBe(853);
    expect(clampDockWidth(undefined, row(1920), 1920)).toBe(640);
    expect(clampDockWidth(undefined, row(1366), 1366)).toBe(455);
    expect(clampDockWidth(undefined, row(2560), 2560)).toBe(853);
  });
});

describe("a dragged width is kept", () => {
  test("the saved width wins over the third, at any window size", () => {
    expect(clampDockWidth(500, row(1366), 1366)).toBe(500);
    expect(clampDockWidth(500, row(1920), 1920)).toBe(500);
    expect(clampDockWidth(500, row(2560), 2560)).toBe(500);
  });

  test("a saved 440 stays 440: only a drag ever saves a width", () => {
    expect(clampDockWidth(440, row(1920), 1920)).toBe(440);
  });

  test("shrinking the window clamps it for the draw, and growing it back restores it", () => {
    // Dragged to 853 on a 2560 window.
    expect(clampDockWidth(853, row(2560), 2560)).toBe(853);
    // At 1366 the cap is 720 and the editor needs 480 of 1018: 538.
    expect(clampDockWidth(853, row(1366), 1366)).toBe(1366 - CHROME - DOCK_WIDTH.editorMin);
    // The saved value is untouched, so back at 2560 it is 853 again.
    expect(clampDockWidth(853, row(2560), 2560)).toBe(853);
  });
});

describe("the cap", () => {
  test("half the window on a wide one, never under the old 720", () => {
    expect(dockMaxWidth(0)).toBe(720);
    expect(dockMaxWidth(1366)).toBe(720);
    expect(dockMaxWidth(1440)).toBe(720);
    expect(dockMaxWidth(1920)).toBe(960);
    expect(dockMaxWidth(2560)).toBe(1280);
  });

  test("a third always fits under it", () => {
    for (const w of [768, 1024, 1366, 1440, 1920, 2560, 3440, 5120]) {
      expect(defaultDockWidth(w)).toBeLessThanOrEqual(dockMaxWidth(w));
    }
  });

  test("a drag past the cap stops at it", () => {
    expect(clampDockWidth(5000, row(2560), 2560)).toBe(1280);
    expect(clampDockWidth(5000, row(1920), 1920)).toBe(960);
    // Without a measured row, only the cap applies.
    expect(clampDockWidth(5000, 0, 3440)).toBe(1720);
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
