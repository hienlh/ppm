// Paired fixture: GET /api/upgrade and POST /api/upgrade/apply using a synthetic HTTPS registry
// release peer (ppm-rs: its own npm platform packages) and a disposable staged Rust binary (never touches real
// binaries or services).
import { existsSync, readdirSync, readFileSync, rmSync, statSync, writeFileSync } from "node:fs";
import { HOMES, call, check, compare, finish } from "/contracts/basic-lib.mjs";

// The current version is whatever the Rust binary reports: the runner writes it into the reference's
// package.json (reference-version.sh), so both sides report it. Other versions are placed relative to it.
const VERSION = JSON.parse(readFileSync("/oracle/package.json", "utf8")).version;
const [VERSION_MAJOR, VERSION_MINOR] = VERSION.split(".").map(Number);
const ver = (minorStep, rest) => `${VERSION_MAJOR}.${VERSION_MINOR + minorStep}.${rest}`;
const BASE = VERSION.replace(/[-+].*/, "");

const CONTROL = "http://127.0.0.1:18455/state";
const setPeer = async (patch) => {
  const r = await fetch(CONTROL, { method: "POST", headers: { "Content-Type": "application/json" }, body: JSON.stringify(patch) });
  return r.json();
};
const writeStatus = (obj) => {
  for (const side of ["ts", "rs"]) {
    const p = `${HOMES[side]}/status.json`;
    if (obj === null) rmSync(p, { force: true });
    else writeFileSync(p, typeof obj === "string" ? obj : JSON.stringify(obj));
  }
};
// The paired reference (b22b8718) predates `update_channel` (TS 76b70b9d1): its answer has no `channel`, ppm-rs's has,
// and a stable machine is never offered a prerelease. Both are checked on ppm-rs alone below.
const normalizeUpgrade = (r) => {
  if (r.body?.data) delete r.body.data.channel;
  if (r.body?.data?.installMethod) {
    r.body.data.installMethod = ["bun", "binary"].includes(r.body.data.installMethod) ? "<method>" : r.body.data.installMethod;
  }
  return r;
};

// ---- auth & wrong methods
await compare("GET /api/upgrade needs login", "/api/upgrade", "GET", undefined, { login: false });
await compare("POST /api/upgrade/apply needs login", "/api/upgrade/apply", "POST", {}, { login: false });
for (const method of ["POST", "PUT", "PATCH", "DELETE"]) {
  await compare(`wrong method ${method} /api/upgrade`, "/api/upgrade", method, {});
}
await compare("wrong method GET /api/upgrade/apply", "/api/upgrade/apply", "GET");

// ---- offline registry + status.json variations
await setPeer({ npmStatus: 503, npmVersion: null });
writeStatus(null);
const [offTs, offRs] = await compare("offline with no status.json", "/api/upgrade", "GET", undefined, { normalize: normalizeUpgrade });
check("installMethod is bun on source TS and binary on compiled Rust",
  offTs.body.data.installMethod === "<method>" && offRs.body.data.installMethod === "<method>",
  { ts: offTs.body.data, rs: offRs.body.data });
{
  const rawTs = await call("ts", "/api/upgrade");
  const rawRs = await call("rs", "/api/upgrade");
  check("raw installMethod values match runtime (ts=bun, rs=binary)",
    rawTs.body.data.installMethod === "bun" && rawRs.body.data.installMethod === "binary",
    { ts: rawTs.body.data.installMethod, rs: rawRs.body.data.installMethod });
}

for (const [label, data] of [
  ["corrupt status.json", "{not json"],
  ["older recorded version", { availableVersion: ver(-1, "47") }],
  ["same recorded version", { availableVersion: VERSION }],
  ["same version prerelease", { availableVersion: `${BASE}-beta.1` }],
  ["newer recorded version", { availableVersion: ver(1, "99") }],
]) {
  writeStatus(data);
  await compare(`status.json: ${label}`, "/api/upgrade", "GET", undefined, { normalize: normalizeUpgrade });
}

// ---- live fake npm registry + caching + refresh=1 + newerOf
writeStatus(null);
await setPeer({ npmStatus: 200, npmVersion: VERSION, npmHits: 0 });
await compare("registry says current version (refresh=1)", "/api/upgrade?refresh=1", "GET", undefined, { normalize: normalizeUpgrade });
await compare("POST /api/upgrade/apply refuses when already on latest", "/api/upgrade/apply", "POST", {});

