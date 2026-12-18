import { afterAll, afterEach, beforeEach, expect, test } from "bun:test";
import { installDom, mount, click, uninstallDom } from "./helpers/react-dom";
installDom();
const React = await import("react");
const { act } = React;
const { choosePath } = await import("../../src/web/components/console-host/console-host-path-choice");
type Input = Parameters<typeof choosePath>[0];
const { useRemoteDesktopDoor } = await import("../../src/web/components/remote-desktop/use-remote-desktop-door");
const { useAdminDoorAutoReturn } = await import("../../src/web/components/remote-desktop/use-admin-door-auto-return");
const { ConsoleHostContainer } = await import("../../src/web/components/console-host/console-host-container");
const unlock = await import("../../src/web/remote-viewer/remote-desktop-unlock-admin");
const { RemoteDesktopSecureScreenPanel, SECURE_SCREEN_HINT } = await import("../../src/web/remote-viewer/remote-desktop-secure-screen-panel");
afterAll(uninstallDom);

const wait = (ms: number) => act(async () => { await new Promise((r) => setTimeout(r, ms)); });

// ---- choosePath: which door goes where ---------------------------------------------------------------------------------

const base: Input = {
  door: "ordinary", supported: true, service: "on", directReady: null,
  pageSecure: true, stableHost: true, relayEnabled: true,
};

test("ordinary door with the service on opens PPM's own viewer, counted as a plain ordinary opening", () => {
  expect(choosePath(base)).toEqual({ path: "legacy", reason: "ordinary", fallback: false });
  // Even when the service's page is ready and the relay is off: ordinary use never needs them.
  expect(choosePath({ ...base, directReady: true, relayEnabled: false }).path).toBe("legacy");
});

test("ordinary door whose viewer cannot show a picture falls through to the service's paths, counted as ordinary-unavailable", () => {
  expect(choosePath({ ...base, ordinaryUnavailable: true })).toMatchObject({ path: "relay", reason: "relay", countedAs: "ordinary-unavailable" });
  expect(choosePath({ ...base, ordinaryUnavailable: true, directReady: true })).toMatchObject({ path: "direct", countedAs: "ordinary-unavailable" });
  // A blocked one still says why, so the panel can explain it.
  expect(choosePath({ ...base, ordinaryUnavailable: true, relayEnabled: false })).toMatchObject({ path: "blocked", reason: "relay-off", countedAs: "ordinary-unavailable" });
});

test("admin door is today's choice, counted under its own reason", () => {
  expect(choosePath({ ...base, door: "admin" })).toEqual({ path: "relay", reason: "relay", fallback: false });
  expect(choosePath({ ...base, door: "admin", directReady: true })).toEqual({ path: "direct", reason: "tailscale", fallback: false });
  expect(choosePath({ ...base, door: "admin", directReady: true, pageSecure: false }).path).toBe("direct-window");
  expect(choosePath({ ...base, door: "admin", relayEnabled: false }).reason).toBe("relay-off");
  expect(choosePath({ ...base, door: "admin", pageSecure: false }).reason).toBe("insecure-page");
  expect(choosePath({ ...base, door: "admin", stableHost: false }).reason).toBe("temporary-address");
});

test("without a service, both doors are PPM's own viewer, as before", () => {
  for (const door of ["ordinary", "admin"] as const) {
    expect(choosePath({ ...base, door, service: "absent" })).toEqual({ path: "legacy", reason: "not-installed", fallback: true });
    expect(choosePath({ ...base, door, service: "off" })).toEqual({ path: "legacy", reason: "switched-off", fallback: true });
    expect(choosePath({ ...base, door, service: "error" })).toEqual({ path: "legacy", reason: "status-unknown", fallback: true });
    expect(choosePath({ ...base, door, supported: false })).toEqual({ path: "legacy", reason: "no-service-here", fallback: false });
  }
});

// ---- the door store ------------------------------------------------------------------------------------------------------

test("the store starts ordinary, unlocks, goes back, and a reset forgets everything", () => {
  const s = useRemoteDesktopDoor;
  s.getState().reset();
  expect(s.getState()).toMatchObject({ door: "ordinary", ordinaryUnavailable: false });
  s.getState().unlockAdmin();
  expect(s.getState().door).toBe("admin");
  s.getState().backToOrdinary();
  expect(s.getState().door).toBe("ordinary");
  s.getState().markOrdinaryUnavailable();
  expect(s.getState().ordinaryUnavailable).toBe(true);
  s.getState().unlockAdmin();
  s.getState().reset();
  expect(s.getState()).toMatchObject({ door: "ordinary", ordinaryUnavailable: false });
  s.getState().reset("admin");
  expect(s.getState().door).toBe("admin");
  s.getState().reset();
});

// ---- auto-return --------------------------------------------------------------------------------------------------------

function Auto({ enabled, surface, onReturn, ms }: { enabled: boolean; surface: Parameters<typeof useAdminDoorAutoReturn>[0]["surface"]; onReturn: () => void; ms: number }) {
  useAdminDoorAutoReturn({ enabled, surface, onReturn, ms });
  return null;
}

