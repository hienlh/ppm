/**
 * The player plays every video, so its buttons follow the design rule (src/web/lib/control-size.ts): the bar's icon
 * buttons and the gear are the 24px / 22px small icon button, and nothing on the bar keeps a 44px minimum. The tap
 * zones on the picture are not buttons and keep their size.
 */
import { afterAll, afterEach, expect, it } from "bun:test";
import { createElement } from "react";
import { installDom, installGlobal, uninstallDom, mount, type Mounted } from "./helpers/react-dom.tsx";

installDom();
installGlobal("MutationObserver", (window as unknown as { MutationObserver: unknown }).MutationObserver);
afterAll(uninstallDom);

const { VideoPlayer } = await import("../../src/web/components/editor/video-player/video-player");
const { ICON_CONTROL_SIZE } = await import("../../src/web/lib/control-size");

let view: Mounted | null = null;
afterEach(async () => { await view?.unmount(); view = null; });

it("sizes the bar's icon buttons by the design rule, with no 44px minimum anywhere on the bar", async () => {
  view = await mount(createElement(VideoPlayer, { filePath: "clip.mp4", projectName: "proj", mode: "native" }));
  const bar = view.container.querySelector<HTMLElement>('[data-testid="video-controls"]')!;
  for (const label of ["Play", "Mute", "Fullscreen", "Playback settings"]) {
    const button = bar.querySelector<HTMLElement>(`button[aria-label="${label}"]`);
    expect(button, label).not.toBeNull();
    expect(button!.className, label).toContain(ICON_CONTROL_SIZE);
  }
  for (const el of bar.querySelectorAll<HTMLElement>("button, input")) expect(el.className).not.toMatch(/(^|\s)(min-h-11|size-11|h-11)(\s|$)/);
});
