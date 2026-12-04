// Paired TS (76b70b9d1) == Rust contract for the p15-cli-d `cloud` and `forward` families.
// Every case runs the same command through both binaries and compares exit code, stdout and stderr
// (minus the per-binary "→ …" / "[config]" notices, the database's file name and the side's own
// home directory), and the requests each side made to the fake PPM Cloud.
//
// Nothing here reaches a real service: PPM Cloud is a Bun.serve peer inside this sandbox (device
// code and browser sign-in, the device registry, aliases, token refresh), `xdg-open` is a script
// that only records the address it was given, and forwards run the fake cloudflared and tailscale
// (no tunnel, DNS or account is ever made). The sides run one after the other, each against a
// fresh peer state, so the peer's logs compare line for line.
import { mkdirSync, writeFileSync, readFileSync, existsSync, chmodSync, copyFileSync, rmSync, unlinkSync } from "node:fs";
import { join } from "node:path";

const PORTS = {
  ts: Number(process.env.PPM_TS_PORT || 8485),
  rs: Number(process.env.PPM_RS_PORT || 8483),
};
const HOMES = {
  ts: process.env.PPM_HOME || "/scratch/reference",
  rs: process.env.PPM_RS_HOME || "/scratch/rust",
};
const SIDES = ["ts", "rs"];
const HOME = process.env.HOME || "/scratch/home";
const BIN = "/scratch/net-bin";
const TS_STATES = { ts: "/scratch/fake-ts-ts", rs: "/scratch/fake-ts-rs" };
const XDG_LOGS = { ts: "/scratch/xdg-open-ts.log", rs: "/scratch/xdg-open-rs.log" };
const ANSI_RE = /\x1b\[[0-9;]*m/g;
const strip = (s) => String(s ?? "").replace(ANSI_RE, "");
// The banner names each binary's own version (76b70b9d1 is a 0.27 beta; the Rust port keeps b22b8718's).
const normalize = (s) =>
  s
    .replaceAll("ppm-rs.db", "ppm.db")
    .replaceAll(HOMES.ts, "<home>")
    .replaceAll(HOMES.rs, "<home>")
    .replace(/^  PPM v\S+$/m, "  PPM v<version>");
const quiet = (s) =>
  normalize(
    strip(s)
      .split("\n")
      .filter((l) => !l.startsWith("→ ") && !/^\[[a-z][a-z0-9-]*\] /.test(l))
      .join("\n"),
  );

let passed = 0;
let failed = 0;
function check(label, ok, detail) {
  if (ok) {
    passed++;
    console.log(`PASS ${label}`);
  } else {
    failed++;
    console.error(`FAIL ${label}`, detail === undefined ? "" : JSON.stringify(detail, null, 1));
  }
}

// ---------------------------------------------------------------------------------------------
// The fakes on PATH: tailscale (state per side) and an xdg-open that records what it was asked to
// open, so the browser sign-in can be completed by this script.
// ---------------------------------------------------------------------------------------------
mkdirSync(BIN, { recursive: true });
copyFileSync("/contracts/fake-tailscale.sh", join(BIN, "tailscale"));
chmodSync(join(BIN, "tailscale"), 0o755);
writeFileSync(join(BIN, "xdg-open"), '#!/bin/sh\nprintf \'%s\\n\' "$1" >> "$XDG_OPEN_LOG"\n');
chmodSync(join(BIN, "xdg-open"), 0o755);
for (const side of SIDES) {
  const binDir = join(HOMES[side], "bin");
  mkdirSync(binDir, { recursive: true });
  copyFileSync("/contracts/fake-cloudflared.sh", join(binDir, "cloudflared"));
  chmodSync(join(binDir, "cloudflared"), 0o755);
  mkdirSync(TS_STATES[side], { recursive: true });
}

function baseEnv(side, extra = {}) {
  return {
    PATH: `${BIN}:${process.env.PATH || "/tools:/usr/bin"}`,
    HOME,
    SHELL: "/bin/bash",
    TZ: "UTC",
    PPM_HOME: HOMES.ts,
    PPM_RS_HOME: HOMES.rs,
    FAKE_TS_STATE: TS_STATES[side],
    XDG_OPEN_LOG: XDG_LOGS[side],
    ...extra,
  };
}

function command(side, args) {
  return side === "ts" ? ["/tools/bun", "/oracle/src/index.ts", ...args] : ["/tools/ppm-server", ...args];
}

function spawnCli(side, args, extraEnv = {}) {
  return Bun.spawn(command(side, args), {
    env: baseEnv(side, extraEnv),
    stdin: "ignore",
    stdout: "pipe",
    stderr: "pipe",
  });
}

async function collect(proc, raw = null) {
  const [stdout, stderr, exitCode] = await Promise.all([
    new Response(proc.stdout).text(),
    new Response(proc.stderr).text(),
    proc.exited,
  ]);
  if (raw) raw.stderr = stderr;
  return { exitCode, stdout: normalize(strip(stdout)), stderr: quiet(stderr) };
}

const runCli = (side, args, extraEnv = {}) => collect(spawnCli(side, args, extraEnv));

async function waitFor(fn, timeoutMs = 10_000, stepMs = 100) {
  const deadline = Date.now() + timeoutMs;
  while (Date.now() < deadline) {
    try {
      const v = await fn();
      if (v) return v;
    } catch {}
    await Bun.sleep(stepMs);
  }
  return null;
}

function startLiveServer(side, port) {
  return Bun.spawn(command(side, ["__serve__", String(port), "127.0.0.1"]), {
    env: baseEnv(side, { PPM_RS_WEB_DIST: "/scratch/web" }),
    cwd: side === "rs" ? "/app" : undefined,
    stdin: "ignore",
    stdout: "ignore",
    stderr: "pipe",
  });
}

// ---------------------------------------------------------------------------------------------
// The fake PPM Cloud. `modes` steers each endpoint; `log` is what the side under test asked.
// ---------------------------------------------------------------------------------------------
const DEVICE_ID = "dev-0123456789abcdef";
const cloud = { log: [], modes: {}, polls: 0, slug: null, listed401: false };
function resetCloud() {
  cloud.log = [];
  cloud.modes = {};
  cloud.polls = 0;
  cloud.slug = null;
  cloud.listed401 = false;
}
const json = (body, status = 200) => Response.json(body, { status });
const DEVICES = [
  { name: "Box 😀", computedStatus: "online", tunnelUrl: "https://box.trycloudflare.com", lastHeartbeat: "2026-12-01T09:05:07.000Z", version: "0.27.0" },
  { name: "Old laptop", computedStatus: "offline", tunnelUrl: null, lastHeartbeat: null, version: "" },
  { name: "Evening", computedStatus: "offline", lastHeartbeat: "2026-11-30T21:00:00.000Z" },
];
const peer = Bun.serve({
  hostname: "127.0.0.1",
  port: 0,
  async fetch(req) {
    const url = new URL(req.url);
    const text = await req.text();
    let body = text;
    try {
      const parsed = JSON.parse(text);
      if (parsed && typeof parsed === "object") {
        if ("machine_id" in parsed) parsed.machine_id = typeof parsed.machine_id === "string" && parsed.machine_id.length > 0 ? "<machine>" : parsed.machine_id;
        if ("version" in parsed) parsed.version = typeof parsed.version === "string" ? "<version>" : parsed.version;
      }
      body = JSON.stringify(parsed);
    } catch {}
    cloud.log.push(`${req.method} ${url.pathname}${url.search} auth=${req.headers.get("authorization") ?? "-"} body=${body}`);
    const m = cloud.modes;
    const path = url.pathname;
    if (path === "/auth/device-code" && req.method === "POST") {
      if (m.deviceCode === "fail") return new Response("nope", { status: 500 });
      if (m.deviceCode === "garbled") return new Response("not-json", { status: 200 });
      if (m.deviceCode === "null") return new Response("null", { status: 200 });
      return json({ device_code: "dc-1", user_code: "WXYZ-1234", verification_uri: `${peerUrl}/verify`, expires_in: m.deviceCode === "short" ? 3.5 : 30, interval: 1 });
    }
    if (path === "/auth/device-code/poll" && req.method === "POST") {
      cloud.polls++;
      if (m.deviceCode === "expired") return new Response("gone", { status: 410 });
      // A poll answered with `null` or with text that is no JSON is skipped without a dot.
      if (m.deviceCode === "oddpolls" && cloud.polls === 1) return new Response("null", { status: 200 });
      if (m.deviceCode === "oddpolls" && cloud.polls === 2) return new Response("{oops", { status: 200 });
      if (m.deviceCode === "oddpolls" && cloud.polls === 3) return json({ status: "pending" });
      if (m.deviceCode === "oddpolls") return json({ status: "approved", access_token: "tok-odd", email: "odd@example.com" });
      if (cloud.polls === 1) return new Response("busy", { status: 503 });
      if (cloud.polls === 2) return json({ status: "pending" });
      return json({ status: "approved", access_token: "tok-device", email: "dev@example.com" });
    }
    if (path === "/auth/refresh" && req.method === "POST") {
      return json({ ok: true, access_token: "tok-refreshed" });
    }
    if (path === "/api/devices" && req.method === "POST") {
      if (m.register === "fail") return new Response("boom", { status: 500 });
      if (m.register === "garbled") return new Response("<html>", { status: 200 });
      if (m.register === "empty") return new Response("", { status: 200 });
      return json({ id: DEVICE_ID, secret_key: "sk-1" });
    }
    if (path === "/api/devices" && req.method === "GET") {
      if (m.list === "401-once" && !cloud.listed401) {
        cloud.listed401 = true;
        return new Response("expired", { status: 401 });
      }
      if (m.list === "fail") return new Response("down", { status: 502 });
      if (m.list === "empty") return json({ devices: [] });
      if (m.list === "none") return json({ ok: true });
      if (m.list === "garbled") return new Response("", { status: 200 });
      return json({ devices: DEVICES });
    }
    const slugPath = path === `/api/devices/${DEVICE_ID}/slug`;
    if (slugPath && req.method === "GET") {
      if (m.slugGet === "401") return new Response("no", { status: 401 });
      if (m.slugGet === "500") return new Response("no", { status: 500 });
      if (m.slugGet === "garbled") return new Response("slug?", { status: 200 });
      if (m.slugGet === "empty") return new Response("", { status: 200 });
      if (m.slugGet === "array") return json([1]);
      return json({ slug: cloud.slug });
    }
    if (slugPath && req.method === "PATCH") {
      const { slug } = JSON.parse(text || "{}");
      if (m.slugSet === "taken") return json({ error: "Slug already taken" }, 409);
      if (m.slugSet === "bare") return new Response("teapot", { status: 418 });
      if (m.slugSet === "noslug") return json({ ok: true });
      if (m.slugSet === "errnum") return json({ error: 5 }, 400);
      if (m.slugSet === "empty") return new Response("", { status: 400 });
      if (m.slugSet === "empty200") return new Response("", { status: 200 });
      if (m.slugSet === "null") return new Response("null", { status: 400 });
      cloud.slug = slug;
      return json({ slug });
    }
    if (path === `/api/devices/${DEVICE_ID}` && req.method === "DELETE") return json({ ok: true });
    return new Response("Not found", { status: 404 });
  },
});
const peerUrl = `http://127.0.0.1:${peer.port}`;

// The browser sign-in: wait for xdg-open to be handed the login address, then call the CLI's
// callback server the way PPM Cloud's redirect would (after a wrong path first).
async function browserLogin(side, args, extraEnv, callbackQuery, { failing = false } = {}) {
  try { unlinkSync(XDG_LOGS[side]); } catch {}
  const proc = spawnCli(side, args, { DISPLAY: ":1", ...extraEnv });
  const opened = await waitFor(() => existsSync(XDG_LOGS[side]) && readFileSync(XDG_LOGS[side], "utf8").trim(), 15_000);
  const port = Number(/cli_port=(\d+)/.exec(opened || "")?.[1] ?? NaN);
  const answers = [];
  if (port) {
    const stray = await fetch(`http://127.0.0.1:${port}/elsewhere`).catch((e) => ({ status: "error", text: async () => String(e) }));
    answers.push(`${stray.status} ${await stray.text()}`);
    const back = await fetch(`http://127.0.0.1:${port}/callback?${callbackQuery}`).catch((e) => ({ status: "error", headers: new Headers(), text: async () => String(e) }));
    // A callback whose save threw is Bun's own 500 page: only its status is compared.
    answers.push(failing ? `${back.status}` : `${back.status} ${back.headers.get("content-type")} ${await back.text()}`);
  }
  const raw = { stderr: "" };
  const r = await collect(proc, raw);
  const mask = (s) => s.replaceAll(`cli_port=${port}`, "cli_port=<port>");
  // Bun prints a source excerpt and a stack around a handler's error (they name the TS sources):
  // keep the error, its properties and the request line, which both report.
  const stderr = failing
    ? r.stderr
        .split("\n")
        .filter((l) => /^(error: |E[A-Z]+: )|^ *(path|syscall|errno|code): |^[A-Z]+ - \/callback\S* failed$|Login failed|Browser login failed/.test(l))
        // Bun's request line carries the callback's query (the tokens); the port prints the path only.
        .map((l) => l.replace(/^([A-Z]+ - \/callback)\?\S* failed$/, "$1 failed"))
        .join("\n")
    : r.stderr;
  return { ...r, stdout: mask(r.stdout), stderr, opened: mask(opened || ""), answers, rawStderr: raw.stderr };
}

// ---------------------------------------------------------------------------------------------
// cloud: one scenario per side, offline (every call here) then through a live server of its own.
// ---------------------------------------------------------------------------------------------
const AI = { PPM_AI_CHAT: "1" };
const LOGIN = ["cloud", "login", "--url", peerUrl];

async function cloudOffline(side) {
  resetCloud();
  const out = [];
  const run = async (label, args, env = {}, modes = null) => {
    if (modes) cloud.modes = modes;
    const r = await runCli(side, args, env);
    out.push([label, r]);
    return r;
  };
  await run("statusOut", ["cloud", "status"]);
  await run("statusOutJson", ["cloud", "status", "--json"]);
  await run("logoutOut", ["cloud", "logout"]);
  await run("devicesOut", ["cloud", "devices"]);
  await run("devicesOutJson", ["cloud", "devices", "--json"]);
  await run("linkOut", ["cloud", "link"]);
  await run("linkAi", ["cloud", "link", "--name", "x"], AI);
  await run("aliasSetAi", ["cloud", "alias", "set", "x"], AI);
  await run("aliasGetOut", ["cloud", "alias", "get"]);
  await run("aliasSetOut", ["cloud", "alias", "set", "x"]);
  await run("aliasRemoveOut", ["cloud", "alias", "remove"]);
  await run("unlinkOut", ["cloud", "unlink"]);
  await run("loginCodeFail", [...LOGIN, "--device-code"], {}, { deviceCode: "fail" });
  await run("loginCodeExpired", [...LOGIN, "--device-code"], {}, { deviceCode: "expired" });
  await run("loginCodeGarbled", [...LOGIN, "--device-code"], {}, { deviceCode: "garbled" });
  await run("loginCodeNull", [...LOGIN, "--device-code"], {}, { deviceCode: "null" });
  cloud.polls = 0;
  await run("loginCodeOddPolls", [...LOGIN, "--device-code"], {}, { deviceCode: "oddpolls" });
  await run("logoutOddPolls", ["cloud", "logout"], {}, {});
  cloud.polls = 0;
  await run("loginCodeLinkFails", [...LOGIN, "--device-code"], {}, { register: "fail" });
  await run("statusIn", ["cloud", "status"]);
  await run("statusInJson", ["cloud", "status", "--json"]);
  await run("loginAgainLinks", LOGIN, {}, {});
  await run("loginAgainLinked", LOGIN);
  await run("statusLinked", ["cloud", "status"]);
  await run("statusLinkedJson", ["cloud", "status", "--json"]);
  await run("devices", ["cloud", "devices"]);
  await run("devicesJson", ["cloud", "devices", "--json"]);
  await run("devicesEmpty", ["cloud", "devices"], {}, { list: "empty" });
  await run("devicesEmptyJson", ["cloud", "devices", "--json"]);
  await run("devicesNoneJson", ["cloud", "devices", "--json"], {}, { list: "none" });
  await run("devicesFail", ["cloud", "devices"], {}, { list: "fail" });
  await run("devicesFailJson", ["cloud", "devices", "--json"]);
  await run("devicesGarbled", ["cloud", "devices"], {}, { list: "garbled" });
  // A device-code sign-in keeps no refresh token: a 401 is the answer.
  await run("devices401NoRefresh", ["cloud", "devices"], {}, { list: "401-once" });
  await run("aliasGetNone", ["cloud", "alias", "get"], {}, {});
  await run("aliasSet", ["cloud", "alias", "set", "my-box"]);
  await run("aliasGet", ["cloud", "alias", "get"]);
  await run("aliasSetTaken", ["cloud", "alias", "set", "other"], {}, { slugSet: "taken" });
  await run("aliasSetBare", ["cloud", "alias", "set", "other"], {}, { slugSet: "bare" });
  await run("aliasSetNoSlug", ["cloud", "alias", "set", "other"], {}, { slugSet: "noslug" });
  await run("aliasGet401", ["cloud", "alias", "get"], {}, { slugGet: "401" });
  await run("aliasGet500", ["cloud", "alias", "get"], {}, { slugGet: "500" });
  await run("aliasGetGarbled", ["cloud", "alias", "get"], {}, { slugGet: "garbled" });
  await run("aliasSetErrNum", ["cloud", "alias", "set", "x"], {}, { slugSet: "errnum" });
  await run("aliasSetEmptyBody", ["cloud", "alias", "set", "x"], {}, { slugSet: "empty" });
  await run("aliasRemoveBare", ["cloud", "alias", "remove"], {}, { slugSet: "bare" });
  await run("aliasRemoveEmptyBody", ["cloud", "alias", "remove"], {}, { slugSet: "empty" });
  await run("aliasRemoveNullBody", ["cloud", "alias", "remove"], {}, { slugSet: "null" });
  await run("aliasSetEmpty200", ["cloud", "alias", "set", "x"], {}, { slugSet: "empty200" });
  await run("aliasGetEmptyBody", ["cloud", "alias", "get"], {}, { slugGet: "empty" });
  await run("aliasGetArray", ["cloud", "alias", "get"], {}, { slugGet: "array" });
  await run("aliasRemoveTaken", ["cloud", "alias", "remove"], {}, { slugSet: "taken" });
  await run("aliasRemove", ["cloud", "alias", "remove"], {}, {});
  await run("aliasGetAfterRemove", ["cloud", "alias", "get"]);
  await run("unlink", ["cloud", "unlink"]);
  await run("statusUnlinked", ["cloud", "status"]);
  await run("aliasRemoveUnlinked", ["cloud", "alias", "remove"]);
  await run("linkNamed", ["cloud", "link", "--name", "Box 😀"]);
  await run("linkNamedFail", ["cloud", "link", "--name", "Again"], {}, { register: "fail" });
  await run("linkGarbled", ["cloud", "link", "--name", "Again"], {}, { register: "garbled" });
  await run("linkEmptyBody", ["cloud", "link", "--name", "Again"], {}, { register: "empty" });
  await run("logoutLinked", ["cloud", "logout"], {}, {});
  await run("statusAfterLogout", ["cloud", "status", "--json"]);

  // Browser sign-in (a display is set): a stray path, then the callback with a refresh token.
  const b = await browserLogin(side, LOGIN, {}, `access_token=tok-browser&refresh_token=rt-1&email=${encodeURIComponent("b<x>@example.com")}`);
  out.push(["loginBrowser", b]);
  // The browser sign-in kept a refresh token: a 401 refreshes and retries.
  await run("devices401Refresh", ["cloud", "devices", "--json"], {}, { list: "401-once" });
  await run("statusAfterRefresh", ["cloud", "status", "--json"], {}, {});
  await run("logoutBrowser", ["cloud", "logout"]);
  // A callback missing its parameters fails the browser flow, which falls back to a device code.
  cloud.polls = 0;
  const f = await browserLogin(side, LOGIN, {}, "email=only%40example.com");
  out.push(["loginBrowserFallback", f]);
  await run("logoutFallback", ["cloud", "logout"]);
  // No display (Linux) or a PPM terminal means a device code without the flag.
  cloud.polls = 0;
  await run("loginNoDisplay", LOGIN, {}, { register: "fail" });
  await run("logoutNoDisplay", ["cloud", "logout"], {}, {});
  cloud.polls = 0;
  await run("loginPpmTerminal", LOGIN, { DISPLAY: ":1", PPM_TERMINAL: "1" }, { register: "fail" });
  await run("logoutPpmTerminal", ["cloud", "logout"], {}, {});

  // The auth file cannot be written (a directory stands in its place): no sign-in succeeds. A
  // device code says why at once; the browser callback answers 500 and leaves the sign-in open, so
  // the CLI waits out its 120 s, falls back to a device code, and that save fails the same way.
  const authPath = join(HOMES[side], "cloud-auth.json");
  mkdirSync(authPath);
  try {
    cloud.polls = 0;
    // The code lives 3.5 s: polls at 1, 2, 3 and 4 s, each half a second from the deadline.
    await run("loginCodeUnwritable", [...LOGIN, "--device-code"], {}, { deviceCode: "short" });
    await run("statusUnwritable", ["cloud", "status", "--json"]);
    cloud.polls = 0;
    const u = await browserLogin(side, LOGIN, {}, "access_token=tok-unwritable-access&refresh_token=tok-unwritable-refresh&email=u%40example.com", { failing: true });
    // The callback's tokens never reach the Rust side's stderr (Bun's request line prints them).
    if (side === "rs") {
      check(
        "rs: the failed callback's log names neither token",
        !u.rawStderr.includes("tok-unwritable-access") && !u.rawStderr.includes("tok-unwritable-refresh") && /GET - \/callback failed/.test(u.rawStderr),
        u.rawStderr,
      );
    }
    delete u.rawStderr;
    cloud.modes = {};
    out.push(["loginBrowserUnwritable", u]);
    await run("statusAfterBrowserUnwritable", ["cloud", "status", "--json"]);
  } finally {
    rmSync(authPath, { recursive: true, force: true });
  }
  return { out, log: cloud.log };
}

async function cloudLive(side) {
  resetCloud();
  const out = [];
  const run = async (label, args, env = {}, modes = null) => {
    if (modes) cloud.modes = modes;
    const r = await runCli(side, args, env);
    out.push([label, r]);
    return r;
  };
  await run("linkNotLoggedIn", ["cloud", "link"]);
  await run("aliasSetNotLinked", ["cloud", "alias", "set", "x"]);
  await run("aliasRemoveNotLinked", ["cloud", "alias", "remove"]);
  await run("unlinkNothing", ["cloud", "unlink"]);
  await run("login", [...LOGIN, "--device-code"], {}, { register: "fail" });
  await run("linkFails", ["cloud", "link"]);
  await run("link", ["cloud", "link"], {}, {});
  await run("linkNamed", ["cloud", "link", "--name", "Desk"]);
  await run("linkAi", ["cloud", "link"], AI);
  await run("aliasSet", ["cloud", "alias", "set", "desk"]);
  await run("aliasGet", ["cloud", "alias", "get"]);
  await run("aliasSetTaken", ["cloud", "alias", "set", "x"], {}, { slugSet: "taken" });
  await run("aliasSetNoSlug", ["cloud", "alias", "set", "x"], {}, { slugSet: "noslug" });
  await run("aliasSetBareLive", ["cloud", "alias", "set", "x"], {}, { slugSet: "bare" });
  await run("linkGarbledLive", ["cloud", "link"], {}, { register: "garbled" });
  await run("aliasSetEmpty", ["cloud", "alias", "set", ""], {}, {});
  await run("aliasRemove", ["cloud", "alias", "remove"]);
  await run("statusLinked", ["cloud", "status", "--json"]);
  await run("unlink", ["cloud", "unlink"]);
  await run("statusUnlinked", ["cloud", "status", "--json"]);
  await run("logout", ["cloud", "logout"]);
  return { out, log: cloud.log };
}

// ---------------------------------------------------------------------------------------------
// forward: refusals with no server, then forwards over the fake cloudflared and tailscale.
// ---------------------------------------------------------------------------------------------
async function forwardOffline(side) {
  const out = [];
  const run = async (label, args, env = {}) => out.push([label, await runCli(side, args, env)]);
  await run("list", ["forward", "list"]);
  await run("listJson", ["forward", "list", "--json"]);
  await run("start", ["forward", "start", "3000"]);
  await run("startTailscale", ["forward", "start", "3000", "--via", "tailscale"]);
  await run("startAi", ["forward", "start", "3000"], AI);
  await run("startAiBadPort", ["forward", "start", "abc"], AI);
  await run("startText", ["forward", "start", "abc"]);
  await run("startZero", ["forward", "start", "0"]);
  await run("startNegative", ["forward", "start", "-5"]);
  await run("startFraction", ["forward", "start", "1.5"]);
  await run("startHex", ["forward", "start", "0x10", "--via", "udp"]);
  await run("startExp", ["forward", "start", "1e3", "--via", "udp"]);
  await run("startBlank", ["forward", "start", " "]);
  await run("startHigh", ["forward", "start", "65536"]);
  await run("startHuge", ["forward", "start", "1e400"]);
  await run("startBadVia", ["forward", "start", "3000", "--via", "udp"]);
  await run("startViaCase", ["forward", "start", "3000", "--via", "Tailscale"]);
  await run("stop", ["forward", "stop", "5"]);
  await run("stopText", ["forward", "stop", "abc"]);
  await run("stopZero", ["forward", "stop", "0"]);
  await run("stopFraction", ["forward", "stop", "2.5"]);
  return out;
}

const devServer = Bun.serve({ hostname: "127.0.0.1", port: 0, fetch: () => new Response("<html><body>dev</body></html>", { headers: { "content-type": "text/html" } }) });
const DEV_PORT = devServer.port;

// An external cloudflared (another program's tunnel) both servers see in /proc.
const EXT_DIR = "/scratch/ext-cf";
mkdirSync(join(EXT_DIR, "bin"), { recursive: true });
copyFileSync("/contracts/fake-cloudflared.sh", join(EXT_DIR, "bin", "cloudflared"));
chmodSync(join(EXT_DIR, "bin", "cloudflared"), 0o755);

// A pid differs per side: each is renamed after the forward it is (`<pid:source/via/port>`), and a
// table's padding (which follows the pid's width) is collapsed.
function pidNamer() {
  const names = new Map();
  const learn = (stdout) => {
    try {
      for (const t of JSON.parse(stdout).tunnels ?? []) {
        if (typeof t.pid === "number") names.set(t.pid, `<pid:${t.source}/${t.via ?? "cloudflare"}/${t.port}>`);
      }
    } catch {}
  };
  const apply = (s) => {
    let text = s;
    for (const [pid, name] of [...names].sort((a, b) => String(b[0]).length - String(a[0]).length)) {
      text = text.replace(new RegExp(`(?<![0-9])${pid}(?![0-9])`, "g"), name);
    }
    return text
      .split("\n")
      .map((l) => (l.startsWith("+") ? l.replace(/-+/g, "-") : l.startsWith("|") ? l.replace(/ +/g, " ") : l))
      .join("\n");
  };
  return { learn, apply };
}

function writeTsState(side, file, content) {
  const p = join(TS_STATES[side], file);
  if (content == null) { try { unlinkSync(p); } catch {} }
  else writeFileSync(p, typeof content === "string" ? content : JSON.stringify(content));
}

async function forwardLive(side) {
  const out = [];
  const names = pidNamer();
  const run = async (label, args, env = {}) => {
    const r = await runCli(side, args, env);
    if (args[1] === "list" && args.includes("--json")) names.learn(r.stdout);
    out.push([label, r]);
    return r;
  };
  const pidOf = (r, pred) => {
    try { return JSON.parse(r.stdout).tunnels.find(pred)?.pid; } catch { return undefined; }
  };
  writeTsState(side, "status.json", { BackendState: "Running", Self: { DNSName: "box.tail-fixture.ts.net." }, CertDomains: ["box.tail-fixture.ts.net"] });
  await run("listEmpty", ["forward", "list"]);
  await run("listEmptyJson", ["forward", "list", "--json"]);
  const ext = Bun.spawn([join(EXT_DIR, "bin", "cloudflared"), "tunnel", "--url", "http://127.0.0.1:9"], { stdin: "ignore", stdout: "ignore", stderr: "ignore" });
  try {
    await Bun.sleep(300);
    await run("startAi", ["forward", "start", String(DEV_PORT)], AI);
    await run("start", ["forward", "start", String(DEV_PORT)]);
    await run("startTailscale", ["forward", "start", String(DEV_PORT), "--via", "tailscale"]);
    const listed = await run("listJson", ["forward", "list", "--json"]);
    await run("list", ["forward", "list"]);
    const own = pidOf(listed, (t) => t.source === "ppm" && t.via !== "tailscale");
    const tail = pidOf(listed, (t) => t.via === "tailscale");
    const other = pidOf(listed, (t) => t.source !== "ppm" && t.source !== "app");
    await run("stopOther", ["forward", "stop", String(other ?? 1)]);
    await run("stopUnknown", ["forward", "stop", "4194305"]);
    await run("stopUnsafe", ["forward", "stop", "9007199254740993"]);
    await run("stopOwn", ["forward", "stop", String(own ?? 1)]);
    await run("stopOwnAgain", ["forward", "stop", String(own ?? 1)]);
    await run("stopTailscale", ["forward", "stop", String(tail ?? 1)]);
    await run("listAfterJson", ["forward", "list", "--json"]);
    writeTsState(side, "serve-mode", "access-denied");
    await run("startTailscaleDenied", ["forward", "start", String(DEV_PORT), "--via", "tailscale"]);
    writeTsState(side, "serve-mode", null);
    writeTsState(side, "status.json", { BackendState: "Stopped" });
    await run("startTailscaleStopped", ["forward", "start", String(DEV_PORT), "--via", "tailscale"]);
  } finally {
    ext.kill();
    await ext.exited;
  }
  await run("listGoneJson", ["forward", "list", "--json"]);
  return out.map(([label, r]) => [label, { ...r, stdout: names.apply(r.stdout), stderr: names.apply(r.stderr) }]);
}

// Stops whatever a side's fakes still run, by the pids they wrote down.
function reapFakes(side) {
  const pids = [];
  const cf = join(HOMES[side], "fake-cf-launches.log");
  if (existsSync(cf)) for (const l of readFileSync(cf, "utf8").split("\n")) if (l) pids.push(Number(l.split("\t")[2]));
  const ts = join(TS_STATES[side], "launches.log");
  if (existsSync(ts)) for (const l of readFileSync(ts, "utf8").split("\n")) if (l) pids.push(Number(l.split("\t")[2]));
  for (const pid of pids) if (pid > 1) { try { process.kill(pid, "SIGTERM"); } catch {} }
}

// ---------------------------------------------------------------------------------------------
const ISO = /\d{4}-\d\d-\d\dT\d\d:\d\d:\d\d(\.\d+)?(Z|[+-]\d\d:\d\d)/g;
const view = (r) => {
  const mask = (s) =>
    String(s)
      .replace(ISO, (m, frac, zone) => `<iso${frac ? `.${frac.length - 1}` : ""}${zone}>`)
      .replace(/"startedAt": 1[0-9]{12}\b/g, '"startedAt": <ms>');
  return { ...r, stdout: mask(r.stdout), stderr: mask(r.stderr) };
};
function canonical(text) {
  try {
    return JSON.stringify(JSON.parse(text));
  } catch {
    return text;
  }
}
const sameResult = (ts, rs) =>
  rs !== undefined && ts.exitCode === rs.exitCode && canonical(ts.stdout) === canonical(rs.stdout) && ts.stderr === rs.stderr &&
  JSON.stringify(ts.answers ?? null) === JSON.stringify(rs.answers ?? null) && (ts.opened ?? "") === (rs.opened ?? "");

function compare(phase, tsRows, rsRows) {
  for (let i = 0; i < tsRows.length; i++) {
    const [label, ts] = tsRows[i];
    const rs = rsRows[i]?.[1];
    const tsView = view(ts);
    const rsView = rs && rsRows[i][0] === label ? view(rs) : undefined;
    check(`${phase} ${label}`, sameResult(tsView, rsView), { ts: tsView, rs: rsView });
  }
  check(`${phase}: same number of cases`, tsRows.length === rsRows.length, { ts: tsRows.length, rs: rsRows.length });
}
function compareLogs(phase, ts, rs) {
  check(`${phase}: the same requests reached PPM Cloud`, JSON.stringify(ts) === JSON.stringify(rs), { ts, rs });
}

try {
  console.log("# phase 1: no server");
  const off = {};
  const fwdOff = {};
  for (const side of SIDES) {
    off[side] = await cloudOffline(side);
    fwdOff[side] = await forwardOffline(side);
  }
  compare("cloud offline", off.ts.out, off.rs.out);
  compareLogs("cloud offline", off.ts.log, off.rs.log);
  compare("forward offline", fwdOff.ts, fwdOff.rs);

  console.log("# phase 2: live server");
  const live = { ts: null, rs: null };
  const fwdLive = { ts: [], rs: [] };
  for (const side of SIDES) {
    const port = PORTS[side];
    const proc = startLiveServer(side, port);
    try {
      const ready = await waitFor(async () => {
        const r = await fetch(`http://127.0.0.1:${port}/api/health`).catch(() => null);
        return r && r.ok;
      }, 20_000);
      check(`${side}: live server started on port ${port}`, Boolean(ready));
      if (!ready) continue;
      live[side] = await cloudLive(side);
      fwdLive[side] = await forwardLive(side);
    } finally {
      proc.kill();
      await proc.exited;
      reapFakes(side);
    }
  }
  if (live.ts && live.rs) {
    compare("cloud live", live.ts.out, live.rs.out);
    compareLogs("cloud live", live.ts.log, live.rs.log);
  }
  compare("forward live", fwdLive.ts, fwdLive.rs);
} finally {
  peer.stop(true);
  devServer.stop(true);
  rmSync(EXT_DIR, { recursive: true, force: true });
}

console.log(`\n${passed} passed, ${failed} failed`);
process.exit(failed === 0 ? 0 : 1);
