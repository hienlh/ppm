/**
 * The viewer package a PPM release carries for the Console Host (`ppm-console-ui`, built by
 * `build:console-host-ui` into `native/ppm-console-host/ui/`). PPM hands it to the service with
 * `stage-ui` when the service holds an older one; the service checks the release signature and
 * every hash again before it serves a single file, so this check is PPM's own consistency check
 * (a half-copied or hand-edited folder is never offered), not the trust boundary.
 *
 * Where it is looked for, first match wins:
 * - `PPM_CONSOLE_HOST_BUNDLE_DIR` (tests);
 * - `<folder of the ppm executable>/console-host/ui` (a release archive);
 * - `native/ppm-console-host/ui` in the source tree (running from a checkout or the npm package).
 */
import { createHash } from "node:crypto";
import { existsSync, readdirSync, readFileSync, statSync } from "node:fs";
import { dirname, join, resolve } from "node:path";

export interface BundledUiFile { path: string; size: number; sha256: string }
export interface BundledUi { dir: string; version: string; protocol: number; minProtocol: number; files: BundledUiFile[] }
export type BundleCheck = { ok: true; ui: BundledUi } | { ok: false; dir: string | null; error: string };

/** Files the folder may hold besides those the manifest lists (the release signature). */
const EXTRA_ALLOWED = new Set(["manifest.json", "manifest.json.minisig"]);
/** Flat names only: the service refuses sub-paths, `..` and anything a path could hide in. */
const SAFE_NAME = /^[A-Za-z0-9][A-Za-z0-9._-]{0,127}$/;
const MAX_FILES = 512;

export function bundledUiCandidates(env = process.env, execPath = process.execPath): string[] {
  const out: string[] = [];
  if (env.PPM_CONSOLE_HOST_BUNDLE_DIR) out.push(resolve(env.PPM_CONSOLE_HOST_BUNDLE_DIR));
  out.push(join(dirname(execPath), "console-host", "ui"));
  out.push(resolve(import.meta.dir, "../../../native/ppm-console-host/ui"));
  return out;
}

export function findBundledUiDir(candidates = bundledUiCandidates()): string | null {
  return candidates.find((d) => existsSync(join(d, "manifest.json"))) ?? null;
}

/** Reads the manifest and checks every file against it. Never throws. */
export function checkBundledUi(dir: string | null = findBundledUiDir()): BundleCheck {
  if (!dir) return { ok: false, dir: null, error: "no viewer package in this PPM" };
  const fail = (error: string): BundleCheck => ({ ok: false, dir, error });
  let m: Record<string, unknown>;
  try {
    m = JSON.parse(readFileSync(join(dir, "manifest.json"), "utf8"));
  } catch {
    return fail("manifest.json is missing or not JSON");
  }
  if (m.name !== "ppm-console-ui") return fail("manifest.json is not a viewer package");
  const version = m.version;
  if (typeof version !== "string" || !parseVersion(version)) return fail("manifest.json has no valid version");
  // `protocol` is optional: the signing script writes `minProtocol` only, which is what the service checks.
  const minProtocol = m.minProtocol;
  const protocol = m.protocol === undefined ? minProtocol : m.protocol;
  if (!Number.isInteger(protocol) || !Number.isInteger(minProtocol)) return fail("manifest.json has no protocol");
  if (!Array.isArray(m.files) || m.files.length === 0 || m.files.length > MAX_FILES) return fail("manifest.json lists no files");

  const files: BundledUiFile[] = [];
  const listed = new Set<string>();
  for (const f of m.files as Array<Record<string, unknown>>) {
    const path = f?.path, size = f?.size, sha256 = f?.sha256;
    if (typeof path !== "string" || !SAFE_NAME.test(path) || EXTRA_ALLOWED.has(path) || listed.has(path)) return fail(`bad file name in manifest: ${String(path).slice(0, 80)}`);
    if (!Number.isSafeInteger(size) || (size as number) < 0) return fail(`bad size for ${path}`);
    if (typeof sha256 !== "string" || !/^[0-9a-f]{64}$/.test(sha256)) return fail(`bad hash for ${path}`);
    listed.add(path);
    files.push({ path, size: size as number, sha256 });
  }
  for (const name of readdirSync(dir)) {
    if (!listed.has(name) && !EXTRA_ALLOWED.has(name)) return fail(`file not in the manifest: ${name}`);
  }
  for (const f of files) {
    const p = join(dir, f.path);
    let st;
    try { st = statSync(p); } catch { return fail(`missing file: ${f.path}`); }
    if (!st.isFile() || st.size !== f.size) return fail(`wrong size: ${f.path}`);
    if (createHash("sha256").update(readFileSync(p)).digest("hex") !== f.sha256) return fail(`wrong hash: ${f.path}`);
  }
  return { ok: true, ui: { dir, version, protocol: protocol as number, minProtocol: minProtocol as number, files } };
}

/** `1.2.3` / `1.2.3-beta.4` → comparable parts; anything else is null. */
function parseVersion(v: string): [number, number, number, number] | null {
  const m = /^(\d+)\.(\d+)\.(\d+)(?:-[A-Za-z]+\.(\d+))?$/.exec(v);
  if (!m) return null;
  // A pre-release sorts below its release: 1.0.0-beta.9 < 1.0.0.
  return [Number(m[1]), Number(m[2]), Number(m[3]), m[4] === undefined ? Number.MAX_SAFE_INTEGER : Number(m[4])];
}

export function compareVersions(a: string, b: string): number | null {
  const x = parseVersion(a), y = parseVersion(b);
  if (!x || !y) return null;
  for (let i = 0; i < 4; i++) if (x[i] !== y[i]) return x[i]! < y[i]! ? -1 : 1;
  return 0;
}

/**
 * Whether PPM should hand its viewer package to the service: only when it is newer than the one
 * the service has, and only when the service speaks a protocol the package accepts. Anything
 * unreadable is "no": the service keeps what it has, and PPM never forces a downgrade.
 */
export function shouldStageUi(
  service: { uiVersion?: string | null; protocolVersion?: number },
  bundled: { version: string; minProtocol: number },
): { stage: boolean; reason: string } {
  if (service.protocolVersion === undefined) return { stage: false, reason: "the service did not say its protocol" };
  if (service.protocolVersion < bundled.minProtocol) return { stage: false, reason: "the service's protocol is older than this viewer needs" };
  if (!service.uiVersion) return { stage: true, reason: "the service has no viewer package" };
  const c = compareVersions(bundled.version, service.uiVersion);
  if (c === null) return { stage: false, reason: "a version could not be read" };
  return c > 0 ? { stage: true, reason: "this PPM carries a newer viewer" } : { stage: false, reason: "the service's viewer is current" };
}