test("auto-return fires after the time on the desktop surface, and only then", async () => {
  let returned = 0;
  const onReturn = () => { returned += 1; };
  const view = await mount(<Auto enabled surface="desktop" onReturn={onReturn} ms={60} />);
  try {
    await wait(30);
    expect(returned).toBe(0);
    await wait(60);
    expect(returned).toBe(1);
  } finally { await view.unmount(); }
});

test("a screen that needs the admin door stops the clock, and the desktop restarts it from zero", async () => {
  let returned = 0;
  const onReturn = () => { returned += 1; };
  const view = await mount(<Auto enabled surface="desktop" onReturn={onReturn} ms={80} />);
  try {
    await wait(50);
    await view.rerender(<Auto enabled surface="uac" onReturn={onReturn} ms={80} />);
    await wait(120);
    expect(returned).toBe(0);
    await view.rerender(<Auto enabled surface="desktop" onReturn={onReturn} ms={80} />);
    await wait(50);
    expect(returned).toBe(0);
    await wait(60);
    expect(returned).toBe(1);
    // Never on a surface the service has not named, nor when the door is not the admin one.
    await view.rerender(<Auto enabled surface={null} onReturn={onReturn} ms={20} />);
    await view.rerender(<Auto enabled={false} surface="desktop" onReturn={onReturn} ms={20} />);
    await wait(60);
    expect(returned).toBe(1);
  } finally { await view.unmount(); }
});

// ---- the unlock pieces --------------------------------------------------------------------------------------------------

test("the secure-screen card keeps today's text without the service and offers Unlock with it", async () => {
  const plain = await mount(<RemoteDesktopSecureScreenPanel active />);
  expect(plain.container.textContent).toContain(SECURE_SCREEN_HINT);
  expect(plain.container.querySelector('[data-testid="remote-desktop-unlock-admin"]')).toBeNull();
  await plain.unmount();

  let pressed = 0;
  const withService = await mount(<RemoteDesktopSecureScreenPanel active onUnlockAdmin={() => { pressed += 1; }} />);
  try {
    expect(withService.container.textContent).not.toContain(SECURE_SCREEN_HINT);
    const button = withService.container.querySelector('[data-testid="remote-desktop-unlock-admin"]');
    expect(button?.textContent).toContain(unlock.UNLOCK_ADMIN_LABEL);
    await click(button);
    expect(pressed).toBe(1);
    // A prompt that has just closed leaves the card (and its button) for a few seconds ...
    await withService.rerender(<RemoteDesktopSecureScreenPanel active={false} onUnlockAdmin={() => { pressed += 1; }} />);
    expect(withService.container.querySelector('[data-testid="remote-desktop-unlock-admin"]')).not.toBeNull();
    // ... but nothing lingers once there is no button to offer.
    await withService.rerender(<RemoteDesktopSecureScreenPanel active={false} />);
    expect(withService.container.querySelector('[data-testid="remote-desktop-secure-screen"]')).toBeNull();
  } finally { await withService.unmount(); }
});

function Linger({ active, ms }: { active: boolean; ms: number }) {
  return <span data-testid="shown">{String(unlock.useLingering(active, ms))}</span>;
}

test("the unlock button outlives a flashing prompt by the lingering time", async () => {
  const shown = (c: HTMLElement) => c.querySelector('[data-testid="shown"]')?.textContent;
  const view = await mount(<Linger active={false} ms={60} />);
  try {
    expect(shown(view.container)).toBe("false");
    await view.rerender(<Linger active ms={60} />);
    expect(shown(view.container)).toBe("true");
    await view.rerender(<Linger active={false} ms={60} />);
    expect(shown(view.container)).toBe("true");
    await wait(100);
    expect(shown(view.container)).toBe("false");
  } finally { await view.unmount(); }
});

test("the phone's Ctrl+Alt+Del prompt offers Unlock, hands over, and can be dismissed", async () => {
  const calls: string[] = [];
  const view = await mount(<unlock.UnlockAdminCadPrompt open={false} onUnlock={() => calls.push("unlock")} onDismiss={() => calls.push("dismiss")} />);
  try {
    expect(view.container.querySelector('[data-testid="remote-desktop-cad-prompt"]')).toBeNull();
    await view.rerender(<unlock.UnlockAdminCadPrompt open onUnlock={() => calls.push("unlock")} onDismiss={() => calls.push("dismiss")} />);
    expect(view.container.textContent).toContain(unlock.CAD_HINT);
    await click(view.container.querySelector('[data-testid="remote-desktop-cad-unlock"]'));
    await click(view.container.querySelector('[data-testid="remote-desktop-cad-dismiss"]'));
    expect(calls).toEqual(["unlock", "dismiss"]);
  } finally { await view.unmount(); }
});

// ---- the box: ordinary first, admin on request, back again --------------------------------------------------------------

