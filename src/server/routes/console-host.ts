/**
 * `/api/console-host`: what PPM knows about the Console Host service, behind PPM's login.
 *
 * - `GET /status`: the service's `hello` + `status` and how recent openings went;
 * - `POST /off`: the emergency off any user may ask for (turning it back on needs an admin);
 * - `POST /path-used`: the Remote Desktop container reports which path an opening took;
 * - `PUT /files?name=`: a file sent from a viewer, streamed into the user's Downloads;
 * - `GET /copied-files`: the files the user copied on this machine, to download one by one;
 * - `POST /restart-machine`: restart this machine, as the signed-in user could.
 *
 * None of these go through the service: files and the restart use the signed-in user's own
 * rights, and control of the screen only ever goes through a session the service authenticated
 * with a passkey. Writes refuse a foreign `Origin`, so another page cannot use the browser's
 * stored login for them.
 */
import { Hono, type Context } from "hono";
import { ok, err } from "../../types/api.ts";
import { getConsoleHostStatus, turnConsoleHostOff } from "../../services/console-host/console-host-status.ts";
import { readPathStats, recordPathUsed } from "../../services/console-host/console-host-path-stats.ts";
import { readCopiedFiles, restartMachine, saveToDownloads } from "../../services/console-host/console-host-files.ts";
import { fsErrorBody } from "../../services/fs-ops/fs-error-response.ts";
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

consoleHostRoutes.put("/files", async (c) => {
  const refused = crossOrigin(c);
  if (refused) return refused;
  try {
    const saved = await saveToDownloads(c.req.query("name") ?? "", c.req.raw.body);
    return c.json(ok(saved), 201);
  } catch (e) {
    const { body, status } = fsErrorBody(e);
    return c.json(body, status);
  }
});

consoleHostRoutes.get("/copied-files", async (c) => c.json(ok(await readCopiedFiles())));

/**
 * Restarting is for a person pressing the button in PPM. A command an AI chat runs marks its
 * calls `X-PPM-AI-Chat: 1` and is refused, and a call with no page `Origin` (a script, curl) is
 * refused too. Both are advisory — anything holding the token can forge either — exactly like
 * the AI-chat refusals of `config-write-guard.ts`; they stop the ordinary way an AI would reach it.
 */
export function restartRefusal(headers: { origin?: string; aiChat?: string }, body: unknown): { status: 400 | 403; error: string } | null {
  if (headers.aiChat === "1") return { status: 403, error: "Restarting the machine is not available from an AI chat; ask the user to press Restart in PPM" };
  if (!headers.origin) return { status: 403, error: "Restarting the machine is only offered from PPM's own page" };
  if (!body || typeof body !== "object" || (body as { confirm?: unknown }).confirm !== true) return { status: 400, error: "Expected { confirm: true }" };
  return null;
}

consoleHostRoutes.post("/restart-machine", async (c) => {
  const refused = crossOrigin(c);
  if (refused) return refused;
  const body = await c.req.json().catch(() => null);
  const why = restartRefusal({ origin: c.req.header("origin"), aiChat: c.req.header("X-PPM-AI-Chat") }, body);
  if (why) return c.json(err(why.error), why.status);
  const r = await restartMachine();
  return r.ok ? c.json(ok({ restarting: true, inSeconds: 5 })) : c.json(err(r.error ?? "could not restart"), 502);
});
