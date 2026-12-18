/**
 * The only messages between the console host's page (in a frame) and the PPM page holding it.
 *
 * - frame → parent: `ready` once the viewer has loaded, so PPM knows the direct path works;
 *   `ppm-file-drop` / `ppm-file-pull` when the user sends a file to PPM or asks for one.
 * - parent → frame: `fit` (the box size) and, from the admin door only, `intent` (the person just asked for
 *   admin screens: sign in with no passkey when offered, Control on). Nothing else: everything that acts on
 *   the machine is pressed inside the frame.
 *
 * The values and shapes are PPM's own (`src/shared/console-host.ts`), so the two sides cannot
 * drift apart.
 */
import {
  CONSOLE_HOST_FILE_DROP_MESSAGE, CONSOLE_HOST_FILE_PULL_MESSAGE, CONSOLE_HOST_FRAME_MESSAGE,
  type ConsoleHostFrameFit, type ConsoleHostFrameIntent,
} from "../../shared/console-host";

export const CONSOLE_HOST_MESSAGE_TYPE = CONSOLE_HOST_FRAME_MESSAGE;
export const FILE_DROP_MESSAGE_TYPE = CONSOLE_HOST_FILE_DROP_MESSAGE;
export const FILE_PULL_MESSAGE_TYPE = CONSOLE_HOST_FILE_PULL_MESSAGE;

export type FitMessage = ConsoleHostFrameFit;

/** A `fit` from the frame's own parent, or null for anything else. */
export function parseParentMessage(ev: { source: unknown; data: unknown }, parent: unknown): FitMessage | null {
  if (ev.source !== parent || typeof ev.data !== "object" || ev.data === null) return null;
  const d = ev.data as Record<string, unknown>;
  if (d.type !== CONSOLE_HOST_MESSAGE_TYPE || d.event !== "fit") return null;
  if (typeof d.width !== "number" || typeof d.height !== "number" || !Number.isFinite(d.width) || !Number.isFinite(d.height)) return null;
  return { type: CONSOLE_HOST_MESSAGE_TYPE, event: "fit", width: d.width, height: d.height };
}

/**
 * An `intent` from the frame's own parent: the person asked for admin screens. Nothing else rides on it.
 *
 * It makes the page sign in with no tap, so it is taken only from an `https:` page that really is this frame's
 * parent (`ev.origin` equals the origin the browser reports for the ancestor, `parentNow`; unknown means no). WHICH
 * pages may frame this page is the service's call, not this code's: the installed service sends `frame-ancestors`
 * with only the PPM origins an administrator set (`update.ps1 -PpmOrigins`), and `'none'` without any, so the browser
 * refuses every other frame. A page that cannot be framed is opened on its own (no parent, no intent): one tap.
 */
export function parseParentIntent(ev: { source: unknown; origin: string; data: unknown }, parent: unknown, parentNow: string | null): ConsoleHostFrameIntent | null {
  if (ev.source !== parent || typeof ev.data !== "object" || ev.data === null) return null;
  if (!isHttpsOrigin(ev.origin) || !parentNow || ev.origin !== parentNow) return null;
  const d = ev.data as Record<string, unknown>;
  if (d.type !== CONSOLE_HOST_MESSAGE_TYPE || d.event !== "intent" || d.admin !== true) return null;
  return { type: CONSOLE_HOST_MESSAGE_TYPE, event: "intent", admin: true };
}

/** `origin` is a plain https origin (no path), not `null`, not http. */
export function isHttpsOrigin(origin: string): boolean {
  try {
    const u = new URL(origin);
    return u.protocol === "https:" && u.origin === origin;
  } catch {
    return false;
  }
}

/** The origin the frame is embedded in, which is where its messages go — never `*`. */
export function parentOrigin(): string | null {
  try {
    const ancestors = (location as Location & { ancestorOrigins?: DOMStringList }).ancestorOrigins;
    if (ancestors && ancestors.length > 0) return ancestors[0]!;
    if (document.referrer) return new URL(document.referrer).origin;
  } catch { /* unknown */ }
  return null;
}

export function postToParent(message: Record<string, unknown>): boolean {
  const origin = parentOrigin();
  if (window.parent === window || !origin) return false;
  window.parent.postMessage(message, origin);
  return true;
}
