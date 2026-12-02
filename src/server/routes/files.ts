import { Hono, type Context } from "hono";
import type { ContentfulStatusCode } from "hono/utils/http-status";
import {
  getSearchHost, replacePayload, REPLACE_DEADLINE_MS, SearchHostError, type SearchHost, type SearchHostReply,
} from "../../services/content-search/search-host-client.ts";
import { MAX_REPLACE_BODY_BYTES, type SearchRequest } from "../../services/content-search/search-options.ts";
import { readCappedBytes } from "../../services/read-capped-body.ts";
import { resolve, isAbsolute, sep } from "node:path";
import { existsSync, mkdirSync } from "node:fs";
import { fileService, SecurityError, NotFoundError, ValidationError } from "../../services/file.service.ts";
import { readSystemFileSync } from "../../services/fs-browse.service.ts";
import { ok, err } from "../../types/api.ts";
import type { FileIndexTooLarge } from "../../types/project.ts";
import { REMOTE_FILE_SEARCH_LIMIT } from "../../shared/file-index-limits.ts";
import { errorStatus } from "../helpers/error-status.ts";
import { isInsideProject } from "../helpers/project-path.ts";
import { rangeFileResponse } from "../helpers/range-file-response.ts";
import { handleMediaProbe, handleMediaTranscode, handleMediaTranscodeStop } from "../helpers/media-route-handlers.ts";
import mammoth from "mammoth";
import { XlsxReadError } from "../../services/xlsx/xlsx-reader.ts";
import { readXlsxPreview } from "../helpers/xlsx-preview.ts";

type Env = { Variables: { projectPath: string; projectName: string } };

const MAX_UPLOAD_SIZE = 50 * 1024 * 1024; // 50MB per file
const MAX_UPLOAD_FILES = 20;

export const fileRoutes = new Hono<Env>();


/**
 * GET /files/list?path=<relPath>
 * Returns one directory level of entries with type and gitignore flag.
 * Applies filesExclude patterns. path defaults to "" (project root).
 */
fileRoutes.get("/list", (c) => {
  try {
    const projectPath = c.get("projectPath");
    const relPath = (c.req.query("path") ?? "").trim();
    // Reject path traversal attempts early
    if (relPath.includes("..")) return c.json(err("Invalid path: traversal not allowed"), 400);
    const entries = fileService.listDir(projectPath, relPath);
    return c.json(ok(entries));
  } catch (e) {
    if (e instanceof SecurityError) return c.json(err((e as Error).message), 403);
    if (e instanceof NotFoundError) return c.json(err((e as Error).message), 404);
    return c.json(err((e as Error).message), errorStatus(e));
  }
});

/**
 * POST /files/list-batch  body: { paths: string[] }  (max 50)
 * Lists multiple directory levels in one round-trip (expanded-state restore,
 * deep expand). Per-path errors are returned inline, not as request failures.
 */
fileRoutes.post("/list-batch", async (c) => {
  try {
    const projectPath = c.get("projectPath");
    const body = await c.req.json().catch(() => null) as { paths?: unknown } | null;
    const paths = body?.paths;
    if (!Array.isArray(paths) || paths.length === 0) {
      return c.json(err("paths must be a non-empty array"), 400);
    }
    if (paths.length > 50) return c.json(err("paths: max 50 per request"), 400);
    if (paths.some((p) => typeof p !== "string" || p.includes(".."))) {
      return c.json(err("Invalid path in batch"), 400);
    }
    const results = fileService.listDirBatch(projectPath, (paths as string[]).map((p) => p.trim()));
    return c.json(ok(results));
  } catch (e) {
    return c.json(err((e as Error).message), errorStatus(e));
  }
});

/**
 * A project's first walk can outlast Bun's 10 s idle timeout — nxsys-workspace took 7.6 s on an
 * idle server and more on a busy one — and Bun then cuts the request off with the walk nearly
 * done. The walk no longer stops the server, so waiting is safe; 30 s is as long as the browser
 * waits for headers. `c.env` is the Bun server that `app.fetch(req, server)` passed.
 */
