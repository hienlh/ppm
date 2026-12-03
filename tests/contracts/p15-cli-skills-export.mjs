// Paired TS (b22b8718) == Rust contract for p15-cli Slice (b5):
//   - `ppm export skill` (preview, --output, --install, --scope user|project, --format claude-code|codex|antigravity,
//     .bak- rotation without chaining, read-only references/db-schema.md)
//   - `ppm skills` / `skills list` / `skills search` / `skills info` (human & --json, priority overrides,
//     strict vs relaxed roots, claude provider filter on search, fuzzy typo search)
//   - Live shell env propagation (`PPM_PROFILE` & `PPM_INSTANCE_ID` overwriting stale parent env on default & dev servers)
//
// Strictly isolated inside `bwrap --unshare-all` with scratch HOME / PPM_HOME / PPM_RS_HOME.
import { existsSync, lstatSync, mkdirSync, readdirSync, readFileSync, rmSync, symlinkSync, writeFileSync } from "node:fs";
import { join } from "node:path";

const PORTS = {
  ts: Number(process.env.PPM_TS_PORT || 8495),
  rs: Number(process.env.PPM_RS_PORT || 8497),
  tsDev: Number(process.env.PPM_TS_DEV_PORT || 8505),
  rsDev: Number(process.env.PPM_RS_DEV_PORT || 8507),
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

async function runCli(side, args, opts = {}) {
  const cmd =
    side === "ts"
      ? ["/tools/bun", "/oracle/src/index.ts", ...args]
      : ["/tools/ppm-server", ...args];
  const proc = Bun.spawn(cmd, {
    cwd: opts.cwd || "/oracle",
    env: baseEnv(opts.env || {}),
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

function startLiveServer(side, port, extraEnv = {}, profile = null) {
  // TS reads the daemon's profile only from the third `__serve__` argument, never from PPM_PROFILE.
  const args = ["__serve__", String(port), "127.0.0.1", ...(profile ? [profile] : [])];
  const cmd =
    side === "ts"
      ? ["/tools/bun", "/oracle/src/index.ts", ...args]
      : ["/tools/ppm-server", ...args];
  return Bun.spawn(cmd, {
    cwd: "/oracle",
    env: baseEnv({ PPM_RS_WEB_DIST: "/scratch/web", ...extraEnv }),
    stdin: "ignore",
    stdout: "ignore",
    stderr: "pipe",
  });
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

function findEndpoint(home, dbPrefix) {
  try {
    const files = readdirSync(home).filter(
      (f) => f.startsWith(`server-endpoint.${dbPrefix}.`) && f.endsWith(".json"),
    );
    if (files.length === 0) return null;
    return JSON.parse(readFileSync(join(home, files[0]), "utf-8"));
  } catch {
    return null;
  }
}

// =========================================================================
// 1. `ppm export skill` (preview, validation, --output, --install scopes & formats, backups, db-schema)
// =========================================================================
const expectedSkillMd = readFileSync("/oracle/assets/skills/ppm/SKILL.md", "utf-8");

for (const side of SIDES) {
  const sideHome = `/scratch/export-home-${side}`;
  const sideCwd = `/scratch/export-proj-${side}`;
  const customOut = `/scratch/export-out-${side}`;
  const dbHome = `/scratch/export-dbhome-${side}`;
  rmSync(sideHome, { recursive: true, force: true });
  rmSync(sideCwd, { recursive: true, force: true });
  rmSync(customOut, { recursive: true, force: true });
  rmSync(dbHome, { recursive: true, force: true });
  mkdirSync(sideHome, { recursive: true });
  mkdirSync(sideCwd, { recursive: true });
  mkdirSync(dbHome, { recursive: true });

  const env = {
    HOME: sideHome,
    PPM_HOME: dbHome,
    PPM_RS_HOME: dbHome,
  };

  // Preview mode prints banner + exact SKILL.md
  const preview = await runCli(side, ["export", "skill"], { env });
  check(
    `${side}: export skill preview prints banner and exact SKILL.md`,
    preview.exitCode === 0 &&
      preview.stdout.includes("PPM v") &&
      preview.stdout.endsWith(expectedSkillMd),
    { exitCode: preview.exitCode, len: preview.stdout.length, tail: preview.stdout.slice(-80) },
  );

  // Invalid format & invalid scope errors
  const badFmt = await runCli(side, ["export", "skill", "--format", "bogus"], { env });
  check(
    `${side}: export skill rejects unsupported --format`,
    badFmt.exitCode !== 0 &&
      badFmt.stderr.includes("Unsupported format: bogus. Supported formats: 'claude-code', 'codex', 'antigravity'."),
    badFmt,
  );
  const badScope = await runCli(side, ["export", "skill", "--scope", "global"], { env });
  check(
    `${side}: export skill rejects invalid --scope`,
    badScope.exitCode !== 0 &&
      badScope.stderr.includes("Invalid scope: global. Use 'user' or 'project'."),
    badScope,
  );

  // --output installs all 4 bundled files + read-only missing db-schema.md without creating DB
  const outRes = await runCli(side, ["export", "skill", "--output", customOut], { env });
  const dbSchema1 = existsSync(join(customOut, "references/db-schema.md"))
    ? readFileSync(join(customOut, "references/db-schema.md"), "utf-8")
    : "";
  const dbName = side === "ts" ? "ppm.db" : "ppm-rs.db";
  check(
    `${side}: export skill --output installs 4 bundled files + missing db-schema without creating DB`,
    outRes.exitCode === 0 &&
      outRes.stdout.includes(`Installed PPM skill → ${customOut}`) &&
      readFileSync(join(customOut, "SKILL.md"), "utf-8") === expectedSkillMd &&
      existsSync(join(customOut, "references/cli-reference.md")) &&
      existsSync(join(customOut, "references/common-tasks.md")) &&
      existsSync(join(customOut, "references/http-api.md")) &&
      dbSchema1.includes("Database not found at") &&
      !existsSync(join(dbHome, dbName)),
    { outRes, dbSchema1 },
  );

  // Re-install backs up existing 5 .md files to .bak-<ts>, and a 3rd install does not chain .bak-.bak-
  const reinstall = await runCli(side, ["export", "skill", "--output", customOut], { env });
  const topBak = readdirSync(customOut).filter((f) => f.includes(".bak-"));
  const refBak = readdirSync(join(customOut, "references")).filter((f) => f.includes(".bak-"));
  check(
    `${side}: export skill re-install backs up 5 existing .md files`,
    reinstall.exitCode === 0 &&
      reinstall.stdout.includes("Backed up 5 existing file(s) with .bak-<timestamp> suffix.") &&
      topBak.length === 1 &&
      refBak.length === 4,
    { reinstall, topBak, refBak },
  );
  const thirdInstall = await runCli(side, ["export", "skill", "--output", customOut], { env });
  const chained = [
    ...readdirSync(customOut),
    ...readdirSync(join(customOut, "references")),
  ].filter((f) => f.split(".bak-").length > 2);
  check(
    `${side}: third install never creates .bak-.bak- chains`,
    thirdInstall.exitCode === 0 &&
      thirdInstall.stdout.includes("Backed up 5 existing file(s)") &&
      chained.length === 0,
    { thirdInstall, chained },
  );

  // User-scope installs for all 3 formats (isolated in scratch sideHome)
  for (const [fmt, relTarget] of [
    ["claude-code", ".claude/skills/ppm"],
    ["codex", ".agents/skills/ppm"],
    ["antigravity", ".gemini/config/skills/ppm"],
  ]) {
    const r = await runCli(side, ["export", "skill", "--install", "--scope", "user", "--format", fmt], { env });
    const target = join(sideHome, relTarget);
    check(
      `${side}: export skill --install --scope user --format ${fmt} writes ${relTarget}`,
      r.exitCode === 0 &&
        r.stdout.includes(`Installed PPM skill → ${target}`) &&
        existsSync(join(target, "SKILL.md")),
      { r, target },
    );
  }

  // Project-scope installs for claude-code and codex/antigravity (isolated in scratch sideCwd)
  for (const [fmt, relTarget] of [
    ["claude-code", ".claude/skills/ppm"],
    ["codex", ".agents/skills/ppm"],
    ["antigravity", ".agents/skills/ppm"],
  ]) {
    const r = await runCli(
      side,
      ["export", "skill", "--install", "--scope", "project", "--format", fmt],
      { env, cwd: sideCwd },
    );
    const target = join(sideCwd, relTarget);
    check(
      `${side}: export skill --install --scope project --format ${fmt} writes ${relTarget}`,
      r.exitCode === 0 &&
        r.stdout.includes(`Installed PPM skill → ${target}`) &&
        existsSync(join(target, "SKILL.md")),
      { r, target },
    );
  }

  // Populated DB schema snapshot (initialize DB via config set, then export)
  const seed = await runCli(side, ["config", "set", "port", "8499"], { env });
  const schemaOut = `/scratch/export-schema-${side}`;
  rmSync(schemaOut, { recursive: true, force: true });
  const popRes = await runCli(side, ["export", "skill", "--output", schemaOut], { env });
  const dbSchema2 = existsSync(join(schemaOut, "references/db-schema.md"))
    ? readFileSync(join(schemaOut, "references/db-schema.md"), "utf-8")
    : "";
  check(
    `${side}: export skill renders populated read-only db-schema.md tables`,
    seed.exitCode === 0 &&
      popRes.exitCode === 0 &&
      dbSchema2.includes("## config") &&
      dbSchema2.includes("| Column | Type | Nullable | PK | Default |"),
    { seed, popRes, head: dbSchema2.slice(0, 400) },
  );
}

// =========================================================================
// 2. `ppm skills` / `list` / `search` / `info` (paired TS == RS parity)
// =========================================================================
const skillsHome = "/scratch/skills-home";
const skillsProj = "/scratch/skills-proj";
rmSync(skillsHome, { recursive: true, force: true });
rmSync(skillsProj, { recursive: true, force: true });
mkdirSync(join(skillsProj, ".git"), { recursive: true });
mkdirSync(join(skillsProj, ".ppm/skills/deploy"), { recursive: true });
mkdirSync(join(skillsHome, ".claude/skills/deploy"), { recursive: true });
mkdirSync(join(skillsProj, ".claude/commands"), { recursive: true });
mkdirSync(join(skillsProj, ".agents/skills/codex-only"), { recursive: true });
mkdirSync(join(skillsHome, ".gemini/config/skills/agy-only"), { recursive: true });

writeFileSync(
  join(skillsProj, ".ppm/skills/deploy/SKILL.md"),
  "---\nname: deploy\ndescription: Project deploy skill\n---\nProject body\n",
);
writeFileSync(
  join(skillsHome, ".claude/skills/deploy/SKILL.md"),
  "---\nname: deploy\ndescription: User deploy skill\n---\nUser body\n",
);
writeFileSync(
  join(skillsProj, ".ppm/skills/quick-tip.md"),
  "---\ndescription: Relaxed project skill\n---\nTip\n",
);
writeFileSync(
  join(skillsHome, ".claude/skills/ignored-loose.md"),
  "---\ndescription: Strict user root ignores loose md\n---\nIgnored\n",
);
writeFileSync(
  join(skillsProj, ".claude/commands/review.md"),
  "---\ndescription: Review current diff\nargument-hint: <branch>\n---\nReview\n",
);
// A valid description with a lone 0xff in the body: TS reads utf-8 and replaces the byte.
writeFileSync(
  join(skillsProj, ".claude/commands/demo.md"),
  Buffer.concat([Buffer.from("---\ndescription: Demo command\n---\nbody "), Buffer.from([0xff])]),
);
writeFileSync(
  join(skillsProj, ".agents/skills/codex-only/SKILL.md"),
  "---\nname: codex-only\ndescription: Agents ecosystem skill\n---\nCodex\n",
);
writeFileSync(
  join(skillsHome, ".gemini/config/skills/agy-only/SKILL.md"),
  "---\nname: agy-only\ndescription: Antigravity user skill\n---\nAgy\n",
);

const skillsEnv = { HOME: skillsHome };
const listJsonBySide = {};
const searchDeployBySide = {};

for (const side of SIDES) {
  // Default `ppm skills --project <proj>` (human list with banner)
  const defRes = await runCli(side, ["skills", "--project", skillsProj], { env: skillsEnv });
  check(
    `${side}: skills --project prints banner, roots, active items, and shadowed section`,
    defRes.exitCode === 0 &&
      defRes.stdout.includes("PPM v") &&
      defRes.stdout.includes("Skill Roots:") &&
      defRes.stdout.includes("deploy") &&
      defRes.stdout.includes("project-ppm") &&
      defRes.stdout.includes("review") &&
      defRes.stdout.includes("Shadowed:") &&
      defRes.stdout.includes("shadowed by project-ppm"),
    defRes,
  );

  // `ppm skills list --json --project <proj>`
  const listRes = await runCli(side, ["skills", "list", "--json", "--project", skillsProj], {
    env: skillsEnv,
    cwd: skillsProj,
  });
  let listParsed = null;
  try {
    listParsed = JSON.parse(listRes.stdout);
  } catch {}
  listJsonBySide[side] = listParsed;
  const activeMap = new Map((listParsed?.active || []).map((i) => [`${i.type}:${i.name}`, i]));
  check(
    `${side}: skills list --json returns active, shadowed, roots with no banner`,
    listRes.exitCode === 0 &&
      !listRes.stdout.includes("PPM v") &&
      listParsed !== null &&
      activeMap.get("skill:deploy")?.source === "project-ppm" &&
      activeMap.get("skill:quick-tip")?.source === "project-ppm" &&
      !activeMap.has("skill:ignored-loose") &&
      activeMap.get("command:review")?.argumentHint === "<branch>" &&
      activeMap.get("skill:codex-only")?.source === "project-agents" &&
      activeMap.get("skill:agy-only")?.source === "user-antigravity" &&
      activeMap.get("builtin:skills")?.source === "bundled" &&
      (listParsed.shadowed || []).some(
        (s) => s.name === "deploy" && s.source === "user-claude" && s.shadowedBy?.source === "project-ppm",
      ),
    { exitCode: listRes.exitCode, stdout: listRes.stdout.slice(0, 600) },
  );

  // The invalid-UTF-8 command is still listed and answers `info`, like TS.
  const demoItem = (listParsed?.active || []).find((i) => i.name === "demo");
  const demoInfo = await runCli(side, ["skills", "info", "demo", "--json"], {
    env: skillsEnv,
    cwd: skillsProj,
  });
  let demoInfoParsed = null;
  try {
    demoInfoParsed = JSON.parse(demoInfo.stdout);
  } catch {}
  check(
    `${side}: a command whose body has an invalid UTF-8 byte is still listed and found by info`,
    demoItem?.type === "command" &&
      demoItem?.description === "Demo command" &&
      demoInfo.exitCode === 0 &&
      demoInfoParsed?.name === "demo",
    { demoItem, info: demoInfo.stdout.slice(0, 300) },
  );

  // The bundled `ppm` skill comes from the built artifact itself: the Rust binary sits in /tools
  // with no assets beside it (and the working directory is never searched), so this passes only
  // when the skill embedded in the executable is exposed.
  const bundledInfo = await runCli(side, ["skills", "info", "ppm", "--json"], {
    env: skillsEnv,
    cwd: "/scratch",
  });
  let bundledParsed = null;
  try {
    bundledParsed = JSON.parse(bundledInfo.stdout);
  } catch {}
  check(
    `${side}: skills info ppm finds the bundled skill in an empty project and HOME`,
    bundledInfo.exitCode === 0 &&
      bundledParsed?.name === "ppm" &&
      bundledParsed?.source === "bundled" &&
      String(bundledParsed?.filePath || "").endsWith("/skills/ppm/SKILL.md"),
    { exitCode: bundledInfo.exitCode, stdout: bundledInfo.stdout.slice(0, 300) },
  );

  // Rust-only: the embedded skill is served from memory, so a read command writes nothing under
  // the PPM dir. Plant a link where a cache used to live: it must stay a link to an untouched
  // sentinel directory, and no file may appear anywhere under PPM_RS_HOME for the skill.
  if (side === "rs") {
    const sentinelDir = "/scratch/sentinel-dir";
    const cacheDir = "/scratch/rust/bundled-skills";
    rmSync(sentinelDir, { recursive: true, force: true });
    mkdirSync(sentinelDir, { recursive: true });
    writeFileSync(join(sentinelDir, "sentinel.txt"), "do not touch");
    rmSync(cacheDir, { recursive: true, force: true });
    symlinkSync(sentinelDir, cacheDir);
    const linked = await runCli(side, ["skills", "info", "ppm", "--json"], {
      env: skillsEnv,
      cwd: "/scratch",
    });
    let linkedParsed = null;
    try {
      linkedParsed = JSON.parse(linked.stdout);
    } catch {}
    check(
      "rs: skills info ppm writes nothing: a planted link stays and its target is untouched",
      linked.exitCode === 0 &&
        linkedParsed?.name === "ppm" &&
        readdirSync(sentinelDir).join(",") === "sentinel.txt" &&
        readFileSync(join(sentinelDir, "sentinel.txt"), "utf8") === "do not touch" &&
        lstatSync(cacheDir).isSymbolicLink(),
      { exitCode: linked.exitCode, stderr: linked.stderr.slice(0, 200), entries: readdirSync(sentinelDir) },
    );
    rmSync(cacheDir, { force: true });
  }

  // TS quirk, kept on purpose: `skills` declares `--project` and so does each subcommand, the
  // parent consumes the flag wherever it stands, and the subcommand's own default
  // (`process.cwd()`) wins the merge. So list/search/info always read the working directory; only
  // bare `ppm skills --project X` honours X.
  const elsewhere = await runCli(side, ["skills", "list", "--json", "--project", "/scratch/nowhere"], {
    env: skillsEnv,
    cwd: skillsProj,
  });
  const elsewhereBack = await runCli(side, ["skills", "list", "--json", "--project", skillsProj], {
    env: skillsEnv,
    cwd: "/scratch",
  });
  let elsParsed = null;
  let elsBackParsed = null;
  try {
    elsParsed = JSON.parse(elsewhere.stdout);
    elsBackParsed = JSON.parse(elsewhereBack.stdout);
  } catch {}
  const srcOf = (j, n) => (j?.active || []).find((i) => i.name === n)?.source;
  check(
    `${side}: skills list ignores --project and reads the working directory`,
    elsewhere.exitCode === 0 &&
      srcOf(elsParsed, "deploy") === "project-ppm" &&
      elsewhereBack.exitCode === 0 &&
      srcOf(elsBackParsed, "deploy") === "user-claude",
    { elsewhere: elsewhere.stdout.slice(0, 200), elsewhereBack: elsewhereBack.stdout.slice(0, 200) },
  );

  // `ppm skills search deploy --json` + fuzzy typo `dploy` + claude-filtered `codex-only`
  const searchRes = await runCli(
    side,
    ["skills", "search", "deploy", "--json", "--project", skillsProj],
    { env: skillsEnv, cwd: skillsProj },
  );
  let searchParsed = null;
  try {
    searchParsed = JSON.parse(searchRes.stdout);
  } catch {}
  searchDeployBySide[side] = searchParsed;
  check(
    `${side}: skills search deploy --json returns flat SlashItems starting with deploy`,
    searchRes.exitCode === 0 &&
      !searchRes.stdout.includes("PPM v") &&
      Array.isArray(searchParsed) &&
      searchParsed.length >= 1 &&
      searchParsed[0].name === "deploy" &&
      !("source" in searchParsed[0]) &&
      !("filePath" in searchParsed[0]),
    { searchRes, searchParsed },
  );

  const typoRes = await runCli(
    side,
    ["skills", "search", "dploy", "--json", "--project", skillsProj],
    { env: skillsEnv, cwd: skillsProj },
  );
  let typoParsed = null;
  try {
    typoParsed = JSON.parse(typoRes.stdout);
  } catch {}
  check(
    `${side}: skills search typo 'dploy' finds deploy via Levenshtein fuzzy match`,
    typoRes.exitCode === 0 &&
      Array.isArray(typoParsed) &&
      typoParsed.some((i) => i.name === "deploy"),
    { typoRes, typoParsed },
  );

  const filteredRes = await runCli(
    side,
    ["skills", "search", "codex-only", "--json", "--project", skillsProj],
    { env: skillsEnv, cwd: skillsProj },
  );
  let filteredParsed = null;
  try {
    filteredParsed = JSON.parse(filteredRes.stdout);
  } catch {}
  check(
    `${side}: skills search excludes project-agents (matching default providerId=claude)`,
    filteredRes.exitCode === 0 &&
      Array.isArray(filteredParsed) &&
      !filteredParsed.some((i) => i.name === "codex-only"),
    { filteredRes, filteredParsed },
  );

  const noMatchRes = await runCli(
    side,
    ["skills", "search", "zzznomatch999", "--project", skillsProj],
    { env: skillsEnv, cwd: skillsProj },
  );
  check(
    `${side}: skills search human prints No matches message`,
    noMatchRes.exitCode === 0 && noMatchRes.stdout.includes('No matches for "zzznomatch999"'),
    noMatchRes,
  );

  // `ppm skills info` (active JSON, human, builtin, missing)
  const infoJson = await runCli(
    side,
    ["skills", "info", "deploy", "--json", "--project", skillsProj],
    { env: skillsEnv, cwd: skillsProj },
  );
  let infoParsed = null;
  try {
    infoParsed = JSON.parse(infoJson.stdout);
  } catch {}
  check(
    `${side}: skills info deploy --json returns full item with source and filePath`,
    infoJson.exitCode === 0 &&
      !infoJson.stdout.includes("PPM v") &&
      infoParsed?.name === "deploy" &&
      infoParsed?.source === "project-ppm" &&
      infoParsed?.filePath === join(skillsProj, ".ppm/skills/deploy/SKILL.md"),
    { infoJson, infoParsed },
  );

  const infoBuiltin = await runCli(
    side,
    ["skills", "info", "skills", "--project", skillsProj],
    { env: skillsEnv, cwd: skillsProj },
  );
  check(
    `${side}: skills info builtin shows (built-in) path`,
    infoBuiltin.exitCode === 0 &&
      infoBuiltin.stdout.includes("/skills") &&
      infoBuiltin.stdout.includes("Path:        (built-in)"),
    infoBuiltin,
  );

  const infoMissing = await runCli(
    side,
    ["skills", "info", "missing-skill-xyz", "--json", "--project", skillsProj],
    { env: skillsEnv, cwd: skillsProj },
  );
  check(
    `${side}: skills info missing exits 1 without banner under --json`,
    infoMissing.exitCode !== 0 &&
      !infoMissing.stdout.includes("PPM v") &&
      infoMissing.stderr.includes('Skill "missing-skill-xyz" not found'),
    infoMissing,
  );
}

// Paired TS == RS structural parity on `skills list --json` and `skills search deploy --json`
const normItems = (arr) =>
  (arr || []).map((i) => `${i.type}|${i.name}|${i.source}|${i.scope}|${i.description}`).sort();
const normShadow = (arr) =>
  (arr || []).map((s) => `${s.type}|${s.name}|${s.source}->${s.shadowedBy?.source}`).sort();
check(
  "paired: skills list --json active & shadowed items match TS == RS",
  JSON.stringify(normItems(listJsonBySide.ts?.active)) ===
    JSON.stringify(normItems(listJsonBySide.rs?.active)) &&
    JSON.stringify(normShadow(listJsonBySide.ts?.shadowed)) ===
      JSON.stringify(normShadow(listJsonBySide.rs?.shadowed)),
  {
    tsActive: normItems(listJsonBySide.ts?.active),
    rsActive: normItems(listJsonBySide.rs?.active),
    tsShadow: normShadow(listJsonBySide.ts?.shadowed),
    rsShadow: normShadow(listJsonBySide.rs?.shadowed),
  },
);
check(
  "paired: skills search deploy --json item order matches TS == RS",
  JSON.stringify((searchDeployBySide.ts || []).map((i) => i.name)) ===
    JSON.stringify((searchDeployBySide.rs || []).map((i) => i.name)),
  {
    ts: (searchDeployBySide.ts || []).map((i) => i.name),
    rs: (searchDeployBySide.rs || []).map((i) => i.name),
  },
);

// =========================================================================
// 3. Live `PPM_PROFILE` and `PPM_INSTANCE_ID` shell propagation (default & dev)
// =========================================================================
const shellProjDir = "/scratch/shell-env-proj";
mkdirSync(shellProjDir, { recursive: true });

async function checkShellEnvPropagation(side, port, profile, extraServerEnv) {
  const home = HOMES[side];
  const dbBase = profile ? `ppm.${profile}.db` : side === "ts" ? "ppm.db" : "ppm-rs.db";
  const profileArgs = profile ? ["--profile", profile] : [];

  // Disable auth + add project offline before starting live server so /shell/run is reachable cleanly
  await runCli(side, [...profileArgs, "config", "set", "auth.enabled", "false"]);
  await runCli(side, [...profileArgs, "projects", "add", shellProjDir, "--name", "envdemo"]);

  const srv = startLiveServer(side, port, extraServerEnv, profile);
  try {
    const ep = await waitFor(() => findEndpoint(home, dbBase), 10_000, 100);
    const label = `${side}(${profile || "default"})`;
    check(
      `${label}: live server published endpoint with instanceId`,
      ep !== null && typeof ep.instanceId === "string" && ep.instanceId.length > 0,
      { ep, home, dbBase },
    );
    if (!ep) return;

    const resp = await fetch(`http://127.0.0.1:${port}/api/project/envdemo/shell/run`, {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify({
        command: `printf 'PROF=<%s>\\nINST=<%s>\\nAI=<%s>\\n' "$PPM_PROFILE" "$PPM_INSTANCE_ID" "\${PPM_AI_CHAT:-}"`,
      }),
    });
    const body = await resp.json();
    const output = body?.data?.output ?? "";
    const expectedProf = profile || "";
    check(
      `${label}: /shell/run propagates PPM_PROFILE=<${expectedProf}>, PPM_INSTANCE_ID=<${ep.instanceId}>, and strips PPM_AI_CHAT`,
      resp.status === 200 &&
        output.includes(`PROF=<${expectedProf}>`) &&
        output.includes(`INST=<${ep.instanceId}>`) &&
        output.includes("AI=<>"),
      { status: resp.status, body, expectedProf, expectedInst: ep.instanceId },
    );
  } finally {
    try {
      srv.kill("SIGTERM");
    } catch {}
    await Promise.race([srv.exited, Bun.sleep(3000)]);
  }
}

for (const side of SIDES) {
  // Default profile server launched with STALE PPM_PROFILE & PPM_INSTANCE_ID in parent env
  await checkShellEnvPropagation(side, PORTS[side], null, {
    PPM_PROFILE: "",
    PPM_INSTANCE_ID: "stale-parent-instance",
    PPM_AI_CHAT: "1",
  });
  // Named `dev` profile server
  await checkShellEnvPropagation(
    side,
    side === "ts" ? PORTS.tsDev : PORTS.rsDev,
    "dev",
    {
      PPM_PROFILE: "dev",
      PPM_INSTANCE_ID: "stale-parent-instance",
      PPM_AI_CHAT: "1",
    },
  );
}

console.log(`\nSUMMARY: ${passed} passed, ${failed} failed`);
process.exit(failed === 0 ? 0 : 1);
