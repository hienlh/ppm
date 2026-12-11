// Packs a TS PPM release (a tag of the TS checkout) and every package its install needs into one folder of tarballs,
// for fake-npm-registry.mjs: `npm install -g @hienlh/ppm@<that version>` and `bun install -g` then work with no
// network. The release is packed from `git archive <tag>` with --ignore-scripts, so its prepublish web build does not
// run; a one-line dist/web/index.html stands in for the web UI. Its dependency closure is read from the tag's own
// bun.lock (production dependencies, optional ones and peers, following nested keys) and each package is packed from
// the TS checkout's node_modules or bun's install cache, at the exact version the lock names. A package of another
// platform (os/cpu that is not this host) or an optional one that is found nowhere is left out, as npm would skip it;
// anything else missing is an error.
//
//   bun tests/packaging/pack-ts-release.ts <ts checkout> <tag> <out dir>
import { spawnSync } from "node:child_process";
import { existsSync, mkdirSync, mkdtempSync, readdirSync, readFileSync, rmSync, statSync, writeFileSync } from "node:fs";
import { homedir, tmpdir } from "node:os";
import { join } from "node:path";

const [checkout, tag, out] = process.argv.slice(2);
if (!checkout || !tag || !out) throw new Error("usage: pack-ts-release.ts <ts checkout> <tag> <out dir>");
mkdirSync(out, { recursive: true });

function run(cmd: string[], cwd?: string, input?: Buffer): Buffer {
  const r = spawnSync(cmd[0], cmd.slice(1), { cwd, input, maxBuffer: 1 << 30 });
  if (r.status !== 0) throw new Error(`${cmd.join(" ")} failed: ${r.stderr?.toString()}`);
  return r.stdout;
}