function outlastFirstWalk(c: { env: unknown; req: { raw: Request } }): void {
  (c.env as { timeout?: (request: Request, seconds: number) => void } | undefined)?.timeout?.(c.req.raw, 30);
}

/** Most entries a `/files/index/search` answers with. */
const MAX_INDEX_SEARCH_LIMIT = 500;

/**
 * GET /files/index?max=<n>
 * Returns flat array of all project files {path, name} for palette/search.
 * Result is cached; a file change marks it stale, and the stale list is served while it rebuilds.
 * With `max`, a project holding more entries than that answers `FileIndexTooLarge` instead of the
 * list, to be searched with `/files/index/search`; a list of `REMOTE_FILE_SEARCH_FROM_ENTRIES` or
 * more always does, since only a sample of it is kept as JSON.
 */
fileRoutes.get("/index", async (c) => {
  try {
    const projectPath = c.get("projectPath");
    outlastFirstWalk(c);
    // The body is serialised and gzipped once per walk, in the walk process: nxsys-workspace's
    // is 22 MB, which cost ~120 ms of the event loop to serialise and compress per download.
    const build = await fileService.buildIndex(projectPath);
    const max = Number(c.req.query("max"));
    // A large build holds only a sample of its list as JSON (see `IndexBuild`), so it is never sent.
    if (build.large || (max > 0 && build.count > max)) {
      return c.json(ok<FileIndexTooLarge>({ tooLarge: true, count: build.count, ...(build.truncated && { truncated: true }) }));
    }
    const gzip = (c.req.header("Accept-Encoding") ?? "").includes("gzip");
    return new Response(gzip ? build.gzip : build.json, {
      headers: {
        "Content-Type": "application/json",
        ...(gzip && { "Content-Encoding": "gzip", Vary: "Accept-Encoding" }),
      },
    });
  } catch (e) {
    return c.json(err((e as Error).message), errorStatus(e));
  }
});

/**
 * GET /files/index/search?q=<query>&kind=file|all&limit=<n>
 * The best entries of the file index for `q`, best first — ranked as the palette ranks a list it
 * holds — searched on the server, for a project whose list is too long to send. `kind=all`
 * includes directories. A blank `q` answers the first entries in list order.
 */
fileRoutes.get("/index/search", async (c) => {
  try {
    const projectPath = c.get("projectPath");
    outlastFirstWalk(c);
    const query = c.req.query("q") ?? "";
    const kind = c.req.query("kind") === "all" ? "all" : "file";
    const limit = Math.min(Math.max(Math.trunc(Number(c.req.query("limit"))) || REMOTE_FILE_SEARCH_LIMIT, 1), MAX_INDEX_SEARCH_LIMIT);
    return c.json(ok(await fileService.searchIndex(projectPath, query, kind, limit)));
  } catch (e) {
    return c.json(err((e as Error).message), errorStatus(e));
  }
});

/**
 * @deprecated Use /files/list for lazy-load tree instead.
 * GET /files/tree?depth=3
 */
fileRoutes.get("/tree", (c) => {
  try {
    const projectPath = c.get("projectPath");
    const depth = parseInt(c.req.query("depth") ?? "3", 10);
    const tree = fileService.getTree(projectPath, depth);
    return c.json(ok(tree));
  } catch (e) {
    return c.json(err((e as Error).message), errorStatus(e));
  }
});