await setPeer({ npmStatus: 200, npmVersion: ver(1, "99") });
await compare("cached read still sees previous registry check without refresh=1", "/api/upgrade", "GET", undefined, { normalize: normalizeUpgrade });
await compare(`refresh=1 sees new version ${ver(1, "99")}`, "/api/upgrade?refresh=1", "GET", undefined, { normalize: normalizeUpgrade });

await setPeer({ npmStatus: 200, npmVersion: ver(1, "100") });
await compare(`cached read holds ${ver(1, "99")} without refresh=1`, "/api/upgrade", "GET", undefined, { normalize: normalizeUpgrade });
await compare(`refresh=1 updates to ${ver(1, "100")}`, "/api/upgrade?refresh=1", "GET", undefined, { normalize: normalizeUpgrade });

// status.json newer than registry wins via newerOf
writeStatus({ availableVersion: ver(2, "5") });
await compare("newer status.json beats older registry", "/api/upgrade", "GET", undefined, { normalize: normalizeUpgrade });
writeStatus({ availableVersion: ver(1, "50") });
await compare("newer registry beats older status.json", "/api/upgrade", "GET", undefined, { normalize: normalizeUpgrade });
writeStatus(null);

// ---- which npm package each side reads: both `@hienlh/ppm` (deviations: npm package)
{
  await setPeer({ npmPackagesAsked: [] });
  await call("rs", "/api/upgrade?refresh=1");
  const rsAsked = (await setPeer({})).npmPackagesAsked;
  // ppm-rs asks for the scoped name escaped (`@hienlh%2fppm`), which the peer decodes; the Rust unit tests pin
  // NPM_PACKAGE itself, since the suite opts the contract build in to the package by name.
  check("ppm-rs reads @hienlh/ppm, like the TS build", rsAsked.includes("@hienlh/ppm"), rsAsked);
  await setPeer({ npmPackagesAsked: [] });
  await call("ts", "/api/upgrade?refresh=1");
  const tsAsked = (await setPeer({})).npmPackagesAsked;
  check("the TS reference reads @hienlh/ppm", tsAsked.includes("@hienlh/ppm"), tsAsked);
}

// ---- update channel (76b70b9d1; ppm-rs only, the paired reference b22b8718 has none)
{
  const rsGet = async (path = "/api/upgrade") => (await call("rs", path)).body.data;
  const channelOf = async () => (await rsGet()).channel;
  check("a fresh machine is on the stable channel", (await channelOf()) === "stable", await rsGet());
  writeStatus({ availableVersion: ver(2, "0-beta.1") });
  check("stable never offers a recorded prerelease", (await rsGet()).availableVersion === ver(1, "100"), await rsGet());
  await setPeer({ npmNext: ver(2, "0-beta.2") });
  check("stable ignores the next dist-tag on refresh", (await rsGet("/api/upgrade?refresh=1")).availableVersion === ver(1, "100"), await rsGet());
  const bad = await call("rs", "/api/upgrade/channel", "PUT", { channel: "canary" });
  check("PUT /api/upgrade/channel refuses an unknown channel",
    bad.status === 400 && bad.body.error === "channel must be one of: stable, beta", bad);
  const none = await call("rs", "/api/upgrade/channel", "PUT", {});
  check("PUT /api/upgrade/channel refuses a body with no channel", none.status === 400, none);
  const beta = await call("rs", "/api/upgrade/channel", "PUT", { channel: "beta" });
  check("PUT /api/upgrade/channel beta answers with the newest beta now",
    beta.status === 200 && beta.body.data.channel === "beta" && beta.body.data.availableVersion === ver(2, "0-beta.2"),
    beta);
  writeStatus(null);
  const betaNext = await rsGet("/api/upgrade?refresh=1");
  check("beta follows next while it is newer than latest",
    betaNext.channel === "beta" && betaNext.availableVersion === ver(2, "0-beta.2"), betaNext);
  await setPeer({ npmVersion: ver(2, "0"), npmNext: ver(2, "0-beta.4") });
  check("beta takes a stable that has caught up with the beta line",
    (await rsGet("/api/upgrade?refresh=1")).availableVersion === ver(2, "0"), await rsGet());
  const back = await call("rs", "/api/upgrade/channel", "PUT", { channel: "stable" });
  check("switching back to stable drops the beta record",
    back.status === 200 && back.body.data.channel === "stable", back);
  await setPeer({ npmVersion: ver(1, "100"), npmNext: null });
  writeStatus(null);
  check("the channel is stable again", (await channelOf()) === "stable", await rsGet());
}

