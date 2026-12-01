/**
 * What PPM tells its own UI about the Console Host: the service's `hello` and `status`
 * answers, reduced to the fields PPM shows. Nothing from those answers is passed on as-is:
 * strings are length-capped and the origin must look like the service's own HTTPS address.
 */
import type { ConsoleHostStatus } from "../../shared/console-host.ts";
import { consoleHostPipes } from "./console-host-pipes.ts";
import { controlRequest, type ControlOptions } from "./console-host-control-client.ts";

const str = (v: unknown, max = 64): string | undefined =>
  typeof v === "string" && v.length > 0 && v.length <= max ? v : undefined;
const bool = (v: unknown): boolean | undefined => (typeof v === "boolean" ? v : undefined);

/** Only `https://<host>:<port>` with no path, so the UI never frames something else. */
export function safeDirectOrigin(v: unknown): string | undefined {
  const s = str(v, 300);
  if (!s) return undefined;
  try {
    const u = new URL(s);
    if (u.protocol !== "https:" || u.username || u.password || (u.pathname !== "/" && u.pathname !== "") || u.search || u.hash) return undefined;
    return u.origin;
  } catch {
    return undefined;
  }
}

/** Turns the two answers into what the UI shows. Exported for tests. */
export function reduceStatus(hello: Record<string, unknown>, status: Record<string, unknown>): ConsoleHostStatus {
  const state = status.state === "off" || status.enabled === false ? "off" : "on";
  const last = status.lastSession as Record<string, unknown> | undefined;
  const lastAt = last && str(last.at, 40);
  const lastPath = last && (last.path === "direct" || last.path === "relay") ? last.path : undefined;
  const protocolVersion = typeof hello.protocolVersion === "number" && Number.isInteger(hello.protocolVersion) ? hello.protocolVersion : undefined;
  return {
    supported: true,
    service: state,
    coreVersion: str(hello.coreVersion),
    uiVersion: str(hello.uiVersion),
    protocolVersion,
    relayEnabled: bool(status.relayEnabled) ?? bool(status.relay),
    directOrigin: safeDirectOrigin(status.directOrigin ?? status.origin),
    lastSession: lastAt && lastPath ? { at: lastAt, path: lastPath } : undefined,
  };
}

export async function getConsoleHostStatus(opts: ControlOptions = {}): Promise<ConsoleHostStatus> {
  if (!consoleHostPipes().supported && !opts.pipePath) return { supported: false, service: "absent" };
  const hello = await controlRequest("hello", {}, opts);
  if (!hello.ok) {
    if (hello.reason === "absent") return { supported: true, service: "absent" };
    return { supported: true, service: "error", error: `the service did not answer (${hello.reason})` };
  }
  const status = await controlRequest("status", {}, opts);
  if (!status.ok) return { supported: true, service: "error", error: `the service did not report its status (${status.reason})` };
  return reduceStatus(hello.answer, status.answer);
}

/** Emergency off. Anyone may ask for it; turning the service back on needs an administrator. */
export async function turnConsoleHostOff(opts: ControlOptions = {}): Promise<{ ok: boolean; error?: string }> {
  const r = await controlRequest("off", {}, opts);
  if (r.ok) return r.answer.ok === false ? { ok: false, error: "the service refused" } : { ok: true };
  return { ok: false, error: r.reason === "absent" ? "the service is not running" : `the service did not answer (${r.reason})` };
}
