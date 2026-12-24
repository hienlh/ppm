/**
 * Tells a page that was left open across an upgrade that it is older than the server.
 *
 * Found on 06/12: a phone tab opened before beta.2 kept running its old bundle after the server
 * moved to beta.3, so Remote Desktop took a path the server no longer offers and showed ffmpeg's
 * raw error instead of the Console Host. Nothing told the person to reload.
 *
 * The server sends its version with every `global_ready` (first connect and every reconnect,
 * which an upgrade always causes); the bundle knows the version it was built from. When they
 * differ, one toast offers Reload, once per server version.
 */
import { toast } from "sonner";
import { clearCachesAndReload } from "./reload-app";

/** The version this bundle was built from; null when unknown (tests, an old build). */
export function webBuildVersion(): string | null {
  return typeof __PPM_WEB_VERSION__ === "string" && __PPM_WEB_VERSION__ ? __PPM_WEB_VERSION__ : null;
}

/** True when the server says it runs another version than this page was built from. */
export function isStaleWeb(build: string | null, server: unknown): server is string {
  return !!build && typeof server === "string" && server.length > 0 && server !== build;
}

export const STALE_WEB_TOAST_ID = "ppm-stale-web";

let notifiedFor: string | null = null;

/** Called with the version on each `global_ready`. */
export function checkServerVersion(server: unknown, build: string | null = webBuildVersion()): boolean {
  if (!isStaleWeb(build, server) || notifiedFor === server) return false;
  notifiedFor = server;
  offerReload(`PPM was updated to ${server}`, `This page still runs ${build}. Reload to use the new version.`);
  return true;
}

/** One toast, under one id, that offers to reload a page that can no longer do something without it. */
export function offerReload(title: string, description: string): void {
  toast(title, {
    id: STALE_WEB_TOAST_ID,
    description,
    duration: Infinity,
    action: { label: "Reload", onClick: () => void clearCachesAndReload() },
  });
}

/** Tests only. */
export function resetStaleWebCheckForTests(): void {
  notifiedFor = null;
}
