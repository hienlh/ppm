import { Hono } from "hono";
import { ok, err } from "../../types/api.ts";
import { createLogger } from "../../services/logger.ts";
import { OrgError } from "../../services/org/org-checks.ts";
import { createOrgRulesService } from "../../services/org-rules/org-rules.service.ts";
import { readJsonObject as readBody } from "./assistant-manager-route-helpers.ts";

/**
 * The layered rules of the agent org chart (`/api/org/rules…`), behind PPM's auth: what a chat is
 * told layer by layer, one layer with its history, the user's own edit (in force at once) and the
 * decision on a change an AI held. Layers are addressed by `kind` and `id` in the query string
 * (a project's id is its folder, which does not fit a path segment). `global` is the user's alone,
 * and every route answers 409 while the agent org chart is off.
 */
export const orgRulesRoutes = new Hono();

const log = createLogger("org-rules");
const rules = createOrgRulesService();

function failure(e: unknown): { message: string; status: 400 | 404 | 409 | 500 } {
  if (e instanceof OrgError) return { message: e.message, status: e.status };
  log.warn(`org rules request failed: ${(e as Error).message}`);
  return { message: (e as Error).message, status: 500 };
}

const layerOf = (c: { req: { query: (name: string) => string | undefined } }) => ({ kind: c.req.query("kind"), id: c.req.query("id") });

/** What one chat is told (`?session=`), or what a project's agents are told (`?project=`). */
orgRulesRoutes.get("/merged", (c) => {
  try {
    return c.json(ok({ view: rules.mergedView({ session: c.req.query("session") || undefined, project: c.req.query("project") || undefined }) }));
  } catch (e) {
    const f = failure(e);
    return c.json(err(f.message), f.status);
  }
});

/** One layer with its history and who receives it. */
orgRulesRoutes.get("/layer", (c) => {
  try {
    return c.json(ok({ detail: rules.layerDetail(layerOf(c)) }));
  } catch (e) {
    const f = failure(e);
    return c.json(err(f.message), f.status);
  }
});

/** The user's own text for a layer: in force at once. */
orgRulesRoutes.put("/layer", async (c) => {
  const body = await readBody(c);
  if (!body) return c.json(err("A JSON object is required"), 400);
  try {
    const layer = await rules.saveLayer({ kind: body.kind, id: body.id }, body.text, c.req.header("sec-fetch-site") ?? null);
    return c.json(ok({ layer }));
  } catch (e) {
    const f = failure(e);
    return c.json(err(f.message), f.status);
  }
});

/** Approve a held change or keep the rules as they are. */
orgRulesRoutes.post("/layer/decision", async (c) => {
  const body = await readBody(c);
  if (!body) return c.json(err("A JSON object is required"), 400);
  try {
    const layer = await rules.decideLayer({ kind: body.kind, id: body.id }, body.action, body.hash, c.req.header("sec-fetch-site") ?? null);
    return c.json(ok({ layer }));
  } catch (e) {
    const f = failure(e);
    return c.json(err(f.message), f.status);
  }
});

/** A layer's history, newest first. */
orgRulesRoutes.get("/history", (c) => {
  try {
    return c.json(ok({ history: rules.layerDetail(layerOf(c)).history }));
  } catch (e) {
    const f = failure(e);
    return c.json(err(f.message), f.status);
  }
});
