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

// The editor area and the panel share the window less the activity bar and, when open, the left
// sidebar: the row the default is a third of. 52 + 228 here, as PPM draws them by default.
const ACTIVITY_BAR = 52;
const SIDEBAR = 228;
const row = (viewport: number, sidebar: boolean) => viewport - ACTIVITY_BAR - (sidebar ? SIDEBAR : 0);
/** The editor area beside a panel of `panel` px in that row. */
const editorBeside = (viewport: number, sidebar: boolean, panel: number) => row(viewport, sidebar) - panel;

describe("a panel never dragged is a third of the editor + panel row", () => {
  for (const viewport of [1366, 1920, 2560]) {
    for (const sidebar of [true, false]) {
      test(`${viewport}, sidebar ${sidebar ? "open" : "closed"}: the editor split in two and the panel are three equal columns`, () => {
        const r = row(viewport, sidebar);
        const panel = clampDockWidth(undefined, r, viewport);
        expect(panel).toBe(Math.round(r / 3));
        // Each half of the editor is within a pixel of the panel.
        expect(Math.abs(editorBeside(viewport, sidebar, panel) / 2 - panel)).toBeLessThanOrEqual(1);
      });
    }
  }

  test("the numbers at the three sizes", () => {
    expect(clampDockWidth(undefined, row(1366, true), 1366)).toBe(362);
    expect(clampDockWidth(undefined, row(1366, false), 1366)).toBe(438);
    expect(clampDockWidth(undefined, row(1920, true), 1920)).toBe(547);
    expect(clampDockWidth(undefined, row(1920, false), 1920)).toBe(623);
    expect(clampDockWidth(undefined, row(2560, true), 2560)).toBe(760);
    expect(clampDockWidth(undefined, row(2560, false), 2560)).toBe(836);
  });

  test("opening and closing the sidebar moves it, since nothing was saved", () => {
    const open = clampDockWidth(undefined, row(1920, true), 1920);
    const closed = clampDockWidth(undefined, row(1920, false), 1920);
    expect(closed - open).toBe(Math.round(SIDEBAR / 3));
  });

  test("before the row is measured, a third of the window; without either, the initial width", () => {
    expect(defaultDockWidth(0, 1920)).toBe(640);
    expect(clampDockWidth(undefined, 0, 1920)).toBe(640);
    expect(defaultDockWidth(0, 0)).toBe(DOCK_WIDTH.initial);
    expect(clampDockWidth(undefined, 0, 0)).toBe(DOCK_WIDTH.initial);
  });

  test("a row so narrow that a third is under the minimum gets the minimum", () => {
    // 900 with the sidebar open: row 620, a third 207, and 620 - 480 leaves 140.
    expect(clampDockWidth(undefined, row(900, true), 900)).toBe(DOCK_WIDTH.min);
    // 1100 with it closed: row 1048, a third 349, which the editor's 480 still leaves room for.
    expect(clampDockWidth(undefined, row(1100, false), 1100)).toBe(349);
  });

  test("follows the window as it resizes", () => {
    expect(clampDockWidth(undefined, row(2560, true), 2560)).toBe(760);
    expect(clampDockWidth(undefined, row(1920, true), 1920)).toBe(547);
    expect(clampDockWidth(undefined, row(1366, true), 1366)).toBe(362);
    expect(clampDockWidth(undefined, row(2560, true), 2560)).toBe(760);
  });
});

describe("a dragged width is kept", () => {
  test("the saved width wins over the third, at any size and with the sidebar either way", () => {
    for (const viewport of [1366, 1920, 2560]) {
      for (const sidebar of [true, false]) expect(clampDockWidth(500, row(viewport, sidebar), viewport)).toBe(500);
    }
  });

  test("a saved 440 stays 440: only a drag ever saves a width", () => {
    expect(clampDockWidth(440, row(1920, true), 1920)).toBe(440);
  });

  test("shrinking the window clamps it for the draw, and growing it back restores it", () => {
    expect(clampDockWidth(1000, row(2560, true), 2560)).toBe(1000);
    // At 1366 the cap is 720, and the editor needs 480 of the 1086 row: 606.
    expect(clampDockWidth(1000, row(1366, true), 1366)).toBe(row(1366, true) - DOCK_WIDTH.editorMin);
    // The saved value is untouched, so back at 2560 it is 1000 again.
    expect(clampDockWidth(1000, row(2560, true), 2560)).toBe(1000);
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

  test("a third of the row always fits under it", () => {
    for (const w of [768, 1024, 1366, 1440, 1920, 2560, 3440, 5120]) {
      for (const sidebar of [true, false]) {
        expect(defaultDockWidth(row(w, sidebar), w)).toBeLessThanOrEqual(dockMaxWidth(w));
      }
    }
  });

  test("a drag past the cap stops at it", () => {
    expect(clampDockWidth(5000, row(2560, true), 2560)).toBe(1280);
    expect(clampDockWidth(5000, row(1920, false), 1920)).toBe(960);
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
