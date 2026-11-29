import { Hono } from "hono";
import { ok, err } from "../../types/api.ts";
import { createLogger } from "../../services/logger.ts";
import { orgService, OrgError } from "../../services/org/org.service.ts";
import { buildOrgView, liveOrgViewEnv } from "../../services/org/org-view.ts";
import { setOrgEnabled } from "../../services/org/org-settings.ts";
import { announceOrgChanged } from "../../services/org/org-announce.ts";
import { readJsonObject as readBody } from "./assistant-manager-route-helpers.ts";
import { providerRegistry } from "../../providers/registry.ts";
import { createOrgAgent } from "../../services/org/org-create-agent.ts";

/**
 * The agent org chart (`/api/org…`), behind PPM's auth. `GET /` is the whole chart (or one
 * project's with `?project=`); members are addressed by their chat's session id and departments
 * by id. Every write answers with the stored row and is followed by `org:changed` on `/ws/global`.
 * Projects are named as PPM names them.
 */
export const orgRoutes = new Hono();

const log = createLogger("org");
const ID_RE = /^[\w.:-]{1,256}$/;

function failure(e: unknown): { message: string; status: 400 | 404 | 409 | 500 } {
  if (e instanceof OrgError) return { message: e.message, status: e.status };
  log.warn(`org request failed: ${(e as Error).message}`);
  return { message: (e as Error).message, status: 500 };
}

/** A session id field: absent stays absent, null or "" clears, anything else must look like an id. */
function optionalId(body: Record<string, unknown>, key: string): { ok: true; value: string | null | undefined } | { ok: false } {
  if (!(key in body)) return { ok: true, value: undefined };
  const v = body[key];
  if (v === null || v === "") return { ok: true, value: null };
  return typeof v === "string" && ID_RE.test(v) ? { ok: true, value: v } : { ok: false };
}

orgRoutes.get("/", async (c) => {
  try {
    const project = c.req.query("project") || undefined;
    return c.json(ok(buildOrgView(await liveOrgViewEnv(), { project })));
  } catch (e) {
    const f = failure(e);
    return c.json(err(f.message), f.status);
  }
});

/** The feature's switch, for PPM's own screens; the tour's answer writes the same setting. */
orgRoutes.put("/settings", async (c) => {
  const body = await readBody(c);
  if (typeof body?.enabled !== "boolean") return c.json(err("enabled must be true or false"), 400);
  setOrgEnabled(body.enabled);
  announceOrgChanged([]);
  return c.json(ok({ enabled: body.enabled }));
});

orgRoutes.post("/members", async (c) => {
  const body = await readBody(c);
  if (!body) return c.json(err("A JSON object is required"), 400);
  if (typeof body.project !== "string" || !body.project) return c.json(err("project is required"), 400);
  if (typeof body.sessionId !== "string" || !ID_RE.test(body.sessionId)) return c.json(err("sessionId is required"), 400);
  const superior = optionalId(body, "superiorSessionId");
  const department = optionalId(body, "departmentId");
  if (!superior.ok) return c.json(err("superiorSessionId is not a session id"), 400);
  if (!department.ok) return c.json(err("departmentId is not an id"), 400);
  // Only stored when PPM recorded no provider for the chat, so it must name one PPM has.
  if (body.providerId !== undefined && (typeof body.providerId !== "string" || !providerRegistry.get(body.providerId))) {
    return c.json(err("providerId is not a provider PPM knows"), 400);
  }
  try {
    const member = orgService.addMember({
      project: body.project,
      sessionId: body.sessionId,
      title: body.title,
      icon: body.icon,
      superiorSessionId: superior.value,
      departmentId: department.value,
      providerId: typeof body.providerId === "string" ? body.providerId : undefined,
      createdBy: { kind: "user" },
    });
    return c.json(ok({ member }), 201);
  } catch (e) {
    const f = failure(e);
    return c.json(err(f.message), f.status);
  }
});

/**
 * A new chat that is an agent from its first moment: `{ project, providerId, title, icon?,
 * superiorSessionId?, departmentId?, firstMessage? }`. The same checks as `POST /members` run
 * before any chat exists; the first message, when given, is sent as the user's own and its outcome
 * is reported without failing the request (the agent exists either way).
 */
