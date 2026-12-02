/**
 * PPM's HTTP token check: the Bearer header and the `?token=` fallback both compare in constant
 * time through `tokensEqual`, and neither lets an empty or near-miss token through.
 */
import { afterAll, beforeAll, describe, expect, test } from "bun:test";
import { readFileSync } from "node:fs";
import { join } from "node:path";
import { Hono } from "hono";
import { configService } from "../../../src/services/config.service.ts";
import { authMiddleware } from "../../../src/server/middleware/auth.ts";

const TOKEN = "5f1c9e2a7b3d4c6e8f0a1b2c3d4e5f60";
const before = configService.get("auth");
beforeAll(() => { configService.set("auth", { ...before, enabled: true, token: TOKEN }); });
afterAll(() => { configService.set("auth", before); });

const app = new Hono();
app.use("/api/*", authMiddleware);
app.get("/api/thing", (c) => c.text("ok"));
app.get("/api/thing/stream", (c) => c.text("ok"));
const status = async (path: string, headers: Record<string, string> = {}) => (await app.request(path, { headers })).status;

describe("HTTP token check", () => {
  test("the right Bearer token passes", async () => {
    expect(await status("/api/thing", { Authorization: `Bearer ${TOKEN}` })).toBe(200);
  });
  test("a wrong, shorter, longer or empty Bearer token is refused", async () => {
    for (const t of [TOKEN.replace(/0$/, "1"), TOKEN.slice(0, -1), `${TOKEN}0`, ""]) {
      expect(await status("/api/thing", { Authorization: `Bearer ${t}` })).toBe(401);
    }
    expect(await status("/api/thing")).toBe(401);
  });
  test("the ?token= fallback passes with the right token and only where it is allowed", async () => {
    expect(await status(`/api/thing/stream?token=${TOKEN}`)).toBe(200);
    expect(await status(`/api/thing?token=${TOKEN}`)).toBe(401);
  });
  test("a wrong, shorter or empty ?token= is refused", async () => {
    for (const t of [TOKEN.replace(/0$/, "1"), TOKEN.slice(0, 8), ""]) {
      expect(await status(`/api/thing/stream?token=${t}`)).toBe(401);
    }
  });
  test("both comparisons go through tokensEqual, none through ===", () => {
    const src = readFileSync(join(import.meta.dir, "../../../src/server/middleware/auth.ts"), "utf8");
    expect(src.match(/tokensEqual\(/g)?.length).toBe(2);
    expect(src).not.toMatch(/===\s*authConfig\.token/);
  });
});
