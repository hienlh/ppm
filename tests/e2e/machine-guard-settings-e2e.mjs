// End-to-end check of Settings → AI Provider → Machine guard against a scratch ppm-rs server: the pane shows the rules
// in force (database rule on, native-build rule off when unset), a switch and the allow list save `ai.machine_guard`
// through the real route, the route refuses a malformed value, and the controls take the heights of
// design-guidelines rule 3 (28/26px text buttons, 24/22px icon buttons) on a desktop and on a 390px phone. Pictures go
// to the out dir.
//
//   PPM_RS_BINARY=<ppm-server> PPM_RS_WEB=<web build> PLAYWRIGHT_MODULE=<playwright-core>/index.mjs CHROME=<chrome> \
//   PORT=<free odd port> node tests/e2e/machine-guard-settings-e2e.mjs <out dir>
import assert from "node:assert/strict";
import { execFileSync, spawn } from "node:child_process";
import { chmodSync, copyFileSync, mkdirSync, realpathSync, symlinkSync } from "node:fs";
import { dirname, join, resolve } from "node:path";

// The real path: the server refuses a data folder reached through a symlink (macOS's /tmp is one).
mkdirSync(resolve(process.argv[2] ?? assert.fail("out dir")), { recursive: true });
const out = realpathSync(resolve(process.argv[2]));
const need = (k) => process.env[k] || assert.fail(k + " is not set");
const port = Number(need("PORT"));
assert.ok(port % 2 === 1 && ![3210, 8080, 8081, 8291, 3291].includes(port), "an odd scratch port");
const { chromium } = await import(need("PLAYWRIGHT_MODULE"));

const home = join(out, "home"), rsHome = join(out, "rust"), bin = join(out, "bin");
for (const d of [home, rsHome, bin]) mkdirSync(d, { recursive: true });
copyFileSync(need("PPM_RS_BINARY"), join(bin, "ppm-server"));
chmodSync(join(bin, "ppm-server"), 0o755);
symlinkSync(need("PPM_RS_WEB"), join(bin, "web"));
const db = join(rsHome, "ppm-rs.db");
const sql = (statement) => execFileSync("sqlite3", ["-cmd", ".timeout 5000", db, statement], { encoding: "utf8" }).trim();

const children = [];
process.on("exit", () => { for (const c of children) { try { process.kill(c.pid, "SIGTERM"); } catch { /* gone */ } } });
const env = {
  HOME: home, PPM_RS_HOME: rsHome, PPM_RS_PORT: String(port), SHELL: "/bin/bash", LANG: "C.UTF-8",
  PATH: [dirname(process.execPath), "/usr/bin", "/bin"].join(":"),
  HTTPS_PROXY: "http://127.0.0.1:9", HTTP_PROXY: "http://127.0.0.1:9", NO_PROXY: "127.0.0.1,localhost",
};
const server = spawn(join(bin, "ppm-server"), [], { cwd: out, env, stdio: ["ignore", "inherit", "inherit"] });
children.push(server);
const base = "http://127.0.0.1:" + port;
for (let i = 0; ; i++) {
  if (await fetch(base + "/api/health").then((r) => r.ok, () => false)) break;
  if (i > 300) assert.fail("server did not start");
  await new Promise((r) => setTimeout(r, 100));
}
const token = sql("SELECT token FROM auth");
const call = async (method, path, body) => {
  const r = await fetch(base + path, { method, headers: { Authorization: "Bearer " + token, "Content-Type": "application/json" }, body: body ? JSON.stringify(body) : undefined });
  return [r.status, await r.json().catch(() => null)];
};
for (const intro of (await call("GET", "/api/feature-intros"))[1]?.data?.pending ?? []) {
  await call("POST", "/api/feature-intros/" + encodeURIComponent(intro.id) + "/answer", { answer: "off" });
}
const guard = async () => ((await call("GET", "/api/settings/ai"))[1]?.data ?? {}).machine_guard ?? {};

