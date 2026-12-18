import { afterAll, expect, test } from "bun:test";
import { installDom, mount, click, uninstallDom } from "./helpers/react-dom";
installDom();
const React = await import("react");
const { act } = React;
const {
  RemoteDesktopInputBlockedBar, parseInputBlocked, inputBlockedText, SHOW_DESKTOP_LABEL,
} = await import("../../src/web/remote-viewer/remote-desktop-input-blocked-bar");
const { normalizeCapabilities } = await import("../../src/web/components/remote-desktop/use-remote-desktop-readiness");
const { remoteDesktopToolSummary } = await import("../../src/web/lib/ppm-tool-summaries-remote-desktop");
afterAll(uninstallDom);

const q = (root: HTMLElement, id: string) => root.querySelector(`[data-testid="${id}"]`);
const BLOCKED = { app: "wireguard.exe" };

test("only an elevated-window block with a readable shape counts as blocked", () => {
  expect(parseInputBlocked({ reason: "elevated-window", app: "wireguard.exe" })).toEqual({ app: "wireguard.exe" });
  expect(parseInputBlocked({ reason: "elevated-window" })).toEqual({ app: null });
  for (const junk of [null, undefined, "x", 3, {}, { reason: "desktop" }]) expect(parseInputBlocked(junk)).toBeNull();
  expect(inputBlockedText("wireguard.exe")).toContain("wireguard.exe runs as administrator");
});

test("the bar is gone while input gets through", async () => {
  const view = await mount(<RemoteDesktopInputBlockedBar blocked={null} onShowDesktop={() => {}} onUnlockAdmin={() => {}} />);
  try { expect(q(view.container, "remote-desktop-input-blocked")).toBeNull(); } finally { await view.unmount(); }
});

test("with nothing to offer the bar is the sentence alone, as before", async () => {
  const view = await mount(<RemoteDesktopInputBlockedBar blocked={BLOCKED} />);
  try {
    expect(q(view.container, "remote-desktop-input-blocked")?.textContent).toContain("wireguard.exe");
    expect(q(view.container, "remote-desktop-input-blocked-actions")).toBeNull();
    expect(q(view.container, "remote-desktop-show-desktop")).toBeNull();
    expect(q(view.container, "remote-desktop-input-blocked-unlock")).toBeNull();
  } finally { await view.unmount(); }
});

test("each button shows only where the host offers it", async () => {
  const showOnly = await mount(<RemoteDesktopInputBlockedBar blocked={BLOCKED} onShowDesktop={() => {}} />);
  try {
    expect(q(showOnly.container, "remote-desktop-show-desktop")?.textContent).toBe(SHOW_DESKTOP_LABEL);
    expect(q(showOnly.container, "remote-desktop-input-blocked-unlock")).toBeNull();
  } finally { await showOnly.unmount(); }
  const unlockOnly = await mount(<RemoteDesktopInputBlockedBar blocked={BLOCKED} onUnlockAdmin={() => {}} />);
  try {
    expect(q(unlockOnly.container, "remote-desktop-show-desktop")).toBeNull();
    expect(q(unlockOnly.container, "remote-desktop-input-blocked-unlock")?.textContent).toBe("Unlock admin screens");
  } finally { await unlockOnly.unmount(); }
});

test("Show desktop asks once, then waits; Unlock admin screens opens the admin door", async () => {
  let shown = 0;
  let unlocked = 0;
  const view = await mount(
    <RemoteDesktopInputBlockedBar blocked={BLOCKED} onShowDesktop={() => { shown++; }} onUnlockAdmin={() => { unlocked++; }} />,
  );
  try {
    const show = q(view.container, "remote-desktop-show-desktop") as HTMLButtonElement;
    expect(show.disabled).toBe(false);
    await click(show);
    expect(shown).toBe(1);
    expect(show.disabled).toBe(true);
    expect(show.textContent).toBe("Showing…");
    // A second tap while it works asks the host nothing more.
    await click(show);
    expect(shown).toBe(1);
    await click(q(view.container, "remote-desktop-input-blocked-unlock"));
    expect(unlocked).toBe(1);
    expect(shown).toBe(1);
  } finally { await view.unmount(); }
});

