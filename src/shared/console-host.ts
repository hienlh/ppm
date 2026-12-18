/**
 * PPM's side of the Console Host: what the server knows about the installed service and the
 * relay socket's close codes. The wire protocol between a viewer and the service is not here:
 * PPM never reads it, it only carries its bytes (see `src/server/ws/console-host-relay.ts`).
 */

/**
 * Pipe that carries the sealed channel between PPM and the service. Under
 * `ProtectedPrefix\Administrators`, so only SYSTEM or an administrator can create the name and
 * no program of the signed-in user can sit in the service's place.
 */
export const CONSOLE_HOST_RELAY_PIPE = String.raw`\\.\pipe\ProtectedPrefix\Administrators\ppm-console-host-relay`;
/** Pipe of the service's narrow control API (one JSON line per request), same protection. */
export const CONSOLE_HOST_CONTROL_PIPE = String.raw`\\.\pipe\ProtectedPrefix\Administrators\ppm-console-host-control`;

/**
 * Messages between PPM's Remote Desktop box and the service's page framed inside it. The frame
 * takes nothing from PPM but the box's size: everything a person can do is inside the frame,
 * on a page PPM cannot change. Both sides check `event.origin` and `event.source`.
 */
export const CONSOLE_HOST_FRAME_MESSAGE = "ppm-console-host";
/** Frame → PPM: the page loaded and reached the service; PPM may show it. */
export interface ConsoleHostFrameReady { type: typeof CONSOLE_HOST_FRAME_MESSAGE; event: "ready" }
/** PPM → frame: the box's size in CSS pixels. The only message the frame accepts. */
export interface ConsoleHostFrameFit { type: typeof CONSOLE_HOST_FRAME_MESSAGE; event: "fit"; width: number; height: number }
/**
 * PPM → frame, sent only by the admin door once the frame said `ready`: the person just pressed "Unlock admin
 * screens". The frame then signs in with no passkey when the service offers it, and turns Control on once the
 * session opens. It changes nothing else: every other instruction from the page around it is still ignored.
 */
export interface ConsoleHostFrameIntent { type: typeof CONSOLE_HOST_FRAME_MESSAGE; event: "intent"; admin: true }
/** Frame → PPM: files the person dropped or picked, to save in this machine's Downloads (`files: File[]`). */
export const CONSOLE_HOST_FILE_DROP_MESSAGE = "ppm-file-drop";
/** Frame → PPM: the person asked for the files copied on this machine. */
export const CONSOLE_HOST_FILE_PULL_MESSAGE = "ppm-file-pull";
/** Path of the service's page meant for a frame, under its HTTPS origin. */
export const CONSOLE_HOST_EMBED_PATH = "/embed";
/** How long the service's page has to say `ready` before PPM tries the relay. */
export const CONSOLE_HOST_DIRECT_PROBE_MS = 3_000;

/** Largest single frame the relay carries in either direction. */
export const CONSOLE_HOST_RELAY_MAX_FRAME_BYTES = 4 * 1024 * 1024;

/**
 * Close codes the relay uses on the browser side. 4000-4999 is the application range, so a
 * viewer can tell "the service is not there" from a network drop (1006) and stop retrying.
 */
export const RELAY_CLOSE = {
  /** A newer viewer took the relay over; this one should not reconnect on its own. */
  replaced: 4000,
  /** No service is listening on the relay pipe (not installed, stopped, or the relay is off). */
  serviceUnavailable: 4404,
  /** The pipe exists but did not accept a connection in time (another viewer holds it). */
  serviceBusy: 4409,
  /** The service ended the pipe. */
  serviceClosed: 4410,
  /** A frame or a buffer went over its limit. */
  tooLarge: 1009,
  /** Not a frame the relay carries: a text message, or an empty one. */
  notAFrame: 1003,
  /** The relay is not offered on this host or without PPM authentication. */
  refused: 1008,
} as const;

/** How the service answered the control pipe. `absent` = no pipe, i.e. not installed or stopped. */
export type ConsoleHostServiceState = "absent" | "off" | "on" | "error";

/** How admin screens (sign-in, lock, administrator prompts) open: a passkey scan, or the owner's own Tailscale devices. */
export type AdminUnlockMode = "passkey" | "tailscale-device";
/**
 * `ceiling`: what an administrator allowed on the machine (`update.ps1 -AdminUnlock`), which PPM cannot change.
 * `preference`: what the signed-in user chose (`PUT /api/console-host/admin-unlock`).
 * `effective`: `tailscale-device` only when both say so.
 */
