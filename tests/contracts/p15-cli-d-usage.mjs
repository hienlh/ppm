// Paired TS (b22b8718) == Rust contract for the command-line grammar of slice (d): every help
// page, usage error, `-V` and "Did you mean" hint of Commander (14.0.3) must come out of the Rust
// binary byte for byte (stdout, stderr and exit code), for every family declared in
// `ppm-server/src/cli/slice_d/`. Nothing here reaches a server: each case ends in Commander.
const ANSI_RE = /\x1b\[[0-9;]*m/g;
const strip = (s) => String(s ?? "").replace(ANSI_RE, "");

let passed = 0;
let failed = 0;

function baseEnv() {
  return {
    PATH: process.env.PATH || "/tools:/usr/bin",
    HOME: process.env.HOME || "/scratch/home",
    SHELL: "/bin/bash",
    PPM_HOME: process.env.PPM_HOME || "/scratch/reference",
    PPM_RS_HOME: process.env.PPM_RS_HOME || "/scratch/rust",
  };
}

async function runCli(side, args) {
  const cmd = side === "ts" ? ["/tools/bun", "/oracle/src/index.ts", ...args] : ["/tools/ppm-server", ...args];
  const proc = Bun.spawn(cmd, { env: baseEnv(), stdin: "ignore", stdout: "pipe", stderr: "pipe" });
  const [stdout, stderr, exitCode] = await Promise.all([
    new Response(proc.stdout).text(),
    new Response(proc.stderr).text(),
    proc.exited,
  ]);
  return { exitCode, stdout: strip(stdout), stderr: strip(stderr) };
}

// The whole command tree of the families, as `ppm … --help` reaches it.
const GROUPS = {
  theme: ["get", "set", "list", "import", "remove", "rename"],
  ai: ["get", "set", "providers", "probe", "models"],
  keybindings: ["list", "set", "reset"],
  proxy: ["get", "set", "key"],
  settings: ["files", "query-audit", "trace"],
};
const NESTED = [
  ["proxy", "key", "generate"],
  ["settings", "files", "get"],
  ["settings", "files", "set"],
  ["settings", "query-audit", "get"],
  ["settings", "query-audit", "set"],
  ["settings", "query-audit", "clear"],
  ["settings", "trace", "set"],
];

const cases = [];
for (const [group, subs] of Object.entries(GROUPS)) {
  cases.push([group, "--help"], [group, "-h"], [group], [group, "bogus"], [group, "-V"], [group, "--versoin"]);
  cases.push([group, "help"], [group, "help", "bogus"]);
  for (const sub of subs) {
    cases.push([group, sub, "--help"], [group, "help", sub], [group, sub, "-h", "--json"]);
    cases.push([group, sub, "--jsno"], [group, sub, "-x"]);
  }
}
// `--` ends the options; with operands still missing, Commander refuses before any work.
cases.push(["theme", "set", "--"], ["theme", "remove", "--"], ["ai", "set", "--"], ["ai", "probe", "--"],
  ["keybindings", "set", "--"], ["proxy", "set", "--"], ["device-name", "--"]);
cases.push(["proxy", "key"], ["proxy", "key", "--help"], ["proxy", "key", "help"]);
for (const path of NESTED) {
  cases.push([...path, "--help"], [...path, "--nope"], [...path, "extra"], [...path, "--help", "extra"]);
}
cases.push(["device-name"], ["device-name", "--help"], ["device-name", "a", "b"], ["device-name", "--bad"]);
// Missing and surplus operands, operand-less options, option values that look like options.
cases.push(
  ["theme", "set"], ["theme", "set", "a", "b"], ["theme", "set", "aurora", "--mode"],
  ["theme", "set", "--mode"], ["theme", "import"], ["theme", "import", "a", "b"],
  ["theme", "remove"], ["theme", "remove", "a", "b"], ["theme", "rename"], ["theme", "rename", "a"],
  ["theme", "rename", "a", "b", "c"], ["theme", "get", "x"], ["theme", "list", "x"],
  ["ai", "get", "a", "b"], ["ai", "set"], ["ai", "set", "a"], ["ai", "set", "a", "b", "c"],
  ["ai", "probe"], ["ai", "models"], ["ai", "models", "a", "b"], ["ai", "providers", "x"],
  ["keybindings", "set"], ["keybindings", "set", "a"], ["keybindings", "reset", "a", "b"],
  ["proxy", "set"], ["proxy", "set", "enabled"], ["proxy", "get", "--revael"], ["proxy", "get", "--reveal=1"],
  ["settings", "files", "set", "--exclude"], ["settings", "files", "set", "--use-ignore-files"],
  ["settings", "files", "set", "--use-ignore"], ["settings", "files", "set", "--exclude-search", "x"],
  ["settings", "query-audit", "set", "--retention-days"], ["settings", "query-audit", "set", "--retention"],
  ["settings", "trace", "set", "--max-size-mb"], ["settings", "trace", "set", "--max-size"],
  ["settings", "files"], ["settings", "files", "bogus"], ["settings", "files", "gett"],
  ["settings", "query-audit"], ["settings", "trace"], ["settings", "trace", "get"],
  ["-V", "theme"], ["theme", "get", "-V"], ["theme", "get", "--version"],
);

for (const args of cases) {
  const [ts, rs] = await Promise.all([runCli("ts", args), runCli("rs", args)]);
  const ok = ts.exitCode === rs.exitCode && ts.stdout === rs.stdout && ts.stderr === rs.stderr;
  if (ok) {
    passed++;
    console.log(`PASS ppm ${args.join(" ")}`);
  } else {
    failed++;
    console.error(`FAIL ppm ${args.join(" ")}`);
    console.error(JSON.stringify({ ts, rs }, null, 2));
  }
}

console.log(`\n${passed} passed, ${failed} failed`);
process.exit(failed === 0 ? 0 : 1);