const realFetch = globalThis.fetch;
let posted: Array<Record<string, unknown>> = [];
let serviceState = "on";
// No service address: the admin door decides at once instead of probing the page for three seconds.
let omitDirect = false;

beforeEach(() => {
  posted = [];
  serviceState = "on";
  omitDirect = false;
  useRemoteDesktopDoor.getState().reset();
  globalThis.fetch = (async (input: RequestInfo | URL, init?: RequestInit) => {
    const url = String(input);
    if (url.includes("/api/console-host/status")) {
      return Response.json({ ok: true, data: {
        supported: true, service: serviceState, relayEnabled: true,
        ...(omitDirect ? {} : { directOrigin: "https://e2e-pc.tail0.ts.net:8444", directListening: true }),
        paths: { counts: {}, fallbacks: 0 },
      } });
    }
    if (url.includes("/api/console-host/path-used")) {
      posted.push(JSON.parse(String(init?.body ?? "{}")));
      return Response.json({ ok: true, data: {} });
    }
    return Response.json({ ok: true, data: {} });
  }) as unknown as typeof fetch;
});
afterEach(() => { globalThis.fetch = realFetch; useRemoteDesktopDoor.getState().reset(); });

function Ordinary({ ctx }: { ctx: { adminAvailable: boolean } }) {
  const unlockAdmin = useRemoteDesktopDoor((s) => s.unlockAdmin);
  return (
    <div data-testid="ordinary-viewer" data-admin={String(ctx.adminAvailable)}>
      {ctx.adminAvailable && <button data-testid="to-admin" onClick={unlockAdmin}>unlock</button>}
    </div>
  );
}

const until = async (cond: () => boolean, label: string) => {
  for (let i = 0; i < 60 && !cond(); i++) await wait(20);
  if (!cond()) throw new Error(`timed out: ${label}`);
};

test("with the service on, the box opens PPM's own viewer at once: no probing frame, counted as ordinary", async () => {
  const view = await mount(<ConsoleHostContainer renderOrdinary={(ctx) => <Ordinary ctx={ctx} />} />);
  try {
    await until(() => !!view.container.querySelector('[data-testid="ordinary-viewer"]'), "ordinary viewer");
    expect(view.container.querySelector('[data-testid="ordinary-viewer"]')?.getAttribute("data-admin")).toBe("true");
    expect(view.container.querySelector("iframe")).toBeNull();
    expect(view.container.querySelector('[data-testid="console-host-back-to-ordinary"]')).toBeNull();
    await until(() => posted.length > 0, "path-used report");
    expect(posted[0]).toEqual({ path: "legacy", reason: "ordinary", fallback: false });
  } finally { await view.unmount(); }
});

test("Unlock unmounts the ordinary viewer before the admin door mounts, and Back returns to it", async () => {
  omitDirect = true;
  const view = await mount(<ConsoleHostContainer renderOrdinary={(ctx) => <Ordinary ctx={ctx} />} />);
  try {
    await until(() => !!view.container.querySelector('[data-testid="to-admin"]'), "unlock button");
    await click(view.container.querySelector('[data-testid="to-admin"]'));
    // Never two viewers at once: the ordinary one is gone as soon as the admin door starts.
    expect(view.container.querySelector('[data-testid="ordinary-viewer"]')).toBeNull();
    await until(() => !!view.container.querySelector('[data-testid="console-host-back-to-ordinary"]'), "back button");
    expect(useRemoteDesktopDoor.getState().door).toBe("admin");
    await click(view.container.querySelector('[data-testid="console-host-back-to-ordinary"]'));
    await until(() => !!view.container.querySelector('[data-testid="ordinary-viewer"]'), "ordinary viewer again");
    expect(view.container.querySelector('[data-testid="console-host-back-to-ordinary"]')).toBeNull();
    expect(useRemoteDesktopDoor.getState().door).toBe("ordinary");
    // Each opening is counted once, under its own reason: ordinary, the admin door, ordinary again
    // (the switch must not re-report the decision that was current before it).
    await until(() => posted.length >= 3, "three reports");
    const reasons = posted.map((p) => p.reason);
    expect(reasons).toHaveLength(3);
    expect(reasons[0]).toBe("ordinary");
    expect(reasons[1]).not.toBe("ordinary");
    expect(reasons[2]).toBe("ordinary");
  } finally { await view.unmount(); }
});

test("without the service the viewer is offered no admin door", async () => {
  serviceState = "absent";
  const view = await mount(<ConsoleHostContainer renderOrdinary={(ctx) => <Ordinary ctx={ctx} />} />);
  try {
    await until(() => !!view.container.querySelector('[data-testid="ordinary-viewer"]'), "ordinary viewer");
    expect(view.container.querySelector('[data-testid="ordinary-viewer"]')?.getAttribute("data-admin")).toBe("false");
    expect(view.container.querySelector('[data-testid="to-admin"]')).toBeNull();
    await until(() => posted.length > 0, "path-used report");
    expect(posted[0]).toEqual({ path: "legacy", reason: "not-installed", fallback: true });
  } finally { await view.unmount(); }
});
