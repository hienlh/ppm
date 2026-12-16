// Scratch-server E2E for the Waiting on you reply box (ppm/356), desktop 1440 and phone 390:
//  1. a reply to a report that was already answered goes at once: no question, the server told to send it whatever the card's state;
//  2. a decision answered elsewhere while the user typed: the reply asks, "Send anyway" is a real button (right height), and it sends the words;
//  3. a pasted/attached Mac screenshot (TIFF) is converted in the browser to a PNG that is attached and sent; one that cannot be converted
//     says so clearly and the text reply still goes.
// No OS input, no live data: a scratch PPM_RS_HOME and a copy of the server binary.
// Usage: PORT=<odd> PLAYWRIGHT_MODULE=<index.mjs> CHROME=<chrome.exe> PPM_RS_BINARY=<exe> PPM_RS_WEB=<dist/web> node waiting-reply-box-e2e.mjs <out dir>
import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import { chmodSync, copyFileSync, mkdirSync, readFileSync, symlinkSync } from "node:fs";
import { dirname, join, resolve } from "node:path";
import { fileURLToPath } from "node:url";
import { DatabaseSync } from "node:sqlite";

const out = resolve(process.argv[2] ?? assert.fail("out dir"));
const need = (k) => process.env[k] || assert.fail(k + " is not set");
const port = Number(need("PORT"));
assert.ok(port % 2 === 1 && ![3210, 3214, 8080, 8081, 8291, 3291, 8451].includes(port), "an odd scratch port");
const { chromium } = await import(need("PLAYWRIGHT_MODULE"));
const tiffFixture = readFileSync(join(dirname(fileURLToPath(import.meta.url)), "..", "fixtures", "images", "mac-screenshot-paste.tiff"));

