/**
 * The two ways into Remote Desktop, as the PPM Assistant reports them (`ppm_status` →
 * `remoteDesktop`), so "what is the remote desktop link?" has an answer on Telegram as well as in
 * PPM:
 *
 * - **Tailscale**: the service's own page, `https://<name>.<tailnet>.ts.net:8444/`. It enrols
 *   passkeys and reaches every screen, and only opens on another device of the owner's tailnet.
 * - **Through PPM** (the relay): PPM's public address, then Remote Desktop. A new device gets in
 *   with a one-time code from "Add a device" on a device already enrolled.
 *
 * Both are read live: the address from the service's own status, PPM's from its tunnel. Nothing is
 * stored, and nothing here is a code, a token or a password.
 */
import { isStablePasskeyHost, type ConsoleHostStatus } from "../../shared/console-host.ts";

export interface RemoteDesktopLinks {
  /** `absent` covers "not installed" and "switched off": the service stops when switched off. */
  consoleHost: "on" | "absent" | "error" | "unsupported";
  tailscale: { url: string; listening: boolean | null; needs: string } | null;
  throughPpm: { url: string; usable: boolean; why?: string; needs: string } | null;
  addDevice: string | null;
}

const TAILSCALE_NEEDS = "the Tailscale app on the device, signed in to the owner's Tailscale account; "
  + "this page also enrols a new device's fingerprint";
const PPM_NEEDS = "open the address, sign in to PPM, then Remote Desktop; a new device enrols with a "
  + "one-time code from Add a device on a device already enrolled (QR code, fingerprint scan first)";

/** PPM's public address with a trailing slash, when it is a web origin. */
function originUrl(url: string | null): string | null {
  if (!url) return null;
  try {
    const u = new URL(url);
    return u.protocol === "https:" || u.protocol === "http:" ? `${u.origin}/` : null;
  } catch {
    return null;
  }
}

/** Whether the relay can be used at `url`, and why not. */
function relayUsable(status: ConsoleHostStatus, url: string): { usable: boolean; why?: string } {
  if (status.relayEnabled === false) return { usable: false, why: "the service was installed to accept Tailscale only" };
  const u = new URL(url);
  if (u.protocol !== "https:") return { usable: false, why: "PPM is not on HTTPS there, so the browser offers no passkeys" };
  if (!isStablePasskeyHost(u.hostname)) return { usable: false, why: "a temporary address: a passkey cannot be kept on it" };
  return { usable: true };
}

export function remoteDesktopLinks(status: ConsoleHostStatus, ppmPublicUrl: string | null): RemoteDesktopLinks {
  if (!status.supported) return { consoleHost: "unsupported", tailscale: null, throughPpm: null, addDevice: null };
  const consoleHost = status.service === "on" ? "on" : status.service === "error" ? "error" : "absent";
  if (consoleHost !== "on") return { consoleHost, tailscale: null, throughPpm: null, addDevice: null };
  const direct = status.directOrigin ? `${status.directOrigin}/` : null;
  const ppm = originUrl(ppmPublicUrl);
  return {
    consoleHost,
    tailscale: direct ? { url: direct, listening: status.directListening ?? null, needs: TAILSCALE_NEEDS } : null,
    throughPpm: ppm ? { url: ppm, ...relayUsable(status, ppm), needs: PPM_NEEDS } : null,
    addDevice: "In Remote Desktop on a device already enrolled: the Add a device button above the picture.",
  };
}
