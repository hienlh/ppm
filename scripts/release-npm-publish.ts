/**
 * The release script's npm decisions, kept in TypeScript so they can be tested: what a finished
 * `npm publish` actually did, and waiting for a submitted version to show up on the registry.
 *
 *   bun scripts/release-npm-publish.ts publish-state <npm exit code> <logs dir>
 *   bun scripts/release-npm-publish.ts wait <package> <version> <timeout seconds> [interval seconds]
 *     exits 0 once visible, 75 if npm still does not show it, 69 if the last check could not ask npm
 *
 * Why this exists: since late 2026 npm runs an automated review ("Validating") on a version after it
 * accepts the upload. Until the review ends — about 17 minutes for 0.27.0 — the version answers E404
 * to `npm view`, the dist-tags do not move, and publishing it again is refused with
 * `409 Conflict … Cannot publish over previously staged version`. None of that is a failed publish,
 * and a script that checks the registry once right after uploading reports it as one.
 *
 * `publish-state` reads npm's own debug log rather than the console, so `npm publish` keeps its
 * terminal: piping it would take the TTY away from the web-login prompt (`auth-type=web`).
 */
import { readdirSync, readFileSync, statSync } from "node:fs";
import { join } from "node:path";

/**
 * - `submitted` — the registry accepted the upload (a 2xx answer to the PUT). It may still be
 *   under review, so it is not necessarily visible yet.
 * - `staged` — the registry already holds this version under review (409 "previously staged"):
 *   an earlier attempt was submitted. Not an error, and never worth retrying.
 * - `already-published` — the version is already public (403 "previously published versions").
 * - `unconfirmed` — npm exited 0 but its log shows no accepted upload (or there is no log). This is
 *   what 0.27.0 looked like from the script; the registry is the only remaining witness.
 * - `failed` — anything else that exited non-zero.
 */
export type PublishState = "submitted" | "staged" | "already-published" | "unconfirmed" | "failed";

const STAGED_RE = /previously staged version/i;
const ALREADY_RE = /previously published version/i;
// npm's debug log records every request as `http fetch PUT <status> <url> <ms>`; the publish is the PUT.
const PUT_OK_RE = /http fetch PUT 2\d\d\b/;
const ERROR_LINE_RE = /^\d+\s+error\s+(.*)$/;

/** The first `error` line npm logged, or null: shown to the person when a publish failed. */
export function firstErrorLine(logText: string): string | null {
  for (const line of logText.split(/\r?\n/)) {
    const m = ERROR_LINE_RE.exec(line);
    // `error code E409` names the code only; the line after it carries the registry's sentence.
    if (m && !/^code\s/.test(m[1]!)) return m[1]!.trim();
  }
  return null;
}

export function classifyPublish(exitCode: number, logText: string | null): PublishState {
  const text = logText ?? "";
  // Checked before the exit code: a 409 for a staged version is the registry's answer to an upload
  // it already holds, whatever npm made of it.
  if (STAGED_RE.test(text)) return "staged";
  if (ALREADY_RE.test(text)) return "already-published";
  if (exitCode !== 0) return "failed";
  return PUT_OK_RE.test(text) ? "submitted" : "unconfirmed";
}

/** The newest `*-debug-*.log` in `dir` (npm's own log of one command), or null. */
export function newestDebugLog(dir: string): string | null {
  let names: string[];
  try {
    names = readdirSync(dir).filter((n) => /-debug-\d+\.log$/.test(n));
  } catch {
    return null;
  }
  let best: { path: string; mtime: number } | null = null;
  for (const name of names) {
    const path = join(dir, name);
    try {
      const mtime = statSync(path).mtimeMs;
      if (!best || mtime > best.mtime) best = { path, mtime };
    } catch { /* vanished between listing and stat */ }
  }
  return best?.path ?? null;
}

/** What one registry lookup of `<pkg>@<version>` said. */
export type VersionCheck =
  | { state: "visible" }
  | { state: "absent" } // E404: not published, or published and still under review
  | { state: "error"; detail: string }; // network trouble, auth, a registry 5xx: say so and keep asking

export interface WaitOptions {
  check: () => Promise<VersionCheck>;
  sleep: (ms: number) => Promise<void>;
  now: () => number;
  timeoutMs: number;
  intervalMs: number;
  /** One line per check, for the person watching. */
  log?: (line: string) => void;
}

export interface WaitResult {
  visible: boolean;
  checks: number;
  /** The last error a check reported, when the wait ended without seeing the version. */
  lastError: string | null;
}

/**
 * Asks the registry until the version is visible or `timeoutMs` has passed, checking at least once
 * (a timeout of 0 is a single check). Never sleeps past the deadline: the last check happens at it.
 */
