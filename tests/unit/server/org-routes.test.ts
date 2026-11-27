/**
 * `/api/org`: the switch, member and department writes with the statuses the UI branches on, and
 * the chart read back whole, through the real service, settings and database.
 */
import { afterAll, beforeEach, describe, expect, it } from "bun:test";
import "../../test-setup.ts";
import { join } from "node:path";
import { getDb, setSessionMetadata, setSessionProvider } from "../../../src/services/db.service.ts";
import { configService } from "../../../src/services/config.service.ts";
import { orgRoutes } from "../../../src/server/routes/org.ts";
import { isOrgEnabled } from "../../../src/services/org/org-settings.ts";
import type { OrgView } from "../../../src/shared/org.ts";

const home = process.env.PPM_HOME!;
const A = { name: "alpha", path: join(home, "routes-alpha") };
const savedProjects = configService.get("projects");
const savedOrg = configService.get("agent_org");

const send = (method: string, path: string, body?: unknown) => orgRoutes.request(path, {
  method,
  ...(body === undefined ? {} : { headers: { "Content-Type": "application/json" }, body: JSON.stringify(body) }),
});
const json = async (res: Response) => (await res.json()) as { ok: boolean; data?: any; error?: string };

function chat(): string {
  const id = `chat-${crypto.randomUUID()}`;
  setSessionMetadata(id, A.name, A.path);
  setSessionProvider(id, "claude");
  return id;
}

beforeEach(() => {
  getDb().run("DELETE FROM org_members");
  getDb().run("DELETE FROM org_departments");
  configService.set("projects", [A]);
  configService.set("agent_org", { enabled: true });
});
afterAll(() => {
  configService.set("projects", savedProjects);
  configService.set("agent_org", savedOrg ?? {});
});

describe("the switch", () => {
  it("is set by PUT /settings, refuses anything but a boolean, and gates every write", async () => {
    expect((await send("PUT", "/settings", { enabled: "yes" })).status).toBe(400);
    expect((await send("PUT", "/settings", { enabled: false })).status).toBe(200);
    expect(isOrgEnabled()).toBe(false);
    expect((await send("POST", "/departments", { project: A.name, name: "Review" })).status).toBe(409);
    const view = await json(await send("GET", "/"));
    expect((view.data as OrgView).enabled).toBe(false);
  });
});

describe("members", () => {
  it("are added, changed, archived, restored and removed, and the chart reads them back", async () => {
    const lead = chat();
    const res = await send("POST", "/members", { project: A.name, sessionId: lead, title: "QL Review PR", icon: "git-pull-request" });
    expect(res.status).toBe(201);
    expect((await json(res)).data.member).toMatchObject({ sessionId: lead, title: "QL Review PR", icon: "git-pull-request" });

    const report = chat();
    expect((await send("POST", "/members", { project: A.name, sessionId: report, title: "Reviewer", superiorSessionId: lead })).status).toBe(201);
    const changed = await json(await send("PATCH", `/members/${report}`, { title: "Senior reviewer", superiorSessionId: null }));
    expect(changed.data.member).toMatchObject({ title: "Senior reviewer", superiorSessionId: null });

    const view = (await json(await send("GET", `/?project=${A.name}`))).data as OrgView;
    expect(view.projects).toHaveLength(1);
    // Both made in the same millisecond here, so compare the set rather than the order.
    expect(view.projects[0]!.members.map((m) => m.title).sort()).toEqual(["QL Review PR", "Senior reviewer"]);

    expect((await json(await send("POST", `/members/${lead}/archive`))).data.member.archivedAt).not.toBeNull();
    expect((await json(await send("POST", `/members/${lead}/restore`))).data.member.archivedAt).toBeNull();
    expect((await send("DELETE", `/members/${lead}`)).status).toBe(200);
    expect((await send("DELETE", `/members/${lead}`)).status).toBe(404);
  });

  it("answers 400 for a bad body, 404 for an unknown project or chat, 409 for a second role", async () => {
    expect((await send("POST", "/members", { project: A.name })).status).toBe(400);
    expect((await send("POST", "/members", { project: A.name, sessionId: "a b" })).status).toBe(400);
    expect((await send("POST", "/members", { project: A.name, sessionId: chat(), title: "x", superiorSessionId: 5 })).status).toBe(400);
    expect((await send("POST", "/members", { project: "nope", sessionId: chat(), title: "x" })).status).toBe(404);
    expect((await send("POST", "/members", { project: A.name, sessionId: "unknown-chat", title: "x" })).status).toBe(404);
    expect((await send("POST", "/members", { project: A.name, sessionId: chat(), title: "" })).status).toBe(400);
    const id = chat();
    expect((await send("POST", "/members", { project: A.name, sessionId: id, title: "x" })).status).toBe(201);
    const again = await send("POST", "/members", { project: A.name, sessionId: id, title: "x" });
    expect(again.status).toBe(409);
    expect((await json(again)).error).toContain("already an agent");
    expect((await send("PATCH", `/members/${chat()}`, { title: "x" })).status).toBe(404);
  });
});

describe("departments", () => {
  it("are created, renamed, given a head and deleted", async () => {
    const created = await send("POST", "/departments", { project: A.name, name: "Review" });
    expect(created.status).toBe(201);
    const id = (await json(created)).data.department.id as string;
    expect((await send("POST", "/departments", { project: A.name, name: "REVIEW" })).status).toBe(409);
    const head = chat();
    await send("POST", "/members", { project: A.name, sessionId: head, title: "QL Review", departmentId: id });
    const renamed = await json(await send("PATCH", `/departments/${id}`, { name: "Code review", headSessionId: head }));
    expect(renamed.data.department).toMatchObject({ name: "Code review", headSessionId: head });
    const view = (await json(await send("GET", "/"))).data as OrgView;
    expect(view.projects[0]!.departments.map((d) => d.name)).toEqual(["Code review"]);
    expect((await send("DELETE", `/departments/${id}`)).status).toBe(200);
    expect((await send("DELETE", `/departments/${id}`)).status).toBe(404);
  });
});