// The route checks what it stores.
for (const bad of [{ allow: [1] }, { block_ppm_db: "no" }, { other: true }]) {
  const [status] = await call("PUT", "/api/settings/ai", { machine_guard: bad });
  assert.equal(status, 400, `refused: ${JSON.stringify(bad)}`);
}
console.log("[api] malformed machine_guard values are refused");

const browser = await chromium.launch({ executablePath: need("CHROME"), headless: true });
for (const [device, viewport] of [["desktop", { width: 1440, height: 900 }], ["phone-390", { width: 390, height: 844 }]]) {
  const ctx = await browser.newContext({ viewport, deviceScaleFactor: 2 });
  await ctx.addInitScript((t) => {
    try {
      localStorage.setItem("ppm-auth-token", t);
      localStorage.setItem("ppm-onboarding-v1", JSON.stringify({ version: 1, status: "dismissed", familiarity: null, goal: null, currentStep: null, completed: [], skipped: [], projectName: null, sessionId: null }));
    } catch { /* opaque origin */ }
  }, token);
  const page = await ctx.newPage();
  page.on("pageerror", (e) => console.log("[page error]", e.message));
  await page.goto(`${base}/?openSettings=ai-provider`);
  const pane = page.locator('[data-testid="machine-guard-settings"]');
  try {
    await pane.waitFor({ timeout: 20_000 });
  } catch (e) {
    await page.screenshot({ path: join(out, `fail-${device}.png`) }).catch(() => {});
    throw e;
  }
  await pane.scrollIntoViewIfNeeded();
  const rust = pane.locator("#ai-guard-rust-build");
  const dbSwitch = pane.locator("#ai-guard-ppm-db");
  assert.equal(await rust.getAttribute("aria-checked"), "false", `${device}: build rule off when unset`);
  assert.equal(await dbSwitch.getAttribute("aria-checked"), "true", `${device}: database rule on when unset`);

  await rust.click();
  await page.waitForFunction(() => document.querySelector("#ai-guard-rust-build")?.getAttribute("aria-checked") === "true");
  assert.equal((await guard()).no_native_rust_build, true, `${device}: the switch saved`);

  await pane.locator("#ai-guard-allow").fill("sqlite3 ~/.ppm/ppm.db .schema");
  const add = pane.getByRole("button", { name: "Add" });
  await add.click();
  await pane.locator('[aria-label="Remove sqlite3 ~/.ppm/ppm.db .schema"]').waitFor({ timeout: 10_000 });
  assert.deepEqual((await guard()).allow, ["sqlite3 ~/.ppm/ppm.db .schema"], `${device}: the entry saved`);

  // Heights follow design-guidelines rule 3.
  const height = async (loc) => Math.round((await loc.boundingBox())?.height ?? 0);
  const remove = pane.locator('[aria-label="Remove sqlite3 ~/.ppm/ppm.db .schema"]');
  assert.equal(await height(add), device === "desktop" ? 28 : 26, `${device} Add button height`);
  assert.equal(await height(remove), device === "desktop" ? 24 : 22, `${device} remove button height`);
  assert.equal(await height(pane.locator("#ai-guard-allow")), device === "desktop" ? 28 : 26, `${device} input matches the Add button`);

  await page.waitForTimeout(300);
  await pane.screenshot({ path: join(out, `machine-guard-pane-${device}.png`) });
  await page.screenshot({ path: join(out, `ai-provider-settings-${device}.png`) });

  // Back to the defaults for the next device.
  await remove.click();
  await page.waitForFunction(() => !document.querySelector('[aria-label="Remove sqlite3 ~/.ppm/ppm.db .schema"]'));
  await rust.click();
  await page.waitForFunction(() => document.querySelector("#ai-guard-rust-build")?.getAttribute("aria-checked") === "false");
  const reset = await guard();
  assert.equal(reset.no_native_rust_build, false);
  assert.deepEqual(reset.allow, []);
  await ctx.close();
  console.log(`[ok] ${device}`);
}
await browser.close();
console.log("machine guard settings e2e: all checks passed");
process.exit(0);