export async function waitForNpmVersion(opts: WaitOptions): Promise<WaitResult> {
  const deadline = opts.now() + Math.max(0, opts.timeoutMs);
  let checks = 0;
  let lastError: string | null = null;
  for (;;) {
    const result = await opts.check();
    checks++;
    if (result.state === "visible") return { visible: true, checks, lastError: null };
    lastError = result.state === "error" ? result.detail : null;
    const remaining = deadline - opts.now();
    if (remaining <= 0) return { visible: false, checks, lastError };
    const wait = Math.min(opts.intervalMs, remaining);
    opts.log?.(
      result.state === "error"
        ? `  .. registry check failed (${result.detail}); asking again in ${Math.round(wait / 1000)}s`
        : `  .. not visible yet (npm may still be validating it); ${formatDuration(remaining)} left`,
    );
    await opts.sleep(wait);
  }
}

export function formatDuration(ms: number): string {
  const s = Math.max(0, Math.round(ms / 1000));
  const m = Math.floor(s / 60);
  return m > 0 ? `${m}m${String(s % 60).padStart(2, "0")}s` : `${s}s`;
}

/** Reads `npm view` output: E404 means absent, any other failure is an error worth reporting. */
export function interpretNpmView(exitCode: number, stdout: string, stderr: string, version: string): VersionCheck {
  if (exitCode === 0) {
    // `npm view pkg@ver version` prints the version; a range matching several prints a list.
    return stdout.split(/\s+/).some((w) => w.replace(/['",[\]]/g, "") === version)
      ? { state: "visible" }
      : { state: "absent" };
  }
  if (/\bE404\b|404 Not Found/i.test(stderr)) return { state: "absent" };
  const line = stderr.split(/\r?\n/).map((l) => l.trim()).find((l) => l.length > 0) ?? `npm view exited ${exitCode}`;
  return { state: "error", detail: line.slice(0, 200) };
}

/** One real registry lookup. `--prefer-online` skips npm's cache, which would answer the old 404. */
async function npmView(pkg: string, version: string): Promise<VersionCheck> {
  try {
    const proc = Bun.spawn(["npm", "view", `${pkg}@${version}`, "version", "--prefer-online"], {
      stdout: "pipe",
      stderr: "pipe",
    });
    const [stdout, stderr, code] = await Promise.all([
      new Response(proc.stdout).text(),
      new Response(proc.stderr).text(),
      proc.exited,
    ]);
    return interpretNpmView(code, stdout, stderr, version);
  } catch (e) {
    // Bun.spawn throws synchronously for a missing executable.
    return { state: "error", detail: e instanceof Error ? e.message : String(e) };
  }
}

const shellQuote = (s: string) => `'${s.replace(/'/g, `'\\''`)}'`;

/** Exit code for "not visible yet": the registry may still be validating. EX_TEMPFAIL. */
export const EXIT_NOT_VISIBLE = 75;
/** Exit code when the last check could not reach an answer (network, auth): EX_UNAVAILABLE. */
export const EXIT_UNREACHABLE = 69;

/** How the `wait` command exits for a finished wait. */
export function waitExitCode(result: WaitResult): number {
  if (result.visible) return 0;
  return result.lastError ? EXIT_UNREACHABLE : EXIT_NOT_VISIBLE;
}

if (import.meta.main) {
  const [cmd, ...rest] = process.argv.slice(2);
  if (cmd === "publish-state") {
    const [code = "", dir = ""] = rest;
    const exitCode = Number.parseInt(code, 10);
    if (!Number.isFinite(exitCode) || !dir) {
      console.error("usage: bun scripts/release-npm-publish.ts publish-state <npm exit code> <logs dir>");
      process.exit(64);
    }
    const logPath = newestDebugLog(dir);
    let text: string | null = null;
    if (logPath) {
      try { text = readFileSync(logPath, "utf8"); } catch { text = null; }
    }
    console.log([
      `PUBLISH_STATE=${classifyPublish(exitCode, text)}`,
      `PUBLISH_LOG=${shellQuote(logPath ?? "")}`,
      `PUBLISH_ERROR=${shellQuote((text && firstErrorLine(text)) ?? "")}`,
    ].join("\n"));
  } else if (cmd === "wait") {
    const [pkg = "", version = "", timeoutSec = "", intervalSec = "30"] = rest;
    const timeout = Number(timeoutSec);
    const interval = Number(intervalSec);
    if (!pkg || !version || !Number.isFinite(timeout) || timeout < 0 || !Number.isFinite(interval) || interval <= 0) {
      console.error("usage: bun scripts/release-npm-publish.ts wait <package> <version> <timeout seconds> [interval seconds]");
      process.exit(64);
    }
    const result = await waitForNpmVersion({
      check: () => npmView(pkg, version),
      sleep: (ms) => new Promise((r) => setTimeout(r, ms)),
      now: () => Date.now(),
      timeoutMs: timeout * 1000,
      intervalMs: interval * 1000,
      log: (line) => console.log(line),
    });
    if (!result.visible && result.lastError) console.log(`  last registry error: ${result.lastError}`);
    process.exit(waitExitCode(result));
  } else {
    console.error("usage: bun scripts/release-npm-publish.ts publish-state <code> <logs dir> | wait <package> <version> <timeout s> [interval s]");
    process.exit(64);
  }
}
