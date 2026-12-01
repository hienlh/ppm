/**
 * `/api/console-host`: what PPM knows about the Console Host service, behind PPM's login.
 *
 * - `GET /status`: the service's `hello` + `status` and how recent openings went;
 * - `POST /off`: the emergency off any user may ask for (turning it back on needs an admin);
 * - `POST /path-used`: the Remote Desktop container reports which path an opening took.
 *
 * None of these reach the desktop: control of the machine only ever goes through a session the
 * service authenticated with a passkey. POSTs still refuse a foreign `Origin`, so another page
 * cannot switch the service off through the browser's stored login.
 */
import { Hono, type Context } from "hono";
import { ok, err } from "../../types/api.ts";
import { getConsoleHostStatus, turnConsoleHostOff } from "../../services/console-host/console-host-status.ts";
import { readPathStats, recordPathUsed } from "../../services/console-host/console-host-path-stats.ts";
import { CONSOLE_HOST_OPEN_PATHS, type ConsoleHostOpenPath, type ConsoleHostOverview } from "../../shared/console-host.ts";

export const consoleHostRoutes = new Hono();

/** Hostname-only, as in `remote-desktop.ts`: Vite's dev proxy changes the port but not the name. */
function crossOrigin(c: Context): Response | null {
  const origin = c.req.header("origin");
  if (!origin) return null;
  let a: string | null = null;
  let b: string | null = null;
  try { a = new URL(origin).hostname; } catch { /* invalid */ }
  try { b = new URL(c.req.url).hostname; } catch { /* invalid */ }
  return a && b && a === b ? null : c.json(err("cross-origin request rejected"), 403);
}

consoleHostRoutes.get("/status", async (c) => {
  const status = await getConsoleHostStatus();
  const body: ConsoleHostOverview = { ...status, paths: readPathStats() };
  return c.json(ok(body));
});

consoleHostRoutes.post("/off", async (c) => {
  const refused = crossOrigin(c);
  if (refused) return refused;
  const r = await turnConsoleHostOff();
  return r.ok ? c.json(ok({ off: true })) : c.json(err(r.error ?? "could not turn the service off"), 502);
});

consoleHostRoutes.post("/path-used", async (c) => {
  const refused = crossOrigin(c);
  if (refused) return refused;
  let body: { path?: unknown; reason?: unknown; fallback?: unknown };
  try { body = await c.req.json(); } catch { return c.json(err("expected JSON"), 400); }
  if (typeof body.path !== "string" || !CONSOLE_HOST_OPEN_PATHS.includes(body.path as ConsoleHostOpenPath)) {
    return c.json(err("unknown path"), 400);
  }
  const reason = typeof body.reason === "string" ? body.reason : undefined;
  return c.json(ok(recordPathUsed(body.path as ConsoleHostOpenPath, reason, body.fallback === true)));
});