/** GET /files/raw?path=...&download=true — serve file directly as binary (for PDF viewer, images, downloads) */
fileRoutes.get("/raw", (c) => {
  try {
    const projectPath = c.get("projectPath");
    const filePath = c.req.query("path");
    if (!filePath) return c.json(err("Missing query parameter: path"), 400);

    // Resolve safely (reuse service's security check)
    const absPath = resolve(projectPath, filePath);
    if (!isInsideProject(projectPath, absPath)) {
      return c.json(err("Access denied"), 403);
    }
    if (!existsSync(absPath)) return c.json(err("File not found"), 404);

    const download = c.req.query("download") === "true";
    const filename = filePath.split("/").pop() ?? "download";

    // Range-aware so <video>/<audio>/pdf.js can seek instead of buffering the whole file.
    return rangeFileResponse(
      absPath,
      c.req.raw,
      { "Content-Disposition": download ? `attachment; filename="${filename}"` : "inline" },
      download ? "application/octet-stream" : undefined,
    );
  } catch (e) {
    return c.json(err((e as Error).message), errorStatus(e));
  }
});

/** Resolve `?path=` inside the project or return the error response to send. */
function resolveProjectFile(c: { get(k: "projectPath"): string; req: { query(k: string): string | undefined } }): string | Response {
  const projectPath = c.get("projectPath");
  const filePath = c.req.query("path");
  if (!filePath) return Response.json(err("Missing query parameter: path"), { status: 400 });
  const absPath = resolve(projectPath, filePath);
  if (!isInsideProject(projectPath, absPath)) return Response.json(err("Access denied"), { status: 403 });
  if (!existsSync(absPath)) return Response.json(err("File not found"), { status: 404 });
  return absPath;
}

/** GET /files/probe?path=... — codec/duration facts + whether ffmpeg transcoding is available */
fileRoutes.get("/probe", async (c) => {
  try {
    const abs = resolveProjectFile(c);
    return abs instanceof Response ? abs : await handleMediaProbe(abs);
  } catch (e) {
    return c.json(err((e as Error).message), errorStatus(e));
  }
});

/** GET /files/transcode?path=...&start=<sec> — ffmpeg → fragmented MP4 for videos the browser cannot decode */
fileRoutes.get("/transcode", async (c) => {
  try {
    const abs = resolveProjectFile(c);
    return abs instanceof Response ? abs : await handleMediaTranscode(abs, c.req.raw, c.req.query("start"), c.req.query("sid"), c.req.query("quality"));
  } catch (e) {
    return c.json(err((e as Error).message), errorStatus(e));
  }
});

/** DELETE /files/transcode?sid=... — stop the player's ffmpeg job (unmount, tab close) */
fileRoutes.delete("/transcode", (c) => handleMediaTranscodeStop(c.req.query("sid")));

/** GET /files/docx-html?path=... — convert project .docx to HTML via mammoth */
fileRoutes.get("/docx-html", async (c) => {
  try {
    const projectPath = c.get("projectPath");
    const filePath = c.req.query("path");
    if (!filePath) return c.json(err("Missing query parameter: path"), 400);

    const absPath = resolve(projectPath, filePath);
    if (!isInsideProject(projectPath, absPath)) return c.json(err("Access denied"), 403);
    if (!existsSync(absPath)) return c.json(err("File not found"), 404);

    const arrayBuf = await Bun.file(absPath).arrayBuffer();
    const result = await mammoth.convertToHtml({ buffer: Buffer.from(arrayBuf) });
    return c.json(ok({ html: result.value, warnings: result.messages }));
  } catch (e) {
    return c.json(err((e as Error).message), errorStatus(e));
  }
});

/**
 * GET /files/xlsx-sheet?path=...&sheet=N — one sheet of a project workbook, for the read-only
 * preview. The path is held to the project with a separator, as `assertWithinProject` does:
 * a bare prefix check lets `../<project>-x/` through.
 */
fileRoutes.get("/xlsx-sheet", async (c) => {
  try {
    const projectPath = resolve(c.get("projectPath"));
    const filePath = c.req.query("path");
    if (!filePath) return c.json(err("Missing query parameter: path"), 400);
    const absPath = resolve(projectPath, filePath);
    if (!absPath.startsWith(projectPath + sep)) return c.json(err("Access denied"), 403);
    if (!existsSync(absPath)) return c.json(err("File not found"), 404);
    return c.json(ok(await readXlsxPreview(absPath, c.req.query("sheet"))));
  } catch (e) {
    if (e instanceof XlsxReadError) return c.json(err(e.message), e.status);
    return c.json(err((e as Error).message), errorStatus(e));
  }
});

