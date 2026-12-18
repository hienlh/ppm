import { afterAll, afterEach, beforeEach, expect, test } from "bun:test";
import { installDom, mount, uninstallDom } from "./helpers/react-dom";
installDom();
const { act } = await import("react");
const { ordinaryViewerCannotWork } = await import("../../src/web/components/remote-desktop/remote-desktop-viewer-cannot-work");
const { RemoteDesktopReadinessGate } = await import("../../src/web/components/remote-desktop/remote-desktop-readiness-gate");
type Caps = NonNullable<Parameters<typeof ordinaryViewerCannotWork>[0]>;
afterAll(uninstallDom);

const row = (over: Record<string, unknown> = {}) => ({
  id: "win-session", ok: false, gates: "video", title: "Windows session on screen",
  detail: "Your Windows session (#2) is disconnected.", actions: [{ kind: "host", label: "Bring session back", action: "reattach" }], ...over,
});
const caps = (over: Record<string, unknown> = {}): Caps => ({
  displays: [], encoders: ["h264_nvenc", "libx264"], ffmpegAvailable: true, videoAvailable: false, inputAvailable: true,
  authRequired: true, platform: "win32", platformSupported: true, requirements: [], videoReady: true, inputReady: true,
  clipboard: { available: false, action: null }, audio: { available: false, reason: null },
  privacy: { available: false, reason: null, canBlank: false }, resolutions: { output: null, modes: [], reason: null },
  ...over,
}) as unknown as Caps;

// ---- the rule ---------------------------------------------------------------------------------------------------------

test("a host that is merely not ready keeps its checklist: a disconnected Windows session has a button that fixes it", () => {
  // This machine on 18/12: ffmpeg fine, the Windows session disconnected, videoReady false.
  expect(ordinaryViewerCannotWork(caps({ videoReady: false, requirements: [row()] }), false)).toBe(false);
  // No ffmpeg, with its install action; a display that is off, with its host action.
  expect(ordinaryViewerCannotWork(caps({ videoReady: false, requirements: [row({ id: "ffmpeg", actions: [{ kind: "install", label: "Install" }] })] }), false)).toBe(false);
  expect(ordinaryViewerCannotWork(caps({ videoReady: false, requirements: [row({ id: "display", actions: [{ kind: "host", label: "Turn on", action: "display-on" }] })] }), false)).toBe(false);
  // One row with a fix is enough to keep the checklist, even beside one without.
  expect(ordinaryViewerCannotWork(caps({ videoReady: false, requirements: [row({ actions: [] }), row({ id: "ffmpeg" })] }), false)).toBe(false);
});

test("a ready host, and one not heard from yet, never leave", () => {
  expect(ordinaryViewerCannotWork(caps(), false)).toBe(false);
  expect(ordinaryViewerCannotWork(null, false)).toBe(false);
  // An input-only gap never blocks the picture.
  expect(ordinaryViewerCannotWork(caps({ inputReady: false, requirements: [row({ gates: "input" })] }), false)).toBe(false);
});

test("it leaves only when the checklist has nothing to offer", () => {
  expect(ordinaryViewerCannotWork(null, true)).toBe(true);                       // capabilities cannot be read
  expect(ordinaryViewerCannotWork(caps({ platformSupported: false }), false)).toBe(true); // no capture of PPM's own here
  expect(ordinaryViewerCannotWork(caps({ videoReady: false, requirements: [row({ actions: [] })] }), false)).toBe(true);
  expect(ordinaryViewerCannotWork(caps({ videoReady: false, requirements: [] }), false)).toBe(true); // not ready, no row to say why
  // An older host that does not send the field is not "unsupported".
  const old = caps({ videoReady: true }) as unknown as Record<string, unknown>;
  delete old.platformSupported;
  expect(ordinaryViewerCannotWork(old as unknown as Caps, false)).toBe(false);
});

// ---- the gate: what the person sees -----------------------------------------------------------------------------------

const realFetch = globalThis.fetch;
let served: Caps = caps();
beforeEach(() => {
  globalThis.fetch = (async (input: RequestInfo | URL) => {
    const url = String(input);
    if (url.includes("/api/remote-desktop/capabilities")) {
      if (served === (null as unknown as Caps)) return new Response("nope", { status: 500 });
      return Response.json({ ok: true, data: served });
    }
    return Response.json({ ok: true, data: {} });
  }) as unknown as typeof fetch;
});
afterEach(() => { globalThis.fetch = realFetch; });

const settle = () => act(async () => { await new Promise((r) => setTimeout(r, 80)); });

async function openGate(onViewerCannotWork: () => void) {
  const view = await mount(
    <RemoteDesktopReadinessGate onCancel={() => {}} onViewerCannotWork={onViewerCannotWork}>
      <div data-testid="viewer" />
    </RemoteDesktopReadinessGate>,
  );
  await settle();
  return view;
}

test("disconnected Windows session: the gate shows the checklist with Bring session back and does not leave", async () => {
  served = caps({ videoReady: false, requirements: [row()] });
  let left = 0;
  const view = await openGate(() => { left += 1; });
  try {
    expect(view.container.querySelector('[data-testid="remote-desktop-readiness-gate"]')).not.toBeNull();
    expect(view.container.textContent).toContain("Bring session back");
    expect(view.container.querySelector('[data-testid="viewer"]')).toBeNull();
    expect(left).toBe(0);
  } finally { await view.unmount(); }
});

test("a failing video row with nothing to press hands the opening over, once", async () => {
  served = caps({ videoReady: false, requirements: [row({ actions: [] })] });
  let left = 0;
  const view = await openGate(() => { left += 1; });
  try { expect(left).toBe(1); } finally { await view.unmount(); }
});

test("a ready host shows the viewer and never leaves", async () => {
  served = caps();
  let left = 0;
  const view = await openGate(() => { left += 1; });
  try {
    expect(view.container.querySelector('[data-testid="viewer"]')).not.toBeNull();
    expect(left).toBe(0);
  } finally { await view.unmount(); }
});

test("capabilities that cannot be read hand the opening over", async () => {
  served = null as unknown as Caps;
  let left = 0;
  const view = await openGate(() => { left += 1; });
  try { expect(left).toBe(1); } finally { await view.unmount(); }
});