test("a refusal from the host is said under the buttons, and a dismissed bar stays dismissed for that block", async () => {
  const view = await mount(
    <RemoteDesktopInputBlockedBar blocked={BLOCKED} onShowDesktop={() => {}} showDesktopError="The taskbar is not running on this PC." />,
  );
  try {
    expect(q(view.container, "remote-desktop-show-desktop-error")?.textContent).toBe("The taskbar is not running on this PC.");
    await click(q(view.container, "remote-desktop-input-blocked-dismiss"));
    expect(q(view.container, "remote-desktop-input-blocked")).toBeNull();
    // The same block, rendered again: still dismissed. Input getting through, then another block: back.
    await view.rerender(<RemoteDesktopInputBlockedBar blocked={{ app: "wireguard.exe" }} onShowDesktop={() => {}} />);
    expect(q(view.container, "remote-desktop-input-blocked")).toBeNull();
    await view.rerender(<RemoteDesktopInputBlockedBar blocked={null} onShowDesktop={() => {}} />);
    await view.rerender(<RemoteDesktopInputBlockedBar blocked={{ app: "wireguard.exe" }} onShowDesktop={() => {}} />);
    expect(q(view.container, "remote-desktop-input-blocked")).not.toBeNull();
  } finally { await view.unmount(); }
});

test("the buttons sit in the middle of the bar, one or two of them", async () => {
  for (const props of [{ onShowDesktop: () => {}, onUnlockAdmin: () => {} }, { onUnlockAdmin: () => {} }]) {
    const view = await mount(<RemoteDesktopInputBlockedBar blocked={BLOCKED} {...props} showDesktopError="x" />);
    try {
      const cls = q(view.container, "remote-desktop-input-blocked-actions")?.className ?? "";
      expect(cls).toContain("justify-center");
      expect(cls).not.toContain("pl-6");
      expect(q(view.container, "remote-desktop-show-desktop-error")?.className).toContain("text-center");
    } finally { await view.unmount(); }
  }
});

test("a refusal frees the Show desktop button for another try", async () => {
  const view = await mount(<RemoteDesktopInputBlockedBar blocked={BLOCKED} onShowDesktop={() => {}} />);
  try {
    const show = () => q(view.container, "remote-desktop-show-desktop") as HTMLButtonElement;
    await click(show());
    expect(show().disabled).toBe(true);
    await view.rerender(<RemoteDesktopInputBlockedBar blocked={BLOCKED} onShowDesktop={() => {}} showDesktopError="The taskbar is not running on this PC." />);
    expect(show().disabled).toBe(false);
    expect(show().textContent).toBe(SHOW_DESKTOP_LABEL);
  } finally { await view.unmount(); }
});

test("the buttons are as tall as the chip row above the chat composer: 28px, 26px on a phone", async () => {
  const view = await mount(<RemoteDesktopInputBlockedBar blocked={BLOCKED} onShowDesktop={() => {}} onUnlockAdmin={() => {}} />);
  try {
    for (const id of ["remote-desktop-show-desktop", "remote-desktop-input-blocked-unlock"]) {
      const cls = q(view.container, id)?.className ?? "";
      expect(cls).toContain("h-7");
      expect(cls).toContain("max-md:h-[26px]");
      expect(cls).not.toContain("min-h-11");
    }
  } finally { await view.unmount(); }
});

test("an older host that never heard of showDesktop reads as unavailable, not as a crash", () => {
  const caps = normalizeCapabilities({} as Parameters<typeof normalizeCapabilities>[0]);
  expect(caps.showDesktop).toEqual({ available: false });
  const given = normalizeCapabilities({ showDesktop: { available: true } } as Parameters<typeof normalizeCapabilities>[0]);
  expect(given.showDesktop.available).toBe(true);
});

test("the Assistant's show-desktop tool has a card line, from the call alone when the output is odd", () => {
  const ctx = (ok: boolean, text: string) => ({ tool: "remote_desktop_show_desktop", args: {}, ok, text } as Parameters<typeof remoteDesktopToolSummary>[0]);
  expect(remoteDesktopToolSummary(ctx(true, JSON.stringify({ outcome: "shown" })))).toEqual({ label: "Showed desktop", detail: "every window minimised" });
  expect(remoteDesktopToolSummary(ctx(false, "Show desktop is only available on a Windows host."))).toEqual({ label: "Show desktop" });
  expect(remoteDesktopToolSummary(ctx(true, "not json"))).toEqual({ label: "Showed desktop" });
  void act;
});
