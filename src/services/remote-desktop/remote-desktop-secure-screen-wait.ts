/**
 * Waits for a secure screen on the PC (UAC prompt, lock or sign-in screen, Ctrl+Alt+Del) to
 * close, then asks the session to capture again. While it waits the session stays open: the
 * viewer keeps the last picture and says what is on the PC, and the picture comes back by itself
 * once the screen closes, with no Reconnect.
 *
 * It polls the input desktop (`remote-desktop-win32-input-desktop.ts`) once a second. When the
 * desktop cannot be read at all it does not spin: it retries the capture every few seconds, and a
 * capture that still fails puts the session back into a new wait.
 *
 * Kept apart from the session so every case is a unit test with a fake clock.
 */
import type { InputDesktopState } from "./remote-desktop-win32-input-desktop.ts";

export const SECURE_SCREEN_POLL_MS = 1_000;
/** Retry interval when the input desktop cannot be read. */
export const SECURE_SCREEN_BLIND_RETRY_MS = 5_000;

export interface SecureScreenWaitDeps {
  readDesktop: () => InputDesktopState;
  /** Called once, when the screen has closed (or a blind retry is due). */
  resume: () => void;
  now?: () => number;
  setInterval?: (fn: () => void, ms: number) => unknown;
  clearInterval?: (handle: unknown) => void;
}

export class SecureScreenWait {
  private handle: unknown = null;
  private readonly startedAt: number;
  private readonly now: () => number;
  private readonly clear: (handle: unknown) => void;

  constructor(private readonly deps: SecureScreenWaitDeps) {
    this.now = deps.now ?? Date.now;
    this.clear = deps.clearInterval ?? ((h) => clearInterval(h as ReturnType<typeof setInterval>));
    this.startedAt = this.now();
    const every = deps.setInterval ?? ((fn: () => void, ms: number) => setInterval(fn, ms));
    // The first look is a poll interval away, never immediate: the session has just seen the
    // capture fail, so the screen is still up, and a capture retried in the same instant the
    // prompt closes can still be refused once.
    this.handle = every(() => this.tick(), SECURE_SCREEN_POLL_MS);
  }

  get active(): boolean {
    return this.handle !== null;
  }

  stop(): void {
    if (this.handle === null) return;
    this.clear(this.handle);
    this.handle = null;
  }

  private tick(): void {
    if (this.handle === null) return;
    const desktop = this.deps.readDesktop();
    if (desktop === "secure") return;
    if (desktop === "unknown" && this.now() - this.startedAt < SECURE_SCREEN_BLIND_RETRY_MS) return;
    this.stop();
    this.deps.resume();
  }
}
