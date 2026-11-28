/**
 * The login token is checked in constant time and on the same wrong-guess counter as PPM's
 * password typed again: five different wrong tokens lock every presented token, the right one
 * included, with a 429. A stale tab repeating one old token, or a request with no token, does not.
 */
import { afterAll, beforeAll, describe, expect, it } from "bun:test";
import { Hono } from "hono";
import { authMiddleware } from "../../../src/server/middleware/auth.ts";
import { configService } from "../../../src/services/config.service.ts";
import { checkAuthToken, checkPpmPassword, PPM_PASSWORD_MAX_FAILURES } from "../../../src/services/ppm-password.ts";
import { isPpmPasswordLockedText } from "../../../src/shared/ppm-password-limit.ts";

const TOKEN = "login-lock-token";
let saved: unknown;

const app = new Hono();
app.use("*", authMiddleware);
app.get("*", (c) => c.text("ok"));

beforeAll(() => {
  saved = structuredClone(configService.get("auth"));
  const auth = (configService as unknown as { config: { auth: { enabled: boolean; token: string } } }).config.auth;
  auth.enabled = true;
  auth.token = TOKEN;
});
afterAll(() => {
  Object.assign((configService as unknown as { config: { auth: object } }).config.auth, saved);
});

const bearer = (token: string) => app.request("/api/auth/check", { headers: { Authorization: `Bearer ${token}` } });

describe("login wrong-guess cap", () => {
  it("lets the right token in and refuses a wrong one with 401", async () => {
    expect((await bearer(TOKEN)).status).toBe(200);
    expect((await bearer("nope")).status).toBe(401);
  });

  it("locks after five different wrong tokens, and then refuses the right one too", async () => {
    const statuses: number[] = [];
    for (let i = 0; i < PPM_PASSWORD_MAX_FAILURES; i++) statuses.push((await bearer(`guess-${i}`)).status);
    expect(statuses).toEqual([401, 401, 401, 401, 429]);
    const right = await bearer(TOKEN);
    expect(right.status).toBe(429);
    expect(isPpmPasswordLockedText(((await right.json()) as { error: string }).error)).toBe(true);
  });

  it("counts ?token= guesses on the same counter", async () => {
    for (let i = 0; i < PPM_PASSWORD_MAX_FAILURES - 1; i++) {
      expect((await app.request(`/api/x/stream?token=q-${i}`)).status).toBe(401);
    }
    expect((await bearer("one-more")).status).toBe(429);
  });

  it("does not lock for a stale tab repeating one old token", async () => {
    for (let i = 0; i < 30; i++) expect((await bearer("password-before-the-change")).status).toBe(401);
    expect((await bearer(TOKEN)).status).toBe(200);
  });

  it("does not count requests that carry no token", async () => {
    for (let i = 0; i < 30; i++) expect((await app.request("/api/projects")).status).toBe(401);
    for (let i = 0; i < PPM_PASSWORD_MAX_FAILURES - 1; i++) expect((await bearer(`g-${i}`)).status).toBe(401);
    expect((await bearer(TOKEN)).status).toBe(200);
  });

  it("is not reset by the owner's own requests, only by the password typed again", async () => {
    for (let i = 0; i < PPM_PASSWORD_MAX_FAILURES - 1; i++) {
      expect((await bearer(`between-${i}`)).status).toBe(401);
      expect((await bearer(TOKEN)).status).toBe(200);
    }
    expect(checkAuthToken("the-fifth")).toBe("locked");
  });

  it("shares the counter with the password typed again", async () => {
    for (let i = 0; i < PPM_PASSWORD_MAX_FAILURES - 1; i++) expect(checkPpmPassword(`typed-${i}`)).toBe(false);
    expect((await bearer("from-the-tunnel")).status).toBe(429);
  });
});
