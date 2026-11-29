/**
 * `/api/org/rules`: a chat's merged view, one layer with its history, the user's edit, the
 * decision on a held change, and the refusals (off switch, unknown layer, over a limit, stale hash).
 */
import { afterAll, beforeEach, describe, expect, it } from "bun:test";
import "../test-setup.ts";
import { Hono } from "hono";
import { orgRulesRoutes } from "../../src/server/routes/org-rules.ts";
import { configService } from "../../src/services/config.service.ts";
import { writeOrgRules } from "../../src/services/org-rules/org-rules-store.ts";
import { createWorld } from "../helpers/org-rules-world.ts";

const app = new Hono().route("/api/org/rules", orgRulesRoutes);
const w = createWorld("routes");
const config = (configService as unknown as { config: { projects: unknown } }).config;
const savedProjects = config.projects;
beforeEach(() => {
  w.reset();
  // The routes use PPM's own environment, which knows projects from its config.
  config.projects = [w.A, w.B];
});
// Later files in the same bun process read the project list too.
afterAll(() => { config.projects = savedProjects; });

async function call(method: string, path: string, body?: unknown) {
  const res = await app.request(`/api/org/rules${path}`, {
    method, headers: { "content-type": "application/json" }, ...(body !== undefined ? { body: JSON.stringify(body) } : {}),
  });
  return { status: res.status, json: await res.json() as { ok: boolean; data?: any; error?: string } };
}
const q = (o: Record<string, string>) => `?${new URLSearchParams(o)}`;

describe("reading", () => {
  it("answers a chat's merged view and one layer with its history and receivers", async () => {
    const manager = w.manager();
    w.rules({ kind: "global", id: "*" }, "- G");
    const view = await call("GET", `/merged${q({ session: manager })}`);
    expect(view.status).toBe(200);
    expect(view.json.data.view).toMatchObject({ subject: { kind: "manager", sessionId: manager }, lines: expect.any(Number) });
    expect(view.json.data.view.text).toContain("- G");
    const layer = await call("GET", `/layer${q({ kind: "global", id: "*" })}`);
    expect(layer.json.data.detail.history).toEqual([expect.objectContaining({ change: "user_edit", text: "- G" })]);
    expect(layer.json.data.detail.receivers.agents).toBe(1);
    const history = await call("GET", `/history${q({ kind: "global", id: "*" })}`);
    expect(history.json.data.history).toHaveLength(1);
  });

  it("answers a project's view by its name, and a project's layer by its key", async () => {
    const view = await call("GET", `/merged${q({ project: w.B.name })}`);
    expect(view.json.data.view.subject).toMatchObject({ kind: "project", name: w.B.name });
    expect((await call("GET", `/layer${q({ kind: "project", id: w.keyB })}`)).status).toBe(200);
  });

  it("is 404 for a chat no rules reach, a layer that does not exist, and 400 for a malformed request", async () => {
    expect((await call("GET", `/merged${q({ session: w.chat() })}`)).status).toBe(404);
    expect((await call("GET", `/layer${q({ kind: "dept", id: "nope" })}`)).status).toBe(404);
    expect((await call("GET", `/layer${q({ kind: "bogus", id: "x" })}`)).status).toBe(400);
    expect((await call("GET", "/merged")).status).toBe(400);
  });
});

describe("writing", () => {
  it("saves the user's text at once, refuses what is over a limit, and needs a JSON object", async () => {
    const ok = await call("PUT", "/layer", { kind: "global", id: "*", text: "- one\n- two" });
    expect(ok.status).toBe(200);
    expect(ok.json.data.layer).toMatchObject({ approved: "- one\n- two", lines: 2 });
    const big = await call("PUT", "/layer", { kind: "global", id: "*", text: "- x\n".repeat(3000) });
    expect(big.status).toBe(400);
    expect(big.json.error).toContain("at most 4.0 KB");
    expect((await call("PUT", "/layer", { kind: "global", id: "*" })).status).toBe(400);
    const notJson = await app.request("/api/org/rules/layer", { method: "PUT", body: "nope", headers: { "content-type": "application/json" } });
    expect(notJson.status).toBe(400);
  });

  it("approves or keeps against a held change, and answers 409 for a hash that is not waiting", async () => {
    const manager = w.manager();
    const scope = { kind: "reports" as const, id: manager };
    w.rules(scope, "- base");
    writeOrgRules({ scope, change: "ai_proposed", actor: "manager", next: (c) => ({ ...c, proposed: "- base\n- more", pendingHash: "h-1" }) });
    const stale = await call("POST", "/layer/decision", { ...scope, action: "approve", hash: "nope" });
    expect(stale.status).toBe(409);
    const approved = await call("POST", "/layer/decision", { ...scope, action: "approve", hash: "h-1" });
    expect(approved.status).toBe(200);
    expect(approved.json.data.layer).toMatchObject({ approved: "- base\n- more", held: null });
    expect((await call("POST", "/layer/decision", { ...scope, action: "revert", hash: "h-1" })).status).toBe(409);
    expect((await call("POST", "/layer/decision", { ...scope, action: "later", hash: "h-1" })).status).toBe(400);
  });
});

describe("while the chart is off", () => {
  it("every route answers 409 and nothing is written", async () => {
    const manager = w.manager();
    configService.set("agent_org", { enabled: false });
    expect((await call("GET", `/merged${q({ session: manager })}`)).status).toBe(409);
    expect((await call("GET", `/layer${q({ kind: "global", id: "*" })}`)).status).toBe(409);
    expect((await call("GET", `/history${q({ kind: "global", id: "*" })}`)).status).toBe(409);
    expect((await call("PUT", "/layer", { kind: "global", id: "*", text: "- x" })).status).toBe(409);
    expect((await call("POST", "/layer/decision", { kind: "global", id: "*", action: "approve", hash: "h" })).status).toBe(409);
    configService.set("agent_org", { enabled: true });
    expect((await call("GET", `/layer${q({ kind: "global", id: "*" })}`)).json.data.detail.history).toEqual([]);
  });
});