orgRoutes.post("/agents", async (c) => {
  const body = await readBody(c);
  if (!body) return c.json(err("A JSON object is required"), 400);
  if (typeof body.project !== "string" || !body.project) return c.json(err("project is required"), 400);
  if (typeof body.providerId !== "string" || !body.providerId) return c.json(err("providerId is required"), 400);
  const superior = optionalId(body, "superiorSessionId");
  const department = optionalId(body, "departmentId");
  if (!superior.ok) return c.json(err("superiorSessionId is not a session id"), 400);
  if (!department.ok) return c.json(err("departmentId is not an id"), 400);
  if (body.firstMessage !== undefined && typeof body.firstMessage !== "string") return c.json(err("firstMessage must be text"), 400);
  try {
    const made = await createOrgAgent({
      project: body.project,
      providerId: body.providerId,
      title: body.title,
      icon: body.icon,
      superiorSessionId: superior.value,
      departmentId: department.value,
      firstMessage: body.firstMessage as string | undefined,
    });
    return c.json(ok(made), 201);
  } catch (e) {
    const f = failure(e);
    return c.json(err(f.message), f.status);
  }
});

orgRoutes.patch("/members/:sessionId", async (c) => {
  const sessionId = c.req.param("sessionId");
  if (!ID_RE.test(sessionId)) return c.json(err("Invalid session id"), 400);
  const body = await readBody(c);
  if (!body) return c.json(err("A JSON object is required"), 400);
  const superior = optionalId(body, "superiorSessionId");
  const department = optionalId(body, "departmentId");
  if (!superior.ok) return c.json(err("superiorSessionId is not a session id"), 400);
  if (!department.ok) return c.json(err("departmentId is not an id"), 400);
  try {
    const member = orgService.updateMember(sessionId, {
      ...("title" in body ? { title: body.title } : {}),
      ...("icon" in body ? { icon: body.icon } : {}),
      superiorSessionId: superior.value,
      departmentId: department.value,
    });
    return c.json(ok({ member }));
  } catch (e) {
    const f = failure(e);
    return c.json(err(f.message), f.status);
  }
});

orgRoutes.post("/members/:sessionId/archive", (c) => {
  const sessionId = c.req.param("sessionId");
  if (!ID_RE.test(sessionId)) return c.json(err("Invalid session id"), 400);
  try {
    return c.json(ok({ member: orgService.archiveMember(sessionId) }));
  } catch (e) {
    const f = failure(e);
    return c.json(err(f.message), f.status);
  }
});

orgRoutes.post("/members/:sessionId/restore", (c) => {
  const sessionId = c.req.param("sessionId");
  if (!ID_RE.test(sessionId)) return c.json(err("Invalid session id"), 400);
  try {
    return c.json(ok({ member: orgService.restoreMember(sessionId) }));
  } catch (e) {
    const f = failure(e);
    return c.json(err(f.message), f.status);
  }
});

/** Takes the agent role away; the chat itself stays. */
orgRoutes.delete("/members/:sessionId", (c) => {
  const sessionId = c.req.param("sessionId");
  if (!ID_RE.test(sessionId)) return c.json(err("Invalid session id"), 400);
  try {
    orgService.removeMember(sessionId);
    return c.json(ok({ removed: true }));
  } catch (e) {
    const f = failure(e);
    return c.json(err(f.message), f.status);
  }
});

orgRoutes.post("/departments", async (c) => {
  const body = await readBody(c);
  if (!body) return c.json(err("A JSON object is required"), 400);
  if (typeof body.project !== "string" || !body.project) return c.json(err("project is required"), 400);
  const head = optionalId(body, "headSessionId");
  if (!head.ok) return c.json(err("headSessionId is not a session id"), 400);
  try {
    const department = orgService.addDepartment({ project: body.project, name: body.name, headSessionId: head.value });
    return c.json(ok({ department }), 201);
  } catch (e) {
    const f = failure(e);
    return c.json(err(f.message), f.status);
  }
});

orgRoutes.patch("/departments/:id", async (c) => {
  const id = c.req.param("id");
  if (!ID_RE.test(id)) return c.json(err("Invalid department id"), 400);
  const body = await readBody(c);
  if (!body) return c.json(err("A JSON object is required"), 400);
  const head = optionalId(body, "headSessionId");
  if (!head.ok) return c.json(err("headSessionId is not a session id"), 400);
  try {
    const department = orgService.updateDepartment(id, { ...("name" in body ? { name: body.name } : {}), headSessionId: head.value });
    return c.json(ok({ department }));
  } catch (e) {
    const f = failure(e);
    return c.json(err(f.message), f.status);
  }
});

/** Deletes the department; its agents stay, in no department. */
orgRoutes.delete("/departments/:id", (c) => {
  const id = c.req.param("id");
  if (!ID_RE.test(id)) return c.json(err("Invalid department id"), 400);
  try {
    orgService.removeDepartment(id);
    return c.json(ok({ removed: true }));
  } catch (e) {
    const f = failure(e);
    return c.json(err(f.message), f.status);
  }
});
