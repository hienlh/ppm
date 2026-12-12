// End-to-end check of the link the PPM Assistant hands out for a setting only the user may change
// (`/?openSettings=<pane>&settingsField=<key>`), in a real browser against a scratch ppm-rs server: Settings opens on
// that pane, the field is scrolled into view and ringed, and the address loses the link. Desktop and a 390px phone;
// pictures go to the out dir.
//
//   PPM_RS_BINARY=<ppm-server> PPM_RS_WEB=<web build> PLAYWRIGHT_MODULE=<playwright-core>/index.mjs CHROME=<chrome> \
//   PORT=<free odd port> node tests/e2e/settings-field-link-e2e.mjs <out dir>
//
// Run it under `env -i`; the scratch home is the out dir. Needs Node 22.5+ (`node:sqlite`).
import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import { chmodSync, copyFileSync, mkdirSync, symlinkSync } from "node:fs";
import { DatabaseSync } from "node:sqlite";
import { dirname, join, resolve } from "node:path";

const out = resolve(process.argv[2] ?? assert.fail("out dir"));
const need = (k) => process.env[k] || assert.fail(k + " is not set");
const port = Number(need("PORT"));
assert.ok(port % 2 === 1 && ![3210, 8080, 8081, 8291, 3291].includes(port), "an odd scratch port");
const { chromium } = await import(need("PLAYWRIGHT_MODULE"));

const home = join(out, "home"), rsHome = join(out, "rust"), bin = join(out, "bin");
for (const d of [home, rsHome, bin]) mkdirSync(d, { recursive: true });
copyFileSync(need("PPM_RS_BINARY"), join(bin, "ppm-server"));
chmodSync(join(bin, "ppm-server"), 0o755);
symlinkSync(need("PPM_RS_WEB"), join(bin, "web"));

const children = [];
process.on("exit", () => { for (const c of children) { try { process.kill(c.pid, "SIGTERM"); } catch { /* gone */ } } });
const env = { HOME: home, PPM_RS_HOME: rsHome, PPM_RS_PORT: String(port), SHELL: "/bin/bash", LANG: "C.UTF-8", PATH: [dirname(process.execPath), "/usr/bin", "/bin"].join(":") };
const server = spawn(join(bin, "ppm-server"), [], { cwd: out, env, stdio: ["ignore", "inherit", "inherit"] });
children.push(server);
const base = "http://127.0.0.1:" + port;
for (let i = 0; ; i++) {
  if (await fetch(base + "/api/health").then((r) => r.ok, () => false)) break;
  if (i > 300) assert.fail("server did not start");
  await new Promise((r) => setTimeout(r, 100));
}
const token = new DatabaseSync(join(rsHome, "ppm-rs.db"), { readOnly: true }).prepare("SELECT token FROM auth").get().token;
const call = async (method, path, body) => {
  const r = await fetch(base + path, { method, headers: { Authorization: "Bearer " + token, "Content-Type": "application/json" }, body: body ? JSON.stringify(body) : undefined });
  return [r.status, await r.json().catch(() => null)];
};
for (const intro of (await call("GET", "/api/feature-intros"))[1]?.data?.pending ?? []) {
  await call("POST", "/api/feature-intros/" + encodeURIComponent(intro.id) + "/answer", { answer: "off" });
}

const browser = await chromium.launch({ executablePath: need("CHROME"), headless: true });
const LINKS = [
  { name: "password", pane: "general", field: "auth.password" },
  { name: "ntfy", pane: "notifications", field: "ntfy.server" },
];
for (const [device, viewport] of [["desktop", { width: 1440, height: 900 }], ["phone-390", { width: 390, height: 844 }]]) {
  for (const link of LINKS) {
    const ctx = await browser.newContext({ viewport, deviceScaleFactor: 2 });
    await ctx.addInitScript((t) => {
      try {
        localStorage.setItem("ppm-auth-token", t);
        localStorage.setItem("ppm-onboarding-v1", JSON.stringify({ version: 1, status: "dismissed", familiarity: null, goal: null, currentStep: null, completed: [], skipped: [], projectName: null, sessionId: null }));
      } catch { /* opaque origin */ }
    }, token);
    const page = await ctx.newPage();
    page.on("pageerror", (e) => console.log("[page error]", e.message));
    await page.goto(`${base}/?openSettings=${link.pane}&settingsField=${link.field}`);
    const ringed = page.locator(`[data-settings-field~="${link.field}"][data-settings-field-focused]`);
    try {
      await ringed.first().waitFor({ timeout: 20_000 });
    } catch (e) {
      // Keep what the page showed, and which anchors it had, so a miss can be read without running it again.
      await page.screenshot({ path: join(out, `fail-${link.name}-${device}.png`) }).catch(() => {});
      const anchors = await page.evaluate(() => [...document.querySelectorAll("[data-settings-field]")].map((el) => el.getAttribute("data-settings-field")));
      console.log("[fail]", device, link.field, "anchors on the page:", JSON.stringify(anchors));
      throw e;
    }
    // The scroll is smooth: give it a moment, then the field must be on screen.
    await page.waitForTimeout(800);
    const box = await ringed.first().boundingBox();
    assert.ok(box && box.y < viewport.height && box.y + Math.min(box.height, 40) > 0, `${device} ${link.field} is on screen: ${JSON.stringify(box)}`);
    // A block taller than the screen is shown from its top, so its first field is not scrolled away.
    if (box.height > viewport.height * 0.6) assert.ok(box.y >= -2 && box.y < viewport.height * 0.4, `${device} ${link.field} starts near the top: ${JSON.stringify(box)}`);
    const address = await page.evaluate(() => location.search);
    assert.ok(!address.includes("openSettings") && !address.includes("settingsField"), `the link leaves the address: ${address}`);
    // The scratch server has no Git Graph extension beside it; close that toast so the picture shows the field.
    // A phone hides the toast's close button, so it is taken out of the picture instead.
    await page.addStyleTag({ content: "[data-sonner-toaster]{display:none!important}" });
    await page.screenshot({ path: join(out, `settings-field-${link.name}-${device}.png`) });
    console.log("shot", link.name, device);
    await ctx.close();
  }
}
await browser.close();
console.log("settings-field-link-e2e: ok");
process.exit(0);
