#!/usr/bin/env bun
// Paired contract test: `PUT /api/console-host/files?name=` (ppm/89 G1; TS 62d8b6e2b `saveToDownloads`).
// A file sent from a Remote Desktop viewer lands in the user's Downloads under a safe name, numbered when taken,
// never over anything. Each server gets a HOME of its own, so its Downloads is compared folder by folder.
//   - no Downloads folder; names refused before the folder is looked up;
//   - ~/Downloads: numbering, leading-dot and double extensions, path parts stripped, Windows device names,
//     refused characters, trailing dots, 200-unit cap, Vietnamese, an empty body, a folder of the same name;
//   - XDG_DOWNLOAD_DIR from user-dirs.dirs; a Downloads inside the PPM home; Origin checks; no login.

import { Database } from "bun:sqlite";
import { spawn } from "node:child_process";
import { mkdirSync, readdirSync, readFileSync, rmSync, writeFileSync } from "node:fs";

const TS_PORT = Number(process.env.PPM_TS_PORT || 8541);
const RS_PORT = Number(process.env.PPM_RS_PORT || 8543);
const PPM = { ts: process.env.PPM_HOME || "/scratch/reference", rs: process.env.PPM_RS_HOME || "/scratch/rust" };
const USER = { ts: "/scratch/home-ts", rs: "/scratch/home-rs" };
const port = (side) => (side === "ts" ? TS_PORT : RS_PORT);

let passed = 0;
let failed = 0;
function check(name, ok, detail = "") {
  if (ok) {
    passed++;
    console.log("PASS " + name);
  } else {
    failed++;
    console.error("FAIL " + name + (detail ? ": " + detail : ""));
  }
}
function canon(v) {
  if (v === null || typeof v !== "object") return v;
  if (Array.isArray(v)) return v.map(canon);
  return Object.fromEntries(Object.keys(v).sort().map((k) => [k, canon(v[k])]));
}
const deepEq = (a, b) => JSON.stringify(canon(a)) === JSON.stringify(canon(b));
/** Each side's own homes read as placeholders. */
const neutral = (side, v) =>
  JSON.parse(JSON.stringify(v ?? null).replaceAll(USER[side], "<USER>").replaceAll(PPM[side], "<PPM>"));

function readToken(side) {
  const db = new Database(PPM[side] + (side === "ts" ? "/ppm.db" : "/ppm-rs.db"), { readonly: true });
  try {
    if (side === "rs") return db.query("SELECT token FROM auth LIMIT 1").get()?.token;
    const row = db.query("SELECT value FROM config WHERE key = 'auth'").get();
    return row ? JSON.parse(row.value).token : "";
  } finally {
    db.close();
  }
}

async function put(side, name, body, { origin, auth = true } = {}) {
  const headers = {};
  if (auth) headers.Authorization = "Bearer " + readToken(side);
  if (origin) headers.Origin = origin.replace("<PORT>", String(port(side)));
  const query = name === undefined ? "" : "?name=" + encodeURIComponent(name).replaceAll("%20", "+");
  const r = await fetch("http://127.0.0.1:" + port(side) + "/api/console-host/files" + query, { method: "PUT", headers, body });
  let json = null;
  try {
    json = await r.json();
  } catch {}
  return { status: r.status, json };
}

/** One send on both servers: status and body must match once each side's homes are placeholders. */
async function same(label, name, body = "data", opts = {}) {
  const ts = await put("ts", name, body, opts);
  const rs = await put("rs", name, body, opts);
  check(label + ": status TS == RS", ts.status === rs.status, "ts=" + ts.status + " rs=" + rs.status);
  if (opts.statusOnly) return { ts, rs };
  const a = neutral("ts", ts.json);
  const b = neutral("rs", rs.json);
  check(label + ": body TS == RS", deepEq(a, b), "ts=" + JSON.stringify(a) + " rs=" + JSON.stringify(b));
  return { ts, rs };
}

/** Every file in a folder with its content, sorted. */
function listing(dir) {
  try {
    return readdirSync(dir, { withFileTypes: true })
      .map((e) => [e.name, e.isDirectory() ? "<dir>" : readFileSync(dir + "/" + e.name, "utf8")])
      .sort(([a], [b]) => (a < b ? -1 : a > b ? 1 : 0));
  } catch (e) {
    return String(e.code);
  }
}
function sameFolder(label, rel) {
  const a = listing(USER.ts + rel);
  const b = listing(USER.rs + rel);
  check(label + ": " + rel + " TS == RS", deepEq(a, b), "ts=" + JSON.stringify(a) + " rs=" + JSON.stringify(b));
}
function onBoth(fn) {
  for (const side of ["ts", "rs"]) fn(USER[side], PPM[side]);
}

