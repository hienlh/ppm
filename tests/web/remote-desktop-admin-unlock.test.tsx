import { afterAll, afterEach, beforeEach, expect, test } from "bun:test";
import { installDom, mount, click, uninstallDom } from "./helpers/react-dom";
installDom();
const React = await import("react");
const { act } = React;
const { choosePath } = await import("../../src/web/components/console-host/console-host-path-choice");
type Input = Parameters<typeof choosePath>[0];
const { useRemoteDesktopDoor } = await import("../../src/web/components/remote-desktop/use-remote-desktop-door");
const { ConsoleHostContainer } = await import("../../src/web/components/console-host/console-host-container");
const { parseParentIntent, parseParentMessage, isHttpsOrigin } = await import("../../src/web/console-host-page/embed-messages");
const { intentMessage } = await import("../../src/web/components/console-host/console-host-frame-messages");
const { isValidViewerMessage, isServiceMessage } = await import("../../src/web/remote-viewer/transport/service-protocol");
const { RemoteDesktopAdminUnlockRow, adminUnlockSummary } = await import("../../src/web/components/settings/remote-desktop-admin-unlock-row");
const { remoteDesktopToolSummary } = await import("../../src/web/lib/ppm-tool-summaries-remote-desktop");
const { ppmToolSummary, ppmToolHasOwnLine } = await import("../../src/web/lib/ppm-tool-call");
const { PpmToolLinks } = await import("../../src/web/components/chat/ppm-tool-header");
const { ConsoleHostGate } = await import("../../src/web/remote-viewer/console-host/console-host-gate");
const { deviceNote } = await import("../../src/web/remote-viewer/console-host/console-host-viewer");
afterAll(uninstallDom);

const wait = (ms: number) => act(async () => { await new Promise((r) => setTimeout(r, ms)); });
const until = async (cond: () => boolean, label: string) => {
  for (let i = 0; i < 60 && !cond(); i++) await wait(20);
  if (!cond()) throw new Error(`timed out: ${label}`);
};

// ---- the admin door never offers a capped relay -------------------------------------------------------------------------

const base: Input = { door: "admin", supported: true, service: "on", directReady: null, pageSecure: true, stableHost: true, relayEnabled: true };

test("a service that caps its relay: the admin door is Tailscale only, with the relay kept for bringing a session back", () => {
  expect(choosePath({ ...base, relayCapped: true })).toEqual({ path: "blocked", reason: "tailscale-only", fallback: false, reclaimViaRelay: true });
  // Over Tailscale the door still opens as before.
  expect(choosePath({ ...base, relayCapped: true, directReady: true }).path).toBe("direct");
  expect(choosePath({ ...base, relayCapped: true, directReady: true, pageSecure: false }).path).toBe("direct-window");
  // The relay cannot be reached here at all: nothing to bring a session back through.
  for (const off of [{ relayEnabled: false }, { pageSecure: false }, { stableHost: false }]) {
    expect(choosePath({ ...base, relayCapped: true, ...off })).toMatchObject({ path: "blocked", reason: "tailscale-only", reclaimViaRelay: false });
  }
});

test("a service older than the cap keeps today's admin door, and the ordinary door's fallback keeps the relay", () => {
  expect(choosePath({ ...base, relayCapped: false })).toEqual({ path: "relay", reason: "relay", fallback: false });
  expect(choosePath(base)).toEqual({ path: "relay", reason: "relay", fallback: false });
  // The ordinary viewer's own fallback acts with the user's rights anyway: a capped relay is right for it.
  expect(choosePath({ ...base, door: "ordinary", ordinaryUnavailable: true, relayCapped: true })).toMatchObject({ path: "relay", countedAs: "ordinary-unavailable" });
});

// ---- the messages ---------------------------------------------------------------------------------------------------------

