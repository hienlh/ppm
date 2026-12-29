// Starts the harness's Vite server on a scratch port and a headless Chrome, for the browser tests that draw real
// components on the app's own stylesheet (`tool-line-spinner-size-e2e.mjs`, `assistant-waiting-card-e2e.mjs`).
// Needs `PLAYWRIGHT_MODULE=<playwright-core>/index.mjs`; `CHROME=<chrome.exe>` is optional; `PORT` defaults to 5199.
import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import { dirname, resolve } from "node:path";
import { fileURLToPath, pathToFileURL } from "node:url";

const here = dirname(fileURLToPath(import.meta.url));
const repo = resolve(here, "../../../..");

export async function startHarness() {
  const pw = process.env.PLAYWRIGHT_MODULE || assert.fail("PLAYWRIGHT_MODULE is not set");
  const { chromium } = await import(/^[a-z]:/i.test(pw) ? pathToFileURL(pw).href : pw);
  const port = Number(process.env.PORT ?? 5199);
  const vite = spawn(process.execPath, [resolve(repo, "node_modules/vite/bin/vite.js"), "--config", resolve(here, "vite.config.mjs"), "--port", String(port), "--strictPort"], {
    cwd: repo, stdio: ["ignore", "inherit", "inherit"],
  });
  const stop = () => { try { process.kill(vite.pid); } catch { /* gone */ } };
  process.on("exit", stop);
  const url = `http://127.0.0.1:${port}/`;
  for (let i = 0; ; i++) {
    if (await fetch(url).then((r) => r.ok, () => false)) break;
    if (i > 300) assert.fail("vite did not start");
    await new Promise((r) => setTimeout(r, 100));
  }
  const browser = await chromium.launch({ headless: true, ...(process.env.CHROME ? { executablePath: process.env.CHROME } : {}) });
  return { url, browser, stop: async () => { await browser.close(); stop(); } };
}
