import { Hono } from "hono";
import { homedir } from "node:os";
import { resolve } from "node:path";
import { projectService } from "../../services/project.service.ts";
import { configService } from "../../services/config.service.ts";
import { gitService } from "../../services/git.service.ts";
import { getConfigValue, setConfigValue } from "../../services/db.service.ts";
import { searchGitDirs } from "../../services/git-dirs.service.ts";
import { invalidateIndexCache } from "../../services/file-list-index.service.ts";
import { writeAvatar, deleteAvatar, avatarReadPath, isAvatarFilename } from "../../services/avatar-storage.service.ts";
import { ok, err } from "../../types/api.ts";
import type { ProjectConfig } from "../../types/config.ts";
import type { ProjectSettings } from "../../types/project.ts";
import { announceProjectChanges } from "./projects-broadcast.ts";
import { approvalSettingsPatchError, cleanMarkers, PROJECT_PROD_HOSTS_KEY, PROJECT_PROD_KEYWORDS_KEY } from "../../shared/project-approval-settings.ts";
import { CHAT_PERMISSION_MODES, isChatPermissionMode, PROJECT_BYPASS_APPROVAL_KEY, PROJECT_DEFAULT_MODE_KEY } from "../../shared/chat-permission-mode.ts";

export const projectRoutes = new Hono();

// Before every route: a handler that answers does not hand on to middleware registered after it.
projectRoutes.use("*", announceProjectChanges);

/** GET /api/projects — list all registered projects */
projectRoutes.get("/", (c) => {
  try {
    const projects = projectService.list();
    return c.json(ok(projects));
  } catch (e) {
    return c.json(err((e as Error).message), 500);
  }
});

/** POST /api/projects — add a project { path, name? } */
projectRoutes.post("/", async (c) => {
  try {
    const body = await c.req.json<{ path: string; name?: string }>();
    if (!body.path) {
      return c.json(err("Missing required field: path"), 400);
    }
    const project = projectService.add(body.path, body.name);
    return c.json(ok(project), 201);
  } catch (e) {
    return c.json(err((e as Error).message), 400);
  }
});

/**
 * GET /api/projects/suggest-dirs?path=/some/dir&q=search
 * Deep-scan `path` (default: home dir) for directories containing .git.
 * Results are cached for 5 minutes. Use `q` to filter by name/path.
 */
projectRoutes.get("/suggest-dirs", (c) => {
  try {
    const root = c.req.query("path") || undefined;
    const query = c.req.query("q") ?? "";
    const results = searchGitDirs(query, root);
    return c.json(ok(results));
  } catch (e) {
    return c.json(err((e as Error).message), 500);
  }
});

/** GET /api/projects/last-clone-dir — return last used clone directory */
projectRoutes.get("/last-clone-dir", (c) => {
  const dir = getConfigValue("lastCloneDir") as string | null;
  return c.json(ok({ dir: dir ?? null }));
});

/** POST /api/projects/git/clone — clone a git repo and register as project */
projectRoutes.post("/git/clone", async (c) => {
  try {
    const { url, targetDir, name } = await c.req.json<{
      url: string;
      targetDir: string;
      name?: string;
    }>();
    if (!url) return c.json(err("Missing: url"), 400);
    if (!targetDir) return c.json(err("Missing: targetDir"), 400);

    // A clone over the network can outlast Bun's 10 s idle timeout; 0 turns the idle timer off
    // for this request so Bun does not cut the connection while git is still cloning.
    (c.env as { timeout?: (request: Request, seconds: number) => void } | undefined)?.timeout?.(c.req.raw, 0);

    // Expand ~ to home directory (path.resolve does not do this)
    const resolvedDir = targetDir.startsWith("~")
      ? targetDir.replace(/^~/, homedir())
      : targetDir;

    const clonedPath = await gitService.cloneRepo(url, resolvedDir, name);
    const project = projectService.add(clonedPath);

    // Persist last clone dir (store raw value with ~ if user typed it)
    setConfigValue("lastCloneDir", targetDir);

    return c.json(ok({ path: clonedPath, project }), 201);
  } catch (e) {
    return c.json(err((e as Error).message), 500);
  }
});

