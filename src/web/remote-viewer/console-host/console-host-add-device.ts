/**
 * The decisions behind "Add a device" and the Tailscale address shown on the relay's screens, kept
 * apart from the components so each case is a plain test:
 *
 * - which PPM address a new device should open with the relay code (`addDevicePpmOrigin`), and the
 *   enrolment link built from it (`relayEnrolLink`, the same link PPM already opens from a QR code:
 *   `console-host-enrol-link.ts`);
 * - whether an address only works with Tailscale on the device (`needsTailscale`);
 * - copying text with the async clipboard, or the gesture copy where there is none (`copyText`).
 *
 * Nothing here stores a code or sends one anywhere: the link carries it in its fragment, which a
 * browser never sends to a server.
 */
import { isStablePasskeyHost } from "../../../shared/console-host";
import { normalizeEnrollCode } from "../transport/enroll-code-format";
import type { Path } from "../transport/sealed-channel-format";
import { ENROL_LINK_PARAM } from "./console-host-enrol-link";
import { copyTextWithGesture, writeClientClipboard } from "../remote-desktop-clipboard-client";

/**
 * `origin` reduced to `https://host[:port]` when a relay passkey can be kept on it: HTTPS, and a
 * name that does not change (not a quick tunnel, not an IP address, not localhost). Null otherwise,
 * because a code sent to such an address would enrol a passkey that is lost or never works.
 */
export function relayEnrolOrigin(origin: string | null | undefined): string | null {
  if (!origin) return null;
  try {
    const u = new URL(origin);
    if (u.protocol !== "https:" || u.username || u.password) return null;
    return isStablePasskeyHost(u.hostname) ? u.origin : null;
  } catch {
    return null;
  }
}

/** `https://<PPM>/?consoleHostEnrol=relay#code=<code>`, or null when either half is unusable. */
export function relayEnrolLink(ppmOrigin: string | null | undefined, code: string): string | null {
  const origin = relayEnrolOrigin(ppmOrigin);
  const normalized = normalizeEnrollCode(code);
  if (!origin || !normalized) return null;
  return `${origin}/?${ENROL_LINK_PARAM}=relay#code=${normalized}`;
}

/**
 * Which PPM a new device should open with a relay code from this session:
 * - relay: this page, which is PPM;
 * - direct inside PPM's Remote Desktop box: the page around the frame, which is PPM;
 * - the service's own page opened by itself, or the tunnel door: none known, so no link (the code
 *   is still shown).
 */
export function addDevicePpmOrigin(input: { path: Path; embedded: boolean; pageOrigin: string; embeddingOrigin: string }): string | null {
  if (input.path === "relay") return relayEnrolOrigin(input.pageOrigin);
  if (input.path === "direct" && input.embedded && input.embeddingOrigin !== input.pageOrigin) {
    return relayEnrolOrigin(input.embeddingOrigin);
  }
  return null;
}

/** A tailnet name (`*.ts.net`) only opens on a device with Tailscale, signed in to the same tailnet. */
export function needsTailscale(origin: string): boolean {
  try {
    return new URL(origin).hostname.toLowerCase().endsWith(".ts.net");
  } catch {
    return false;
  }
}

export const TAILSCALE_DOWNLOAD_URL = "https://tailscale.com/download";

/** The service's page address with a trailing slash, or null for anything that is not a web origin. */
export function directPageUrl(origin: string | null | undefined): string | null {
  if (!origin) return null;
  try {
    const u = new URL(origin);
    if (u.protocol !== "https:" && u.protocol !== "http:") return null;
    return `${u.origin}/`;
  } catch {
    return null;
  }
}

/** The host as people read it (`pc.example.com`, `hien-pc.tail1234.ts.net:8444`). */
export function displayHost(origin: string): string {
  try { return new URL(origin).host; } catch { return origin; }
}

/**
 * Copy `text` from a click. The async clipboard needs a secure context and a focused document;
 * the gesture copy is the fallback and has to run inside the click, so it is tried straight away
 * where the async one does not exist. Never throws.
 */
export async function copyText(text: string): Promise<boolean> {
  if (!("clipboard" in navigator)) return copyTextWithGesture(text);
  if (await writeClientClipboard(text)) return true;
  return copyTextWithGesture(text);
}