test("the frame accepts the admin intent only from its own parent, on https, once the browser names that parent", () => {
  const parent = {};
  const good = intentMessage();
  const from = (origin: string, parentNow: string | null = origin, data: unknown = good, source: unknown = parent) =>
    parseParentIntent({ source, origin, data }, parent, parentNow);
  expect(good).toEqual({ type: "ppm-console-host", event: "intent", admin: true });
  // The admin-set PPM origin (a Cloudflare hostname) and PPM on the tailnet name over https both qualify.
  expect(from("https://pc.hienle.tech")).toEqual(good);
  expect(from("https://hien-pc.tail1.ts.net:8443")).toEqual(good);
  // Plain http, an opaque origin, a path, junk: never.
  for (const origin of ["http://hien-pc.tail1.ts.net", "http://100.64.0.5:8080", "null", "", "not a url", "https://pc.hienle.tech/x"]) {
    expect(from(origin)).toBeNull();
  }
  // The origin must be the one the browser reports for this frame's ancestor; unknown (Safari with no referrer) is no.
  expect(from("https://evil.example", "https://pc.hienle.tech")).toBeNull();
  expect(from("https://pc.hienle.tech", null)).toBeNull();
  expect(from("https://pc.hienle.tech", "https://pc.hienle.tech", good, {})).toBeNull();
  expect(from("https://pc.hienle.tech", "https://pc.hienle.tech", { ...good, admin: false })).toBeNull();
  expect(from("https://pc.hienle.tech", "https://pc.hienle.tech", { ...good, event: "fit" })).toBeNull();
  expect(from("https://pc.hienle.tech", "https://pc.hienle.tech", null)).toBeNull();
  expect(isHttpsOrigin("https://pc.hienle.tech")).toBe(true);
  expect(isHttpsOrigin("https://pc.hienle.tech:8443")).toBe(true);
  expect(isHttpsOrigin("http://pc.hienle.tech")).toBe(false);
  // An intent is not a `fit`, and a `fit` is not an intent.
  expect(parseParentMessage({ source: parent, data: good }, parent)).toBeNull();
  expect(parseParentIntent({ source: parent, origin: "https://pc.hienle.tech", data: { type: "ppm-console-host", event: "fit", width: 1, height: 2 } }, parent, "https://pc.hienle.tech")).toBeNull();
});

test("auth-tailscale is a valid, empty viewer message; a challenge may carry tailscaleDevice", () => {
  expect(isValidViewerMessage({ t: "auth-tailscale" })).toBe(true);
  expect(isValidViewerMessage({ t: "auth-tailscale", extra: 1 })).toBe(false);
  const b = "AAAA";
  const challenge = { t: "challenge", v: 1, serviceEph: b, serviceStatic: b, staticSig: b, nonce: b, rpId: null, origin: null, active: false, coreVersion: "1" };
  expect(isServiceMessage(challenge)).toBe(true);
  expect(isServiceMessage({ ...challenge, tailscaleDevice: true })).toBe(true);
  expect(isServiceMessage({ ...challenge, tailscaleDevice: "yes" })).toBe(false);
});

test("the strip names the device a no-passkey session was opened by", () => {
  expect(deviceNote("hien-phone")).toBe("Signed in as this Tailscale device (hien-phone)");
  expect(deviceNote(null)).toBe("Signed in as this Tailscale device");
});

// ---- the Settings row -----------------------------------------------------------------------------------------------------

const realFetch = globalThis.fetch;
let puts: Array<Record<string, unknown>> = [];
let putStatus = 200;
beforeEach(() => {
  puts = []; putStatus = 200;
  globalThis.fetch = (async (input: RequestInfo | URL, init?: RequestInit) => {
    const url = String(input);
    if (url.includes("/api/console-host/admin-unlock") && init?.method === "PUT") {
      puts.push(JSON.parse(String(init.body ?? "{}")));
      return putStatus === 200 ? Response.json({ ok: true, data: {} }) : Response.json({ ok: false, error: "An administrator must allow this on the machine first: update.ps1 -AdminUnlock tailscale-device" }, { status: putStatus });
    }
    return Response.json({ ok: true, data: {} });
  }) as unknown as typeof fetch;
});
afterEach(() => { globalThis.fetch = realFetch; useRemoteDesktopDoor.getState().reset(); });

const state = (ceiling: "passkey" | "tailscale-device", preference: "passkey" | "tailscale-device", effective: "passkey" | "tailscale-device") => ({ ceiling, preference, effective });
const q = (root: Element, id: string) => root.querySelector(`[data-testid="${id}"]`) as HTMLButtonElement | null;