/** GET /files/read?path=... */
fileRoutes.get("/read", (c) => {
  try {
    const projectPath = c.get("projectPath");
    const filePath = c.req.query("path");
    if (!filePath) {
      return c.json(err("Missing query parameter: path"), 400);
    }
    const result = fileService.readFile(projectPath, filePath);
    return c.json(ok(result));
  } catch (e) {
    return c.json(err((e as Error).message), errorStatus(e));
  }
});

/** PUT /files/write — body: { path, content } */
fileRoutes.put("/write", async (c) => {
  try {
    const projectPath = c.get("projectPath");
    const body = await c.req.json<{ path: string; content: string }>();
    if (!body.path || body.content === undefined) {
      return c.json(err("Missing required fields: path, content"), 400);
    }
    fileService.writeFile(projectPath, body.path, body.content);
    return c.json(ok({ written: body.path }));
  } catch (e) {
    return c.json(err((e as Error).message), errorStatus(e));
  }
});

/** POST /files/create — body: { path, type } */
fileRoutes.post("/create", async (c) => {
  try {
    const projectPath = c.get("projectPath");
    const body = await c.req.json<{ path: string; type: "file" | "directory" }>();
    if (!body.path || !body.type) {
      return c.json(err("Missing required fields: path, type"), 400);
    }
    fileService.createFile(projectPath, body.path, body.type);
    return c.json(ok({ created: body.path, type: body.type }), 201);
  } catch (e) {
    return c.json(err((e as Error).message), errorStatus(e));
  }
});

/** POST /files/upload — upload files from OS drag-drop into project directory */
fileRoutes.post("/upload", async (c) => {
  try {
    const projectPath = c.get("projectPath");
    const body = await c.req.parseBody({ all: true });
    const targetDir = String(body["targetDir"] ?? "");
    const rawFiles = body["files"];
    const files = Array.isArray(rawFiles) ? rawFiles : rawFiles ? [rawFiles] : [];

    if (files.length === 0) return c.json(err("No files provided"), 400);
    if (files.length > MAX_UPLOAD_FILES) return c.json(err(`Max ${MAX_UPLOAD_FILES} files per upload`), 400);

    const absTargetDir = resolve(projectPath, targetDir);
    if (!isInsideProject(projectPath, absTargetDir)) return c.json(err("Access denied"), 403);
    if (!existsSync(absTargetDir)) mkdirSync(absTargetDir, { recursive: true });

    const uploaded: { name: string; path: string; size: number }[] = [];
    for (const file of files) {
      if (!(file instanceof File)) continue;
      if (file.size > MAX_UPLOAD_SIZE) {
        return c.json(err(`File "${file.name}" exceeds 50MB limit`), 400);
      }
      const safeName = file.name.replace(/[/\\]/g, "_");
      const absPath = resolve(absTargetDir, safeName);
      if (!isInsideProject(projectPath, absPath)) return c.json(err("Access denied"), 403);
      await Bun.write(absPath, file);
      uploaded.push({ name: safeName, path: absPath.slice(projectPath.length + 1).split("\\").join("/"), size: file.size });
    }

    return c.json(ok({ uploaded }), 201);
  } catch (e) {
    return c.json(err((e as Error).message), errorStatus(e));
  }
});

/** DELETE /files/delete — body: { path } */
fileRoutes.delete("/delete", async (c) => {
  try {
    const projectPath = c.get("projectPath");
    const body = await c.req.json<{ path: string }>();
    if (!body.path) {
      return c.json(err("Missing required field: path"), 400);
    }
    fileService.deleteFile(projectPath, body.path);
    return c.json(ok({ deleted: body.path }));
  } catch (e) {
    return c.json(err((e as Error).message), errorStatus(e));
  }
});