// ---- binary upgrade apply (staged disposable copy in /scratch/upgrade-stage, fake npm platform package + fake supervisor)
const stageDir = "/scratch/upgrade-stage";
const stageBin = `${stageDir}/ppm-server`;
const stageWeb = `${stageDir}/web/index.html`;
const stageWalk = `${stageDir}/ppm-walk`;
const origBinHead = readFileSync(stageBin).subarray(0, 16);
const origBinMode = statSync(stageBin).mode & 0o777;
const origWeb = readFileSync(stageWeb, "utf8");
const hasLeftovers = () =>
  readdirSync(stageDir).some((n) => n.endsWith(".old") || n.startsWith(".ppm-upgrade-stage-"));

// 1. The main package is published but this machine's platform package not yet (npm metadata 404): the window seen at
//    0.28.0-beta.3. Changed on purpose with ops/upgrade_offer.rs: the version is no longer offered in that window, so
//    the status names no update and apply refuses before any download, saying why, instead of failing at the download.
await setPeer({ npmStatus: 200, npmVersion: ver(1, "100"), platformPublished: false, releasePresent: false, releaseBadIntegrity: false, releaseBadWalkDir: false });
{
  const offered = (await call("rs", "/api/upgrade?refresh=1")).body.data;
  check("a release whose platform package is not on npm yet is not offered", offered.availableVersion === null, offered);
}
const missingAsset = await call("rs", "/api/upgrade/apply", "POST", {});
check("apply refuses a release whose platform package is not on npm yet, says why, and leaves the binary untouched",
  missingAsset.status === 500
    && typeof missingAsset.body.error === "string"
    && missingAsset.body.error.startsWith(`v${ver(1, "100")} is not offered on this machine yet: `)
    && /@hienlh\/ppm-(linux|darwin|win32)-(x64|arm64)@/.test(missingAsset.body.error)
    && missingAsset.body.error.includes(`@${ver(1, "100")} is not on the registry yet`)
    && Buffer.compare(readFileSync(stageBin).subarray(0, 16), origBinHead) === 0
    && readFileSync(stageWeb, "utf8") === origWeb
    && !hasLeftovers(),
  missingAsset);
await setPeer({ platformPublished: true });

// 2. A tarball that does not match its dist.integrity refuses before extracting and leaves binary untouched
await setPeer({ releasePresent: true, releaseBadIntegrity: true, releaseBadWalkDir: false, releaseVersion: ver(1, "100") });
const badSum = await call("rs", "/api/upgrade/apply", "POST", {});
check("bad npm integrity returns 500 checksum mismatch and leaves binary untouched",
  badSum.status === 500
    && typeof badSum.body.error === "string" && badSum.body.error.includes("checksum mismatch")
    && Buffer.compare(readFileSync(stageBin).subarray(0, 16), origBinHead) === 0
    && readFileSync(stageWeb, "utf8") === origWeb
    && !hasLeftovers(),
  badSum);

// 3. Invalid payload (ppm-walk is a directory) refuses during staging before touching live files
await setPeer({ releasePresent: true, releaseBadIntegrity: false, releaseBadWalkDir: true, releaseEmptyWebDir: false, releaseVersion: ver(1, "100") });
const badPayload = await call("rs", "/api/upgrade/apply", "POST", {});
check("invalid payload ppm-walk dir returns 500 and preserves original files, modes, and no leftovers",
  badPayload.status === 500
    && typeof badPayload.body.error === "string" && badPayload.body.error.includes("ppm-walk must be a regular file")
    && Buffer.compare(readFileSync(stageBin).subarray(0, 16), origBinHead) === 0
    && (statSync(stageBin).mode & 0o777) === origBinMode
    && readFileSync(stageWeb, "utf8") === origWeb
    && !existsSync(stageWalk)
    && !hasLeftovers(),
  badPayload);

// 3b. Empty web/ directory (missing web/index.html) refuses during staging before retiring live web tree
await setPeer({ releasePresent: true, releaseBadIntegrity: false, releaseBadWalkDir: false, releaseEmptyWebDir: true, releaseVersion: ver(1, "100") });
const emptyWeb = await call("rs", "/api/upgrade/apply", "POST", {});
check("empty web dir (missing web/index.html) returns 500 and preserves original web, binary, and modes",
  emptyWeb.status === 500
    && typeof emptyWeb.body.error === "string" && emptyWeb.body.error.includes("web/index.html missing")
    && Buffer.compare(readFileSync(stageBin).subarray(0, 16), origBinHead) === 0
    && (statSync(stageBin).mode & 0o777) === origBinMode
    && readFileSync(stageWeb, "utf8") === origWeb
    && !existsSync(stageWalk)
    && !hasLeftovers(),
  emptyWeb);

