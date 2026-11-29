/**
 * Deleting a chat through the chat service takes it out of the org chart: its agent row goes and
 * whoever reported to it moves up, even while the chart is switched off.
 */
import { afterAll, beforeEach, describe, expect, it } from "bun:test";
import "../../test-setup.ts";
import { join } from "node:path";
import { configService } from "../../../src/services/config.service.ts";
import { getDb, setSessionMetadata, setSessionProvider } from "../../../src/services/db.service.ts";
import { providerRegistry } from "../../../src/providers/registry.ts";
import { chatService } from "../../../src/services/chat.service.ts";
import { orgService } from "../../../src/services/org/org.service.ts";
import { getOrgMemberRow } from "../../../src/services/org/org-db.ts";
import type { AIProvider } from "../../../src/types/chat.ts";

const STUB = "stub-org-delete";
providerRegistry.register({
  id: STUB, name: "Stub",
  async createSession() { return { id: `o-${crypto.randomUUID()}`, providerId: STUB, title: "", createdAt: "" }; },
  async resumeSession(id: string) { return { id, providerId: STUB, title: "", createdAt: "" }; },
  async listSessions() { return []; },
  async deleteSession() {},
  async *sendMessage() {},
} as AIProvider);

const A = { name: "alpha", path: join(process.env.PPM_HOME!, "delete-alpha") };
const savedProjects = configService.get("projects");
const savedOrg = configService.get("agent_org");

function chat(): string {
  const id = `chat-${crypto.randomUUID()}`;
  setSessionMetadata(id, A.name, A.path);
  setSessionProvider(id, STUB);
  return id;
}

beforeEach(() => {
  getDb().run("DELETE FROM org_members");
  configService.set("projects", [A]);
  configService.set("agent_org", { enabled: true });
});
afterAll(() => {
  configService.set("projects", savedProjects);
  configService.set("agent_org", savedOrg ?? {});
});

describe("deleting an agent's chat", () => {
  it("removes its row and moves its reports up, whatever the switch says", async () => {
    const lead = chat();
    const report = chat();
    orgService.addMember({ project: A.name, sessionId: lead, title: "QL Review" });
    orgService.addMember({ project: A.name, sessionId: report, title: "Reviewer", superiorSessionId: lead });
    configService.set("agent_org", { enabled: false });
    await chatService.deleteSession(STUB, lead);
    expect(getOrgMemberRow([lead])).toBeNull();
    expect(getOrgMemberRow([report])?.superiorSessionId).toBeNull();
  });
});