test("below the ceiling the Tailscale choice is off and the row says what an administrator runs", async () => {
  const view = await mount(<RemoteDesktopAdminUnlockRow state={state("passkey", "passkey", "passkey")} onChanged={() => {}} />);
  try {
    expect(q(view.container, "admin-unlock-tailscale-device")?.disabled).toBe(true);
    expect(q(view.container, "admin-unlock-passkey")?.getAttribute("aria-checked")).toBe("true");
    expect(q(view.container, "admin-unlock-needs-admin")?.textContent).toContain("update.ps1 -AdminUnlock tailscale-device");
    await click(q(view.container, "admin-unlock-tailscale-device"));
    expect(puts).toEqual([]);
  } finally { await view.unmount(); }
});

test("lowering protection asks first; going back to a passkey does not", async () => {
  let changed = 0;
  const view = await mount(<RemoteDesktopAdminUnlockRow state={state("tailscale-device", "passkey", "passkey")} onChanged={() => { changed++; }} />);
  try {
    expect(q(view.container, "admin-unlock-needs-admin")).toBeNull();
    await click(q(view.container, "admin-unlock-tailscale-device"));
    expect(q(view.container, "admin-unlock-confirm")?.textContent).toContain("without a passkey");
    expect(puts).toEqual([]);
    await click(q(view.container, "admin-unlock-confirm-no"));
    expect(q(view.container, "admin-unlock-confirm")).toBeNull();
    expect(puts).toEqual([]);
    await click(q(view.container, "admin-unlock-tailscale-device"));
    await click(q(view.container, "admin-unlock-confirm-yes"));
    await until(() => puts.length === 1, "the PUT");
    expect(puts[0]).toEqual({ mode: "tailscale-device" });
    await until(() => changed === 1, "status reloaded");
  } finally { await view.unmount(); }
  const back = await mount(<RemoteDesktopAdminUnlockRow state={state("tailscale-device", "tailscale-device", "tailscale-device")} onChanged={() => {}} />);
  try {
    await click(q(back.container, "admin-unlock-passkey"));
    await until(() => puts.length === 2, "the second PUT");
    expect(puts[1]).toEqual({ mode: "passkey" });
  } finally { await back.unmount(); }
});

test("the summary line follows the three values", () => {
  expect(adminUnlockSummary(state("tailscale-device", "tailscale-device", "tailscale-device"))).toContain("without a passkey");
  expect(adminUnlockSummary(state("passkey", "passkey", "passkey"))).toBe("A passkey scan opens admin screens.");
  expect(adminUnlockSummary(state("tailscale-device", "passkey", "passkey"))).toContain("this is off");
});

// ---- the Assistant's cards ------------------------------------------------------------------------------------------------

const set = (args: unknown, output: string | undefined, isError = false) =>
  ppmToolSummary("mcp__ppm-assistant__remote_desktop_admin_unlock_set", args, { output, isError });

test("both tools have a line of their own under Claude's name and Codex's", () => {
  expect(ppmToolHasOwnLine("remote_desktop_admin_unlock_get")).toBe(true);
  expect(ppmToolHasOwnLine("remote_desktop_admin_unlock_set")).toBe(true);
  expect(ppmToolSummary("ppm_assistant:remote_desktop_admin_unlock_get", {}, { output: undefined, isError: false })?.label).toBe("Read admin screens setting");
});

test("a change reads 'passkey → Tailscale devices' and offers an Undo that sets the previous mode back", () => {
  const out = JSON.stringify({ outcome: "changed", mode: "tailscale-device", previous: "passkey", adminUnlock: {}, undo: { mode: "passkey" } });
  expect(set({ mode: "tailscale-device" }, out)).toEqual({ label: "Changed admin screens", detail: "passkey → Tailscale devices", undo: { mode: "passkey", expect: "tailscale-device" } });
  const down = JSON.stringify({ outcome: "changed", mode: "passkey", previous: "tailscale-device" });
  expect(set({ mode: "passkey" }, down)).toMatchObject({ detail: "Tailscale devices → passkey", undo: { mode: "tailscale-device", expect: "passkey" } });
});

