/**
 * What PPM tells its own UI about the Console Host: the service's `hello` and `status`
 * answers (the control pipe's documented shapes), reduced to the fields PPM shows. Nothing
 * from those answers is passed on as-is: each field is type-checked, strings are length-capped
 * and the address must look like the service's own HTTPS origin.
 *
 * A service that was switched off stops, so its pipe disappears: from here "off" and "not
 * installed" look the same, and both send Remote Desktop down the old path.
 */
import type { ConsoleHostStatus } from "../../shared/console-host.ts";
import { consoleHostPipes } from "./console-host-pipes.ts";
import { controlRequest, type ControlOptions } from "./console-host-control-client.ts";

type Obj = Record<string, unknown>;

const str = (v: unknown, max = 64): string | undefined =>
  typeof v === "string" && v.length > 0 && v.length <= max ? v : undefined;
const bool = (v: unknown): boolean | undefined => (typeof v === "boolean" ? v : undefined);
const int = (v: unknown): number | undefined => (typeof v === "number" && Number.isSafeInteger(v) && v >= 0 ? v : undefined);
const obj = (v: unknown): Obj | undefined => (v && typeof v === "object" && !Array.isArray(v) ? (v as Obj) : undefined);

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

/** A DNS name only (letters, digits, dots, hyphens), so it can be shown and linked safely. */
export function safeHostname(v: unknown): string | undefined {
  const s = str(v, 253)?.toLowerCase();
  return s && /^(?=.{1,253}$)([a-z0-9]([a-z0-9-]{0,61}[a-z0-9])?\.)+[a-z]{2,63}$/.test(s) ? s : undefined;
}

/** Turns the two answers into what the UI shows. Exported for tests. */
export function reduceStatus(hello: Obj, status: Obj): ConsoleHostStatus {
  const direct = obj(status.direct);
  const relay = obj(status.relay);
  const session = obj(status.session);
  const lockout = obj(status.lockout);
  const sessionPath = session?.path === "direct" || session?.path === "relay" ? session.path : undefined;
  const sessionSince = int(session?.since);
  const lockDirect = bool(lockout?.direct);
  const lockRelay = bool(lockout?.relay);
  const lockTunnel = bool(lockout?.tunnel);
  const tunnel = obj(status.tunnel);
  const tunnelHost = safeHostname(tunnel?.hostname);
  const tunnelRights = tunnel?.rights === "user" || tunnel?.rights === "full" ? tunnel.rights : undefined;
  return {
    supported: true,
    service: "on",
    coreVersion: str(hello.coreVersion),
    uiVersion: str(hello.uiVersion),
    protocolVersion: int(hello.protocolVersion),
    relayEnabled: bool(relay?.enabled) ?? bool(hello.relay),
    directOrigin: safeDirectOrigin(direct?.url),
    directListening: bool(direct?.listening),
    mode: status.mode === "test" || status.mode === "real" ? status.mode : undefined,
    expiresAt: int(status.expiresAt),
    session: sessionPath && sessionSince !== undefined ? { path: sessionPath, since: sessionSince } : undefined,
    tunnel: tunnelHost && tunnelRights ? { hostname: tunnelHost, rights: tunnelRights } : undefined,
    lockout: lockDirect !== undefined && lockRelay !== undefined
      ? { direct: lockDirect, relay: lockRelay, ...(lockTunnel !== undefined ? { tunnel: lockTunnel } : {}) }
      : undefined,
  };
}

/** `{ok:false, error}` from the service: its words are not shown, only that it refused. */
const refused = (a: Obj) => a.ok !== true;

export async function getConsoleHostStatus(opts: ControlOptions = {}): Promise<ConsoleHostStatus> {
  if (!consoleHostPipes().supported && !opts.pipePath) return { supported: false, service: "absent" };
  const hello = await controlRequest("hello", {}, opts);
  if (!hello.ok) {
    if (hello.reason === "absent") return { supported: true, service: "absent" };
    return { supported: true, service: "error", error: `the service did not answer (${hello.reason})` };
  }
  if (refused(hello.answer)) return { supported: true, service: "error", error: "the service refused hello" };
  const status = await controlRequest("status", {}, opts);
  if (!status.ok) return { supported: true, service: "error", error: `the service did not report its status (${status.reason})` };
  if (refused(status.answer)) return { supported: true, service: "error", error: "the service refused status" };
  return reduceStatus(hello.answer, status.answer);
}

/** Emergency off. Anyone may ask for it; turning the service back on needs an administrator. */
export async function turnConsoleHostOff(opts: ControlOptions = {}): Promise<{ ok: boolean; error?: string }> {
  const r = await controlRequest("off", {}, opts);
  if (r.ok) return refused(r.answer) ? { ok: false, error: "the service refused" } : { ok: true };
  return { ok: false, error: r.reason === "absent" ? "the service is not running" : `the service did not answer (${r.reason})` };
}
