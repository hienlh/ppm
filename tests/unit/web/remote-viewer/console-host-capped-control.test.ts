import { describe, expect, test } from "bun:test";
import { cappedControlHint, isCappedSession } from "../../../../src/web/remote-viewer/console-host/console-host-session-bar";

describe("which sessions act with the signed-in user's rights only", () => {
  test("only what the service says: capped:true", () => {
    expect(isCappedSession({ capped: true })).toBe(true);
    expect(isCappedSession({ capped: false })).toBe(false);
  });

  test("no session yet is not capped, whichever door", () => {
    expect(isCappedSession(null)).toBe(false);
    expect(isCappedSession(undefined)).toBe(false);
  });
});

describe("the note beside a dimmed Control button", () => {
  test("an administrator window can be closed", () => {
    expect(cappedControlHint(true, "elevated")).toBe("Close the admin window, or use Tailscale");
  });

  test("a UAC prompt can only be answered, over Tailscale or at the machine", () => {
    expect(cappedControlHint(true, "uac")).toBe("Answer it over Tailscale or at the machine");
  });

  test("the lock, sign-in and Ctrl+Alt+Del screens point to unlocking over Tailscale", () => {
    for (const s of ["lock", "login", "secure"] as const) {
      expect(cappedControlHint(true, s)).toBe("Unlock or sign in over Tailscale");
    }
  });

  test("nothing on the desktop, and nothing for a session with full rights", () => {
    expect(cappedControlHint(true, "desktop")).toBeNull();
    for (const s of ["elevated", "uac", "secure", "lock", "login", "desktop"] as const) {
      expect(cappedControlHint(false, s)).toBeNull();
    }
  });
});
