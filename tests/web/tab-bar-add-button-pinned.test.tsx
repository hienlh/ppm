/**
 * The tab bar's "+" (new tab / command palette) must stay in sight (ppm/106).
 *
 * With Wrap Tabs on, the tabs live in an `overflow-y-auto` area; the "+" used to be its last
 * child, so it sat at the end of the last row and a tall area (many tabs, a tablet) scrolled it
 * away. In wrap mode it is now a sibling *beside* that area, pinned over the first row; without
 * wrap it stays the sticky last child of the horizontally scrolling row.
 */
import { afterAll, afterEach, expect, it } from "bun:test";
import { installDom, uninstallDom, mount, type Mounted } from "./helpers/react-dom";

// happy-dom's observers are not installed by the helper; the tab bar only needs them to exist.
const g = globalThis as Record<string, unknown>;
const observerStubs = ["ResizeObserver", "MutationObserver"].map((name) => [name, g[name]] as const);
class NoopObserver { observe() {} unobserve() {} disconnect() {} takeRecords() { return []; } }

installDom();
for (const [name] of observerStubs) g[name] = NoopObserver;
afterAll(() => {
  for (const [name, original] of observerStubs) { if (original === undefined) delete g[name]; else g[name] = original; }
  uninstallDom();
});
const { TabBar } = await import("../../src/web/components/layout/tab-bar");
const { useSettingsStore } = await import("../../src/web/stores/settings-store");
const { tabAddButtonClass, tabAddPinnedClass } = await import("../../src/web/lib/tab-bar-style");

let view: Mounted | null = null;
afterEach(async () => {
  await view?.unmount();
  view = null;
  useSettingsStore.setState({ tabWrap: false });
});

const addButton = () => document.querySelector<HTMLButtonElement>('button[title^="Open command palette"]');

it("without wrap the + is inside the scrolling tab row and sticky", async () => {
  useSettingsStore.setState({ tabWrap: false });
  view = await mount(<TabBar panelId="main" />);
  const button = addButton();
  expect(button).not.toBeNull();
  expect(button!.closest(".scrollbar-none")).not.toBeNull();
  expect(button!.className).toContain("sticky");
});

it("with wrap the + sits outside the scroll area, pinned to the first row", async () => {
  useSettingsStore.setState({ tabWrap: true });
  view = await mount(<TabBar panelId="main" />);
  const button = addButton();
  expect(button).not.toBeNull();
  expect(button!.closest(".scrollbar-none")).toBeNull();
  expect(button!.className).toContain("absolute");
  // Beside the scroll area, in the bar itself, so wrapping can never move it below the tabs.
  const scroll = document.querySelector(".scrollbar-none")!;
  expect(button!.parentElement).toBe(scroll.parentElement);
});

it("every tab style pins the + to the first row in wrap mode", () => {
  for (const style of ["default", "boxed", "pill"] as const) {
    expect(tabAddPinnedClass(style)).toContain("absolute");
    expect(tabAddPinnedClass(style)).not.toContain("sticky");
    expect(tabAddButtonClass(style)).not.toContain("absolute");
  }
});
