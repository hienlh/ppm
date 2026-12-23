#!/usr/bin/env bun
// For npm-selfheal-e2e.sh: takes a packed main package (`hienlh-ppm-<version>.tgz`, as scripts/npm-packages.ts packed
// it for some release) and packs it again with this checkout's launchers (`writeLaunchers`: bin/ppm.js, the TS entry
// files and the self-heal), so the e2e runs today's launcher code without building a Rust binary or the app bundles.
// The platforms the launchers know are the package's own optionalDependencies, as for the release.
//
//   bun tests/packaging/selfheal-repack-main.ts <main .tgz> <out dir>
import { mkdirSync, mkdtempSync, readFileSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { PLATFORMS, writeLaunchers, type Platform } from "../../scripts/npm-packages.ts";

const [tgz, outArg] = process.argv.slice(2);
if (!tgz || !outArg) {
  console.error("usage: selfheal-repack-main.ts <main .tgz> <out dir>");
  process.exit(2);
}
const out = resolve(outArg);
const work = mkdtempSync(join(tmpdir(), "selfheal-repack-"));
const run = (cmd: string[], cwd?: string) => {
  const r = Bun.spawnSync(cmd, { cwd, stdout: "pipe", stderr: "pipe" });
  if (r.exitCode !== 0) throw new Error(`${cmd.join(" ")} failed:\n${r.stderr.toString()}`);
  return r.stdout.toString();
};
run(["tar", "-xzf", resolve(tgz), "-C", work]);
const pkgDir = join(work, "package");
const manifest = JSON.parse(readFileSync(join(pkgDir, "package.json"), "utf8"));
const platforms = Object.keys(manifest.optionalDependencies ?? {})
  .map((dep) => dep.slice(manifest.name.length + 1))
  .filter((p): p is Platform => p in PLATFORMS);
writeLaunchers(pkgDir, manifest.name, manifest.version, platforms);
mkdirSync(out, { recursive: true });
const userconfig = join(work, ".npmrc-empty");
writeFileSync(userconfig, "");
const r = Bun.spawnSync(["npm", "pack", "--offline", "--ignore-scripts", "--json", "--pack-destination", out], {
  cwd: pkgDir,
  env: { ...process.env, NPM_CONFIG_USERCONFIG: userconfig },
  stdout: "pipe",
  stderr: "pipe",
});
if (r.exitCode !== 0) throw new Error(`npm pack failed:\n${r.stderr.toString()}`);
const [info] = JSON.parse(r.stdout.toString());
console.log(`repacked ${manifest.name}@${manifest.version} (launchers for ${platforms.join(", ")}): ${join(out, info.filename)}`);
