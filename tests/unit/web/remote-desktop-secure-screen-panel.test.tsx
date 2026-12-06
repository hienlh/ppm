/**
 * The panel PPM's own Remote Desktop path shows while the PC is on a secure screen, in place of
 * ffmpeg's raw error (06/12 report): what it says, and that it is gone when the host says the
 * screen closed.
 */
import { afterAll, afterEach, describe, expect, it } from "bun:test";
import { installDom, mount, uninstallDom, type Mounted } from "../../helpers/react-dom.tsx";

installDom();
afterAll(uninstallDom);
const {
  RemoteDesktopSecureScreenPanel, SECURE_SCREEN_TITLE, SECURE_SCREEN_BODY,
} = await import("../../../src/web/remote-viewer/remote-desktop-secure-screen-panel.tsx");
const { wireQuality } = await import("../../../src/web/components/remote-desktop/use-remote-desktop-connection.ts");

let view: Mounted | undefined;
afterEach(async () => { await view?.unmount(); view = undefined; });

describe("RemoteDesktopSecureScreenPanel", () => {
  it("says what is on the PC and that the picture comes back by itself", async () => {
    view = await mount(<RemoteDesktopSecureScreenPanel active />);
    const panel = view.container.querySelector('[data-testid="remote-desktop-secure-screen"]');
    expect(panel).not.toBeNull();
    expect(panel!.textContent).toContain(SECURE_SCREEN_TITLE);
    expect(panel!.textContent).toContain(SECURE_SCREEN_BODY);
    expect(panel!.textContent).toContain("Settings → Remote Desktop");
    // Never ffmpeg's words, and nothing to reconnect: the host captures again on its own.
    expect(panel!.textContent).not.toMatch(/ffmpeg|pipe:1|Reconnect/i);
  });

  it("renders nothing while the PC is on its normal desktop", async () => {
    view = await mount(<RemoteDesktopSecureScreenPanel active={false} />);
    expect(view.container.querySelector('[data-testid="remote-desktop-secure-screen"]')).toBeNull();
  });
});

describe("wireQuality", () => {
  it("drops the message type so the rung can ride inside auth", () => {
    expect(wireQuality({ type: "quality", preset: "speed" })).toEqual({ preset: "speed" });
    expect(wireQuality({ type: "quality", preset: "custom", percent: 80, fps: 30 })).toEqual({ preset: "custom", percent: 80, fps: 30 });
  });
});
