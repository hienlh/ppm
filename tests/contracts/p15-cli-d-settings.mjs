// Paired TS (b22b8718) == Rust contract for p15-cli-d Family 1 (24 commands):
//   theme (get, set, list, import, remove, rename)
//   ai (get, set, providers, probe, models)
//   keybindings (list, set, reset)
//   proxy (get, set, key generate)
//   device-name
//   settings (files get|set, query-audit get|set|clear, trace set)
// Exercises offline direct-fallback mode, live server HTTP mode, --json banner suppression,
// PPM_AI_CHAT=1 refusals, secret-key refusals, and strict --instance refusal.
import { writeFileSync } from "node:fs";

const PORTS = {
  ts: Number(process.env.PPM_TS_PORT || 8485),
  rs: Number(process.env.PPM_RS_PORT || 8483),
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

// Create a valid minimal VS Code theme JSON fixture for `ppm theme import`
const themeFixturePath = "/scratch/fixtures/sample-theme.json";
writeFileSync(
  themeFixturePath,
  JSON.stringify(
    {
      name: "Ocean Night",
      type: "dark",
      colors: {
        "editor.background": "#101820",
        "editor.foreground": "#e6edf3",
        "sideBar.background": "#0b1117",
        "button.background": "#2f81f7",
      },
    },
    null,
    2,
  ),
);

function parseJson(raw) {
  try {
    return JSON.parse(raw);
  } catch {
    return null;
  }
}

// =========================================================================
// 1. Offline direct-fallback parity (all 6 groups)
// =========================================================================
const results = { ts: {}, rs: {} };
const regress = { ts: {}, rs: {} };
const noBanner = (t) => t.replace(/^ {2}PPM v.*\n\n?/m, "");

for (const side of SIDES) {
  // ---- theme ----
  const themeGet = await runCli(side, ["theme", "get"]);
  const themeGetJson = await runCli(side, ["theme", "get", "--json"]);
  check(
    `${side}: theme get default prints aurora (system) and --json has no banner`,
    themeGet.exitCode === 0 &&
      themeGet.stdout.includes("aurora (system)") &&
      themeGetJson.exitCode === 0 &&
      !themeGetJson.stdout.includes("PPM v") &&
      parseJson(themeGetJson.stdout)?.style === "aurora" &&
      parseJson(themeGetJson.stdout)?.mode === "system",
    { themeGet, themeGetJson },
  );

  const themeSetBadMode = await runCli(side, ["theme", "set", "slate", "--mode", "neon"]);
  check(
    `${side}: theme set rejects bad --mode`,
    themeSetBadMode.exitCode === 1 && themeSetBadMode.stderr.includes("--mode must be one of: light, dark, system"),
    themeSetBadMode,
  );

  const themeSet = await runCli(side, ["theme", "set", "slate", "--mode", "dark"]);
  check(
    `${side}: theme set slate --mode dark succeeds offline`,
    themeSet.exitCode === 0 &&
      themeSet.stdout.includes("Theme: slate (dark)") &&
      themeSet.stderr.includes("written directly"),
    themeSet,
  );

  const themeSetKeepMode = await runCli(side, ["theme", "set", "precision"]);
  check(
    `${side}: theme set precision keeps dark mode`,
    themeSetKeepMode.exitCode === 0 && themeSetKeepMode.stdout.includes("Theme: precision (dark)"),
    themeSetKeepMode,
  );

  const themeSetMissing = await runCli(side, ["theme", "set", "does-not-exist"]);
  check(
    `${side}: theme set missing theme exits 1`,
    themeSetMissing.exitCode === 1 && themeSetMissing.stderr.includes('No theme "does-not-exist"'),
    themeSetMissing,
  );

  const themeListEmpty = await runCli(side, ["theme", "list"]);
  check(
    `${side}: theme list empty shows built-in and No imported themes`,
    themeListEmpty.exitCode === 0 &&
      themeListEmpty.stdout.includes("Built-in: aurora, slate, precision") &&
      themeListEmpty.stdout.includes("No imported themes."),
    themeListEmpty,
  );

  const themeImport = await runCli(side, ["theme", "import", themeFixturePath, "--name", "Ocean Custom"]);
  const importedIdMatch = themeImport.stdout.match(/Imported:\s+(\S+)/);
  const importedId = importedIdMatch?.[1] ?? "";
  check(
    `${side}: theme import JSON file succeeds and prints id`,
    themeImport.exitCode === 0 && importedId.startsWith("custom-") && themeImport.stdout.includes("Ocean Custom (dark)"),
    { themeImport, importedId },
  );

  const themeListJson = await runCli(side, ["theme", "list", "--json"]);
  const parsedThemeList = parseJson(themeListJson.stdout);
  check(
    `${side}: theme list --json includes builtin and imported`,
    themeListJson.exitCode === 0 &&
      Array.isArray(parsedThemeList?.builtin) &&
      parsedThemeList.builtin.join(",") === "aurora,slate,precision" &&
      parsedThemeList.imported.some((t) => t.id === importedId && t.name === "Ocean Custom"),
    { themeListJson, parsedThemeList },
  );

  const themeSetByName = await runCli(side, ["theme", "set", "ocean custom"]);
  check(
    `${side}: theme set matches imported theme case-insensitively`,
    themeSetByName.exitCode === 0 && themeSetByName.stdout.includes(`Theme: ${importedId} (dark)`),
    themeSetByName,
  );

  const themeRename = await runCli(side, ["theme", "rename", importedId, "Deep Sea"]);
  check(
    `${side}: theme rename succeeds`,
    themeRename.exitCode === 0 && themeRename.stdout.includes(`Renamed: ${importedId} → Deep Sea`),
    themeRename,
  );

  const themeRemove = await runCli(side, ["theme", "remove", importedId]);
  check(
    `${side}: theme remove succeeds`,
    themeRemove.exitCode === 0 && themeRemove.stdout.includes(`Removed: ${importedId}`),
    themeRemove,
  );

  // ---- ai ----
  const aiGetAll = await runCli(side, ["ai", "get"]);
  const aiGetKey = await runCli(side, ["ai", "get", "default_provider"]);
  const aiGetKeyPrefixed = await runCli(side, ["ai", "get", "ai.providers.claude.effort"]);
  const aiGetJson = await runCli(side, ["ai", "get", "--json"]);
  const aiGetGroup = await runCli(side, ["ai", "get", "session_collab"]);
  const aiGetMissing = await runCli(side, ["ai", "get", "no_such_key"]);
  check(
    `${side}: ai get (all, key, prefixed, group, --json, missing)`,
    aiGetAll.exitCode === 0 &&
      aiGetAll.stdout.includes("default_provider = claude") &&
      aiGetKey.exitCode === 0 &&
      aiGetKey.stdout.includes("default_provider = claude") &&
      aiGetKeyPrefixed.exitCode === 0 &&
      aiGetKeyPrefixed.stdout.includes("providers.claude.effort = high") &&
      aiGetJson.exitCode === 0 &&
      !aiGetJson.stdout.includes("PPM v") &&
      parseJson(aiGetJson.stdout)?.default_provider === "claude" &&
      aiGetGroup.exitCode === 0 &&
      parseJson(aiGetGroup.stdout.replace(/^.*PPM v[^\n]*\n\n/s, ""))?.["session_collab.maxDepth"] === 3 &&
      aiGetMissing.exitCode === 1 &&
      aiGetMissing.stderr.includes('No AI setting "no_such_key"'),
    { aiGetKey, aiGetKeyPrefixed, aiGetGroup, aiGetMissing },
  );

  const aiSetEffort = await runCli(side, ["ai", "set", "providers.claude.effort", "low"]);
  const aiSetTool = await runCli(side, ["ai", "set", "ppm_tools.open_url", "false"]);
  const aiSetCollab = await runCli(side, ["ai", "set", "session_collab.maxDepth", "4"]);
  const aiSetSecret = await runCli(side, ["ai", "set", "providers.claude.api_key", "sk-leak"]);
  const aiSetAiChatRefused = await runCli(
    side,
    ["ai", "set", "providers.claude.system_prompt", "hijack"],
    { PPM_AI_CHAT: "1" },
  );
  const aiSetToolAiChatRefused = await runCli(
    side,
    ["ai", "set", "ppm_tools.open_url", "true"],
    { PPM_AI_CHAT: "1" },
  );
  const aiSetBadTool = await runCli(side, ["ai", "set", "ppm_tools.not_a_tool", "true"]);
  check(
    `${side}: ai set writes valid keys and enforces secret/AI-chat/unknown-tool guards`,
    aiSetEffort.exitCode === 0 &&
      aiSetEffort.stdout.includes("Updated: ai.providers.claude.effort = low") &&
      aiSetTool.exitCode === 0 &&
      aiSetTool.stdout.includes("Updated: ai.ppm_tools.open_url = false") &&
      aiSetCollab.exitCode === 0 &&
      aiSetCollab.stdout.includes("Updated: ai.session_collab.maxDepth = 4") &&
      aiSetSecret.exitCode === 1 &&
      aiSetSecret.stderr.includes("is a secret and is never set on a command line") &&
      aiSetAiChatRefused.exitCode === 1 &&
      aiSetAiChatRefused.stderr.includes("refused here from an AI chat") &&
      aiSetAiChatRefused.stderr.includes("Settings → AI Provider") &&
      aiSetToolAiChatRefused.exitCode === 1 &&
      aiSetToolAiChatRefused.stderr.includes("Settings → Tools") &&
      aiSetBadTool.exitCode === 1 &&
      aiSetBadTool.stderr.includes('is not one of PPM\'s tools'),
    { aiSetEffort, aiSetTool, aiSetCollab, aiSetSecret, aiSetAiChatRefused, aiSetToolAiChatRefused, aiSetBadTool },
  );

  const aiProvidersJson = await runCli(side, ["ai", "providers", "--json"]);
  const aiModelsJson = await runCli(side, ["ai", "models", "claude", "--json"]);
  const aiModelsHuman = await runCli(side, ["ai", "models", "claude"]);
  const aiProbeBad = await runCli(side, ["ai", "probe", "unknown-prov"]);
  check(
    `${side}: ai providers/models/probe responses match`,
    aiProvidersJson.exitCode === 0 &&
      Array.isArray(parseJson(aiProvidersJson.stdout)) &&
      aiModelsJson.exitCode === 0 &&
      Array.isArray(parseJson(aiModelsJson.stdout)) &&
      parseJson(aiModelsJson.stdout).length > 0 &&
      aiModelsHuman.exitCode === 0 &&
      aiModelsHuman.stdout.includes("claude-") &&
      aiProbeBad.exitCode === 1,
    { aiProvidersJson, aiModelsJson, aiProbeBad },
  );

  // ---- keybindings ----
  const kbEmpty = await runCli(side, ["keybindings", "list"]);
  const kbEmptyJson = await runCli(side, ["keybindings", "list", "--json"]);
  const kbSetAiRefused = await runCli(side, ["keybindings", "set", "open-chat", "Mod+Shift+L"], {
    PPM_AI_CHAT: "1",
  });
  const kbSetBadId = await runCli(side, ["keybindings", "set", "Bad_Id", "Mod+K"]);
  const kbSet = await runCli(side, ["keybindings", "set", "open-chat", "Mod+Shift+L"]);
  const kbList = await runCli(side, ["keybindings", "list"]);
  const kbResetOne = await runCli(side, ["keybindings", "reset", "open-chat"]);
  const kbResetEmpty = await runCli(side, ["keybindings", "reset"]);
  check(
    `${side}: keybindings list/set/reset and AI chat guard`,
    kbEmpty.exitCode === 0 &&
      kbEmpty.stdout.includes("Every shortcut is at its default.") &&
      kbEmptyJson.exitCode === 0 &&
      kbEmptyJson.stdout.trim() === "{}" &&
      kbSetAiRefused.exitCode === 1 &&
      kbSetAiRefused.stderr.includes("Settings → Keyboard Shortcuts") &&
      kbSetBadId.exitCode === 1 &&
      kbSetBadId.stderr.includes("is not a command id") &&
      kbSet.exitCode === 0 &&
      kbSet.stdout.includes("Bound: open-chat → Mod+Shift+L") &&
      kbList.exitCode === 0 &&
      kbList.stdout.includes("open-chat  Mod+Shift+L") &&
      kbResetOne.exitCode === 0 &&
      kbResetOne.stdout.includes("Reset: open-chat") &&
      kbResetEmpty.exitCode === 0 &&
      kbResetEmpty.stdout.includes("Every shortcut is already at its default."),
    { kbEmpty, kbSetAiRefused, kbSetBadId, kbSet, kbList, kbResetOne, kbResetEmpty },
  );

  // Regression (review hold on 93cb235d): `reset ''` chooses every key (truthiness) but prints the
  // raw empty operand (`command ?? count`) => "Reset: " with nothing after it.
  await runCli(side, ["keybindings", "set", "open-chat", "Mod+Shift+L"]);
  await runCli(side, ["keybindings", "set", "toggle-sidebar", "Mod+B"]);
  const kbResetBlank = await runCli(side, ["keybindings", "reset", ""]);
  const kbAfterBlank = await runCli(side, ["keybindings", "list", "--json"]);
  regress[side].kbResetBlank = { exitCode: kbResetBlank.exitCode, stdout: noBanner(kbResetBlank.stdout) };
  check(
    `${side}: keybindings reset '' resets all keys and prints "Reset: " with the raw operand`,
    kbResetBlank.exitCode === 0 &&
      noBanner(kbResetBlank.stdout) === "Reset: \n" &&
      kbAfterBlank.stdout.trim() === "{}",
    { kbResetBlank, kbAfterBlank },
  );

  // Regression: a path through a regular file is ENOTDIR with the absolute path, as Node prints it.
  const themeNotDir = await runCli(side, ["theme", "import", `${themeFixturePath}/child`]);
  regress[side].themeNotDir = themeNotDir;
  check(
    `${side}: theme import <file>/child fails with the Node ENOTDIR text and path`,
    themeNotDir.exitCode === 1 &&
      themeNotDir.stderr.includes(`ENOTDIR: not a directory, open '${themeFixturePath}/child'`),
    themeNotDir,
  );

  // ---- proxy ----
  const proxyGet = await runCli(side, ["proxy", "get"]);
  const proxyGetJson = await runCli(side, ["proxy", "get", "--json"]);
  const proxyRevealAiRefused = await runCli(side, ["proxy", "get", "--reveal"], { PPM_AI_CHAT: "1" });
  const proxySetAiRefused = await runCli(side, ["proxy", "set", "enabled", "true"], { PPM_AI_CHAT: "1" });
  const proxySetBadKey = await runCli(side, ["proxy", "set", "authKey", "x"]);
  const proxySetBadVal = await runCli(side, ["proxy", "set", "enabled", "yes"]);
  const proxySetOn = await runCli(side, ["proxy", "set", "enabled", "true"]);
  const proxyGenAiRefused = await runCli(side, ["proxy", "key", "generate"], { PPM_AI_CHAT: "1" });
  const proxyGen = await runCli(side, ["proxy", "key", "generate"]);
  const proxyRevealJson = await runCli(side, ["proxy", "get", "--reveal", "--json"]);
  const proxyMaskedJson = await runCli(side, ["proxy", "get", "--json"]);
  const revealedKey = parseJson(proxyRevealJson.stdout)?.authKey ?? "";
  const maskedKey = parseJson(proxyMaskedJson.stdout)?.authKey ?? "";
  check(
    `${side}: proxy get/set/key generate, redaction, reveal, and AI chat guards`,
    proxyGet.exitCode === 0 &&
      proxyGet.stdout.includes("Enabled:   no") &&
      proxyGet.stdout.includes("Auth key:  (none)") &&
      proxyGetJson.exitCode === 0 &&
      parseJson(proxyGetJson.stdout)?.enabled === false &&
      proxyRevealAiRefused.exitCode === 1 &&
      proxyRevealAiRefused.stderr.includes("Settings → API Proxy") &&
      proxySetAiRefused.exitCode === 1 &&
      proxySetBadKey.exitCode === 1 &&
      proxySetBadKey.stderr.includes('Only "enabled" can be set here') &&
      proxySetBadVal.exitCode === 1 &&
      proxySetBadVal.stderr.includes("enabled takes true or false") &&
      proxySetOn.exitCode === 0 &&
      proxySetOn.stdout.includes("Proxy: on") &&
      proxyGenAiRefused.exitCode === 1 &&
      proxyGen.exitCode === 0 &&
      proxyGen.stdout.includes("New auth key:") &&
      revealedKey.startsWith("ppm-proxy-") &&
      revealedKey.length > 20 &&
      maskedKey.endsWith("…") &&
      maskedKey !== revealedKey,
    { proxyGet, proxySetOn, proxyGen, revealedKey, maskedKey },
  );

  // ---- device-name ----
  const dnSet = await runCli(side, ["device-name", "Workstation-A"]);
  const dnClear = await runCli(side, ["device-name", ""]);
  check(
    `${side}: device-name sets and clears`,
    dnSet.exitCode === 0 &&
      dnSet.stdout.includes("Device name: Workstation-A") &&
      dnClear.exitCode === 0 &&
      dnClear.stdout.includes("Device name: (none)"),
    { dnSet, dnClear },
  );

  // ---- settings files / query-audit / trace ----
  const filesGet = await runCli(side, ["settings", "files", "get"]);
  const filesSet = await runCli(side, [
    "settings",
    "files",
    "set",
    "--exclude",
    "dist/**",
    "*.log",
    "--search-exclude",
    "vendor/**",
    "--use-ignore-files",
    "false",
  ]);
  const filesGetJson = await runCli(side, ["settings", "files", "get", "--json"]);
  const parsedFiles = parseJson(filesGetJson.stdout);
  const filesClearExclude = await runCli(side, ["settings", "files", "set", "--exclude", ""]);
  const filesAfterClear = parseJson((await runCli(side, ["settings", "files", "get", "--json"])).stdout);
  check(
    `${side}: settings files get/set including variadic globs and empty-string clear`,
    filesGet.exitCode === 0 &&
      filesGet.stdout.includes("Honour .gitignore:") &&
      filesSet.exitCode === 0 &&
      filesSet.stdout.includes("Updated: the global file filters") &&
      parsedFiles?.filesExclude?.join(",") === "dist/**,*.log" &&
      parsedFiles?.searchExclude?.join(",") === "vendor/**" &&
      parsedFiles?.useIgnoreFiles === false &&
      filesClearExclude.exitCode === 0 &&
      Array.isArray(filesAfterClear?.filesExclude) &&
      filesAfterClear.filesExclude.length === 0,
    { filesGet, filesSet, parsedFiles, filesAfterClear },
  );

  const auditGet = await runCli(side, ["settings", "query-audit", "get"]);
  const auditSet = await runCli(side, ["settings", "query-audit", "set", "--retention-days", "14", "--max-size-mb", "120"]);
  const auditGetJson = await runCli(side, ["settings", "query-audit", "get", "--json"]);
  const auditClearNoYes = await runCli(side, ["settings", "query-audit", "clear"]);
  const auditClearAiRefused = await runCli(side, ["settings", "query-audit", "clear", "--yes"], {
    PPM_AI_CHAT: "1",
  });
  const auditClearYes = await runCli(side, ["settings", "query-audit", "clear", "--yes"]);
  check(
    `${side}: settings query-audit get/set/clear and guards`,
    auditGet.exitCode === 0 &&
      auditGet.stdout.includes("Kept for 30 days, at most 500 MB") &&
      auditSet.exitCode === 0 &&
      auditSet.stdout.includes("Updated: kept for 14 days, at most 120 MB") &&
      parseJson(auditGetJson.stdout)?.retention_days === 14 &&
      parseJson(auditGetJson.stdout)?.max_size_mb === 120 &&
      auditClearNoYes.exitCode === 1 &&
      auditClearNoYes.stderr.includes("Run it again with --yes to go ahead.") &&
      auditClearAiRefused.exitCode === 1 &&
      auditClearAiRefused.stderr.includes("Settings → Storage") &&
      auditClearYes.exitCode === 0 &&
      auditClearYes.stdout.includes("Cleared: 0 statements"),
    { auditGet, auditSet, auditClearNoYes, auditClearAiRefused, auditClearYes },
  );

  const traceAiRefused = await runCli(side, ["settings", "trace", "set", "--retention-days", "7"], {
    PPM_AI_CHAT: "1",
  });
  const traceBadNum = await runCli(side, ["settings", "trace", "set", "--retention-days", "3.5"]);
  const traceSet = await runCli(side, ["settings", "trace", "set", "--retention-days", "15", "--max-size-mb", "200"]);
  check(
    `${side}: settings trace set validation, AI-chat refusal, and update`,
    traceAiRefused.exitCode === 1 &&
      traceAiRefused.stderr.includes("Settings → Storage") &&
      traceBadNum.exitCode === 1 &&
      traceBadNum.stderr.includes('--retention-days takes a whole number, got "3.5"') &&
      traceSet.exitCode === 0 &&
      traceSet.stdout.includes("Updated: kept for 15 days, at most 200 MB"),
    { traceAiRefused, traceBadNum, traceSet },
  );

  // ---- strict --instance refusal (never falls back to direct DB) ----
  const strictRefused = await runCli(side, ["--instance", "999999", "theme", "set", "aurora"]);
  check(
    `${side}: --instance mismatch refuses instead of falling back`,
    strictRefused.exitCode === 1 && !strictRefused.stderr.includes("written directly"),
    strictRefused,
  );

  results[side] = {
    themeGetJson: parseJson(themeGetJson.stdout),
    parsedFiles,
  };
}

check(
  "ts == rs: default theme JSON and files JSON match identically",
  JSON.stringify(results.ts.themeGetJson) === JSON.stringify(results.rs.themeGetJson) &&
    JSON.stringify(results.ts.parsedFiles) === JSON.stringify(results.rs.parsedFiles),
  results,
);

check(
  "ts == rs: keybindings reset '' and theme import ENOTDIR print the same bytes",
  JSON.stringify(regress.ts) === JSON.stringify(regress.rs),
  regress,
);

// =========================================================================
// 2. Live running-server HTTP round-trip parity
// =========================================================================
for (const side of SIDES) {
  const port = PORTS[side];
  const proc = startLiveServer(side, port);
  try {
    const ready = await waitFor(async () => {
      const r = await fetch(`http://127.0.0.1:${port}/api/health`).catch(() => null);
      return r && r.ok;
    }, 15_000);
    check(`${side}: live server started on port ${port}`, Boolean(ready));
    if (!ready) continue;

    const liveThemeSet = await runCli(side, ["theme", "set", "aurora", "--mode", "light"]);
    const liveThemeGet = await runCli(side, ["theme", "get", "--json"]);
    check(
      `${side}: live theme set & get go through running server`,
      liveThemeSet.exitCode === 0 &&
        liveThemeSet.stdout.includes("Theme: aurora (light)") &&
        liveThemeSet.stderr.includes(`at 127.0.0.1:${port}`) &&
        !liveThemeSet.stderr.includes("written directly") &&
        parseJson(liveThemeGet.stdout)?.style === "aurora" &&
        parseJson(liveThemeGet.stdout)?.mode === "light",
      { liveThemeSet, liveThemeGet },
    );

    const liveDn = await runCli(side, ["device-name", "Live-Box"]);
    check(
      `${side}: live device-name goes through running server`,
      liveDn.exitCode === 0 &&
        liveDn.stdout.includes("Device name: Live-Box") &&
        liveDn.stderr.includes(`at 127.0.0.1:${port}`),
      liveDn,
    );

    const liveKb = await runCli(side, ["keybindings", "set", "toggle-sidebar", "Mod+B"]);
    const liveKbList = await runCli(side, ["keybindings", "list", "--json"]);
    check(
      `${side}: live keybindings set & list round-trip`,
      liveKb.exitCode === 0 && parseJson(liveKbList.stdout)?.["toggle-sidebar"] === "Mod+B",
      { liveKb, liveKbList },
    );

    const liveAiSet = await runCli(side, ["ai", "set", "providers.claude.effort", "medium"]);
    const liveAiGet = await runCli(side, ["ai", "get", "providers.claude.effort"]);
    check(
      `${side}: live ai set & get round-trip`,
      liveAiSet.exitCode === 0 &&
        liveAiGet.exitCode === 0 &&
        liveAiGet.stdout.includes("providers.claude.effort = medium"),
      { liveAiSet, liveAiGet },
    );

    const liveProxyOff = await runCli(side, ["proxy", "set", "enabled", "false"]);
    const liveProxyGet = await runCli(side, ["proxy", "get", "--json"]);
    check(
      `${side}: live proxy set & get round-trip`,
      liveProxyOff.exitCode === 0 &&
        liveProxyOff.stdout.includes("Proxy: off") &&
        parseJson(liveProxyGet.stdout)?.enabled === false,
      { liveProxyOff, liveProxyGet },
    );
  } finally {
    proc.kill();
    await proc.exited.catch(() => {});
  }
}

console.log(`\nSummary: ${passed} passed, ${failed} failed`);
process.exit(failed === 0 ? 0 : 1);