/** PATCH /api/projects/reorder — reorder projects array */
projectRoutes.patch("/reorder", async (c) => {
  try {
    const body = await c.req.json<{ order: string[] }>();
    if (!Array.isArray(body.order)) {
      return c.json(err("Missing required field: order (string[])"), 400);
    }
    const projects = configService.get("projects");
    const orderMap = new Map(body.order.map((name, i) => [name, i]));
    const reordered = [...projects].sort((a, b) => {
      const ai = orderMap.get(a.name) ?? Infinity;
      const bi = orderMap.get(b.name) ?? Infinity;
      return ai - bi;
    });
    configService.set("projects", reordered);
    configService.save();
    return c.json(ok({ reordered: reordered.length }));
  } catch (e) {
    return c.json(err((e as Error).message), 400);
  }
});

/** PATCH /api/projects/:name/color — set project color */
projectRoutes.patch("/:name/color", async (c) => {
  try {
    const name = c.req.param("name");
    const body = await c.req.json<{ color: string | null }>();
    const projects = configService.get("projects");
    const idx = projects.findIndex((p) => p.name === name);
    if (idx === -1) return c.json(err(`Project not found: ${name}`), 404);
    const updated = { ...projects[idx]! };
    if (body.color) updated.color = body.color;
    else delete updated.color;
    projects[idx] = updated;
    configService.set("projects", projects);
    configService.save();
    return c.json(ok(updated));
  } catch (e) {
    return c.json(err((e as Error).message), 400);
  }
});

/** POST /api/projects/:name/image — upload a custom avatar (multipart, field `file`) */
projectRoutes.post("/:name/image", async (c) => {
  try {
    const name = c.req.param("name");
    const exists = (list: ProjectConfig[]) => list.findIndex((p) => p.name === name);
    if (exists(configService.get("projects")) === -1) return c.json(err(`Project not found: ${name}`), 404);

    const form = await c.req.formData();
    const file = form.get("file");
    if (!(file instanceof File)) return c.json(err("Missing file"), 400);
    if (file.size > 2_000_000) return c.json(err("Image too large (max 2MB)"), 400);

    const bytes = new Uint8Array(await file.arrayBuffer());

    // Read the list again now that the body is in: while it uploaded, another process (the CLI,
    // another tab) may have added, removed or renamed projects, and a read here may have adopted
    // that. Writing back the list read before the awaits would apply it as a revert. Nothing is
    // awaited from here to the save.
    const projects = configService.get("projects");
    const idx = exists(projects);
    if (idx === -1) return c.json(err(`Project not found: ${name}`), 404);
    const filename = writeAvatar(bytes);

    const old = projects[idx]!.image;
    const updated = { ...projects[idx]!, image: filename };
    projects[idx] = updated;
    configService.set("projects", projects);
    configService.save();
    // Only if no other project shares the file (avatars are content-addressed).
    if (old && old !== filename) deleteAvatar(old);

    return c.json(ok(updated));
  } catch (e) {
    return c.json(err((e as Error).message), 400);
  }
});

/** DELETE /api/projects/:name/image — remove a project's custom avatar */
projectRoutes.delete("/:name/image", (c) => {
  try {
    const name = c.req.param("name");
    const projects = configService.get("projects");
    const idx = projects.findIndex((p) => p.name === name);
    if (idx === -1) return c.json(err(`Project not found: ${name}`), 404);

    const updated = { ...projects[idx]! };
    const old = updated.image;
    delete updated.image;
    projects[idx] = updated;
    configService.set("projects", projects);
    configService.save();
    // After the save: until then this project's own row still names the file.
    deleteAvatar(old);
    return c.json(ok(updated));
  } catch (e) {
    return c.json(err((e as Error).message), 400);
  }
});

/** GET /api/projects/:name/image — stream the project's avatar (immutable cache) */
projectRoutes.get("/:name/image", async (c) => {
  const name = c.req.param("name");
  const project = configService.get("projects").find((p) => p.name === name);
  if (!project?.image) return c.json(err("No image"), 404);
  // The column is also writable from the CLI; only a name `writeAvatar` could return is served.
  if (!isAvatarFilename(project.image)) return c.json(err("Invalid filename"), 400);

  const path = avatarReadPath(project.image);
  if (!path) return c.json(err("No image"), 404);
  const f = Bun.file(path);
  return new Response(f, {
    headers: {
      "Content-Type": "image/webp",
      "Cache-Control": "public, max-age=31536000, immutable",
    },
  });
});

/** GET /api/projects/:name/settings — return per-project settings JSON */
projectRoutes.get("/:name/settings", (c) => {
  try {
    const name = c.req.param("name");
    const projects = configService.get("projects");
    const project = projects.find((p) => p.name === name);
    if (!project) return c.json(err(`Project not found: ${name}`), 404);
    const settings = configService.getProjectSettings(project.path);
    return c.json(ok(settings));
  } catch (e) {
    return c.json(err((e as Error).message), 500);
  }
});

