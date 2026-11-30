import { afterEach, beforeEach, expect, it } from "bun:test";
import "../../test-setup.ts";
import { getDb } from "../../../src/services/db.service.ts";
import { configService } from "../../../src/services/config.service.ts";
import { rememberedApprovals } from "../../../src/services/remembered-approvals/remembered-approvals.service.ts";
import { applySmartApprovalsUpgrade } from "../../../src/services/smart-approval/smart-approvals-upgrade.ts";

let before: Record<string, unknown>;
beforeEach(() => {
  const config = (configService as any).config;
  before = { ai: structuredClone(config.ai), remembered: config.remembered_approvals, smart: config.smart_approvals };
  config.ai = { ...config.ai, providers: { claude: { type: "agent-sdk", permission_mode: "bypassPermissions" }, codex: { type: "cli", permission_mode: "default" } } };
  config.remembered_approvals = { enabled: false };
  delete config.smart_approvals;
  const db = getDb();
  db.run("DELETE FROM session_metadata WHERE session_id LIKE 'upg-%'");
  db.query("INSERT INTO session_metadata (session_id, permission_mode) VALUES (?, ?)").run("upg-ask", "default");
  db.query("INSERT INTO session_metadata (session_id, permission_mode) VALUES (?, ?)").run("upg-bypass", "bypassPermissions");
  db.query("INSERT INTO session_metadata (session_id, permission_mode, assistant) VALUES (?, ?, 1)").run("upg-assistant", "default");
});
afterEach(() => {
  const config = (configService as any).config;
  config.ai = before.ai;
  config.remembered_approvals = before.remembered;
  config.smart_approvals = before.smart;
  getDb().run("DELETE FROM session_metadata WHERE session_id LIKE 'upg-%'");
});

const modeOf = (id: string) =>
  (getDb().query("SELECT permission_mode FROM session_metadata WHERE session_id = ?").get(id) as { permission_mode: string }).permission_mode;

it("moves Ask chats to Smart, makes Smart every provider's default and turns on Allow & remember", async () => {
  const result = await applySmartApprovalsUpgrade();
  expect(result.movedChats).toBeGreaterThanOrEqual(1);
  expect(modeOf("upg-ask")).toBe("acceptEdits");
  expect(modeOf("upg-bypass")).toBe("bypassPermissions");
  // The PPM Assistant's chats follow their own setting, not a chat mode.
  expect(modeOf("upg-assistant")).toBe("default");
  const providers = configService.get("ai").providers;
  expect(providers.claude!.permission_mode).toBe("acceptEdits");
  expect(providers.codex!.permission_mode).toBe("acceptEdits");
  expect(rememberedApprovals.enabled()).toBe(true);
  expect(configService.get("smart_approvals")).toEqual({ enabled: true });
});