test("a refusal, an unapproved card, unchanged and odd output give a line from the input, never undefined", () => {
  const refused = "An administrator must allow this on the machine first: update.ps1 -AdminUnlock tailscale-device";
  const a = set({ mode: "tailscale-device" }, refused, true);
  expect(a).toEqual({ label: "Change admin screens", detail: "to Tailscale devices", undo: undefined });
  expect(set({ mode: "passkey" }, undefined)).toMatchObject({ label: "Change admin screens", detail: "to passkey" });
  expect(set({ mode: "passkey" }, JSON.stringify({ outcome: "unchanged", mode: "passkey" }))).toEqual({ label: "Admin screens unchanged", detail: "already passkey" });
  expect(set({}, "{not json")).toMatchObject({ label: "Changed admin screens" });
  expect(JSON.stringify(set({}, "[]"))).not.toContain("undefined");
  const get = remoteDesktopToolSummary({ tool: "remote_desktop_admin_unlock_get", args: {}, text: JSON.stringify({ adminUnlock: { effective: "tailscale-device" } }), isError: false, ok: true });
  expect(get?.detail).toBe("in force: Tailscale devices");
  const old = remoteDesktopToolSummary({ tool: "remote_desktop_admin_unlock_get", args: {}, text: JSON.stringify({ adminUnlock: null, needsUpdate: true }), isError: false, ok: true });
  expect(old?.detail).toContain("needs an update");
  expect(remoteDesktopToolSummary({ tool: "other", args: {}, text: "", isError: false, ok: false })).toBeNull();
});

test("the card's Undo is the person's own press: it sends what the card left, and says so", async () => {
  const summary = { label: "Changed admin screens", undo: { mode: "passkey" as const, expect: "tailscale-device" as const } };
  const view = await mount(<PpmToolLinks summary={summary} projectName="__assistant__" />);
  try {
    await click(q(view.container, "admin-unlock-undo"));
    await until(() => puts.length === 1, "the Undo PUT");
    expect(puts[0]).toEqual({ mode: "passkey", expect: "tailscale-device" });
    await until(() => !!q(view.container, "admin-unlock-undone"), "Undone");
    expect(q(view.container, "admin-unlock-undo")).toBeNull();
  } finally { await view.unmount(); }
  putStatus = 409;
  const again = await mount(<PpmToolLinks summary={summary} projectName="__assistant__" />);
  try {
    await click(q(again.container, "admin-unlock-undo"));
    await until(() => puts.length === 2, "the refused PUT");
    await wait(60);
    expect(q(again.container, "admin-unlock-undo")).not.toBeNull();
    expect(q(again.container, "admin-unlock-undone")).toBeNull();
  } finally { await again.unmount(); }
});

test("an Undo that would let the Tailscale devices in asks what Settings asks, and is drawn only in the Assistant's own chat", async () => {
  const summary = { label: "Changed admin screens", undo: { mode: "tailscale-device" as const, expect: "passkey" as const } };
  const view = await mount(<PpmToolLinks summary={summary} projectName="__assistant__" />);
  try {
    await click(q(view.container, "admin-unlock-undo"));
    expect(q(view.container, "admin-unlock-undo-confirm")?.textContent).toContain("without a passkey");
    expect(puts).toEqual([]);
    await click(q(view.container, "admin-unlock-undo-no"));
    expect(q(view.container, "admin-unlock-undo-confirm")).toBeNull();
    expect(puts).toEqual([]);
    await click(q(view.container, "admin-unlock-undo"));
    await click(q(view.container, "admin-unlock-undo-yes"));
    await until(() => puts.length === 1, "the confirmed PUT");
    expect(puts[0]).toEqual({ mode: "tailscale-device", expect: "passkey" });
  } finally { await view.unmount(); }
  // A tool of the same name in any other chat is not the Assistant's tool: no Undo.
  for (const project of [undefined, "some-project", "ppm"]) {
    const other = await mount(<PpmToolLinks summary={summary} projectName={project} />);
    try { expect(q(other.container, "admin-unlock-undo")).toBeNull(); } finally { await other.unmount(); }
  }
});

