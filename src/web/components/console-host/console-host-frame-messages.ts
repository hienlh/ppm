/**
 * The two messages that cross between PPM's Remote Desktop box and the service's framed page:
 * `ready` from the frame, `fit` to it. Pure so the checks are tested on their own.
 */
import {
  CONSOLE_HOST_EMBED_PATH,
  CONSOLE_HOST_FRAME_MESSAGE,
  type ConsoleHostFrameFit,
  type ConsoleHostFrameIntent,
} from "../../../shared/console-host";

/**
 * A `ready` counts only from the frame PPM made, at the origin the service reported: any other
 * window can post a look-alike, and a frame that navigated elsewhere keeps its `contentWindow`.
 */
export function isFrameReady(
  ev: { origin: string; source: unknown; data: unknown },
  expectedOrigin: string,
  frameWindow: unknown,
): boolean {
  if (ev.origin !== expectedOrigin || !frameWindow || ev.source !== frameWindow) return false;
  const d = ev.data as { type?: unknown; event?: unknown } | null;
  return !!d && typeof d === "object" && d.type === CONSOLE_HOST_FRAME_MESSAGE && d.event === "ready";
}

export function fitMessage(width: number, height: number): ConsoleHostFrameFit {
  return { type: CONSOLE_HOST_FRAME_MESSAGE, event: "fit", width: Math.max(0, Math.round(width)), height: Math.max(0, Math.round(height)) };
}

export function intentMessage(): ConsoleHostFrameIntent {
  return { type: CONSOLE_HOST_FRAME_MESSAGE, event: "intent", admin: true };
}

export function embedUrl(origin: string): string {
  return `${origin}${CONSOLE_HOST_EMBED_PATH}`;
}

/**
 * What the frame may do. `allow-same-origin` keeps it its own origin (its passkeys, its socket);
 * downloads are for screenshots and recordings; popups for "open in its own window".
 */
export const FRAME_SANDBOX = "allow-scripts allow-same-origin allow-downloads allow-popups";
export const FRAME_ALLOW =
  "publickey-credentials-get; publickey-credentials-create; clipboard-write; autoplay; keyboard-map";
