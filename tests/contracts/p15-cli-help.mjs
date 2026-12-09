// Paired TS (76b70b9d1) == Rust contract for the CLI's help: `ppm`, `ppm help`, `ppm --help`, `ppm -h`,
// `ppm help <unknown>` / `help help` / `help --help` / `help -V`, and `ppm <family> --help` / `ppm help <family>`
// for every command the TS root help lists. Stdout, stderr (less the
// TS `[db] ` lines) and the exit code must be byte-identical.
//
// A family is pending while ppm-rs does not dispatch it yet; its row is then missing from the Rust root help, which
// is how this suite finds the pending ones (nothing is hard-coded). Pending families are listed, their own pages are
// not run (an unknown command would start a server), and the root help is compared with their rows taken out of
// the TS page. PPM_HELP_STRICT=1 fails the run while any family is pending (the final rc must run with it).
import { mkdirSync } from "node:fs";
import { dropRustOnlyHelp } from "./rust-only-help.mjs";

const STRICT = process.env.PPM_HELP_STRICT === "1";
const TIMEOUT_MS = 30_000;
const failures = [];
let passes = 0;
const check = (label, cond, detail) => {
  if (cond) { passes++; console.log("PASS " + label); return; }
  failures.push(label);
  console.log("FAIL " + label + (detail === undefined ? "" : "\n" + detail));
};

const homes = { ts: "/scratch/help-ts", rs: "/scratch/help-rs" };
for (const home of Object.values(homes)) mkdirSync(home, { recursive: true });

function run(side, args) {
  const cmd = side === "ts" ? ["/tools/bun", "/oracle/src/index.ts", ...args] : ["/tools/ppm", ...args];
  const r = Bun.spawnSync(cmd, {
    env: { PATH: "/tools:/usr/bin", HOME: "/scratch/home", SHELL: "/bin/bash", PPM_HOME: homes[side], PPM_RS_HOME: homes[side] },
    stdout: "pipe",
    stderr: "pipe",
    timeout: TIMEOUT_MS,
  });
  const stderr = r.stderr.toString().split("\n").filter((l) => !l.startsWith("[db] ")).join("\n");
  return { stdout: r.stdout.toString(), stderr, code: r.exitCode ?? `signal ${r.signalCode}` };
}

function firstDiff(a, b) {
  const x = a.split("\n"), y = b.split("\n");
  for (let i = 0; i < Math.max(x.length, y.length); i++) {
    if (x[i] !== y[i]) return `  line ${i + 1}\n    ts: ${JSON.stringify(x[i])}\n    rs: ${JSON.stringify(y[i])}`;
  }
  return "";
}

function same(label, ts, rs) {
  const bad = ["stdout", "stderr", "code"].filter((k) => ts[k] !== rs[k]);
  check(label, bad.length === 0,
    bad.map((k) => (k === "code" ? `  code ts=${ts.code} rs=${rs.code}` : `  ${k}:\n${firstDiff(ts[k], rs[k])}`)).join("\n"));
}

/** The command names of a root help page, in order ("help" excluded). */
function commandNames(page) {
  const lines = page.split("\n");
  const at = lines.indexOf("Commands:");
  return lines.slice(at + 1)
    .filter((l) => /^  \S/.test(l))
    .map((l) => l.trim().split(/\s+/)[0])
    .filter((n) => n !== "help");
}

/** The TS root page with the rows (and their wrapped continuation lines) of `names` taken out. */
function withoutRows(page, names) {
  const lines = page.split("\n");
  const out = [];
  let skipping = false;
  for (const l of lines) {
    if (/^  \S/.test(l)) skipping = names.includes(l.trim().split(/\s+/)[0]);
    else if (!/^ {3,}\S/.test(l)) skipping = false;
    if (!skipping) out.push(l);
  }
  return out.join("\n");
}

const rootTs = run("ts", ["--help"]);
const rootRs = run("rs", ["--help"]);
const tsNames = commandNames(rootTs.stdout);
const rsNames = new Set(commandNames(rootRs.stdout));
check("the TS root help lists its commands", tsNames.length > 40, rootTs.stdout);
const pending = tsNames.filter((n) => !rsNames.has(n));
const extra = [...rsNames].filter((n) => !tsNames.includes(n));
check("the Rust root help lists no command TS lacks", extra.length === 0, "  extra: " + extra.join(", "));

const strip = (r) => ({ ...r, stdout: withoutRows(r.stdout, pending), stderr: withoutRows(r.stderr, pending) });
for (const args of [[], ["help"], ["--help"], ["-h"], ["help", "no-such-command"], ["help", "help"], ["help", "--help"], ["help", "-V"]]) {
  const label = `ppm ${args.join(" ")}`.trim();
  const ts = run("ts", args);
  const rs = run("rs", args);
  same(`${label}: root help matches TS less the pending rows`, strip(ts), rs);
  if (STRICT) same(`${label}: root help matches TS`, ts, rs);
}

for (const name of tsNames) {
  if (pending.includes(name)) continue;
  // A family page drops the lines of commands and options only ppm-rs has (docs/deviations.md, ppm/85).
  const rsPage = (r) => ({ ...r, stdout: dropRustOnlyHelp(r.stdout, name) });
  same(`ppm ${name} --help`, run("ts", [name, "--help"]), rsPage(run("rs", [name, "--help"])));
  same(`ppm help ${name}`, run("ts", ["help", name]), rsPage(run("rs", ["help", name])));
}

console.log(`PENDING (${pending.length}, not dispatched by ppm-rs yet; root rows and pages not compared): ${pending.join(", ") || "none"}`);
if (STRICT) check("no family is pending", pending.length === 0, "  pending: " + pending.join(", "));
console.log(`SUMMARY p15-cli-help: ${passes} pass, ${failures.length} fail`);
if (failures.length) { console.log("FAILED:\n" + failures.join("\n")); process.exit(1); }
