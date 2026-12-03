// Paired TS (b22b8718) == Rust contract for p15-cli Slice (b2) `projects *` commands:
//   list [--json], add [-n], remove (by name & path), rename, move, color, icon (upload + --clear),
//   reorder, clone (local bare repo), settings get [--json], settings set.
// Exercises BOTH offline direct-fallback mode and live running-server HTTP mode, plus
// PPM_AI_CHAT=1 folder refusal, cross-DB refusal, and strict --instance refusal.
import { Database } from "bun:sqlite";
import { existsSync, mkdirSync, rmSync } from "node:fs";
import { join } from "node:path";

const PORTS = {
  ts: Number(process.env.PPM_TS_PORT || 8491),
  rs: Number(process.env.PPM_RS_PORT || 8493),
};
const HOMES = {
  ts: process.env.PPM_HOME || "/scratch/reference",
  rs: process.env.PPM_RS_HOME || "/scratch/rust",
};
const SIDES = ["ts", "rs"];
const ANSI_RE = /\x1b\[[0-9;]*m/g;

let passed = 0;
let failed = 0;
function check(label, ok, detail) {
  if (ok) {
    passed++;
    console.log(`PASS ${label}`);
  } else {
    failed++;
    console.error(`FAIL ${label}`, detail === undefined ? "" : JSON.stringify(detail));
  }
}

function stripAnsi(s) {
  return String(s ?? "").replace(ANSI_RE, "");
}

function baseEnv(extra = {}) {
  return {
    PATH: process.env.PATH || "/tools:/usr/bin",
    HOME: process.env.HOME || "/scratch/home",
    SHELL: "/bin/bash",
    PPM_HOME: HOMES.ts,
    PPM_RS_HOME: HOMES.rs,
    ...extra,
  };
}

async function runCli(side, args, extraEnv = {}) {
  const cmd =
    side === "ts"
      ? ["/tools/bun", "/oracle/src/index.ts", ...args]
      : ["/tools/ppm-server", ...args];
  const proc = Bun.spawn(cmd, {
    env: baseEnv(extraEnv),
    stdin: "ignore",
    stdout: "pipe",
    stderr: "pipe",
  });
  const [stdout, stderr, exitCode] = await Promise.all([
    new Response(proc.stdout).text(),
    new Response(proc.stderr).text(),
    proc.exited,
  ]);
  return {
    exitCode,
    stdout: stripAnsi(stdout),
    stderr: stripAnsi(stderr),
  };
}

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

function queryProjectRow(side, name) {
  const dbPath = join(HOMES[side], side === "ts" ? "ppm.db" : "ppm-rs.db");
  const db = new Database(dbPath, { readonly: true });
  try {
    return db.query("SELECT name, path, color, image FROM projects WHERE name = ?").get(name);
  } finally {
    db.close();
  }
}

function startLiveServer(side, port) {
  const args = ["__serve__", String(port), "127.0.0.1"];
  const cmd =
    side === "ts"
      ? ["/tools/bun", "/oracle/src/index.ts", ...args]
      : ["/tools/ppm-server", ...args];
  return Bun.spawn(cmd, {
    env: baseEnv({ PPM_RS_WEB_DIST: "/scratch/web" }),
    stdin: "ignore",
    stdout: "ignore",
    stderr: "pipe",
  });
}

// =========================================================================
// 1. Offline mode: empty state + all 11 subcommands + validation + AI guards
// =========================================================================
for (const side of SIDES) {
  // Empty state (read-only)
  const emptyJson = await runCli(side, ["projects", "list", "--json"]);
  check(
    `${side}: projects list --json on empty DB returns [] without banner`,
    emptyJson.exitCode === 0 && emptyJson.stdout.trim() === "[]",
    emptyJson,
  );
  const emptyHuman = await runCli(side, ["projects", "list"]);
  check(
    `${side}: projects list on empty DB prints No projects registered`,
    emptyHuman.exitCode === 0 && emptyHuman.stdout.includes("No projects registered"),
    emptyHuman,
  );
  const missingSettings = await runCli(side, ["projects", "settings", "get", "nope", "--json"]);
  check(
    `${side}: projects settings get missing exits 1`,
    missingSettings.exitCode !== 0 && missingSettings.stderr.includes("Project not found: nope"),
    missingSettings,
  );

  // `add` (default name + `-n` custom name + non-git dir)
  const addA = await runCli(side, ["projects", "add", "/scratch/work/repo-a"]);
  check(
    `${side}: offline projects add repo-a prints direct-write notice and Added project`,
    addA.exitCode === 0 &&
      addA.stdout.includes("Added project: repo-a → /scratch/work/repo-a") &&
      addA.stderr.includes("written directly"),
    addA,
  );
  const addB = await runCli(side, ["projects", "add", "/scratch/work/repo-b", "-n", "custom-b"]);
  check(
    `${side}: offline projects add -n custom-b registers with custom name`,
    addB.exitCode === 0 && addB.stdout.includes("Added project: custom-b → /scratch/work/repo-b"),
    addB,
  );
  const addPlain = await runCli(side, ["projects", "add", "/scratch/work/plain-dir"]);
  check(
    `${side}: offline projects add plain-dir succeeds`,
    addPlain.exitCode === 0 && addPlain.stdout.includes("Added project: plain-dir → /scratch/work/plain-dir"),
    addPlain,
  );

  // `list --json` and human `list` table
  const listJson = await runCli(side, ["projects", "list", "--json"]);
  let parsedList = null;
  try {
    parsedList = JSON.parse(listJson.stdout);
  } catch {}
  check(
    `${side}: projects list --json prints exact [{name,path}] without banner`,
    listJson.exitCode === 0 &&
      Array.isArray(parsedList) &&
      parsedList.length === 3 &&
      parsedList[0].name === "repo-a" &&
      parsedList[1].name === "custom-b" &&
      parsedList[2].name === "plain-dir" &&
      Object.keys(parsedList[0]).sort().join(",") === "name,path",
    { exitCode: listJson.exitCode, stdout: listJson.stdout },
  );

  const listTable = await runCli(side, ["projects", "list"]);
  check(
    `${side}: projects list table shows clean, dirty, and no git statuses`,
    listTable.exitCode === 0 &&
      listTable.stdout.includes("Name") &&
      listTable.stdout.includes("Branch") &&
      listTable.stdout.includes("Status") &&
      listTable.stdout.includes("repo-a") &&
      listTable.stdout.includes("clean") &&
      listTable.stdout.includes("custom-b") &&
      listTable.stdout.includes("dirty") &&
      listTable.stdout.includes("plain-dir") &&
      listTable.stdout.includes("no git"),
    listTable,
  );

  // `color` (set, reject invalid, clear with `none`)
  const colorSet = await runCli(side, ["projects", "color", "repo-a", "#1A2B3C"]);
  const rowAfterColor = queryProjectRow(side, "repo-a");
  check(
    `${side}: projects color normalizes hex and persists #1a2b3c`,
    colorSet.exitCode === 0 &&
      colorSet.stdout.includes("Colour: repo-a → #1a2b3c") &&
      rowAfterColor?.color === "#1a2b3c",
    { colorSet, rowAfterColor },
  );
  const colorBad = await runCli(side, ["projects", "color", "repo-a", "not-a-color"]);
  check(
    `${side}: projects color rejects invalid colour`,
    colorBad.exitCode !== 0 && colorBad.stderr.includes("is not a colour: give #rrggbb, or none"),
    colorBad,
  );
  const colorClear = await runCli(side, ["projects", "color", "repo-a", "none"]);
  const rowAfterClear = queryProjectRow(side, "repo-a");
  check(
    `${side}: projects color none clears colour`,
    colorClear.exitCode === 0 &&
      colorClear.stdout.includes("Colour: repo-a → none") &&
      !rowAfterClear?.color,
    { colorClear, rowAfterClear },
  );

  // `icon` (upload PNG, validation errors, --clear)
  const iconBad = await runCli(side, ["projects", "icon", "repo-a", "/scratch/icons/not-image.txt"]);
  check(
    `${side}: projects icon rejects non-image file`,
    iconBad.exitCode !== 0 && iconBad.stderr.includes("is not a PNG, JPEG, GIF or WebP image"),
    iconBad,
  );
  const iconBoth = await runCli(side, ["projects", "icon", "repo-a", "/scratch/icons/tiny.png", "--clear"]);
  check(
    `${side}: projects icon rejects file + --clear together`,
    iconBoth.exitCode !== 0 && iconBoth.stderr.includes("Give a file or --clear, not both"),
    iconBoth,
  );
  const iconMissingArg = await runCli(side, ["projects", "icon", "repo-a"]);
  check(
    `${side}: projects icon requires file or --clear`,
    iconMissingArg.exitCode !== 0 && iconMissingArg.stderr.includes("Give an image file, or --clear"),
    iconMissingArg,
  );
  const iconSet = await runCli(side, ["projects", "icon", "repo-a", "/scratch/icons/tiny.png"]);
  const rowAfterIcon = queryProjectRow(side, "repo-a");
  check(
    `${side}: projects icon uploads PNG and stores avatar`,
    iconSet.exitCode === 0 &&
      iconSet.stdout.includes("Icon set: repo-a") &&
      Boolean(rowAfterIcon?.image) &&
      existsSync(join(HOMES[side], "avatars", rowAfterIcon.image)),
    { iconSet, rowAfterIcon },
  );
  const iconClear = await runCli(side, ["projects", "icon", "repo-a", "--clear"]);
  const rowAfterIconClear = queryProjectRow(side, "repo-a");
  check(
    `${side}: projects icon --clear removes project icon`,
    iconClear.exitCode === 0 &&
      iconClear.stdout.includes("Icon cleared: repo-a") &&
      !rowAfterIconClear?.image,
    { iconClear, rowAfterIconClear },
  );

  // `settings set` + `settings get --json` + invalid key (including non-ASCII Unicode letters)
  const badKey = await runCli(side, ["projects", "settings", "set", "repo-a", "123bad", "true"]);
  check(
    `${side}: projects settings set rejects invalid key`,
    badKey.exitCode !== 0 && badKey.stderr.includes('"123bad" is not a settings key'),
    badKey,
  );
  const badUnicodeKey = await runCli(side, ["projects", "settings", "set", "repo-a", "files.aé", "true"]);
  check(
    `${side}: projects settings set rejects non-ASCII key files.aé`,
    badUnicodeKey.exitCode !== 0 && badUnicodeKey.stderr.includes('"files.aé" is not a settings key'),
    badUnicodeKey,
  );
  const asciiUnderscoreDigit = await runCli(side, ["projects", "settings", "set", "repo-a", "custom_1.flag_2", "true"]);
  check(
    `${side}: projects settings set accepts ASCII digits and underscores`,
    asciiUnderscoreDigit.exitCode === 0 && asciiUnderscoreDigit.stdout.includes("Updated: repo-a custom_1.flag_2"),
    asciiUnderscoreDigit,
  );
  const setIgnore = await runCli(side, ["projects", "settings", "set", "repo-a", "files.useIgnoreFiles", "false"]);
  const setExclude = await runCli(side, ["projects", "settings", "set", "repo-a", "files.filesExclude", '["dist","tmp"]']);
  const getSettings = await runCli(side, ["projects", "settings", "get", "repo-a", "--json"]);
  let parsedSettings = null;
  try {
    parsedSettings = JSON.parse(getSettings.stdout);
  } catch {}
  check(
    `${side}: projects settings set & get --json round-trip nested filters`,
    setIgnore.exitCode === 0 &&
      setIgnore.stdout.includes("Updated: repo-a files.useIgnoreFiles") &&
      setExclude.exitCode === 0 &&
      getSettings.exitCode === 0 &&
      parsedSettings?.files?.useIgnoreFiles === false &&
      JSON.stringify(parsedSettings?.files?.filesExclude) === '["dist","tmp"]',
    { setIgnore, setExclude, getSettings, parsedSettings },
  );

  // `reorder`
  const reorderRes = await runCli(side, ["projects", "reorder", "plain-dir", "custom-b"]);
  const afterReorder = JSON.parse((await runCli(side, ["projects", "list", "--json"])).stdout);
  check(
    `${side}: projects reorder moves named projects ahead of unlisted ones`,
    reorderRes.exitCode === 0 &&
      reorderRes.stdout.includes("Reordered: 3 projects") &&
      afterReorder.map((p) => p.name).join(",") === "plain-dir,custom-b,repo-a",
    { reorderRes, order: afterReorder.map((p) => p.name) },
  );

  // `rename` & `move`
  const renameRes = await runCli(side, ["projects", "rename", "plain-dir", "plain-renamed"]);
  check(
    `${side}: projects rename renames project`,
    renameRes.exitCode === 0 && renameRes.stdout.includes("Renamed: plain-dir → plain-renamed"),
    renameRes,
  );
  const moveRes = await runCli(side, ["projects", "move", "plain-renamed", "/scratch/work/moved-dir"]);
  check(
    `${side}: projects move updates path`,
    moveRes.exitCode === 0 && moveRes.stdout.includes("Moved: plain-renamed → /scratch/work/moved-dir"),
    moveRes,
  );

  // `clone` from local bare repo (zero network)
  const cloneParent = `/scratch/clones-${side}`;
  rmSync(cloneParent, { recursive: true, force: true });
  mkdirSync(cloneParent, { recursive: true });
  const cloneRes = await runCli(side, [
    "projects",
    "clone",
    "/scratch/bare-origin.git",
    cloneParent,
    "-n",
    "cloned-app",
  ]);
  check(
    `${side}: projects clone clones local bare repo and registers it`,
    cloneRes.exitCode === 0 &&
      cloneRes.stdout.includes(`Cloned: cloned-app → ${cloneParent}/cloned-app`) &&
      existsSync(join(cloneParent, "cloned-app", ".git")) &&
      Boolean(queryProjectRow(side, "cloned-app")),
    cloneRes,
  );

  // `remove` by folder path AND by name (files remain on disk)
  const rmByPath = await runCli(side, ["projects", "remove", "/scratch/work/moved-dir"]);
  check(
    `${side}: projects remove resolves folder path and leaves files on disk`,
    rmByPath.exitCode === 0 &&
      rmByPath.stdout.includes("Removed project: plain-renamed") &&
      !queryProjectRow(side, "plain-renamed") &&
      existsSync("/scratch/work/moved-dir"),
    rmByPath,
  );
  const rmByName = await runCli(side, ["projects", "remove", "cloned-app"]);
  check(
    `${side}: projects remove by name removes cloned-app`,
    rmByName.exitCode === 0 &&
      rmByName.stdout.includes("Removed project: cloned-app") &&
      !queryProjectRow(side, "cloned-app"),
    rmByName,
  );

  // AI-chat guards (`PPM_AI_CHAT=1`)
  const aiAddRef = await runCli(side, ["projects", "add", "/scratch/home/.ssh"], { PPM_AI_CHAT: "1" });
  check(
    `${side}: PPM_AI_CHAT=1 refuses projects add on ~/.ssh`,
    aiAddRef.exitCode !== 0 &&
      aiAddRef.stderr.includes("Not added:") &&
      aiAddRef.stderr.includes("An AI chat does not register"),
    aiAddRef,
  );
  const aiMoveRef = await runCli(side, ["projects", "move", "repo-a", "/scratch/home/.ssh"], { PPM_AI_CHAT: "1" });
  check(
    `${side}: PPM_AI_CHAT=1 refuses projects move to ~/.ssh`,
    aiMoveRef.exitCode !== 0 && aiMoveRef.stderr.includes("Not moved:"),
    aiMoveRef,
  );
  const aiCloneRef = await runCli(
    side,
    ["projects", "clone", "/scratch/bare-origin.git", "/scratch/home/.ssh", "-n", "sneaky"],
    { PPM_AI_CHAT: "1" },
  );
  check(
    `${side}: PPM_AI_CHAT=1 refuses projects clone into ~/.ssh`,
    aiCloneRef.exitCode !== 0 && aiCloneRef.stderr.includes("Not cloned:"),
    aiCloneRef,
  );
  const crossDbRef = await runCli(side, ["projects", "color", "repo-a", "#112233"], {
    PPM_AI_CHAT: "1",
    PPM_ASSISTANT_DB: "/scratch/other/ppm.dev.db",
  });
  check(
    `${side}: PPM_AI_CHAT=1 refuses cross-DB project write`,
    crossDbRef.exitCode !== 0 && crossDbRef.stderr.includes("This chat belongs to the PPM on ppm.dev.db"),
    crossDbRef,
  );
}

// =========================================================================
// 2. Live running-server mode (HTTP loopback routing + strict --instance refusal)
// =========================================================================
for (const side of SIDES) {
  const port = PORTS[side];
  await runCli(side, ["config", "set", "host", "127.0.0.1"]);
  await runCli(side, ["config", "set", "port", String(port)]);
  await runCli(side, ["config", "set", "tunnel.enabled", "false"]);

  const srv = startLiveServer(side, port);
  try {
    const healthy = await waitFor(async () => {
      const r = await fetch(`http://127.0.0.1:${port}/api/health`);
      return r.ok;
    }, 10_000);
    check(`${side}: live server answers /api/health on ${port}`, Boolean(healthy));

    const liveAdd = await runCli(side, ["projects", "add", "/scratch/work/live-dir", "-n", "live-proj"]);
    check(
      `${side}: live projects add routes over HTTP loopback`,
      liveAdd.exitCode === 0 &&
        liveAdd.stdout.includes("Added project: live-proj → /scratch/work/live-dir") &&
        liveAdd.stderr.includes(`127.0.0.1:${port}`) &&
        !liveAdd.stderr.includes("written directly"),
      liveAdd,
    );

    const liveRename = await runCli(side, ["projects", "rename", "live-proj", "live-proj-2"]);
    check(
      `${side}: live projects rename routes over HTTP`,
      liveRename.exitCode === 0 && liveRename.stdout.includes("Renamed: live-proj → live-proj-2"),
      liveRename,
    );

    const liveColor = await runCli(side, ["projects", "color", "live-proj-2", "abcdef"]);
    check(
      `${side}: live projects color routes over HTTP`,
      liveColor.exitCode === 0 &&
        liveColor.stdout.includes("Colour: live-proj-2 → #abcdef") &&
        queryProjectRow(side, "live-proj-2")?.color === "#abcdef",
      liveColor,
    );

    const liveIcon = await runCli(side, ["projects", "icon", "live-proj-2", "/scratch/icons/tiny.png"]);
    const liveRow = queryProjectRow(side, "live-proj-2");
    check(
      `${side}: live projects icon multipart upload succeeds over HTTP`,
      liveIcon.exitCode === 0 &&
        liveIcon.stdout.includes("Icon set: live-proj-2") &&
        Boolean(liveRow?.image),
      { liveIcon, liveRow },
    );

    const liveSet = await runCli(side, [
      "projects",
      "settings",
      "set",
      "live-proj-2",
      "files.useIgnoreFiles",
      "false",
    ]);
    const liveGet = await runCli(side, ["projects", "settings", "get", "live-proj-2", "--json"]);
    let liveParsed = null;
    try {
      liveParsed = JSON.parse(liveGet.stdout);
    } catch {}
    check(
      `${side}: live projects settings set + get --json route over HTTP`,
      liveSet.exitCode === 0 &&
        liveGet.exitCode === 0 &&
        liveGet.stderr.includes(`127.0.0.1:${port}`) &&
        liveParsed?.files?.useIgnoreFiles === false,
      { liveSet, liveGet, liveParsed },
    );

    const liveIconClear = await runCli(side, ["projects", "icon", "live-proj-2", "--clear"]);
    check(
      `${side}: live projects icon --clear succeeds over HTTP`,
      liveIconClear.exitCode === 0 && liveIconClear.stdout.includes("Icon cleared: live-proj-2"),
      liveIconClear,
    );

    // Strict --instance mismatch MUST refuse and NOT fall back to offline DB!
    const badInst = await runCli(side, ["--instance", "999999", "projects", "color", "live-proj-2", "#000000"]);
    check(
      `${side}: --instance 999999 refuses project write without falling back`,
      badInst.exitCode !== 0 &&
        badInst.stderr.includes("999999") &&
        queryProjectRow(side, "live-proj-2")?.color === "#abcdef",
      badInst,
    );

    const liveRm = await runCli(side, ["projects", "remove", "live-proj-2"]);
    check(
      `${side}: live projects remove succeeds over HTTP`,
      liveRm.exitCode === 0 &&
        liveRm.stdout.includes("Removed project: live-proj-2") &&
        !queryProjectRow(side, "live-proj-2"),
      liveRm,
    );
  } finally {
    try {
      srv.kill("SIGTERM");
    } catch {}
    await Promise.race([srv.exited, Bun.sleep(3000)]);
  }
}

console.log(`\nSUMMARY: ${passed} passed, ${failed} failed`);
if (failed > 0) process.exit(1);