/** PATCH /api/projects/:name/settings — merge-patch per-project settings, invalidate index cache */
projectRoutes.patch("/:name/settings", async (c) => {
  try {
    const name = c.req.param("name");
    const projects = configService.get("projects");
    const project = projects.find((p) => p.name === name);
    if (!project) return c.json(err(`Project not found: ${name}`), 404);

    const body = await c.req.json<ProjectSettings>();

    // Validate files.filesExclude / searchExclude are bounded arrays of strings
    if (body.files) {
      const f = body.files;
      if (f.filesExclude !== undefined) {
        if (!Array.isArray(f.filesExclude)) return c.json(err("files.filesExclude must be an array"), 400);
        f.filesExclude = f.filesExclude.filter((p) => typeof p === "string").slice(0, 200);
      }
      if (f.searchExclude !== undefined) {
        if (!Array.isArray(f.searchExclude)) return c.json(err("files.searchExclude must be an array"), 400);
        f.searchExclude = f.searchExclude.filter((p) => typeof p === "string").slice(0, 200);
      }
      if (f.useIgnoreFiles !== undefined && typeof f.useIgnoreFiles !== "boolean") {
        return c.json(err("files.useIgnoreFiles must be a boolean"), 400);
      }
    }

    // The mode new chats of the project start in: one of the four modes, or null to go back to the
    // provider's default. Anything else would be read as "no default" and silently do nothing.
    if (PROJECT_DEFAULT_MODE_KEY in body) {
      const mode = body[PROJECT_DEFAULT_MODE_KEY];
      if (mode !== null && !isChatPermissionMode(mode)) {
        return c.json(err(`${PROJECT_DEFAULT_MODE_KEY} must be one of ${CHAT_PERMISSION_MODES.join(", ")}, or null`), 400);
      }
    }

    // Smart approvals: strictness and the project's production keywords and hosts.
    const approvalError = approvalSettingsPatchError(body as Record<string, unknown>);
    if (approvalError) return c.json(err(approvalError), 400);
    for (const key of [PROJECT_PROD_KEYWORDS_KEY, PROJECT_PROD_HOSTS_KEY]) {
      if (Array.isArray(body[key])) body[key] = cleanMarkers(body[key]);
    }

    // Bypass allowed for the project's chats is recorded by the server when the user allows a mode
    // card; through this route it can only be revoked.
    if (PROJECT_BYPASS_APPROVAL_KEY in body && body[PROJECT_BYPASS_APPROVAL_KEY] !== null) {
      return c.json(err(`${PROJECT_BYPASS_APPROVAL_KEY} can only be set to null (revoked); allowing Bypass happens on a mode card`), 400);
    }

    configService.setProjectSettings(project.path, body);
    // Bust server-side index cache so next /files/index re-builds with new filters
    invalidateIndexCache(project.path);

    const updated = configService.getProjectSettings(project.path);
    return c.json(ok(updated));
  } catch (e) {
    return c.json(err((e as Error).message), 400);
  }
});

/** PATCH /api/projects/:name — update a project's name/path */
projectRoutes.patch("/:name", async (c) => {
  try {
    const name = c.req.param("name");
    const body = await c.req.json<{ name?: string; path?: string }>();
    const current = configService.get("projects").find((p) => p.name === name);
    const newName = body.name?.trim();
    const renames = !!current && !!newName && newName !== name;
    const moves = !!current && !!body.path && resolve(body.path) !== current.path;
    if (!renames || !moves) return c.json(ok(projectService.update(name, body)));

    // The table recognises a moved project by its name and a renamed one by its path, so both at
    // once would match neither: the row would be replaced, its id would change and everything
    // keyed on it (`jira_config`) would cascade away. Move first — the step whose checks (the
    // folder exists, is not registered) are likeliest to refuse — then rename, and put the path
    // back if the rename is refused, so the request either does both or neither.
    projectService.update(name, { path: body.path });
    try {
      return c.json(ok(projectService.update(name, { name: newName })));
    } catch (e) {
      try { projectService.update(name, { path: current!.path }); } catch { /* the error below matters more */ }
      throw e;
    }
  } catch (e) {
    return c.json(err((e as Error).message), 400);
  }
});

/** DELETE /api/projects/:name — remove a project by name */
projectRoutes.delete("/:name", (c) => {
  try {
    const name = c.req.param("name");
    projectService.remove(name);
    return c.json(ok({ removed: name }));
  } catch (e) {
    return c.json(err((e as Error).message), 404);
  }
});
