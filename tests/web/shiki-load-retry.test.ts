/**
 * ppm/286: the highlighter's chunks failing to load once (a flaky tunnel) left every code block of
 * that tab without colour until a reload, because the rejected promise was kept for good.
 */
import { afterAll, describe, expect, it, spyOn } from "bun:test";
import * as shiki from "shiki";
import { installDom, uninstallDom } from "./helpers/react-dom";

installDom();
afterAll(uninstallDom);

describe("a highlighter that failed to load", () => {
  it("is built again for the next block, and says so", async () => {
    const real = shiki.createHighlighter;
    let calls = 0;
    const spy = spyOn(shiki, "createHighlighter").mockImplementation(((options: Parameters<typeof real>[0]) =>
      ++calls === 1 ? Promise.reject(new Error("Failed to fetch dynamically imported module")) : real(options)) as typeof real);
    // A fresh copy of the adapter: another test file may already have built the shared one.
    const adapter: typeof import("../../src/web/theme/adapters/shiki-adapter") =
      await import("../../src/web/theme/adapters/shiki-adapter?load-retry" as string);
    let announced = 0;
    const heard = () => { announced++; };
    window.addEventListener("ppm:shiki-theme-change", heard);
    try {
      await expect(adapter.highlightToHtml("const a = 1", "ts")).rejects.toThrow("Failed to fetch");
      await expect(adapter.highlightToHtml("const a = 1", "ts")).resolves.toContain('class="shiki');
      expect(announced).toBe(1); // blocks already drawn plain redraw themselves on this
    } finally {
      window.removeEventListener("ppm:shiki-theme-change", heard);
      spy.mockRestore();
    }
  });
});