// ---- the gate -------------------------------------------------------------------------------------------------------------

test("a service that offers the no-passkey sign-in gets a one-tap button, beside the scan", async () => {
  const calls: string[] = [];
  const props = { path: "direct" as const, detail: null, onScan: async () => { calls.push("scan"); }, onEnroll: async () => {}, onReconnect: () => {} };
  const plain = await mount(<ConsoleHostGate {...props} state="ready-to-scan" />);
  try {
    expect(q(plain.container, "console-host-device-signin")).toBeNull();
    expect(q(plain.container, "console-host-scan")).not.toBeNull();
  } finally { await plain.unmount(); }
  const view = await mount(<ConsoleHostGate {...props} state="ready-to-scan" deviceOffered onSignInAsDevice={async () => { calls.push("device"); }} />);
  try {
    expect(q(view.container, "console-host-device-signin")?.textContent).toContain("without a passkey");
    await click(q(view.container, "console-host-signin-device"));
    await until(() => calls.includes("device"), "device sign-in");
    expect(calls).toEqual(["device"]);
    expect(q(view.container, "console-host-scan")).not.toBeNull();
  } finally { await view.unmount(); }
  const closed = await mount(<ConsoleHostGate {...props} state="closed" deviceOffered onSignInAsDevice={async () => {}} />);
  try { expect(q(closed.container, "console-host-device-signin")).toBeNull(); } finally { await closed.unmount(); }
});

// ---- the box off Tailscale --------------------------------------------------------------------------------------------------

let status: Record<string, unknown> = {};
const posted: Array<Record<string, unknown>> = [];
function fakeStatus() {
  globalThis.fetch = (async (input: RequestInfo | URL, init?: RequestInit) => {
    const url = String(input);
    if (url.includes("/api/console-host/status")) return Response.json({ ok: true, data: { supported: true, service: "on", paths: { counts: {}, fallbacks: 0 }, ...status } });
    if (url.includes("/api/console-host/path-used")) posted.push(JSON.parse(String(init?.body ?? "{}")));
    return Response.json({ ok: true, data: {} });
  }) as unknown as typeof fetch;
}
function Ordinary({ ctx }: { ctx: { adminAvailable: boolean } }) {
  const unlockAdmin = useRemoteDesktopDoor((s) => s.unlockAdmin);
  return <div data-testid="ordinary-viewer">{ctx.adminAvailable && <button data-testid="to-admin" onClick={unlockAdmin}>unlock</button>}</div>;
}

test("Unlock off Tailscale on a capped relay shows the Tailscale-only panel, not the relay, with the way to bring a session back", async () => {
  status = { relayEnabled: true, relayRights: "user", adminUnlock: state("tailscale-device", "tailscale-device", "tailscale-device") };
  posted.length = 0;
  fakeStatus();
  Object.defineProperty(window, "isSecureContext", { value: true, configurable: true });
  const view = await mount(<ConsoleHostContainer renderOrdinary={(ctx) => <Ordinary ctx={ctx} />} />);
  try {
    await until(() => !!q(view.container, "to-admin"), "unlock button");
    await click(q(view.container, "to-admin"));
    await until(() => !!q(view.container, "console-host-blocked"), "the Tailscale-only panel");
    expect(q(view.container, "console-host-blocked")?.textContent).toContain("only from a device on your Tailscale");
    expect(view.container.querySelector('[data-testid="console-host-viewer"]')).toBeNull();
    await until(() => posted.some((p) => p.reason === "tailscale-only"), "reported as tailscale-only");
  } finally { await view.unmount(); }
});

test("an older service keeps the relay for the admin door: no Tailscale-only panel", async () => {
  status = { relayEnabled: true };
  fakeStatus();
  const view = await mount(<ConsoleHostContainer renderOrdinary={(ctx) => <Ordinary ctx={ctx} />} />);
  try {
    await until(() => !!q(view.container, "to-admin"), "unlock button");
    await click(q(view.container, "to-admin"));
    await wait(100);
    expect(q(view.container, "console-host-blocked")?.textContent ?? "").not.toContain("only from a device on your Tailscale");
  } finally { await view.unmount(); }
});