// --- the release itself ---
const work = mkdtempSync(join(tmpdir(), "pack-ts-release-"));
try {
  const src = join(work, "src");
  mkdirSync(src);
  run(["tar", "-x", "-C", src], undefined, run(["git", "-C", checkout, "archive", tag]));
  mkdirSync(join(src, "dist", "web"), { recursive: true });
  writeFileSync(join(src, "dist", "web", "index.html"), "<!doctype html><title>PPM</title>stand-in web UI\n");
  writeFileSync(join(work, "npmrc"), "");
  run(["npm", "pack", "--offline", "--ignore-scripts", "--pack-destination", out], src);

  // --- its dependency closure ---
  const lockText = run(["git", "-C", checkout, "show", `${tag}:bun.lock`]).toString();
  const lock = JSON.parse(lockText.replace(/,(\s*[}\]])/g, "$1"));
  const root = lock.workspaces[""];
  type Entry = [string, string, { dependencies?: Record<string, string>; optionalDependencies?: Record<string, string>; peerDependencies?: Record<string, string>; peerDependenciesMeta?: Record<string, { optional?: boolean }>; os?: string | string[]; cpu?: string | string[] }, string?];
  const packages: Record<string, Entry> = lock.packages;

  const resolveKey = (from: string, name: string): string | null => {
    // bun.lock nests a package that conflicts under its parent's key: "parent/name", "a/b/name", … then "name".
    const parts = from ? from.split("/") : [];
    for (let i = parts.length; i >= 0; i--) {
      const key = [...parts.slice(0, i), name].join("/");
      if (packages[key]) return key;
    }
    return null;
  };
  const platformOk = (meta: Entry[2]) => {
    const has = (v: string | string[] | undefined, want: string) => {
      if (!v || v === "none") return true;
      const list = Array.isArray(v) ? v : [v];
      if (list.some((x) => x === `!${want}`)) return false;
      const positive = list.filter((x) => !x.startsWith("!"));
      return positive.length === 0 || positive.includes(want) || positive.includes("any");
    };
    return has(meta.os, process.platform) && has(meta.cpu, process.arch);
  };

  const needed = new Map<string, { optional: boolean }>(); // key -> optional
  const queue: { key: string; optional: boolean }[] = [];
  const add = (from: string, deps: Record<string, string> | undefined, optional: boolean, peerMeta?: Entry[2]["peerDependenciesMeta"]) => {
    for (const name of Object.keys(deps ?? {})) {
      const key = resolveKey(from, name);
      const opt = optional || !!peerMeta?.[name]?.optional;
      if (!key) {
        if (!opt && !peerMeta) throw new Error(`bun.lock has no entry for ${name} (needed by ${from || "the release"})`);
        continue;
      }
      const seen = needed.get(key);
      if (seen && (seen.optional <= opt)) continue;
      needed.set(key, { optional: opt });
      queue.push({ key, optional: opt });
    }
  };
  add("", root.dependencies, false);
  add("", root.optionalDependencies, true);
  add("", root.peerDependencies, true, root.peerDependenciesMeta ?? {});
  while (queue.length) {
    const { key, optional } = queue.shift()!;
    const meta = packages[key][2] ?? {};
    add(key, meta.dependencies, optional);
    add(key, meta.optionalDependencies, true);
    add(key, meta.peerDependencies, optional, meta.peerDependenciesMeta ?? {});
  }

  // --- where each name@version sits on this machine ---
  const found = new Map<string, string>();
  const index = (dir: string, depth = 0) => {
    if (depth > 12 || !existsSync(dir)) return;
    for (const name of readdirSync(dir)) {
      if (name.startsWith(".")) continue;
      const p = join(dir, name);
      if (name.startsWith("@")) { index(p, depth); continue; }
      let pj: { name?: string; version?: string } | null = null;
      try { pj = JSON.parse(readFileSync(join(p, "package.json"), "utf8")); } catch { /* not a package */ }
      if (pj?.name && pj.version && !found.has(`${pj.name}@${pj.version}`)) found.set(`${pj.name}@${pj.version}`, p);
      if (existsSync(join(p, "node_modules"))) index(join(p, "node_modules"), depth + 1);
    }
  };
  index(join(checkout, "node_modules"));
  const cache = join(homedir(), ".bun", "install", "cache");
  if (existsSync(cache)) {
    const take = (dir: string, entry: string) => {
      const m = entry.match(/^(.+)@([^@]+)@@@\d+$/);
      if (!m) return;
      const full = dir === cache ? m[1] : `${dir.slice(cache.length + 1)}/${m[1]}`;
      const key = `${full}@${m[2]}`;
      if (!found.has(key) && existsSync(join(dir, entry, "package.json"))) found.set(key, join(dir, entry));
    };
    for (const e of readdirSync(cache)) {
      const p = join(cache, e);
      if (e.startsWith("@") && statSync(p).isDirectory()) for (const s of readdirSync(p)) take(p, s);
      else take(cache, e);
    }
  }

  let packed = 0;
  const skipped: string[] = [];
  const done = new Set<string>();
  for (const [key, { optional }] of needed) {
    const [spec, , meta] = packages[key];
    if (spec.includes("@workspace:") || spec.includes("@file:") || spec.includes("@link:")) continue;
    const at = spec.lastIndexOf("@");
    const name = spec.slice(0, at), version = spec.slice(at + 1);
    if (done.has(spec)) continue;
    done.add(spec);
    const dir = found.get(`${name}@${version}`);
    if (!dir) {
      if (optional || !platformOk(meta ?? {})) { skipped.push(spec); continue; }
      throw new Error(`${spec} is needed and is in neither ${checkout}/node_modules nor bun's cache`);
    }
    const file = join(out, `${name.replace("@", "").replace("/", "-")}-${version}.tgz`);
    // npm's tarball layout: everything under package/, the package's own node_modules left out.
    run(["tar", "-czf", file, "--exclude=./node_modules", "--transform=s,^\\.,package,", "-C", dir, "."]);
    packed++;
  }
  console.log(`packed ${tag} and ${packed} dependencies into ${out}; left out ${skipped.length} (other platforms / optional): ${skipped.slice(0, 8).join(", ")}${skipped.length > 8 ? ", …" : ""}`);
} finally {
  rmSync(work, { recursive: true, force: true });
}
