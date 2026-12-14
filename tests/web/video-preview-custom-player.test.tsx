/**
 * Every video plays in PPM's own player. The browser's controls hid the speed choice in some
 * browsers' 3-dot menu (Firefox has no such menu, Android WebView has no speed item), so a video
 * file opened from the editor, a window or a card must never fall back to `<video controls>`.
 */
import { afterAll, afterEach, describe, expect, it } from "bun:test";
import { createElement } from "react";
import { installDom, uninstallDom, mount, type Mounted } from "./helpers/react-dom.tsx";

installDom();
afterAll(uninstallDom);

const { VideoPreview } = await import("../../src/web/components/editor/video-preview");

let view: Mounted | null = null;
afterEach(async () => { await view?.unmount(); view = null; });

describe("VideoPreview", () => {
  for (const file of ["clip.mp4", "clip.mov", "clip.webm"]) {
    it("plays " + file + " in the PPM player, not the browser's controls", async () => {
      view = await mount(createElement(VideoPreview, { filePath: file, projectName: "proj" }));
      expect(view.container.querySelector('[data-testid="video-player"]')).not.toBeNull();
      expect(view.container.querySelector('[data-testid="native-video"]')).toBeNull();
      const video = view.container.querySelector("video");
      expect(video).not.toBeNull();
      expect(video!.hasAttribute("controls")).toBe(false);
    });
  }
});
