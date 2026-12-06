/**
 * PPM's own Remote Desktop path when the PC shows a secure screen (UAC prompt, lock or sign-in
 * screen): which capture failures mean "wait for it to close", what the input desktop says, and
 * that the wait resumes the capture once, at the right time.
 *
 * Reported on 06/12 from a phone: a UAC prompt ended the session with ffmpeg's words, and the
 * Reconnect during the prompt failed with "Output file does not contain any stream".
 */
import { describe, expect, it } from "bun:test";
import { isSecureScreenFailure } from "../../../../src/services/remote-desktop/remote-desktop-capture-error.ts";
import { classifyInputDesktop } from "../../../../src/services/remote-desktop/remote-desktop-win32-input-desktop.ts";
import {
  SECURE_SCREEN_BLIND_RETRY_MS, SECURE_SCREEN_POLL_MS, SecureScreenWait,
} from "../../../../src/services/remote-desktop/remote-desktop-secure-screen-wait.ts";
import type { InputDesktopState } from "../../../../src/services/remote-desktop/remote-desktop-win32-input-desktop.ts";

const RUNNING_REFUSED = "[gdigrab @ 0x1] Couldn't get cursor info (error 5) | [gdigrab @ 0x1] Failed to capture image (error 5)";
const START_REFUSED = "[out#0/h264 @ 0x2] Output file does not contain any stream | Error opening output file pipe:1.";

describe("isSecureScreenFailure", () => {
  it("waits when the input desktop is the secure one, whatever ffmpeg said", () => {
    expect(isSecureScreenFailure({ platform: "win32", reason: "anything", sessionState: "active", inputDesktop: "secure" })).toBe(true);
  });

  it("takes both of the 06/12 refusals as the secure screen when the desktop cannot be read", () => {
    for (const reason of [RUNNING_REFUSED, START_REFUSED]) {
      expect(isSecureScreenFailure({ platform: "win32", reason, sessionState: "active", inputDesktop: "unknown" })).toBe(true);
    }
  });

  it("never waits for a disconnected session, which keeps its own message", () => {
    expect(isSecureScreenFailure({ platform: "win32", reason: RUNNING_REFUSED, sessionState: "disconnected", inputDesktop: "secure" })).toBe(false);
  });

  it("does not wait when the normal desktop is in front: the capture is broken for another reason", () => {
    expect(isSecureScreenFailure({ platform: "win32", reason: RUNNING_REFUSED, sessionState: "active", inputDesktop: "default" })).toBe(false);
  });

  it("does not wait for other failures, or off Windows", () => {
    expect(isSecureScreenFailure({ platform: "win32", reason: "Unknown encoder 'h264_nvenc'", sessionState: "active", inputDesktop: "unknown" })).toBe(false);
    expect(isSecureScreenFailure({ platform: "linux", reason: RUNNING_REFUSED, sessionState: null, inputDesktop: "secure" })).toBe(false);
  });
});

describe("classifyInputDesktop", () => {
  it("reads a refused open as the Winlogon desktop", () => {
    expect(classifyInputDesktop(false, null)).toBe("secure");
  });
  it("tells Default from any other desktop by name, ignoring case", () => {
    expect(classifyInputDesktop(true, "Default")).toBe("default");
    expect(classifyInputDesktop(true, "default")).toBe("default");
    expect(classifyInputDesktop(true, "Winlogon")).toBe("secure");
  });
  it("says unknown when the name could not be read", () => {
    expect(classifyInputDesktop(true, null)).toBe("unknown");
  });
});

/** A clock and one interval the test advances by hand. */
function fakeTimers() {
  let now = 1_000_000;
  let tick: (() => void) | null = null;
  let cleared = false;
  return {
    now: () => now,
    setInterval: (fn: () => void, ms: number) => { expect(ms).toBe(SECURE_SCREEN_POLL_MS); tick = fn; return 1; },
    clearInterval: () => { cleared = true; },
    advance(ms: number) {
      const steps = Math.floor(ms / SECURE_SCREEN_POLL_MS);
      for (let i = 0; i < steps; i++) { now += SECURE_SCREEN_POLL_MS; if (!cleared) tick?.(); }
    },
    get cleared() { return cleared; },
  };
}

describe("SecureScreenWait", () => {
  it("waits while the secure screen is up and resumes once when it closes", () => {
    const t = fakeTimers();
    let desktop: InputDesktopState = "secure";
    let resumed = 0;
    const wait = new SecureScreenWait({ readDesktop: () => desktop, resume: () => { resumed++; }, ...t });
    t.advance(10_000);
    expect(resumed).toBe(0);
    expect(wait.active).toBe(true);
    desktop = "default";
    t.advance(SECURE_SCREEN_POLL_MS);
    expect(resumed).toBe(1);
    expect(wait.active).toBe(false);
    expect(t.cleared).toBe(true);
    t.advance(5_000);
    expect(resumed).toBe(1);
  });

  it("never resumes in the same instant it starts", () => {
    const t = fakeTimers();
    let resumed = 0;
    new SecureScreenWait({ readDesktop: () => "default", resume: () => { resumed++; }, ...t });
    expect(resumed).toBe(0);
    t.advance(SECURE_SCREEN_POLL_MS);
    expect(resumed).toBe(1);
  });

  it("retries blind every few seconds when the desktop cannot be read, instead of spinning", () => {
    const t = fakeTimers();
    let resumed = 0;
    new SecureScreenWait({ readDesktop: () => "unknown", resume: () => { resumed++; }, ...t });
    t.advance(SECURE_SCREEN_BLIND_RETRY_MS - SECURE_SCREEN_POLL_MS);
    expect(resumed).toBe(0);
    t.advance(SECURE_SCREEN_POLL_MS);
    expect(resumed).toBe(1);
  });

  it("does nothing after stop (the session closed)", () => {
    const t = fakeTimers();
    let resumed = 0;
    const wait = new SecureScreenWait({ readDesktop: () => "default", resume: () => { resumed++; }, ...t });
    wait.stop();
    t.advance(5_000);
    expect(resumed).toBe(0);
  });
});