// 4. Valid release retry after failed attempts, no supervisorPid -> swaps staged binary + web + ppm-walk, restart=false
await setPeer({ releasePresent: true, releaseBadIntegrity: false, releaseBadWalkDir: false, releaseEmptyWebDir: false, releaseVersion: ver(1, "100") });
writeFileSync(`${HOMES.rs}/status.json`, JSON.stringify({ availableVersion: ver(1, "100") }));
const noSup = await call("rs", "/api/upgrade/apply", "POST", {});
check("valid binary upgrade without supervisorPid swaps staged files (0755) and returns restart=false",
  noSup.status === 200
    && noSup.body.ok === true
    && noSup.body.data.success === true
    && noSup.body.data.newVersion === ver(1, "100")
    && noSup.body.data.restart === false
    && noSup.body.data.message === `Upgraded to v${ver(1, "100")}. Restart manually: ppm restart (signal failed: No supervisor PID)`
    && readFileSync(stageBin, "utf8").includes(`fake-upgraded-ppm-${ver(1, "100")}`)
    && (statSync(stageBin).mode & 0o777) === 0o755
    && readFileSync(stageWeb, "utf8") === `<html>upgraded-${ver(1, "100")}</html>`
    && readFileSync(stageWalk, "utf8").includes(`fake-upgraded-walk-${ver(1, "100")}`)
    && (statSync(stageWalk).mode & 0o777) === 0o755
    && !hasLeftovers(),
  noSup);

// 4b. The server reads the web/ beside its binary (app_files.rs), so the swapped UI is the one served.
{
  const shell = await call("rs", "/");
  check("after the swap the server serves the new web/ beside its binary",
    shell.status === 200 && String(shell.body).includes(`<html>upgraded-${ver(1, "100")}</html>`), shell);
}

// 5. Out-of-range supervisorPid (e.g. u32::MAX that would narrow to -1) rejected before any signal
for (const [label, rawJson] of [
  ["negative -1", '{"supervisorPid": -1}'],
  ["i32::MAX + 1", '{"supervisorPid": 2147483648}'],
  ["u32::MAX (wraps to -1 if cast)", '{"supervisorPid": 4294967295}'],
  ["2^32 (wraps to 0 if cast)", '{"supervisorPid": 4294967296}'],
]) {
  writeFileSync(`${HOMES.rs}/status.json`, rawJson);
  const badPid = await call("rs", "/api/upgrade/apply", "POST", {});
  check(`out-of-range supervisorPid (${label}) returns restart=false without signaling`,
    badPid.status === 200
      && badPid.body.ok === true
      && badPid.body.data.success === true
      && badPid.body.data.restart === false
      && badPid.body.data.message === `Upgraded to v${ver(1, "100")}. Restart manually: ppm restart (signal failed: Invalid supervisor PID)`
      && !hasLeftovers(),
    badPid);
}

// 6. Valid release with disposable fake supervisor process -> receives SIGUSR1 and returns restart=true
rmSync("/scratch/got-usr1", { force: true });
const fakeSup = Bun.spawn(
  ["bun", "-e", 'process.on("SIGUSR1", () => { require("node:fs").writeFileSync("/scratch/got-usr1", "got"); process.exit(0); }); setInterval(() => {}, 1000);'],
  { stdin: "ignore", stdout: "ignore", stderr: "ignore" },
);
await Bun.sleep(150);
try {
  await setPeer({ npmVersion: ver(1, "101"), releaseVersion: ver(1, "101") });
  writeFileSync(`${HOMES.rs}/status.json`, JSON.stringify({ supervisorPid: fakeSup.pid }));
  const withSup = await call("rs", "/api/upgrade/apply", "POST", {});
  let signalled = false;
  for (let i = 0; i < 40; i++) {
    if (existsSync("/scratch/got-usr1")) { signalled = true; break; }
    await Bun.sleep(50);
  }
  check("valid binary upgrade with fake supervisorPid sends SIGUSR1 and returns restart=true",
    withSup.status === 200
      && withSup.body.ok === true
      && withSup.body.data.success === true
      && withSup.body.data.newVersion === ver(1, "101")
      && withSup.body.data.restart === true
      && signalled
      && readFileSync(stageBin, "utf8").includes(`fake-upgraded-ppm-${ver(1, "101")}`),
    { withSup, signalled });
} finally {
  if (fakeSup.exitCode === null) fakeSup.kill();
}

finish("p10-upgrade");
