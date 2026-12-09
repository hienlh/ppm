// Paired TS (b22b8718) == Rust contract for the command-line grammar of slice (d): every help
// page, usage error, `-V` and "Did you mean" hint of Commander (14.0.3) must come out of the Rust
// binary byte for byte (stdout, stderr and exit code), for every family declared in
// `ppm-server/src/cli/slice_d/`. Nothing here reaches a server: each case ends in Commander.
import { dropRustOnlyHelp, helpFamily } from "./rust-only-help.mjs";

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
  // `ppm notify feed` is Rust-only (docs/deviations.md): its line on the notify help page is left out of what is compared.
  const page = (t) => (side === "rs" ? dropRustOnlyHelp(strip(t), helpFamily(args)) : strip(t));
  return { exitCode, stdout: page(stdout), stderr: page(stderr) };
}

// The whole command tree of the families, as `ppm … --help` reaches it.
const GROUPS = {
  theme: ["get", "set", "list", "import", "remove", "rename"],
  ai: ["get", "set", "providers", "probe", "models"],
  keybindings: ["list", "set", "reset"],
  proxy: ["get", "set", "key"],
  settings: ["files", "query-audit", "trace"],
  notify: ["get", "set", "delay", "ntfy", "telegram", "push"],
  "telegram-bot": ["get", "set", "remove", "test"],
  ppmbot: ["get", "set", "token", "chats", "revoke", "connect"],
  mcp: ["list", "add", "edit", "remove", "import"],
  accounts: ["list", "add", "pick", "verify", "rename", "enable", "disable", "remove", "settings"],
  ext: ["install", "remove", "list", "enable", "disable", "run", "dev"],
  lsp: ["list", "install", "remove"],
  speech: ["status", "install", "remove", "learned"],
  vault: ["status", "lock"],
  teams: ["list", "delete"],
  "group-chat": ["list", "show", "create", "set", "members", "message", "stop", "resume", "delete"],
  jira: ["config", "watch", "results", "track"],
  cloud: ["login", "logout", "status", "devices", "link", "unlink", "alias"],
  forward: ["list", "start", "stop"],
  system: ["processes", "process", "kill", "signal", "resources", "services", "service"],
};
const NESTED = [
  ["proxy", "key", "generate"],
  ["settings", "files", "get"],
  ["settings", "files", "set"],
  ["settings", "query-audit", "get"],
  ["settings", "query-audit", "set"],
  ["settings", "query-audit", "clear"],
  ["settings", "trace", "set"],
  ["notify", "ntfy", "set"],
  ["notify", "ntfy", "remove"],
  ["notify", "ntfy", "test"],
  ["notify", "telegram", "chats"],
  ["notify", "telegram", "connect"],
  ["notify", "push", "test"],
  ["speech", "learned", "list"],
  ["speech", "learned", "remove"],
  ["speech", "learned", "restore"],
  ["group-chat", "members", "add"],
  ["group-chat", "members", "edit"],
  ["group-chat", "members", "remove"],
  ["jira", "config", "set"],
  ["jira", "config", "show"],
  ["jira", "config", "remove"],
  ["jira", "config", "test"],
  ["jira", "watch", "add"],
  ["jira", "watch", "list"],
  ["jira", "watch", "enable"],
  ["jira", "watch", "disable"],
  ["jira", "watch", "remove"],
  ["jira", "watch", "test"],
  ["jira", "watch", "pull"],
  ["jira", "results", "delete"],
  ["cloud", "alias", "set"],
  ["cloud", "alias", "get"],
  ["cloud", "alias", "remove"],
];

const cases = [];
for (const [group, subs] of Object.entries(GROUPS)) {
  cases.push([group, "--help"], [group, "-h"], [group], [group, "bogus"], [group, "-V"], [group, "--versoin"]);
  cases.push([group, "help"], [group, "help", "bogus"]);
  for (const sub of subs) {
    cases.push([group, sub, "--help"], [group, "help", sub], [group, sub, "-h", "--json"]);
    // `ext run` takes any option and runs: those cases would reach a server.
    if (!(group === "ext" && sub === "run")) cases.push([group, sub, "--jsno"], [group, sub, "-x"]);
  }
}
// `--` ends the options; with operands still missing, Commander refuses before any work.
cases.push(["theme", "set", "--"], ["theme", "remove", "--"], ["ai", "set", "--"], ["ai", "probe", "--"],
  ["keybindings", "set", "--"], ["proxy", "set", "--"], ["device-name", "--"]);
