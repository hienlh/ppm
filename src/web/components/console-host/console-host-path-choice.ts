/**
 * Which way a Remote Desktop opening goes. A pure function so every case is a table test; the
 * container (`console-host-container.tsx`) gathers the inputs and acts on the answer.
 *
 * There is no switch for the person to pick a path. The `ordinary` door (every opening starts
 * there) goes to PPM's own viewer at once, with the signed-in user's rights; it only falls
 * through to the order below when that viewer cannot show a picture (`ordinaryUnavailable`) on a
 * host whose service is on. The `admin` door (the person asked for admin screens) always takes
 * the order below. In order:
 * 1. the service's own page over Tailscale, if it said `ready` in time: framed when PPM is on
 *    HTTPS, otherwise in its own window, because a frame inside an insecure page gets no
 *    passkeys (a secure context needs every ancestor to be secure);
 * 2. PPM's copy of the viewer through the relay, which needs this page to be HTTPS on a name
 *    that does not change (a passkey is bound to it) and the relay switched on at install. A
 *    service that caps its relay (`relayCapped`) never gets this step on the admin door: the relay
 *    cannot act on admin screens, so off Tailscale the answer is `blocked` (`tailscale-only`);
 * 3. the old Remote Desktop, but only while the service is not installed or is switched off.
 *    With the service on and both of its paths unusable the answer is `blocked` with the
 *    reason, rather than quietly bypassing the service.
 */
import { isStablePasskeyHost, type ConsoleHostOpenPath, type ConsoleHostServiceState } from "../../../shared/console-host";

/** `ordinary`: PPM's own viewer. `admin`: the service's paths, for UAC, lock and sign-in screens. */
export type RemoteDesktopDoor = "ordinary" | "admin";

export interface PathChoiceInput {
  /** Which door this opening is for. */
  door: RemoteDesktopDoor;
  /** The ordinary door's viewer cannot work here at all and its checklist has nothing to offer
   *  (`ordinaryViewerCannotWork`): not a host that is merely not ready, which keeps its checklist. */
  ordinaryUnavailable?: boolean;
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
  /** The service caps its relay to the signed-in user's rights (it says so in its status): the admin door
   *  has no use for it, so admin screens open only over Tailscale. An older service's relay has full rights. */
  relayCapped?: boolean;
}

export type PathChoiceReason =
  | "no-service-here" | "not-installed" | "switched-off" | "status-unknown"
  | "ordinary"
  | "tailscale" | "tailscale-insecure-page"
  | "relay"
  | "relay-off" | "insecure-page" | "temporary-address"
  | "tailscale-only";

export interface PathChoice {
  path: ConsoleHostOpenPath;
  reason: PathChoiceReason;
  /** The old path was used on a host that has (or could have) the service. */
  fallback: boolean;
  /** Set when the ordinary viewer could not show a picture and the service's paths took over:
   *  what is counted in place of `reason`, which still says why this path was picked (and why
   *  a blocked one is blocked). */
  countedAs?: "ordinary-unavailable";
  /** With `tailscale-only`: the relay could still bring the user's own session back to the machine's screen
   *  (nobody signed in at the console), which needs no admin rights. */
  reclaimViaRelay?: boolean;
}

export function choosePath(i: PathChoiceInput): PathChoice {
  if (!i.supported) return { path: "legacy", reason: "no-service-here", fallback: false };
  if (i.service === "absent") return { path: "legacy", reason: "not-installed", fallback: true };
  if (i.service === "off") return { path: "legacy", reason: "switched-off", fallback: true };
  // An unreadable status is most likely a stopped or broken service; the old path keeps the
  // person in, and the counter shows it happened.
  if (i.service === "error") return { path: "legacy", reason: "status-unknown", fallback: true };

  // The service is on. Ordinary use does not need it: PPM's viewer opens at once.
  if (i.door === "ordinary" && !i.ordinaryUnavailable) return { path: "legacy", reason: "ordinary", fallback: false };
  const viaService = serviceChoice(i);
  // Counted apart, so Settings shows how often the ordinary viewer could not show a picture.
  return i.door === "ordinary" ? { ...viaService, countedAs: "ordinary-unavailable" } : viaService;
}

/** The service's own ways in, used by the admin door and when the ordinary viewer cannot work. */
function serviceChoice(i: PathChoiceInput): PathChoice {
  if (i.directReady) {
    return i.pageSecure
      ? { path: "direct", reason: "tailscale", fallback: false }
      : { path: "direct-window", reason: "tailscale-insecure-page", fallback: false };
  }
  // A capped relay cannot act on admin screens, so the admin door never offers it; only Tailscale reaches them.
  if (i.door === "admin" && i.relayCapped) {
    const relayUsable = i.relayEnabled !== false && i.pageSecure && i.stableHost;
    return { path: "blocked", reason: "tailscale-only", fallback: false, reclaimViaRelay: relayUsable };
  }
  if (i.relayEnabled === false) return { path: "blocked", reason: "relay-off", fallback: false };
  if (!i.pageSecure) return { path: "blocked", reason: "insecure-page", fallback: false };
  if (!i.stableHost) return { path: "blocked", reason: "temporary-address", fallback: false };
  return { path: "relay", reason: "relay", fallback: false };
}

export { isStablePasskeyHost };
