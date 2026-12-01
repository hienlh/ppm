import type { Context, Next } from "hono";
import { configService } from "../../services/config.service.ts";
import { consumeDownloadToken } from "../../services/download-token.service.ts";
import { isExportTicket } from "../../services/database/grid-export-tickets.ts";
import { GRID_EXPORT_DOWNLOAD_PREFIX } from "../../shared/db-grid-export.ts";
import { DOWNLOAD_TICKET_PREFIX, isDownloadTicket } from "../../services/web-browser/download-manager.ts";
import { err } from "../../types/api.ts";
import { tokensEqual } from "../../services/token-equal.ts";

/** Auth middleware — checks Bearer token against config */
export async function authMiddleware(c: Context, next: Next) {
  const authConfig = configService.get("auth");

  // Skip auth if disabled
  if (!authConfig.enabled) {
    return next();
  }

  // Allow health check without auth
  if (c.req.path === "/api/health") {
    return next();
  }

  const header = c.req.header("Authorization");
  if (header?.startsWith("Bearer ")) {
    // Constant time, and an empty token never matches (`tokensEqual`).
    if (tokensEqual(header.slice(7), authConfig.token)) {
      return next();
    }
  }

  // Fallback: ?token= query param for SSE/EventSource & iframe embeds (can't set custom headers)
  // Scoped to /stream, /files/raw, /files/transcode (<video src> cannot set headers) to avoid leaking token on all GET routes
  if (c.req.method === "GET") {
    const p = c.req.path;
    const isMediaPath = p.endsWith("/files/raw") || p.endsWith("/files/transcode") || p === "/api/fs/raw" || p === "/api/fs/transcode";
    // An <img> cannot send an Authorization header either. This one route is safe
    // to widen to: it takes an APP ID, not a path, and answers only with the icon
    // that app's own desktop entry already points at.
    const isAppIcon = p.startsWith("/api/system/app-icon/");
    // A report card's file played by `<video src>`: it takes an id PPM made, never a path, and
    // only the bytes route (not `/info`) is widened.
    const isCardFile = /^\/api\/card-files\/[0-9a-f]{32}$/.test(p);
    if (p.endsWith("/stream") || isMediaPath || isAppIcon || isCardFile || p.endsWith("/image")) {
      const queryToken = c.req.query("token");
      if (tokensEqual(queryToken, authConfig.token)) {
        return next();
      }
    }
  }

  // Fallback: short-lived download token for browser-initiated downloads only
  if (c.req.method === "GET") {
    const path = c.req.path;
    const isDownloadPath = path.endsWith("/files/raw") || path.endsWith("/files/download/zip") || path.endsWith("/fs/raw");
    if (isDownloadPath) {
      const dlToken = c.req.query("dl_token");
      if (dlToken && consumeDownloadToken(dlToken)) {
        return next();
      }
    }
  }

  // A download from PPM's web browser: same shape, a one-use ticket in the path.
  if (c.req.method === "GET" && c.req.path.startsWith(DOWNLOAD_TICKET_PREFIX)) {
    if (isDownloadTicket(c.req.path.slice(DOWNLOAD_TICKET_PREFIX.length))) return next();
  }

  // A database export's download: the ticket in its path was issued, once, to an authenticated
  // request, and the handler spends it.
  if (c.req.method === "GET" && c.req.path.startsWith(GRID_EXPORT_DOWNLOAD_PREFIX)) {
    if (isExportTicket(c.req.path.slice(GRID_EXPORT_DOWNLOAD_PREFIX.length))) return next();
  }

  return c.json(err("Unauthorized"), 401);
}
