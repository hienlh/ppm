/**
 * No viewer control may sit on the remote screen (TS cd8225591, a6c5708be): in a small window the toolbar,
 * the session bar and the file buttons once floated over the host's Start button, so a click there went to
 * the viewer instead of the machine. TS checks it in a real Chromium against its stand-in hosts
 * (`remote-viewer-start-button-e2e.mjs`); ppm-rs has neither stand-in, so the layout that guarantees it is
 * pinned here on the rendered DOM:
 * - desktop: every persistent control is in the strip above the picture, a sibling in the column's flow
 *   (never `absolute`), and the picture area holds the canvas and no control;
 * - phone: the stage starts where the top strip ends and stops where the bottom bar begins, at their
 *   measured heights.
 */
import { afterAll, afterEach, describe, expect, it } from "bun:test";
import { installDom, mount, uninstallDom, type Mounted } from "./helpers/react-dom";

installDom();
const { createElement, createRef } = await import("react");
const { RemoteViewerDesktop } = await import("../../src/web/remote-viewer/remote-viewer-desktop");
const { RemoteViewerMobile } = await import("../../src/web/remote-viewer/remote-viewer-mobile");
type Connection = import("../../src/web/remote-viewer/remote-viewer-contract").RemoteViewerConnection;
type Settings = import("../../src/web/remote-viewer/remote-viewer-contract").RemoteViewerSettings;
type Host = import("../../src/web/remote-viewer/remote-viewer-contract").RemoteViewerHost;

const noop = () => {};
const connection = {
  connState: "streaming", errorMessage: null, decoderStatus: "ready", decoderErrorMessage: null,
  sendMessage: noop, reconnect: noop, getTotalBytes: () => 0, getFrameCount: () => 0,
  frameSize: { width: 1920, height: 1080 }, quality: { preset: "balanced", held: 0 },
  setQuality: noop, setCustomQuality: noop, showCursor: true, setShowCursor: noop,
  codec: null, setCodec: noop, audioOn: false, setAudioOn: noop, getAudioTracks: () => [],
  privacyOn: false, privacyError: null, setPrivacyOn: noop,
  hostModeId: null, hostOriginalModeId: null, resolutionError: null, setHostMode: noop,
  inputBlocked: null, secureScreen: false, pendingHostClipboard: null, clearHostClipboard: noop,
  sendClipboard: noop, requestHostClipboard: noop,
} as unknown as Connection;
const settings = {
  statsVisible: false, toggleStats: noop, viewStyle: "adaptive", setViewStyle: noop, customScale: 100,
  setCustomScale: noop, clipboardSync: true, setClipboardSync: noop, qualityChoice: "balanced",
  customQualityPercent: 70, customFps: 30, customQualityMore: false, setCustomQualityMore: noop,
  cursorSize: "normal", setCursorSize: noop, touchInputMode: "touch", setTouchInputMode: noop,
  viewerScreen: "auto", setViewerScreen: noop,
} as unknown as Settings;
const host = {
  display: { displays: [{ id: "d1", label: "Display 1", primary: true, width: 1920, height: 1080 }], current: undefined, select: noop, next: noop },
  codecs: ["libx264"], hostModes: [], canResizeHost: false, audioReason: null, privacyReason: null,
  privacyCanBlank: false, clipboardFix: null,
} as unknown as Host;

const button = (id: string) => createElement("button", { "data-testid": id, type: "button" }, id);
const by = (root: ParentNode, id: string) => root.querySelector(`[data-testid="${id}"]`) as HTMLElement | null;

/**
 * Heights for the two measured parts of the phone screen: the top strip, and the block in the bottom bar that
 * holds the key bar and the toolbar (the panels above it open over the picture on demand and are not counted).
 */
function measure({ strip, toolbar }: { strip: number; toolbar: number }): void {
  HTMLElement.prototype.getBoundingClientRect = function (this: HTMLElement) {
    const inBottomBar = this.parentElement?.getAttribute("data-testid") === "remote-desktop-mobile-bottom-bar";
    const height = this.getAttribute("data-testid") === "remote-desktop-mobile-controls-strip" ? strip
      : inBottomBar && !this.hasAttribute("data-testid") && this.querySelector("button") ? toolbar : 0;
    return { x: 0, y: 0, top: 0, left: 0, right: 390, bottom: height, width: 390, height, toJSON() {} } as DOMRect;
  };
}

