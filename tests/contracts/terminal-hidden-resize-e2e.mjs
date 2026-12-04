// Adapted from the reference terminal-hidden-resize-e2e.mjs for the authenticated Rust scratch server.
import assert from "node:assert/strict";
import {mkdir,mkdtemp,writeFile} from "node:fs/promises";
import {readdirSync,readFileSync,readlinkSync} from "node:fs";
import {execFileSync} from "node:child_process";
const {chromium}=await import(process.env.PLAYWRIGHT_MODULE);
const root=await mkdtemp("/tmp/hidden-pty-"), artifacts=root+"/artifacts";
await mkdir(artifacts);
const origin="http://127.0.0.1:8303",serverPid=Number(process.env.PPM_TEST_SERVER_PID);
const token=execFileSync("ppm-server",["token"],{encoding:"utf8",env:{...process.env,PPM_RS_DEV_DOORS:"1"}}).trim();
async function until(label, fn, timeout = 30000) { const end = Date.now() + timeout; while (Date.now() < end) { try { const value = await fn(); if (value) return value; } catch {} await new Promise((r) => setTimeout(r, 100)); } throw Error("Timeout: " + label); }
async function api(path, opts={}) {const r=await fetch(origin+path,{...opts,headers:{"Content-Type":"application/json",Authorization:"Bearer "+token}});const j=await r.json();assert(r.ok&&j.ok,JSON.stringify(j));return j.data;}
/** The size of the PTY the server gave the shell it started in `dir`, from that shell's tty. */
function ptySize(dir) {
  for (const pid of readdirSync("/proc").filter((d) => /^\d+$/.test(d))) {
    try {
      if (readlinkSync(`/proc/${pid}/cwd`) !== dir) continue;
      const stat = readFileSync(`/proc/${pid}/stat`, "utf8");
      if (Number(stat.slice(stat.lastIndexOf(")") + 2).split(" ")[1]) !== serverPid) continue;
      const [rows, cols] = execFileSync("stty", ["-F", readlinkSync(`/proc/${pid}/fd/1`), "size"], { encoding: "utf8" }).trim().split(" ").map(Number);
      return { cols, rows };
    } catch {}
  }
  return null;
}
let browser; const results = [];
try {
  await until("binary healthy", async () => { const r = await fetch(origin + "/api/health"); return (await r.json()).ok; }, 60000);
  browser = await chromium.launch({ headless: true, ...(process.env.CHROME ? { executablePath: process.env.CHROME } : {}) });
  for (const [device, options] of [["desktop", { viewport: { width: 1280, height: 900 } }], ["mobile", { viewport: { width: 390, height: 844 }, hasTouch: true, isMobile: true }]]) {
    const name = "hidden-terminal-" + device, project = root + "/project-" + device, main = "main-" + device;
    await mkdir(project, { recursive: true });
    await api("/api/projects", { method: "POST", body: JSON.stringify({ name, path: project }) });
    const terminalTab = { id: "dock-terminal-" + device, type: "terminal", title: "Terminal", projectId: name, closable: true, metadata: { projectName: name } };
    // The terminal is the dock's active tab and the dock is closed: hidden on the desktop, and
    // saved open on the phone, which collapses it on restore anyway.
    await api(`/api/project/${name}/workspace`, { method: "PUT", body: JSON.stringify({ layout: {
      panels: { [main]: { id: main, tabs: [], activeTabId: null, tabHistory: [] } }, grid: [[main]], focusedPanelId: main,
      dock: { visible: device === "mobile", height: 30 },
      dockPanel: { id: "__dock__", tabs: [terminalTab], activeTabId: terminalTab.id, tabHistory: [terminalTab.id] },
    } }) });
    const context = await browser.newContext({ ...options, serviceWorkers: "block" });
    await context.addInitScript(() => localStorage.setItem("ppm-onboarding-v1", JSON.stringify({ version: 1, status: "dismissed", familiarity: null, goal: null, currentStep: null, completed: [], skipped: [], projectName: null, sessionId: null })));
    await context.addInitScript(t=>localStorage.setItem("ppm-auth-token",t), token);
    const page = await context.newPage(), errors = []; page.on("pageerror", (e) => errors.push(String(e)));
    await page.goto(`${origin}/project/${name}`);

    // The hidden terminal still connects, so its shell exists; the size its socket sends on
    // open lands just after, hence the second read.
    await until("a shell for the hidden terminal", () => ptySize(project), 30000);
    await page.waitForTimeout(1500);
    const hidden = ptySize(project);
    results.push({ device, step: "dock hidden", pty: hidden });
    assert(hidden.cols >= 20 && hidden.rows >= 2, `${device}: the hidden terminal resized its shell to ${hidden.cols}x${hidden.rows}`);

    if (device === "desktop") {
      // Shown, it is fitted to the dock: the guard must not stop a terminal that has a size.
      const intro=page.getByRole("button",{name:"Close",exact:true}).first();
      if(await intro.isVisible()) await intro.click();
      await page.getByRole("button", { name: "Show panel" }).click();
      const shown = await until("the shell sized to the open dock", () => { const s = ptySize(project); return s && s.cols > 80 && s; }, 15000);
      results.push({ device, step: "dock shown", pty: shown });
      await page.screenshot({ path: `${artifacts}/${device}-dock-shown.png` });
    }
    assert.deepEqual(errors, [], `${device}: page errors`);
    await context.close();
  }
  console.log(JSON.stringify({ passed: true, origin, artifacts, results }, null, 2));
} catch (error) {
  process.exitCode = 1; console.error(error);
  console.error(JSON.stringify({ results }, null, 2));
} finally {
  await writeFile(artifacts + "/results.json", JSON.stringify({ origin, artifacts, results, passed: !process.exitCode }, null, 2));
  await browser?.close();
}