const home = join(out, "home"), rsHome = join(out, "rust"), bin = join(out, "bin"), project = join(out, "alpha");
for (const d of [home, rsHome, bin, project]) mkdirSync(d, { recursive: true });
const executable = join(bin, process.platform === "win32" ? "ppm-server.exe" : "ppm-server");
copyFileSync(need("PPM_RS_BINARY"), executable);
chmodSync(executable, 0o755);
symlinkSync(need("PPM_RS_WEB"), join(bin, "web"), process.platform === "win32" ? "junction" : "dir");
const env = { HOME: home, PPM_RS_HOME: rsHome, PPM_RS_PORT: String(port), SHELL: "/bin/bash", LANG: "C.UTF-8", PATH: "/usr/bin:/bin" };
if (process.platform === "win32") Object.assign(env, { SystemRoot: process.env.SystemRoot, WINDIR: process.env.WINDIR, PATH: process.env.PATH, TEMP: home, TMP: home, USERPROFILE: home });
const server = spawn(executable, [], { cwd: out, env, windowsHide: true, stdio: ["ignore", "ignore", "ignore"] });
console.log(`Scratch server PID: ${server.pid}`);
process.on("exit", () => { try { process.kill(server.pid, "SIGTERM"); } catch { /* gone */ } });
const base = "http://127.0.0.1:" + port;
let browser;
try {
  for (let i = 0; ; i++) {
    if (await fetch(base + "/api/health").then((r) => r.ok, () => false)) break;
    if (i > 300) assert.fail("server did not start");
    await new Promise((r) => setTimeout(r, 100));
  }
  const sql = (q) => { const c = new DatabaseSync(join(rsHome, "ppm-rs.db")); try { c.exec("PRAGMA busy_timeout=5000"); return /^SELECT/i.test(q) ? Object.values(c.prepare(q).get())[0] : c.exec(q); } finally { c.close(); } };
  const token = sql("SELECT token FROM auth");
  const call = async (method, path, body) => {
    const r = await fetch(base + path, { method, headers: { Authorization: "Bearer " + token, "Content-Type": "application/json" }, body: body ? JSON.stringify(body) : undefined });
    return [r.status, await r.json().catch(() => null)];
  };
  assert.equal((await call("POST", "/api/projects", { path: project, name: "alpha" }))[0], 201);
  const [, created] = await call("POST", "/api/project/alpha/chat/sessions", { providerId: "claude", title: "alpha manager" });
  const session = created.data.id;
  assert.ok((await call("PUT", "/api/assistant/managers/alpha", { sessionId: session }))[0] < 300);
  for (const intro of (await call("GET", "/api/feature-intros"))[1]?.data?.pending ?? []) await call("POST", "/api/feature-intros/" + encodeURIComponent(intro.id) + "/answer", { answer: "off" });

  const esc = (s) => s.replaceAll("'", "''");
  let serial = 0;
  const seed = (kind, title, payload = {}, ageMin = 30) => {
    const id = `00000000-0000-4000-8000-${String(++serial + 500).padStart(12, "0")}`;
    const at = Date.now() - ageMin * 60_000;
    sql(`INSERT INTO assistant_cards(id,kind,project_key,session_id,title,body,payload_json,status,created_at,updated_at) VALUES('${id}','${kind}','${esc(project)}','${session}','${esc(title)}','','${esc(JSON.stringify(payload))}','open',${at},${at})`);
    return id;
  };
  // Another device (or an earlier reply) answered the card: the server now says it no longer waits, this screen has not heard yet.
  const answerOnServer = (id) => sql(`UPDATE assistant_cards SET status='answered', updated_at=${Date.now()} WHERE id='${id}'`);
  const near = (actual, expected, what) => assert.ok(Math.abs(actual - expected) < 0.6, `${what}: ${actual} != ${expected}`);
  const waitFor = async (what, fn, ms = 20000) => {
    for (const until = Date.now() + ms; Date.now() < until;) { if (await fn()) return; await new Promise((r) => setTimeout(r, 150)); }
    assert.fail("Timed out: " + what);
  };

  browser = await chromium.launch({ executablePath: need("CHROME"), headless: true });
  const errors = [];
  for (const [device, width, height] of [["desktop", 1440, 900], ["phone", 390, 844]]) {
    const phone = width < 768, name = device + "-dark";
    // Fresh cards per viewport: a reply made here must not touch the next run's cards.
    sql("DELETE FROM assistant_cards");
    const answeredReport = seed("done", "Dashboard bots-company đã xong", {}, 40);
    const decision = seed("needs_decision", "Which provider should we use?", { options: [{ id: "h", label: "Harbor ID" }, { id: "c", label: "Cedar Verify" }], rev: 1 }, 30);
    const picReport = seed("done", "Preview build is ready", {}, 20);
    const brokenPicReport = seed("done", "Nightly check finished", {}, 10);
    await call("PUT", "/api/settings/theme", { style: "aurora", mode: "dark" });
    const ctx = await browser.newContext({ viewport: { width, height }, serviceWorkers: "block" });
    await ctx.addInitScript((t) => {
      localStorage.setItem("ppm-auth-token", t);
      localStorage.setItem("ppm-settings", JSON.stringify({ themeStyle: "aurora", themeMode: "dark" }));
      localStorage.setItem("ppm-onboarding-v1", JSON.stringify({ version: 1, status: "dismissed", completed: [], skipped: [] }));
    }, token);
    const pg = await ctx.newPage();
    pg.on("pageerror", (e) => errors.push(`${name}: ${e}`));
    await pg.goto(base + "/waiting");
    const win = pg.locator("[data-waiting-window]:visible");
    await win.waitFor({ timeout: 45000 });
    await waitFor("all four rows", async () => (await win.locator("[data-waiting-item]").count()) === 4);
    const detail = win.locator("[data-waiting-detail]");
    // A picture for the report, never an assertion: a page still fetching a font must not fail the run.
    const shot = (suffix) => (phone ? pg : win).screenshot({ path: join(out, `${name}-${suffix}.png`), timeout: 8000, animations: "disabled" }).catch((e) => console.log(`(no screenshot ${name}-${suffix}: ${String(e.message).split("\n")[0]})`));
    const openRow = async (id) => {
      if (phone && await win.getByRole("button", { name: "Back to the list" }).isVisible().catch(() => false)) await win.getByRole("button", { name: "Back to the list" }).click();
      await win.locator(`[data-waiting-item="${id}"]`).click();
      await waitFor("detail " + id, async () => (await detail.getAttribute("data-waiting-detail")) === id);
    };
    const field = () => detail.locator("[data-decision-reply]");
    const replyPosts = [];
    pg.on("request", (r) => { if (r.method() === "POST" && r.url().endsWith("/reply")) replyPosts.push(r.postDataJSON()); });
    const nextReply = () => pg.waitForResponse((r) => r.request().method() === "POST" && r.url().endsWith("/reply"), { timeout: 20000 });
    const noQuestion = async (what) => {
      const text = (await win.innerText()).toLowerCase();
      assert.ok(!text.includes("send anyway"), `${name}: ${what}: no "send anyway" anywhere`);
    };

    // ---- 1. a reply to a report that was already answered: at once, no question
    await openRow(answeredReport);
    await detail.getByRole("button", { name: /^Reply/ }).click();
    await field().waitFor();
    await field().fill("a mở ra thấy offline ko có dữ liệu");
    answerOnServer(answeredReport); // answered already on the server; this screen still shows it waiting
    const first = pg.waitForResponse((r) => r.request().method() === "POST" && r.url().endsWith("/reply") && r.request().postDataJSON().force === true, { timeout: 20000 });
    const sendButton = detail.getByRole("button", { name: "Send reply" });
    const beforeBlur = await sendButton.boundingBox();
    await sendButton.evaluate(button => {
      window.__replyPointerTargets = [];
      for (const type of ["pointerdown", "pointerup"]) document.addEventListener(type, event => {
        window.__replyPointerTargets.push({ type, same: event.target === button, y: button.getBoundingClientRect().y });
      }, { once: true, capture: true });
    });
    await sendButton.click();
    const pointerTargets = await pg.evaluate(() => window.__replyPointerTargets);
    assert.deepEqual(pointerTargets.map(({type,same}) => ({type,same})), [{type:"pointerdown",same:true},{type:"pointerup",same:true}], name + ": send press stays on one button");
    for (const point of pointerTargets) near(point.y, beforeBlur.y, name + ": blur does not move Send reply");
    const firstResponse = await first;
    const firstBody = firstResponse.request().postDataJSON();
    assert.equal(firstBody.text, "a mở ra thấy offline ko có dữ liệu");
    assert.equal(firstResponse.status(), 200, `${name}: the server takes it forced, with no question: ` + await firstResponse.text());
    await noQuestion("report");
    await shot("report-reply-sent");

    // ---- 2. a decision answered elsewhere while the user typed: asks, with a real Send anyway button
    await openRow(decision);
    await field().fill("also, one more question");
    // Another device answers the card at the very moment this reply reaches the server: this screen has not heard of it,
    // so the server asks and the card is still here to ask on (a card the list already dropped has nothing to confirm on).
    let flipped = false;
    await pg.route(/\/api\/assistant\/cards\/[^/]+\/reply$/, async (route) => { if (!flipped) { flipped = true; answerOnServer(decision); } await route.continue(); });
    await detail.locator("[data-decision-send]").click();
    await waitFor("the reply is held", async () => (await pg.locator("[data-waiting-toast]").innerText().catch(() => "")).includes("Reply sent"));
    const asked = await nextReply();
    assert.equal(asked.request().postDataJSON().force, undefined, `${name}: the first send does not force`);
    assert.equal(asked.status(), 409, `${name}: the server asks first`);
    await openRow(decision).catch(() => {});
    const confirm = win.locator("[data-decision-confirm]");
    await confirm.waitFor({ timeout: 15000 }).catch(async (e) => {
      await shot("decision-confirm-missing").catch(() => {});
      console.log(`--- ${name}: no confirm panel. rows: ${await win.locator("[data-waiting-item]").count()}, detail: ${await detail.getAttribute("data-waiting-detail").catch(() => "none")}`);
      console.log((await win.innerText()).slice(0, 1500));
      throw e;
    });
    assert.match(await confirm.innerText(), /send anyway\?/i);
    const anyway = confirm.getByRole("button", { name: "Send anyway", exact: true });
    await anyway.waitFor();
    near(await anyway.evaluate((e) => e.getBoundingClientRect().height), phone ? 26 : 28, "Send anyway height (rule 3)");
    await shot("decision-send-anyway");
    const second = nextReply();
    await anyway.click();
    const secondResponse = await second;
    assert.equal(secondResponse.request().postDataJSON().force, true, `${name}: Send anyway sends the words regardless`);
    assert.equal(secondResponse.request().postDataJSON().text, "also, one more question");
    assert.equal(secondResponse.status(), 200, `${name}: ` + await secondResponse.text());

    // ---- 3. a Mac screenshot (TIFF) is converted and sent as a PNG
    await openRow(picReport);
    await detail.getByRole("button", { name: /^Reply/ }).click();
    await field().waitFor();
    await detail.locator("input[type=file]").setInputFiles({ name: "file-af42ccf6b127ff6338733c94ac92db62.tiff", mimeType: "image/tiff", buffer: tiffFixture });
    const thumb = detail.locator("[data-decision-reply-images] img");
    await thumb.waitFor({ timeout: 20000 });
    assert.equal(await thumb.count(), 1);
    assert.match(await thumb.getAttribute("src"), /^data:image\/png;base64,/, `${name}: the picture is a PNG`);
    assert.equal(await thumb.getAttribute("alt"), "file-af42ccf6b127ff6338733c94ac92db62.png", `${name}: named for the original`);
    // the picture really decodes in the browser: its natural size is the fixture's (96x64), not a broken image
    assert.deepEqual(await thumb.evaluate((img) => [img.naturalWidth, img.naturalHeight]), [96, 64]);
    assert.equal(await detail.locator("[role=alert]").filter({ hasNotText: /Extension/ }).count(), 0, `${name}: no error about the picture`);
    await field().fill("the dashboard looks like this");
    await shot("tiff-attached");
    const third = nextReply();
    await detail.getByRole("button", { name: "Send reply" }).click();
    const thirdResponse = await third;
    const thirdBody = thirdResponse.request().postDataJSON();
    assert.equal(thirdBody.images?.length, 1, `${name}: the picture goes with the words`);
    assert.equal(thirdBody.images[0].mediaType, "image/png");
    assert.ok(thirdBody.images[0].data.length > 100);
    assert.equal(thirdResponse.status(), 200, `${name}: ` + await thirdResponse.text());

    // ---- 4. a picture that cannot be converted: said clearly, no picture added, the text reply still goes
    await openRow(brokenPicReport);
    await detail.getByRole("button", { name: /^Reply/ }).click();
    await field().waitFor();
    await detail.locator("input[type=file]").setInputFiles({ name: "file-broken.tiff", mimeType: "image/tiff", buffer: Buffer.from([0x4d, 0x4d, 0x00, 0x2a, 1, 2, 3, 4]) });
    const problem = detail.locator("[role=alert]").filter({ hasText: "file-broken.tiff" });
    await problem.waitFor({ timeout: 15000 });
    assert.equal((await problem.innerText()).trim(), "file-broken.tiff could not be converted. Try a PNG or JPEG.");
    assert.equal(await detail.locator("[data-decision-reply-images] img").count(), 0, `${name}: no picture was added`);
    await field().fill("the picture would not attach");
    await shot("tiff-failed");
    const fourth = nextReply();
    await detail.getByRole("button", { name: "Send reply" }).click();
    const fourthResponse = await fourth;
    assert.equal(fourthResponse.request().postDataJSON().text, "the picture would not attach");
    assert.equal(fourthResponse.request().postDataJSON().images, undefined);
    assert.equal(fourthResponse.status(), 200, `${name}: ` + await fourthResponse.text());
    await ctx.close();
  }
  assert.deepEqual(errors, []);
  console.log("PASS waiting-reply-box: desktop + phone: reply to an answered report at once; answered decision asks and Send anyway sends; TIFF converted to PNG and sent; unconvertible TIFF said clearly, text still sent");
} finally {
  if (browser) await browser.close();
  try { server.kill(); } catch { /* gone */ }
}