let mounted: Mounted | null = null;
const realRect = HTMLElement.prototype.getBoundingClientRect;
afterEach(async () => {
  await mounted?.unmount();
  mounted = null;
  HTMLElement.prototype.getBoundingClientRect = realRect;
});
afterAll(uninstallDom);

describe("desktop viewer", () => {
  it("puts the toolbar and the host's controls in the strip above the picture, none over it", async () => {
    mounted = await mount(createElement(RemoteViewerDesktop, {
      canvasRef: createRef<HTMLCanvasElement>(), connection, settings, host,
      controlsStart: button("session-controls"), controlsEnd: button("file-buttons"),
    }));
    const root = by(mounted.container, "remote-desktop-window")!;
    const strip = by(root, "remote-desktop-controls-bar")!;
    const picture = by(root, "remote-desktop-picture-area")!;
    expect(strip).not.toBeNull();
    expect(picture).not.toBeNull();
    // Two rows of one column: the strip first, then the picture, both in flow.
    expect(root.className).toContain("flex-col");
    expect([...root.children]).toEqual([strip, picture]);
    expect(strip.className).not.toContain("absolute");
    expect(strip.className).toContain("shrink-0");
    // The host's controls and every toolbar button are in the strip.
    expect(strip.contains(by(root, "session-controls"))).toBe(true);
    expect(strip.contains(by(root, "file-buttons"))).toBe(true);
    const buttons = [...root.querySelectorAll("button")];
    expect(buttons.length).toBeGreaterThan(2);
    for (const b of buttons) expect(strip.contains(b)).toBe(true);
    // The picture holds the canvas and no control at all.
    expect(picture.contains(by(root, "remote-desktop-canvas"))).toBe(true);
    expect(picture.querySelectorAll("button, [role=button], [role=menu], input, select")).toHaveLength(0);
  });
});

describe("phone viewer", () => {
  it("starts the stage below the top strip and ends it above the bottom bar, at their measured heights", async () => {
    // happy-dom lays nothing out: give the strip and the toolbar the heights a phone would.
    measure({ strip: 44, toolbar: 56 });
    mounted = await mount(createElement(RemoteViewerMobile, {
      canvasRef: createRef<HTMLCanvasElement>(), connection, settings, host, onClose: noop,
      controlsTop: button("session-controls"),
    }));
    const view = by(mounted.container, "remote-desktop-mobile-view")!;
    const strip = by(view, "remote-desktop-mobile-controls-strip")!;
    const stage = by(view, "remote-desktop-mobile-stage-container")!;
    const bottom = by(view, "remote-desktop-mobile-bottom-bar")!;
    expect(strip.contains(by(view, "session-controls"))).toBe(true);
    expect(stage.style.top).toBe("44px");
    expect(stage.style.bottom).toBe("56px");
    // Neither the strip nor the bar is inside the stage, and the stage holds no control of its own.
    expect(stage.contains(strip)).toBe(false);
    expect(stage.contains(bottom)).toBe(false);
    expect(stage.querySelectorAll("button, [role=button]")).toHaveLength(0);
    expect(stage.contains(by(view, "remote-desktop-canvas"))).toBe(true);
  });

  it("takes the whole height for the stage top when there is no strip", async () => {
    measure({ strip: 44, toolbar: 56 });
    mounted = await mount(createElement(RemoteViewerMobile, {
      canvasRef: createRef<HTMLCanvasElement>(), connection, settings, host, onClose: noop,
    }));
    const stage = by(mounted.container, "remote-desktop-mobile-stage-container")!;
    expect(by(mounted.container, "remote-desktop-mobile-controls-strip")).toBeNull();
    expect(stage.style.top).toBe("0px");
    expect(stage.style.bottom).toBe("56px");
  });
});
