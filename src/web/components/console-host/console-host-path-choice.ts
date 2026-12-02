/**
 * Which way a Remote Desktop opening goes. A pure function so every case is a table test; the
 * container (`console-host-container.tsx`) gathers the inputs and acts on the answer.
 *
 * There is no switch for the person to pick a path. In order:
 * 1. the service's own page over Tailscale, if it said `ready` in time: framed when PPM is on
 *    HTTPS, otherwise in its own window, because a frame inside an insecure page gets no
 *    passkeys (a secure context needs every ancestor to be secure);
 * 2. PPM's copy of the viewer through the relay, which needs this page to be HTTPS on a name
 *    that does not change (a passkey is bound to it) and the relay switched on at install;
 * 3. the old Remote Desktop, but only while the service is not installed or is switched off.
 *    With the service on and both of its paths unusable the answer is `blocked` with the
 *    reason, rather than quietly bypassing the service.
 */
import type { ConsoleHostOpenPath, ConsoleHostServiceState } from "../../../shared/console-host";

export interface PathChoiceInput {
  /** False on hosts with no service yet (Linux, macOS). */
  supported: boolean;
  service: ConsoleHostServiceState;
  /** null: not probed (the service gave no address); true: its page said `ready` in time. */
  directReady: boolean | null;
  /** `window.isSecureContext` of the PPM page. */
  pageSecure: boolean;
  /** The PPM page's hostname is one a passkey can stay bound to (not a temporary tunnel). */
  stableHost: boolean;
  relayEnabled: boolean | undefined;
}

export type PathChoiceReason =
  | "no-service-here" | "not-installed" | "switched-off" | "status-unknown"
  | "tailscale" | "tailscale-insecure-page"
  | "relay"
  | "relay-off" | "insecure-page" | "temporary-address";

export interface PathChoice {
  path: ConsoleHostOpenPath;
  reason: PathChoiceReason;
  /** The old path was used on a host that has (or could have) the service. */
  fallback: boolean;
}

export function choosePath(i: PathChoiceInput): PathChoice {
  if (!i.supported) return { path: "legacy", reason: "no-service-here", fallback: false };
  if (i.service === "absent") return { path: "legacy", reason: "not-installed", fallback: true };
  if (i.service === "off") return { path: "legacy", reason: "switched-off", fallback: true };
  // An unreadable status is most likely a stopped or broken service; the old path keeps the
  // person in, and the counter shows it happened.
  if (i.service === "error") return { path: "legacy", reason: "status-unknown", fallback: true };

  if (i.directReady) {
    return i.pageSecure
      ? { path: "direct", reason: "tailscale", fallback: false }
      : { path: "direct-window", reason: "tailscale-insecure-page", fallback: false };
  }
  if (i.relayEnabled === false) return { path: "blocked", reason: "relay-off", fallback: false };
  if (!i.pageSecure) return { path: "blocked", reason: "insecure-page", fallback: false };
  if (!i.stableHost) return { path: "blocked", reason: "temporary-address", fallback: false };
  return { path: "relay", reason: "relay", fallback: false };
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
