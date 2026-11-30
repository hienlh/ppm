/**
 * `**​/X` used to compile to `(^|.*​/)X(/|$)`. The test is unanchored, so `(^|/)X(/|$)` matches the
 * same paths, without the backtracking over the whole path that made the regex ~8x the cost of a
 * file index walk. This compares `matchesGlob` with the old regex over every pattern shape.
 */
import { describe, it, expect } from "bun:test";
import { matchesGlob } from "../../../src/services/file-glob.ts";

/** `globPatternToRegex` as it was before the change, verbatim apart from the cache. */
function oldGlobRegex(pattern: string): RegExp {
  let p = pattern.split("\\").join("/");
  if (p.startsWith("./")) p = p.slice(2);
  const hasStarstarPrefix = p.startsWith("**/");
  if (hasStarstarPrefix) p = p.slice(3);
  const escaped = p
    .replace(/[.+^${}()|[\]]/g, "\\$&")
    .replace(/\*\*/g, "\x00")
    .replace(/\*/g, "[^/]*")
    .replace(/\x00/g, ".*")
    .replace(/\?/g, "[^/]");
  if (hasStarstarPrefix) return new RegExp(`(^|.*/)${escaped}(/|$)`);
  if (p.includes("/")) return new RegExp(`^${escaped}(/|$)`);
  return new RegExp(`(^|/)${escaped}(/|$)`);
}

const PATTERNS = [
  // **/X
  "**/.git", "**/node_modules", "**/dist", "**/.next", "**/*.log", "**/?.md", "**/a?c", "**/.*",
  "**/a/b", "**/a/**/c", "**/**/x", "**/src/*.ts", "**/(x)", "**/a+b", "**/$x", "**/[a]",
  // X/Y
  "src/*.ts", "src/**", "a/b", "a/**/c", "./build", "./a/b", "a\\b", "**",
  // *.ext and ?
  "*.ext", "*.log", "?.md", "a?c", "*", "?", ".git", "node_modules", "x.y.z",
];

const PATHS = [
  "", ".git", "a", "x", "a/b", "a/b/c", "a/x/b", "src/.git", "src/.git/HEAD", "deep/src/.git", "dotgit.txt",
  ".git.lock", ".gitignore", "x.git", "node_modules", "pkg/node_modules/lib/index.js", "my_node_modules",
  "dist", "dist/app.js", "src/dist", "distribution", ".next/cache", "build", "build/out", "src/build",
  "app.log", "logs/app.log", "app.log.1", "a.md", "ab.md", "docs/a.md", "abc", "a/abc", "abcd",
  "a/c", "a/b/c", "x/a/b", "x/a/y/z/c", "src/x.ts", "src/x/y.ts", "lib/src/x.ts", "x", "x/y", "q/x",
  "(x)", "dir/(x)/y", "a+b", "aab", "$x", "dir/$x", "[a]", "a", "a/x.ext", "x.ext", "x.ext/y",
  "x.y.z", "dir/x.y.z", "xay.z", "a\\b", "a/b\\c", "a\nb/.git", "a/b\n/.git", "\n.git", ".hidden",
  "src/.hidden/x", "a//b", "/a/b", "a/b/", "//.git", "a/./b",
];

/** Paths built from the patterns' own pieces, so near-misses are plentiful. */
function randomPaths(count: number): string[] {
  const parts = ["a", "b", "c", "x", ".git", "src", "node_modules", "a.md", "x.log", "abc", "(x)", "a+b", ".", "", "a\nb"];
  let seed = 0x2f6b;
  const next = () => (seed = (seed * 1103515245 + 12345) & 0x7fffffff) % parts.length;
  const out: string[] = [];
  for (let i = 0; i < count; i++) {
    const depth = 1 + (next() % 5);
    out.push(Array.from({ length: depth }, () => parts[next()]).join("/"));
  }
  return out;
}

describe("matchesGlob against the old regexes", () => {
  it("matches exactly the same paths for every pattern shape", () => {
    const mismatches: string[] = [];
    for (const pattern of PATTERNS) {
      const old = oldGlobRegex(pattern);
      for (const path of [...PATHS, ...randomPaths(2_000)]) {
        // `matchesGlob` turns `\` into `/` before testing, as it always did.
        if (old.test(path.split("\\").join("/")) !== matchesGlob(path, [pattern])) mismatches.push(`${pattern} on ${JSON.stringify(path)}`);
      }
    }
    expect(mismatches).toEqual([]);
  });

  it("no longer backtracks over a long path", () => {
    const path = `${"segment/".repeat(400)}file.ts`;
    const started = performance.now();
    for (let i = 0; i < 200; i++) matchesGlob(path, ["**/.git", "**/node_modules", "**/dist"]);
    // Measured for one `**/.git` × 600: old 1,730 ms, new 0.2 ms. The bound leaves room for a slow machine.
    expect(performance.now() - started).toBeLessThan(500);
  });
});
