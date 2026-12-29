#!/usr/bin/env bun
// Measures memory_search against a fixed set of questions, through the real `ppm-server __memory__` child.
//
//   bun scripts/memory-eval.ts --binary <ppm-server> --home <scratch data home> --project <path> --questions <file.json> [--rows]
//
// `--home` holds a COPY of the notes (`memory/`) and of the local model (`memory-embed/`), never the live data home:
// the run writes an index and vectors into it. Questions: [{ "n": 1, "queries": { "en": "..." },
// "expect": [{ "id": "m-1", "marker": "text that answers it" }] | [] | null }]; `null` = the question has no answer,
// `[]` = it has one that no note in reach holds (counted, can never hit: see the printed ceiling).
import { spawn } from "node:child_process";
import { readFileSync, existsSync, readdirSync, mkdtempSync, realpathSync, rmSync } from "node:fs";
import { join, resolve } from "node:path";
import { homedir, tmpdir } from "node:os";
import { createInterface } from "node:readline";

const arg = (name: string) => {
  const i = process.argv.indexOf(`--${name}`);
  return i > 0 ? process.argv[i + 1] : undefined;
};
const need = (name: string) => {
  const v = arg(name);
  if (!v) throw new Error(`--${name} is required`);
  return v;
};
const binary = resolve(need("binary"));
const home = resolve(need("home"));
const project = need("project");
const questions = JSON.parse(readFileSync(need("questions"), "utf8"));
const real = (p: string) => (existsSync(p) ? realpathSync(p) : p);
for (const live of [".ppm", ".ppm-rs"].map((d) => real(join(homedir(), d)))) {
  if (real(home) === live || real(home).startsWith(live + "/")) throw new Error("--home must be a scratch copy");
}

const LIMIT = 5;
const WEAK_SHOWN = Number(arg("weak-shown") ?? 5);
const PAGE = 8000;

const childHome = mkdtempSync(join(tmpdir(), "memory-eval-"));
process.on("exit", () => rmSync(childHome, { recursive: true, force: true }));
const child = spawn(binary, ["__memory__"], {
  // The server refuses a data home that is also HOME.
  env: { PATH: process.env.PATH, HOME: childHome, PPM_RS_HOME: home },
  stdio: ["pipe", "pipe", "inherit"],
});
// Any exit before the table is printed is a failed run, a signal or an early clean exit included.
let finished = false;
child.on("exit", (code, signal) => {
  if (!finished) {
    console.error(`memory child ended early: code=${code} signal=${signal}`);
    process.exit(1);
  }
});
const waiting = new Map<number, (v: any) => void>();
let ready: () => void;
const started = new Promise<void>((r) => (ready = r));
createInterface({ input: child.stdout! }).on("line", (line) => {
  const m = JSON.parse(line);
  if (m.ready) return ready();
  if (m.id !== undefined) waiting.get(m.id)?.(m);
});
let seq = 0;
const call = (op: string, args: unknown) =>
  new Promise<any>((done, fail) => {
    const id = ++seq;
    waiting.set(id, (m) => (m.ok ? done(m.result) : fail(new Error(m.error))));
    child.stdin!.write(JSON.stringify({ id, op, args }) + "\n");
  });

await started;
await call("configure", { ai: { memory: { embedding: { source: "local" } } } });
await call("search", { projectPath: project, query: "warm", limit: 1, timeoutMs: 120_000 });
await call("kick", { key: null, await: true });

const bodyOf = (id: string) => {
  const root = join(home, "memory");
  const dirs = [join(root, "global"), ...readdirSync(join(root, "projects")).map((k) => join(root, "projects", k))];
  const file = dirs.map((d) => join(d, `${id}.md`)).find(existsSync);
  if (!file) return undefined;
  const text = readFileSync(file, "utf8");
  const close = text.startsWith("---") ? text.indexOf("\n---", 3) : -1;
  return close < 0 ? text : text.slice(text.indexOf("\n", close + 1) + 1);
};

const readable = (row: any, marker: string) => {
  const body = bodyOf(row.id);
  if (body === undefined) return false;
  // Every occurrence: a later page or passage may be the one returned.
  for (let at = body.indexOf(marker); at >= 0; at = body.indexOf(marker, at + 1)) {
    if (at + marker.length <= PAGE) return true;
    // With matching passages, the answer also counts when it is in the passage or on the page read from its position.
    if (row.offset !== undefined && at >= row.offset && at + marker.length <= row.offset + PAGE) return true;
  }
  return row.passage?.includes(marker) === true;
};

const totals: Record<string, { hit: number; of: number; quiet: number; none: number }> = {};
for (const q of questions) {
  for (const [column, query] of Object.entries(q.queries as Record<string, string>)) {
    const res = await call("search", { projectPath: project, query, limit: LIMIT, timeoutMs: 120_000 });
    if (res.mode !== "hybrid") throw new Error(`not hybrid: ${res.reason}`);
    const strong = res.results.filter((r: any) => r.strong);
    const shown = strong.length ? strong : res.results.slice(0, WEAK_SHOWN);
    const t = (totals[column] ??= { hit: 0, of: 0, quiet: 0, none: 0 });
    let verdict: string;
    if (q.expect) {
      t.of++;
      const rank = shown.findIndex((r: any) => q.expect.some((e: any) => e.id === r.id && readable(r, e.marker)));
      if (rank >= 0) t.hit++;
      verdict = rank >= 0 ? `hit@${rank + 1}${strong.length ? "" : " (weak)"}` : "miss";
    } else {
      t.none++;
      if (!strong.length) t.quiet++;
      verdict = strong.length ? `${strong.length} strong` : "quiet";
    }
    console.log(`Q${q.n} ${column}: ${verdict}`);
    if (process.argv.includes("--rows")) {
      for (const r of res.results) {
        const want = q.expect?.some((e: any) => e.id === r.id) ? "*" : " ";
        console.log(`   ${want} ${r.id} score=${r.score.toFixed(3)} strong=${r.strong} cov=${r.coverage.toFixed(3)} z=${r.z?.toFixed(2) ?? "-"}`);
      }
    }
  }
}
console.log("\ncolumn      answered  quiet-when-no-answer");
for (const [column, t] of Object.entries(totals)) console.log(`${column.padEnd(12)}${t.hit}/${t.of}      ${t.quiet}/${t.none}`);
const reachable = questions.filter((q: any) => q.expect?.length).length;
const answerable = questions.filter((q: any) => q.expect).length;
console.log(`ceiling: ${reachable}/${answerable} questions have a note that answers them`);
finished = true;
child.stdin!.end();