export interface AdminUnlockState { ceiling: AdminUnlockMode; preference: AdminUnlockMode; effective: AdminUnlockMode }
/** The warning shown before the owner's own Tailscale devices are let in without a passkey (Settings, an Undo to it). */
export const ADMIN_UNLOCK_RISK_TEXT =
  "Any device on your own Tailscale account could then open the sign-in, lock and administrator screens of this machine without a passkey. A stolen unlocked phone or a taken-over Tailscale login would be enough. Keep Tailscale device approval and key expiry on.";
/** What an administrator runs on the machine to allow the owner's own Tailscale devices. */
export const ADMIN_UNLOCK_ELEVATED_COMMAND = "update.ps1 -AdminUnlock tailscale-device";

export interface ConsoleHostStatus {
  /** Windows only for now; elsewhere the old path is the only one. */
  supported: boolean;
  service: ConsoleHostServiceState;
  coreVersion?: string;
  uiVersion?: string;
  protocolVersion?: number;
  /** Whether the service accepts relay sessions; set by its installer, read-only here. */
  relayEnabled?: boolean;
  /** `https://<machine>.<tailnet>.ts.net:8444`, when the service knows it. */
  directOrigin?: string;
  /** Whether the service's own HTTPS port is up. */
  directListening?: boolean;
  /** `test` runs stop by themselves; `real` is the installed, permanent mode. */
  mode?: "test" | "real";
  /** Unix ms when a test install stops working, if it does. */
  expiresAt?: number;
  /**
   * How admin screens open. Absent from a service older than the setting: passkey only, and the
   * setting is not offered.
   */
  adminUnlock?: AdminUnlockState;
  /** `user` from a service that caps its relay to the signed-in user's rights; absent from an older one (full rights). */
  relayRights?: "user";
  /** The session open right now, if any. */
  session?: { path: ConsoleHostTransportPath; since: number };
  /**
   * The service's own address on the owner's Cloudflare hostname, when an administrator set one
   * up. `user`: it acts with the signed-in user's rights, like the relay; `full`: like Tailscale.
   */
  tunnel?: { hostname: string; rights: "user" | "full" };
  /** A door locked after too many failed attempts (`tunnel` only from services that have one). */
  lockout?: { direct: boolean; relay: boolean; tunnel?: boolean };
  /** Why `service` is `error`, in words; never contains anything the service sent verbatim. */
  error?: string;
}

export type ConsoleHostTransportPath = "direct" | "relay";

/**
 * How one Remote Desktop opening went:
 * - `direct`: the service's own page framed inside PPM (device on Tailscale, PPM on HTTPS);
 * - `direct-window`: the same page in its own window, because PPM itself is plain HTTP and a
 *   frame inside an insecure page gets no passkeys;
 * - `relay`: PPM's copy of the viewer through `/ws/console-host-relay`;
 * - `legacy`: the old Remote Desktop, only while the service is not installed or is off;
 * - `blocked`: the service is on but neither of its paths can be used from this page.
 */
export const CONSOLE_HOST_OPEN_PATHS = ["direct", "direct-window", "relay", "legacy", "blocked"] as const;
export type ConsoleHostOpenPath = (typeof CONSOLE_HOST_OPEN_PATHS)[number];

export interface ConsoleHostPathStats {
  counts: Record<ConsoleHostOpenPath, number>;
  /** Openings that had to use the old path on a host where the service is supported. */
  fallbacks: number;
  last?: { path: ConsoleHostOpenPath; at: string; reason?: string };
}

/**
 * Whether a passkey can stay bound to this hostname. A quick tunnel's name changes every start,
 * so a passkey made on it is lost the next time; an IP address cannot be a WebAuthn RP ID.
 */
export function isStablePasskeyHost(hostname: string): boolean {
  const h = hostname.toLowerCase();
  if (!h || h === "localhost") return false;
  if (h.endsWith(".trycloudflare.com")) return false;
  if (/^\d{1,3}(\.\d{1,3}){3}$/.test(h) || h.includes(":")) return false;
  return h.includes(".");
}

/** `GET /api/console-host/status`. */
export interface ConsoleHostOverview extends ConsoleHostStatus {
  paths: ConsoleHostPathStats;
}
