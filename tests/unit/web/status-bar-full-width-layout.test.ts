import { describe, expect, test } from "bun:test";
import { readFileSync } from "node:fs";
import { join } from "node:path";

const web = join(import.meta.dir, "..", "..", "..", "src", "web");
const app = readFileSync(join(web, "app.tsx"), "utf8");
const windowLayer = readFileSync(join(web, "components", "floating-window", "window-layer.tsx"), "utf8");

describe("status bar spans everything right of the sidebar", () => {
  test("the bar is drawn after the Assistant's side panel, not inside the content area", () => {
    const tabPool = app.indexOf("<TabPool />");
    const layer = app.indexOf("<WindowLayer />");
    const dock = app.indexOf("<AssistantSideDock />");
    const bar = app.indexOf("<StatusBar />");
    expect(tabPool).toBeGreaterThan(-1);
    expect(layer).toBeGreaterThan(tabPool);
    expect(dock).toBeGreaterThan(layer);
    // A bar rendered before the dock is a child of the content area again, and stops where the dock begins.
    expect(bar).toBeGreaterThan(dock);
  });

  test("the Assistant's side panel is still the content area's next sibling", () => {
    // `AssistantSideDock` measures `previousElementSibling` as the editor area.
    const between = app.slice(app.indexOf("<WindowLayer />"), app.indexOf("<AssistantSideDock />"));
    expect(between).toContain("<RulesChangeViewerHost />");
    expect(between.match(/<\/div>/g)?.length).toBe(1);
  });

  test("the window layer fills the working area instead of reserving a strip for the bar", () => {
    // The working area already ends above the bar, so a reserved strip would leave a dead 26px gap.
    expect(windowLayer).not.toContain("bottom-[26px]");
    expect(windowLayer).toMatch(/data-window-layer=""\s+className="absolute inset-0 /);
  });
});
