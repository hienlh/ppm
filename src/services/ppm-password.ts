import { createHash, timingSafeEqual } from "node:crypto";
import { configService } from "./config.service.ts";
import { ppmPasswordLockedText } from "../shared/ppm-password-limit.ts";
import { createLogger } from "./logger.ts";

const log = createLogger("auth");

/**
 * PPM's password — the auth token a browser logs in with (checked here too, for every request:
 * `checkAuthToken`) — typed again to approve a write on
 * a database (an AI's `db_execute`, a Query tab run with write access once), before secrets
 * leave the machine (account and connection exports), and to change the password itself.
 *
 * Typing it proves a person is at the screen, because an AI cannot type into PPM's page. It is
 * not a secret the AI lacks: the token sits in `ppm.db`, readable by any process of this OS
 * user, a chat's shell included. That is the trade the user chose over a separate password.
 */

/** Approving asks for the password; PPM run without auth has none to ask for. */
export function ppmPasswordRequired(): boolean {
  const auth = configService.get("auth");
  return !!auth.enabled && !!auth.token;
}

const digest = (value: string): Buffer => createHash("sha256").update(value, "utf8").digest();

/**
 * Wrong guesses are capped, for the login token and for the password typed again alike, on one
 * counter: `MAX_FAILURES` different wrong values within `FAILURE_WINDOW_MS` lock every check for
 * `LOCK_MS`, the right value included, or the cap would only slow a guesser down. One counter for
 * the whole process, not per client: behind the tunnel or the supervisor every client is one
 * address, and there is one password to protect.
 *
 * Only *different* wrong values count. A browser tab still holding the password from before a
 * change sends that one value on every request, and would otherwise lock PPM for its owner within
 * a second; a guesser gains nothing from sending one value twice. A request that carries no token
 * at all is not a guess and is not counted. The right token on an ordinary request does not clear
 * the count — the owner's own traffic would otherwise reset it for an attacker every few seconds —
 * only the password typed again into a dialog does.
 */
export const PPM_PASSWORD_MAX_FAILURES = 5;
export const PPM_PASSWORD_LOCK_MS = 5 * 60_000;
export const PPM_PASSWORD_FAILURE_WINDOW_MS = 15 * 60_000;

const wrongSeen = new Set<string>();
let windowStart = 0;
let lockedUntil = 0;

/** Seconds until wrong guesses are accepted again; 0 when the password can be tried now. */
export function ppmPasswordLockSeconds(now = Date.now()): number {
  return lockedUntil > now ? Math.ceil((lockedUntil - now) / 1000) : 0;
}

/** Whether `presented` is the auth token, in constant time. Counts nothing: for re-checking a token already let in. */
export function authTokenMatches(presented: unknown): boolean {
  const token = configService.get("auth").token;
  if (!token || typeof presented !== "string" || presented.length === 0 || presented.length > 1_000) return false;
  return timingSafeEqual(digest(presented), digest(token));
}

function recordWrong(presented: unknown, now: number): void {
  if (now - windowStart > PPM_PASSWORD_FAILURE_WINDOW_MS) {
    wrongSeen.clear();
    windowStart = now;
  }
  wrongSeen.add(typeof presented === "string" ? digest(presented).toString("hex") : "<none>");
  if (wrongSeen.size >= PPM_PASSWORD_MAX_FAILURES) {
    wrongSeen.clear();
    lockedUntil = now + PPM_PASSWORD_LOCK_MS;
    log.warn(`${PPM_PASSWORD_MAX_FAILURES} different wrong passwords: refusing every one, the right one too, for ${PPM_PASSWORD_LOCK_MS / 60_000} min`);
  }
}

/**
 * The login check: the token a request presents, against the configured one. "locked" while the
 * cap holds, whatever was presented. Callers pass only a token that was actually sent.
 */
export function checkAuthToken(presented: unknown, now = Date.now()): "ok" | "wrong" | "locked" {
  if (ppmPasswordLockSeconds(now) > 0) return "locked";
  if (authTokenMatches(presented)) return "ok";
  recordWrong(presented, now);
  return ppmPasswordLockSeconds(now) > 0 ? "locked" : "wrong";
}

/** Whether `typed` is PPM's password; always true when none is required. Constant-time, and capped. */
export function checkPpmPassword(typed: unknown, now = Date.now()): boolean {
  if (!ppmPasswordRequired()) return true;
  if (checkAuthToken(typed, now) !== "ok") return false;
  // Typed into a dialog by someone who knows it: the wrong values before it were their typos.
  wrongSeen.clear();
  return true;
}

/**
 * What a route answers when the password is not PPM's: null to go on, else the status and error.
 * A locked check says so and for how long, rather than "wrong", so the user stops retrying.
 */
export function ppmPasswordRefusal(typed: unknown, now = Date.now()): { status: 403 | 429; error: string } | null {
  if (checkPpmPassword(typed, now)) return null;
  const wait = ppmPasswordLockSeconds(now);
  if (wait > 0) return { status: 429, error: ppmPasswordLockedText(wait) };
  return { status: 403, error: "Wrong PPM password" };
}

/** For tests: forget every wrong guess. */
export function _resetPpmPasswordAttempts(): void {
  wrongSeen.clear();
  windowStart = 0;
  lockedUntil = 0;
}
