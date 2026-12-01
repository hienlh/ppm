/**
 * PPM's side of the Console Host: what the server knows about the installed service and the
 * relay socket's close codes. The wire protocol between a viewer and the service is not here:
 * PPM never reads it, it only carries its bytes (see `src/server/ws/console-host-relay.ts`).
 */

/** Pipe that carries the sealed channel between PPM and the service, one viewer at a time. */
export const CONSOLE_HOST_RELAY_PIPE = String.raw`\\.\pipe\ppm-console-host-relay`;
/** Pipe of the service's narrow control API (one JSON line per request). */
export const CONSOLE_HOST_CONTROL_PIPE = String.raw`\\.\pipe\ppm-console-host-control`;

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
  /** The relay is not offered on this host or without PPM authentication. */
  refused: 1008,
} as const;

/** How the service answered the control pipe. `absent` = no pipe, i.e. not installed or stopped. */
export type ConsoleHostServiceState = "absent" | "off" | "on" | "error";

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
  /** ISO time and path of the last session the service saw, if it reports one. */
  lastSession?: { at: string; path: ConsoleHostTransportPath };
  /** Why `service` is `error`, in words; never contains anything the service sent verbatim. */
  error?: string;
}

export type ConsoleHostTransportPath = "direct" | "relay";