/** GET /files/compare?file1=path1&file2=path2 */
fileRoutes.get("/compare", (c) => {
  try {
    const projectPath = c.get("projectPath");
    const file1 = c.req.query("file1");
    const file2 = c.req.query("file2");
    if (!file1 || !file2) {
      return c.json(err("Missing query parameters: file1, file2"), 400);
    }
    // Support absolute paths (files outside project, e.g. /tmp/)
    const readSide = (p: string) =>
      isAbsolute(p) ? readSystemFileSync(p).content : fileService.readFile(projectPath, p).content;
    const original = readSide(file1);
    const modified = readSide(file2);
    return c.json(ok({ original, modified }));
  } catch (e) {
    return c.json(err((e as Error).message), errorStatus(e));
  }
});

/** POST /files/rename — body: { oldPath, newPath } */
fileRoutes.post("/rename", async (c) => {
  try {
    const projectPath = c.get("projectPath");
    const body = await c.req.json<{ oldPath: string; newPath: string }>();
    if (!body.oldPath || !body.newPath) {
      return c.json(err("Missing required fields: oldPath, newPath"), 400);
    }
    fileService.renameFile(projectPath, body.oldPath, body.newPath);
    return c.json(ok({ renamed: { from: body.oldPath, to: body.newPath } }));
  } catch (e) {
    return c.json(err((e as Error).message), errorStatus(e));
  }
});

/** GET /files/resolve?name=filename — resolve filename to project path(s) */
fileRoutes.get("/resolve", (c) => {
  try {
    const projectPath = c.get("projectPath");
    const name = c.req.query("name");
    if (!name || name.includes("/") || name.includes("\\")) {
      return c.json(err("Invalid filename"), 400);
    }
    const matches = fileService.resolveFilename(projectPath, name);
    return c.json(ok({ matches }));
  } catch (e) {
    return c.json(err((e as Error).message), errorStatus(e));
  }
});

let searchHostOverride: SearchHost | null = null;

/** Routes search and replace to `host` instead of the server's own search host; null restores it. */
export function setSearchHostForTests(host: SearchHost | null): void {
  searchHostOverride = host;
}

const searchHost = (): SearchHost => searchHostOverride ?? getSearchHost();

/** "Files to include/exclude": comma-separated globs, where a comma inside `{…}` belongs to the glob. */
function splitGlobs(value: string | undefined): string[] {
  const globs: string[] = [];
  let depth = 0;
  let start = 0;
  const text = value ?? "";
  for (let i = 0; i <= text.length; i++) {
    const ch = text[i];
    if (ch === "{") depth++;
    else if (ch === "}") depth = Math.max(0, depth - 1);
    else if (i === text.length || (ch === "," && depth === 0)) {
      const glob = text.slice(start, i).trim();
      if (glob) globs.push(glob);
      start = i + 1;
    }
  }
  return globs;
}

/** The host's reply bytes as they are: never parsed, decoded or re-compressed on the main thread. */
function hostReply(reply: SearchHostReply): Response {
  const headers: Record<string, string> = { "Content-Type": "application/json" };
  if (reply.gzip) {
    headers["Content-Encoding"] = "gzip";
    headers["Vary"] = "Accept-Encoding";
  }
  return new Response(reply.body, { headers });
}

function hostError(c: Context, error: unknown): Response {
  const status = error instanceof SearchHostError ? error.status : 500;
  return c.json(err(error instanceof Error ? error.message : String(error)), status as ContentfulStatusCode);
}

/** Bun cuts a request that sends nothing for 10 s; `c.env` is the server `app.fetch(req, server)` passed. */
function allowSeconds(c: { env: unknown; req: { raw: Request } }, seconds: number): void {
  (c.env as { timeout?: (request: Request, seconds: number) => void } | undefined)?.timeout?.(c.req.raw, seconds);
}