cases.push(["proxy", "key"], ["proxy", "key", "--help"], ["proxy", "key", "help"]);
for (const path of NESTED) {
  cases.push([...path, "--help"], [...path, "--nope"], [...path, "--help", "extra"]);
  // `extra` is a valid operand of `speech learned remove|restore <word>`: it would reach a server.
  // The same for jira's leaves that take one optional or required operand: `extra` runs the command
  // (the paired family6 suite covers those).
  const runsOnExtra =
    (path[0] === "speech" && path[1] === "learned" && path[2] !== "list") ||
    (path[0] === "jira" && !["add", "list"].includes(path[2]) && !(path[1] === "config" && path[2] === "set")) ||
    (path[0] === "cloud" && path[2] === "set");
  if (!runsOnExtra) cases.push([...path, "extra"]);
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
// Family 2: the groups below a group, missing and surplus operands, repeatable and required options.
cases.push(
  ["notify", "ntfy"], ["notify", "ntfy", "help"], ["notify", "ntfy", "help", "set"], ["notify", "ntfy", "bogus"],
  ["notify", "telegram"], ["notify", "telegram", "help"], ["notify", "telegram", "chat"],
  ["notify", "telegram", "remove", "--help"], ["notify", "telegram", "remove", "--nope"], ["notify", "telegram", "help", "remove"],
  ["notify", "push"], ["notify", "push", "help"], ["notify", "push", "tset"],
  ["notify", "set"], ["notify", "set", "done"], ["notify", "set", "done", "on", "x"],
  ["notify", "delay"], ["notify", "delay", "1", "2"], ["notify", "get", "x"], ["notify", "get", "--jsno"],
  ["notify", "ntfy", "set", "--server"], ["notify", "ntfy", "set", "--topic"], ["notify", "ntfy", "set", "--token"],
  ["notify", "ntfy", "set", "--tokenprompt"], ["notify", "ntfy", "set", "x"], ["notify", "ntfy", "remove", "x"],
  ["notify", "telegram", "remove"], ["notify", "telegram", "remove", "1", "2"], ["notify", "telegram", "connect", "--cancle"],
  ["notify", "push", "test", "--device"], ["notify", "push", "test", "--devise", "x"],
  ["telegram-bot", "set"], ["telegram-bot", "set", "extra"], ["telegram-bot", "set", "--token-prompt", "extra"],
  ["telegram-bot", "set", "--token"], ["telegram-bot", "get", "x"], ["telegram-bot", "remove", "x"],
  ["ppmbot", "set"], ["ppmbot", "set", "enabled"], ["ppmbot", "set", "a", "b", "c"], ["ppmbot", "revoke"],
  ["ppmbot", "revoke", "1", "2"], ["ppmbot", "token", "--remov"], ["ppmbot", "token", "x"],
  ["ppmbot", "connect", "--cancle"], ["ppmbot", "chats", "x"], ["ppmbot", "get", "--jsno"],
  ["mcp", "add"], ["mcp", "add", "a", "b"], ["mcp", "add", "a", "--arg"], ["mcp", "add", "a", "--command"],
  ["mcp", "add", "a", "--url"], ["mcp", "add", "a", "--type"], ["mcp", "add", "a", "--env"], ["mcp", "add", "a", "--header"],
  ["mcp", "add", "a", "--unset-env", "X"], ["mcp", "add", "a", "--comand", "x"], ["mcp", "add", "a", "--arg=x", "--help"],
  ["mcp", "edit"], ["mcp", "edit", "a", "b"], ["mcp", "edit", "a", "--unset-env"], ["mcp", "edit", "a", "--unset-header"],
  ["mcp", "edit", "a", "--unset-envs", "x"], ["mcp", "remove"], ["mcp", "remove", "a", "b"], ["mcp", "import", "a", "b"],
  ["mcp", "list", "x"], ["mcp", "list", "--jsno"],
  ["accounts", "verify"], ["accounts", "verify", "a", "b"], ["accounts", "rename"], ["accounts", "rename", "a"],
  ["accounts", "rename", "a", "b", "c"], ["accounts", "enable"], ["accounts", "enable", "a", "b"], ["accounts", "disable"],
  ["accounts", "remove"], ["accounts", "remove", "a", "b"], ["accounts", "remove", "a", "--ys"], ["accounts", "add", "x"],
  ["accounts", "pick", "--provider"], ["accounts", "pick", "x"], ["accounts", "list", "--provider"],
  ["accounts", "settings", "--strategy"], ["accounts", "settings", "--max-retry"], ["accounts", "settings", "--cooldown"],
  ["accounts", "settings", "--max-retries", "1"], ["accounts", "settings", "x"],
  ["notify", "set", "--"], ["ppmbot", "set", "--"], ["mcp", "add", "--"], ["accounts", "verify", "--"],
);

// Family 3: operands of the extension commands, and the only `ext run` cases Commander answers.
cases.push(
  ["ext", "install"], ["ext", "install", "a", "b"], ["ext", "remove"], ["ext", "remove", "a", "b"],
  ["ext", "enable"], ["ext", "enable", "a", "b"], ["ext", "disable"], ["ext", "disable", "a", "b"],
  ["ext", "dev"], ["ext", "dev", "a", "b"], ["ext", "list", "x"], ["ext", "list", "--jsno"],
  ["ext", "run", "--help"], ["ext", "run", "-h"], ["ext", "run", "x", "--help"], ["ext", "run", "x", "-h"],
  ["ext", "run", "--json", "--help"], ["ext", "run", "--timeout", "5", "-h"], ["ext", "run", "--timeout", "--help"],
  ["ext", "run", "--timeout=5", "--help"], ["ext", "run", "-x", "--help"],
  ["ext", "help", "run"], ["ext", "help", "install"],
  ["ext", "bogus"], ["ext", "runn"], ["ext", "-V"], ["ext", "--versoin"],
);

// Family 4: operands and options of lsp, speech and vault, and the group below `speech`.
cases.push(
  ["lsp", "install"], ["lsp", "install", "a", "b"], ["lsp", "install", "a", "-p"], ["lsp", "install", "a", "--project"],
  ["lsp", "install", "a", "--projct", "x"], ["lsp", "install", "--help", "a"], ["lsp", "remove"], ["lsp", "remove", "a", "b"],
  ["lsp", "list", "x"], ["lsp", "list", "--jsno"],
  ["speech", "status", "x"], ["speech", "status", "--jsno"], ["speech", "install", "x"], ["speech", "install", "--model"],
  ["speech", "install", "--modle", "x"], ["speech", "remove", "x"], ["speech", "remove", "--force"],
  ["speech", "learned"], ["speech", "learned", "help"], ["speech", "learned", "help", "list"], ["speech", "learned", "lst"],
  ["speech", "learned", "list", "x"], ["speech", "learned", "list", "--project"], ["speech", "learned", "list", "--projet", "x"],
  ["speech", "learned", "remove"], ["speech", "learned", "remove", "a", "b"], ["speech", "learned", "remove", "a", "--project"],
  ["speech", "learned", "restore"], ["speech", "learned", "restore", "a", "b"], ["speech", "learned", "restore", "--"],
  ["speech", "learned", "--help", "x"], ["speech", "learned", "-V"],
  ["vault", "status", "x"], ["vault", "status", "--jsno"], ["vault", "lock", "x"], ["vault", "lock", "--now"],
  ["lsp", "install", "--"], ["lsp", "remove", "--"],
);

// Family 5: operands and options of teams and group-chat, and the group below `group-chat`.
cases.push(
  ["teams", "list", "x"], ["teams", "list", "--jsno"], ["teams", "delete"], ["teams", "delete", "a", "b"],
  ["teams", "delete", "--"],
  ["group-chat", "list", "x"], ["group-chat", "list", "-p"], ["group-chat", "list", "--projct", "x"],
  ["group-chat", "show"], ["group-chat", "show", "a", "b"], ["group-chat", "show", "--jsno", "a"],
  ["group-chat", "create"], ["group-chat", "create", "a"], ["group-chat", "create", "--leader", "x"],
  ["group-chat", "create", "a", "b", "--leader", "x"], ["group-chat", "create", "a", "--leader"],
  ["group-chat", "create", "a", "--leadr", "x"], ["group-chat", "create", "a", "--leader", "x", "--member"],
  ["group-chat", "create", "a", "--leader", "x", "--max-turns"], ["group-chat", "create", "--help", "a"],
  ["group-chat", "set"], ["group-chat", "set", "a"], ["group-chat", "set", "a", "b"], ["group-chat", "set", "a", "--max-turns"],
  ["group-chat", "set", "a", "--max-turn", "5"],
  ["group-chat", "members"], ["group-chat", "members", "help"], ["group-chat", "members", "help", "add"],
  ["group-chat", "members", "bogus"], ["group-chat", "members", "-V"],
  ["group-chat", "members", "add"], ["group-chat", "members", "add", "a"], ["group-chat", "members", "add", "a", "b", "c"],
  ["group-chat", "members", "add", "a", "b", "--persona"], ["group-chat", "members", "add", "a", "b", "--leder"],
  ["group-chat", "members", "add", "a", "b", "--color"], ["group-chat", "members", "add", "a", "b", "--model"],
  ["group-chat", "members", "edit", "a"], ["group-chat", "members", "edit", "a", "b", "c"],
  ["group-chat", "members", "edit", "a", "b", "--name"], ["group-chat", "members", "edit", "a", "b", "--nme", "x"],
  ["group-chat", "members", "remove"], ["group-chat", "members", "remove", "a"], ["group-chat", "members", "remove", "a", "b", "c"],
  ["group-chat", "message"], ["group-chat", "message", "a"], ["group-chat", "message", "a", "b", "c"],
  ["group-chat", "stop"], ["group-chat", "stop", "a", "b"], ["group-chat", "resume"], ["group-chat", "resume", "a", "b"],
  ["group-chat", "delete"], ["group-chat", "delete", "a", "b"],
  ["group-chat", "create", "--"], ["group-chat", "message", "--"], ["group-chat", "members", "add", "--"],
);

// Family 6: jira. `results` has an action of its own and a sub-command; `--token` is hidden.
cases.push(
  ["jira", "config"], ["jira", "config", "bogus"], ["jira", "config", "help", "set"],
  ["jira", "config", "set"], ["jira", "config", "set", "a"], ["jira", "config", "set", "a", "--url", "u"],
  ["jira", "config", "set", "a", "--url", "u", "--email"], ["jira", "config", "set", "a", "--url", "u", "--email", "e", "--tokn"],
  ["jira", "config", "set", "a", "--url", "u", "--email", "e", "--token-promt"], ["jira", "config", "set", "a", "b", "--url", "u", "--email", "e"],
  ["jira", "config", "set", "--help"], ["jira", "config", "show"], ["jira", "config", "show", "a", "b"],
  ["jira", "config", "remove"], ["jira", "config", "test"], ["jira", "config", "test", "a", "b"],
  ["jira", "watch"], ["jira", "watch", "bogus"], ["jira", "watch", "add"], ["jira", "watch", "add", "--config", "1"],
  ["jira", "watch", "add", "--config", "1", "--name", "n"], ["jira", "watch", "add", "--config", "1", "--name", "n", "--jql"],
  ["jira", "watch", "add", "--config", "1", "--name", "n", "--jql", "j", "--interval"],
  ["jira", "watch", "add", "--config", "1", "--name", "n", "--jql", "j", "--mod", "notify"],
  ["jira", "watch", "add", "x", "--config", "1", "--name", "n", "--jql", "j"], ["jira", "watch", "add", "--help"],
  ["jira", "watch", "list", "x"], ["jira", "watch", "list", "--config"], ["jira", "watch", "list", "--jsno"],
  ["jira", "watch", "enable"], ["jira", "watch", "enable", "1", "2"], ["jira", "watch", "disable"], ["jira", "watch", "remove"],
  ["jira", "watch", "test"], ["jira", "watch", "test", "1", "2"], ["jira", "watch", "pull", "1", "2"],
  ["jira", "results", "bogus", "x"], ["jira", "results", "--help"], ["jira", "results", "--watcher"], ["jira", "results", "--status"],
  ["jira", "results", "--wacher", "1"], ["jira", "results", "help"], ["jira", "results", "help", "delete"],
  ["jira", "results", "delete"], ["jira", "results", "delete", "1", "2"], ["jira", "results", "delete", "--"],
  ["jira", "track"], ["jira", "track", "NX-1"], ["jira", "track", "NX-1", "--config"], ["jira", "track", "a", "b", "--config", "1"],
  ["jira", "track", "NX-1", "--confg", "1"],
  ["jira", "config", "set", "--"], ["jira", "watch", "add", "--"], ["jira", "track", "--"],
);

// cloud and forward: missing and surplus operands, option values that look like options. Nothing
// here gets as far as a request (the paired p15-cli-d-net suite covers those).
cases.push(
  ["cloud", "alias"], ["cloud", "alias", "bogus"], ["cloud", "alias", "help"], ["cloud", "alias", "help", "set"],
  ["cloud", "alias", "-V"], ["cloud", "alias", "set"], ["cloud", "alias", "set", "a", "b"], ["cloud", "alias", "set", "--"],
  ["cloud", "login", "--url"], ["cloud", "login", "x"], ["cloud", "login", "--device-code=1"], ["cloud", "login", "--devicecode"],
  ["cloud", "link", "--name"], ["cloud", "link", "a"], ["cloud", "link", "--nam", "x"], ["cloud", "status", "a"],
  ["cloud", "devices", "a"], ["cloud", "logout", "a"], ["cloud", "unlink", "a"], ["cloud", "status", "--json=1"],
  ["forward", "start"], ["forward", "start", "1", "2"], ["forward", "start", "1", "--via"], ["forward", "start", "1", "--vi", "x"],
  ["forward", "start", "--"], ["forward", "stop"], ["forward", "stop", "1", "2"], ["forward", "stop", "--"],
  ["forward", "list", "a"], ["forward", "list", "--json=1"],
);

// Family 6b: system. Operands are checked before any request; a complete command with no server
// says the Task Manager lives in the running PPM (the paired family6b suite covers the live side).
cases.push(
  ["system", "processes", "x"], ["system", "processes", "--sort"], ["system", "processes", "-n"], ["system", "processes", "--limit"],
  ["system", "processes", "--filter"], ["system", "processes", "--srt", "cpu"], ["system", "processes", "-n", "5", "--json", "extra"],
  ["system", "process"], ["system", "process", "1", "2"], ["system", "process", "--json"],
  ["system", "kill"], ["system", "kill", "1", "2"], ["system", "kill", "1", "--expect-name"], ["system", "kill", "1", "--forse"],
  ["system", "signal"], ["system", "signal", "1"], ["system", "signal", "1", "TERM", "extra"], ["system", "signal", "1", "TERM", "--expect-name"],
  ["system", "resources", "x"], ["system", "resources", "--jsno"],
  ["system", "services", "x"], ["system", "services", "--filter"], ["system", "services", "--usr"],
  ["system", "service"], ["system", "service", "a", "b", "c"], ["system", "service", "--log"],
  ["system", "help", "kill"], ["system", "help", "service"], ["system", "kill", "--help", "1"],
  ["system", "kill", "--"], ["system", "signal", "--"], ["system", "process", "--"],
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

// `ppm notify feed` is Rust-only (ppm/85, docs/deviations.md): the reference has no such command.
{
  const one = (label, ok, detail) => {
    if (ok) { passed++; console.log(`PASS ${label}`); } else { failed++; console.error(`FAIL ${label}`); console.error(JSON.stringify(detail, null, 2)); }
  };
  const ts = await runCli("ts", ["notify", "feed"]);
  one("the reference has no `notify feed`", ts.exitCode !== 0 && /unknown command 'feed'/.test(ts.stderr), ts);
  const rs = await runCli("rs", ["notify", "feed"]);
  one("`notify feed` with nothing sent says so", rs.exitCode === 0 && rs.stdout.includes("No notifications."), rs);
  const json = await runCli("rs", ["notify", "feed", "--json"]);
  one("`notify feed --json` prints an empty list", json.exitCode === 0 && json.stdout.trim() === "[]", json);
  const bad = await runCli("rs", ["notify", "feed", "--limit", "201"]);
  one("`notify feed --limit 201` is refused", bad.exitCode === 1 && bad.stderr.includes("--limit takes a whole number from 1 to 200"), bad);
}

console.log(`\n${passed} passed, ${failed} failed`);
process.exit(failed === 0 ? 0 : 1);
