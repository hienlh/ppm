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
 *
 * A redeploy can keep the version and still rename every file under `/assets`, and an open page
 * then asks for files that are gone (ppm/290). So when the versions agree, the app page the
 * server serves now is read and its entry script compared with the one this page started from.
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

export function checkServerVersion(server: unknown, build: string | null = webBuildVersion()): boolean {
  if (!isStaleWeb(build, server) || notifiedFor === server) return false;
  notifiedFor = server;
  offerReload(`PPM was updated to ${server}`, `This page still runs ${build}. Reload to use the new version.`);
  return true;
}

/** The entry script of an app page; null for any other page (vite dev, a sign-in or error page). */
export function entryScript(page: Document): string | null {
  return page.querySelector('script[type="module"][src^="/assets/"]')?.getAttribute("src") ?? null;
}

let checkingBuild = false;
let notifiedBuild: string | null = null;

/** True when the server now serves an app page built differently from this one, and said so. */
export async function checkServerBuild(running: string | null = entryScript(document)): Promise<boolean> {
  if (!running || checkingBuild) return false;
  checkingBuild = true;
  try {
    // The query keeps the service worker from answering with the shell it has stored.
    const response = await fetch(`/index.html?build-check=${Date.now()}`, { cache: "no-store", signal: AbortSignal.timeout(10_000) });
    if (!response.ok || !response.headers.get("content-type")?.includes("text/html")) return false;
    const served = entryScript(new DOMParser().parseFromString(await response.text(), "text/html"));
    if (!served || served === running || served === notifiedBuild) return false;
    notifiedBuild = served;
    offerReload("PPM was updated", "Reload to use the new version.");
    return true;
  } catch {
    return false; // The next `global_ready` asks again.
  } finally {
    checkingBuild = false;
  }
}

/** Called on each `global_ready`. */
export function checkServerOnReady(server: unknown, build: string | null = webBuildVersion()): void {
  if (isStaleWeb(build, server)) checkServerVersion(server, build);
  else void checkServerBuild();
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
  notifiedBuild = null;
  checkingBuild = false;
}
