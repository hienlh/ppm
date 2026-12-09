/**
 * The link an enrolment QR code opens (`ppm-console-host enroll-code`, the installer). The code
 * rides in the fragment (`#code=…`), which a browser never sends to a server, so no access log on
 * the way sees it:
 *
 * - relay: `https://<PPM>/?consoleHostEnrol=relay#code=…`, read by PPM's app, which opens Remote
 *   Desktop on the relay path;
 * - direct and tunnel: `https://<service page>/#code=…`, read by the service's own page.
 *
 * The code is held here until the matching enrol form takes it, once, and the address loses it
 * straight away so a reload or a shared screenshot of the address bar does not carry it on.
 */
import { normalizeEnrollCode } from "../transport/enroll-code-format";
import type { Path } from "../transport/sealed-channel-format";

export const ENROL_LINK_PARAM = "consoleHostEnrol";

export interface EnrolLink {
  /** The path the code is for; `null` means the page's own (the service's page names no path). */
  path: Path | null;
  /** Normalized, 12 characters. */
  code: string;
}

/** The link in an address, or null when it carries no valid code. */
export function parseEnrolLink(search: string, hash: string): EnrolLink | null {
  const fragment = new URLSearchParams(hash.replace(/^#/, ""));
  const code = normalizeEnrollCode(fragment.get("code") ?? "");
  if (!code) return null;
  const named = new URLSearchParams(search).get(ENROL_LINK_PARAM);
  const path: Path | null = named === "relay" || named === "direct" || named === "tunnel" ? named : null;
  return { path, code };
}

/** PPM's half: only a link that names the relay is PPM's to act on. */
export function relayEnrolLinkFromAddress(search: string, hash: string): EnrolLink | null {
  const link = parseEnrolLink(search, hash);
  return link?.path === "relay" ? link : null;
}

/** The address without the link: no `consoleHostEnrol` parameter, no fragment. */
export function addressWithoutEnrolLink(href: string): string {
  const url = new URL(href);
  url.searchParams.delete(ENROL_LINK_PARAM);
  url.hash = "";
  return url.toString();
}

let held: EnrolLink | null = null;

/** Keep a link's code for the enrol form of its path. A newer link replaces an older one. */
export function holdEnrolCode(link: EnrolLink): void {
  held = link;
}

/** Whether a link left a code for `path` that no form has taken yet. */
export function hasHeldEnrolCode(path: Path): boolean {
  return !!held && (held.path === null || held.path === path);
}

/** The code a link left for `path`, handed out once. A code for another path stays held. */
export function takeEnrolCode(path: Path): string | null {
  if (!held || !hasHeldEnrolCode(path)) return null;
  const { code } = held;
  held = null;
  return code;
}

/** A session opened (the device was enrolled already, or just was): a code still held is not
 *  needed, and must not keep steering later openings onto the relay. */
export function dropHeldEnrolCode(): void {
  held = null;
}

/** For tests only. */
export function resetHeldEnrolCodeForTests(): void {
  held = null;
}