/**
 * GET /files/search?q&caseSensitive&wholeWord&regex&include&exclude&useIgnore&replace&preserveCase
 * — run in the search host (`ppm __search__`). An empty `q` only starts the host, so the panel's
 * first real query does not wait for it. Aborting the request cancels the host's search.
 */
fileRoutes.get("/search", async (c) => {
  const query = c.req.query("q") ?? "";
  if (query === "") {
    searchHost().ensureStarted().catch(() => {}); // a host that cannot start is reported by the next search
    return c.json(ok({ results: [], total: 0, files: 0, limitHit: false, engine: "rg" }));
  }
  // The host answers within TIME_LIMIT_MS (30 s) and is killed at 35 s; Bun must not cut it first.
  allowSeconds(c, 40);
  const replace = c.req.query("replace");
  const request: SearchRequest = {
    projectPath: c.get("projectPath"),
    query,
    caseSensitive: c.req.query("caseSensitive") === "true",
    wholeWord: c.req.query("wholeWord") === "true",
    regex: c.req.query("regex") === "true",
    include: splitGlobs(c.req.query("include")),
    exclude: splitGlobs(c.req.query("exclude")),
    useIgnore: c.req.query("useIgnore") !== "false",
    ...(replace !== undefined ? { replace, preserveCase: c.req.query("preserveCase") === "true" } : {}),
    gzip: (c.req.header("Accept-Encoding") ?? "").includes("gzip"),
  };
  try {
    const reply = await searchHost().request("search", new TextEncoder().encode(JSON.stringify(request)),
      { signal: c.req.raw.signal });
    return hostReply(reply);
  } catch (error) {
    return hostError(c, error);
  }
});

/**
 * POST /files/replace — body `{ files: ReplaceRequest["files"] }`, handed to the search host as raw
 * bytes behind the project path (`replacePayload`); the host checks, rewrites and writes each file.
 * A body over `MAX_REPLACE_BODY_BYTES` is a 413 here; too many files or matches, a 413 from the host.
 */
fileRoutes.post("/replace", async (c) => {
  allowSeconds(c, REPLACE_DEADLINE_MS / 1000 + 10);
  const tooLarge = () => c.json(err(`Replace request is larger than ${MAX_REPLACE_BODY_BYTES / (1024 * 1024)} MB`), 413);
  if (Number(c.req.header("content-length") ?? "0") > MAX_REPLACE_BODY_BYTES) return tooLarge();
  try {
    const body = await readCappedBytes(c.req.raw, MAX_REPLACE_BODY_BYTES);
    if (body === null) return tooLarge();
    return hostReply(await searchHost().request("replace", replacePayload(c.get("projectPath"), body)));
  } catch (error) {
    return hostError(c, error);
  }
});

/** POST /files/move — body: { source, destination } */
fileRoutes.post("/move", async (c) => {
  try {
    const projectPath = c.get("projectPath");
    const body = await c.req.json<{ source: string; destination: string }>();
    if (!body.source || !body.destination) {
      return c.json(err("Missing required fields: source, destination"), 400);
    }
    fileService.moveFile(projectPath, body.source, body.destination);
    return c.json(ok({ moved: { from: body.source, to: body.destination } }));
  } catch (e) {
    return c.json(err((e as Error).message), errorStatus(e));
  }
});

/** POST /files/copy — body: { source, destination } */
fileRoutes.post("/copy", async (c) => {
  try {
    const projectPath = c.get("projectPath");
    const body = await c.req.json<{ source: string; destination: string }>();
    if (!body.source || !body.destination) {
      return c.json(err("Missing required fields: source, destination"), 400);
    }
    fileService.copyFile(projectPath, body.source, body.destination);
    return c.json(ok({ copied: { from: body.source, to: body.destination } }));
  } catch (e) {
    return c.json(err((e as Error).message), errorStatus(e));
  }
});
