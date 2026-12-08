/**
 * Moving the Remote Desktop session into a browser window of its own (window.open, not PiP), so
 * it can go to another monitor and full screen.
 *
 * The host takes one session at a time, and a viewer that loses it reconnects by itself the next
 * time its tab is shown, which would take it back. So the windows of this PPM origin agree on
 * who holds it, through a record in `localStorage` and a `BroadcastChannel`:
 * - the separate window (opened at `/?remoteDesktopWindow=1`) is the holder while it is open:
 *   it writes the record, refreshes it, and announces `opened` / `closed`;
 * - every other Remote Desktop box of this origin, on seeing a live holder, unmounts its viewer
 *   (closing its connection) and says the session is in another window, instead of connecting;
 * - "Bring it back here" announces `take-back`: the separate window gives the session up and
 *   closes itself, and the box that asked connects again.
 * Nothing is handed over: the new window opens its own session (a passkey scan where the path
 * needs one), because the resume ticket lives only in the old connection's memory.
 */

export const REMOTE_DESKTOP_WINDOW_PARAM = "remoteDesktopWindow";
/** The browser window's name: a second press reuses (and focuses) the same window. */
export const REMOTE_DESKTOP_WINDOW_NAME = "ppm-remote-desktop";
export const HOLDER_STORAGE_KEY = "ppm-remote-desktop-holder";
export const HANDOFF_CHANNEL = "ppm-remote-desktop-window";
/** How often the holder refreshes its record, and how old a record may be and still count.
 *  Generous on purpose: a hidden or minimised window's timers are throttled to about once a
 *  minute, and a stale record only matters when the holder vanished without `pagehide`. */
export const HOLDER_REFRESH_MS = 20_000;
export const HOLDER_FRESH_MS = 90_000;

export interface HolderRecord { id: string; at: number }

export type HandoffMessage =
  | { type: "opened"; id: string }
  | { type: "closed"; id: string }
  | { type: "take-back"; id: string };

export function isRemoteDesktopWindowAddress(search: string): boolean {
  return new URLSearchParams(search).get(REMOTE_DESKTOP_WINDOW_PARAM) === "1";
}

export function remoteDesktopWindowUrl(origin: string): string {
  return `${origin}/?${REMOTE_DESKTOP_WINDOW_PARAM}=1`;
}

/** A desktop-sized window centred on the screen the page is on, never larger than it. */
export function remoteDesktopWindowFeatures(screen: {
  availWidth: number; availHeight: number; availLeft?: number; availTop?: number;
}): string {
  const width = Math.max(480, Math.min(1280, screen.availWidth - 40));
  const height = Math.max(360, Math.min(820, screen.availHeight - 40));
  const left = Math.round((screen.availLeft ?? 0) + Math.max(0, (screen.availWidth - width) / 2));
  const top = Math.round((screen.availTop ?? 0) + Math.max(0, (screen.availHeight - height) / 2));
  return `popup,width=${width},height=${height},left=${left},top=${top}`;
}

export function parseHolder(raw: string | null): HolderRecord | null {
  if (!raw) return null;
  try {
    const v = JSON.parse(raw) as Partial<HolderRecord>;
    return typeof v.id === "string" && typeof v.at === "number" ? { id: v.id, at: v.at } : null;
  } catch { return null; }
}

/** The holder another window keeps, if it is still live; never this window's own. */
export function liveHolder(raw: string | null, selfId: string, now: number): HolderRecord | null {
  const h = parseHolder(raw);
  if (!h || h.id === selfId) return null;
  return now - h.at <= HOLDER_FRESH_MS && h.at <= now + 5_000 ? h : null;
}

export function parseHandoffMessage(data: unknown): HandoffMessage | null {
  if (!data || typeof data !== "object") return null;
  const m = data as { type?: unknown; id?: unknown };
  if (typeof m.id !== "string") return null;
  return m.type === "opened" || m.type === "closed" || m.type === "take-back" ? { type: m.type, id: m.id } : null;
}

function storage(): Storage | null {
  try { return window.localStorage; } catch { return null; }
}

export function readHolderRaw(): string | null {
  try { return storage()?.getItem(HOLDER_STORAGE_KEY) ?? null; } catch { return null; }
}

export function writeHolder(id: string): void {
  try { storage()?.setItem(HOLDER_STORAGE_KEY, JSON.stringify({ id, at: Date.now() })); } catch { /* private mode */ }
}

/** Removes the record only if it is still `id`'s (another window may have taken over); says
 *  whether it did. */
export function clearHolder(id: string): boolean {
  try {
    const s = storage();
    if (parseHolder(s?.getItem(HOLDER_STORAGE_KEY) ?? null)?.id !== id) return false;
    s?.removeItem(HOLDER_STORAGE_KEY);
    return true;
  } catch { return false; }
}

export function openHandoffChannel(): BroadcastChannel | null {
  try { return typeof BroadcastChannel === "undefined" ? null : new BroadcastChannel(HANDOFF_CHANNEL); } catch { return null; }
}

/** One id per page load: tells this window's own messages and record from another's. */
export const THIS_WINDOW_ID = typeof crypto !== "undefined" && "randomUUID" in crypto
  ? (() => { try { return crypto.randomUUID(); } catch { return `w-${Math.random().toString(36).slice(2)}`; } })()
  : `w-${Math.random().toString(36).slice(2)}`;

/** Opens (or reuses) the separate window from a click. Null means the browser blocked it. */
export function openRemoteDesktopWindow(win: Window = window): Window | null {
  try {
    return win.open(remoteDesktopWindowUrl(win.location.origin), REMOTE_DESKTOP_WINDOW_NAME, remoteDesktopWindowFeatures(win.screen as Screen & { availLeft?: number; availTop?: number }));
  } catch { return null; }
}