async function waitHealth(p, label) {
  for (let i = 0; i < 150; i++) {
    try {
      if ((await fetch("http://127.0.0.1:" + p + "/api/health")).ok) return;
    } catch {}
    await Bun.sleep(100);
  }
  throw new Error(label + " failed to become healthy on port " + p);
}
function startServer(side) {
  mkdirSync(PPM[side], { recursive: true });
  mkdirSync(USER[side], { recursive: true });
  const cmd = side === "ts" ? ["/tools/bun", "src/server/index.ts", "__serve__", String(TS_PORT), "127.0.0.1"] : ["/tools/ppm-server"];
  const env = {
    ...process.env,
    HOME: USER[side],
    ...(side === "ts" ? { PPM_HOME: PPM.ts } : { PPM_RS_HOME: PPM.rs, PPM_RS_PORT: String(RS_PORT) }),
  };
  const proc = spawn(cmd[0], cmd.slice(1), { cwd: "/oracle", env, stdio: ["ignore", "pipe", "pipe"] });
  let logs = "";
  proc.stdout.on("data", (d) => (logs += d.toString()));
  proc.stderr.on("data", (d) => (logs += d.toString()));
  return { proc, getLogs: () => logs };
}
async function stopServer(s) {
  if (!s) return;
  try {
    s.proc.kill("SIGTERM");
  } catch {}
  for (let i = 0; i < 60; i++) {
    if (s.proc.exitCode !== null || s.proc.signalCode !== null) return;
    await Bun.sleep(50);
  }
  try {
    s.proc.kill("SIGKILL");
  } catch {}
  await Bun.sleep(200);
}

const running = {};
try {
  running.ts = startServer("ts");
  running.rs = startServer("rs");
  await Promise.all([waitHealth(TS_PORT, "TS"), waitHealth(RS_PORT, "RS")]);

  await same("no login", "a.txt", "x", { auth: false });
  await same("no Downloads folder", "a.txt");
  for (const [label, name] of [
    ["no name", undefined],
    ["empty name", ""],
    ["dot-dot", ".."],
    ["a trailing slash", "a/b/"],
    ["dots and spaces only", " . . "],
  ]) {
    await same("name refused before the folder: " + label, name);
  }

  onBoth((home) => mkdirSync(home + "/Downloads"));
  await same("cross-origin Origin", "a.txt", "x", { origin: "http://evil.example:<PORT>" });
  await same("same host, other port", "same-origin.txt", "x", { origin: "http://127.0.0.1:1" });
  await same("first send", "report.pdf", "one");
  await same("taken once", "report.pdf", "two");
  await same("taken twice", "report.pdf", "three");
  await same("leading dot", ".bashrc", "a");
  await same("leading dot taken", ".bashrc", "b");
  await same("double extension", "archive.tar.gz", "a");
  await same("double extension taken", "archive.tar.gz", "b");
  await same("no extension taken", "README", "a");
  await same("no extension taken again", "README", "b");
  await same("path parts", "../../evil.txt", "e");
  await same("Windows path parts", "C:\\Users\\x\\win.txt", "w");
  await same("device name", "con.txt", "c");
  await same("device name, superscript", "COM¹", "c");
  await same("refused characters", 'a<b>:c"d|e?f*g.txt', "r");
  await same("control characters", "tab\there\u0001.txt", "t");
  await same("trailing dots and spaces", "notes.txt. . ", "n");
  await same("ideographic space trimmed", "\u3000wide.txt", "w");
  await same("plus as space", "plus name.txt", "p");
  await same("Vietnamese", "báo cáo tháng 12.pdf", "v");
  await same("200-unit cap", "x".repeat(300) + ".txt", "l");
  await same("empty body", "empty.txt", "");
  onBoth((home) => mkdirSync(home + "/Downloads/photos"));
  await same("a folder of that name", "photos", "x");
  sameFolder("after every send", "/Downloads");

  onBoth((home) => {
    mkdirSync(home + "/.config", { recursive: true });
    mkdirSync(home + "/Dl");
    writeFileSync(home + "/.config/user-dirs.dirs", 'XDG_DOWNLOAD_DIR="$HOME/Dl"\n');
  });
  await same("XDG_DOWNLOAD_DIR", "moved.txt", "m");
  sameFolder("XDG_DOWNLOAD_DIR", "/Dl");

  onBoth((home, ppm) => writeFileSync(home + "/.config/user-dirs.dirs", 'XDG_DOWNLOAD_DIR="' + ppm + '"\n'));
  // TS words this refusal "Refusing to operate on a credential directory" (EPROTECTED); ppm-rs's filesystem doors all
  // answer "Access denied" (EDENIED), as p2-files compares them, by status only.
  await same("Downloads inside the PPM home", "ppm-rs.db", "x", { statusOnly: true });
  await same("Downloads inside the PPM home, a new name", "new.txt", "x", { statusOnly: true });
  check("Downloads inside the PPM home: nothing written on either side", !readdirSync(PPM.ts).includes("new.txt") && !readdirSync(PPM.rs).includes("new.txt"));

  onBoth((home) => {
    rmSync(home + "/.config", { recursive: true });
    rmSync(home + "/Dl", { recursive: true });
    rmSync(home + "/Downloads", { recursive: true });
    writeFileSync(home + "/Downloads", "a file, not a folder");
  });
  await same("~/Downloads is a file", "a.txt");
} catch (err) {
  failed++;
  console.error("UNCAUGHT:", err);
  if (running.ts) console.error("TS LOGS:\n", running.ts.getLogs().slice(-3000));
  if (running.rs) console.error("RS LOGS:\n", running.rs.getLogs().slice(-3000));
} finally {
  await Promise.all([stopServer(running.ts), stopServer(running.rs)]);
}

console.log("SUMMARY passed=" + passed + " failed=" + failed);
process.exit(failed === 0 ? 0 : 1);
