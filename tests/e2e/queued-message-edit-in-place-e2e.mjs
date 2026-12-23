// Scratch-server E2E: the person's own queued message is edited in place. A Claude chat runs a long turn on the fake
// Claude CLI (fixtures/ai-messaging-fake-claude.py, `HOLD`), so the person's queued messages sit inside the CLI and an
// edit first asks for them back. Checks, at 1440 and at 390px: Edit keeps the message in the queue marked "Being
// edited" on the editing tab and on a second tab, the composer gets its text and says it is an edit; Cancel leaves it
// as it was and empties the composer. Send replaces it in place (its place, new text, one entry). The editing tab
// closing gives nothing up; a reload or a reconnect takes the edit up again. The same edit on a
// Codex chat (fixtures/send-now-fake-codex.py), whose queue PPM holds.
// Usage: PORT=<odd> PLAYWRIGHT_MODULE=<index.mjs> CHROME=<chrome> PPM_RS_BINARY=<exe> PPM_RS_WEB=<dist/web> BUN_DIR=<folder of bun> node queued-message-edit-in-place-e2e.mjs <out dir>
import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import { chmodSync, copyFileSync, existsSync, mkdirSync, openSync, readFileSync, symlinkSync, writeFileSync } from "node:fs";
import { dirname, join, resolve } from "node:path";
import { fileURLToPath } from "node:url";
import { DatabaseSync } from "node:sqlite";

const out = resolve(process.argv[2] ?? assert.fail("out dir"));
const need = (k) => process.env[k] || assert.fail(k + " is not set");
const port = Number(need("PORT"));
assert.ok(port % 2 === 1 && ![3210, 8080, 8081, 8291, 3291, 8451].includes(port), "an odd scratch port");
const { chromium } = await import(need("PLAYWRIGHT_MODULE"));
const fixtures = join(dirname(fileURLToPath(import.meta.url)), "fixtures");

const home = join(out, "home"), rsHome = join(out, "rust"), bin = join(out, "bin"), cli = join(out, "cli"), codexDir = join(out, "codex"), alphaDir = join(out, "alpha");
for (const d of [home, rsHome, bin, cli, codexDir, alphaDir]) mkdirSync(d, { recursive: true });
for (const [dir, name, as] of [[cli, "ai-messaging-fake-claude.py", "fake-claude.py"], [codexDir, "send-now-fake-codex.py", "fake.py"]]) {
  writeFileSync(join(dir, as), readFileSync(join(fixtures, name)));
  chmodSync(join(dir, as), 0o755);
}
const executable = join(bin, "ppm-server");
copyFileSync(need("PPM_RS_BINARY"), executable);
chmodSync(executable, 0o755);
symlinkSync(need("PPM_RS_WEB"), join(bin, "web"), "dir");
// Drafts are stored through the checkout's converter, run with bun from the server's folder (as from a checkout): a
// draft opened in another tab must come from the server, not this tab's own storage.
symlinkSync(resolve(dirname(fileURLToPath(import.meta.url)), "../../scripts"), join(out, "scripts"), "dir");
const env = { HOME: home, PPM_RS_HOME: rsHome, PPM_RS_PORT: String(port), PPM_RS_CLAUDE_CLI: join(cli, "fake-claude.py"), PPM_RS_CODEX_CLI: join(codexDir, "fake.py"),
  RUST_MIN_STACK: process.env.RUST_MIN_STACK ?? "16777216", SHELL: "/bin/bash", LANG: "C.UTF-8",
  PATH: [need("BUN_DIR"), "/usr/bin", "/bin", "/usr/local/bin", "/opt/homebrew/bin"].join(":") };
const serverLog = openSync(join(out, "server.log"), "a");
const server = spawn(executable, [], { cwd: out, env, stdio: ["ignore", serverLog, serverLog], detached: true });
console.log(`Scratch server PID: ${server.pid} (its own process group, fake CLIs included)`);
const stopServer = () => { try { process.kill(-server.pid, "SIGTERM"); } catch { /* gone */ } };
process.on("exit", stopServer);
const base = "http://127.0.0.1:" + port;
let browser;
const sockets = [];
const results = [];
const ok = (name) => { results.push(name); console.log("PASS " + name); };
const waitFor = async (what, fn, ms = 30000) => {
  for (const until = Date.now() + ms; Date.now() < until;) { const v = await fn(); if (v) return v; await new Promise((r) => setTimeout(r, 200)); }
  assert.fail("Timed out: " + what);
};
try {
  for (let i = 0; ; i++) {
    if (await fetch(base + "/api/health").then((r) => r.ok, () => false)) break;
    if (i > 300) assert.fail("server did not start");
    await new Promise((r) => setTimeout(r, 100));
  }
  const db = new DatabaseSync(join(rsHome, "ppm-rs.db"), { readOnly: true });
  const token = db.prepare("SELECT token FROM auth").get().token;
  db.close();
  const call = async (method, path, body) => {
    const r = await fetch(base + path, { method, headers: { Authorization: "Bearer " + token, "Content-Type": "application/json" }, body: body ? JSON.stringify(body) : undefined });
    return [r.status, await r.json().catch(() => null)];
  };
  assert.equal((await call("POST", "/api/projects", { path: alphaDir, name: "alpha" }))[0], 201);
  for (const intro of (await call("GET", "/api/feature-intros"))[1]?.data?.pending ?? []) await call("POST", "/api/feature-intros/" + encodeURIComponent(intro.id) + "/answer", { answer: "off" });
  const chat = async (providerId, title) => (await call("POST", "/api/project/alpha/chat/sessions", { providerId, title }))[1].data.id;

  // A chat's socket as a person's tab holds it: every frame it gets is kept.
  const open = (id, providerId, extra = "") => new Promise((done, fail) => {
    const ws = new WebSocket(`ws://127.0.0.1:${port}/ws/project/alpha/chat/${id}?providerId=${providerId}&token=${encodeURIComponent(token)}${extra}`);
    const tab = { ws, frames: [], send: (o) => ws.send(JSON.stringify(o)) };
    sockets.push(ws);
    ws.onmessage = (e) => { const f = JSON.parse(String(e.data)); tab.frames.push(f); if (f.type === "session_state") done(tab); };
    ws.onerror = () => fail(Error("socket to " + id));
  });
  const lastQueue = (tab) => tab.frames.filter((f) => f.type === "queue_state").at(-1)?.queue ?? [];
  const entry = (tab, text) => lastQueue(tab).find((e) => String(e.content).includes(text));

  browser = await chromium.launch({ executablePath: need("CHROME"), headless: true });
  // `hold`: the page's chat socket goes through a route that can hold back the server's queue updates, so the tab is stale.
  const page = async (url, width = 1440, height = 900, hold = null) => {
    const ctx = await browser.newContext({ viewport: { width, height }, serviceWorkers: "block", deviceScaleFactor: 2 });
    if (hold) {
      await ctx.routeWebSocket(/\/ws\/project\//, (route) => {
        const server = route.connectToServer();
        route.onMessage((m) => server.send(m));
        server.onMessage((m) => { if (!(hold.queue && String(m).includes('"type":"queue_state"'))) route.send(m); });
      });
    }
    await ctx.addInitScript((t) => {
      localStorage.setItem("ppm-auth-token", t);
      localStorage.setItem("ppm-onboarding-v1", JSON.stringify({ version: 1, status: "dismissed", completed: [], skipped: [] }));
    }, token);
    const pg = await ctx.newPage();
    const errors = [];
    pg.on("pageerror", (e) => errors.push(String(e)));
    await pg.goto(url);
    await pg.locator('textarea[aria-label="Message"]:visible').waitFor({ timeout: 30000 });
    return { ctx, pg, errors };
  };
  const composer = (pg) => pg.locator('textarea[aria-label="Message"]:visible');
  const stack = (pg) => pg.locator('[data-testid="queued-messages"]:visible');
  const row = (pg, text) => stack(pg).locator("li", { hasText: text });
  const banner = (pg) => pg.locator('[data-testid="queued-edit-banner"]:visible');
  const overflow = (pg) => pg.evaluate(() => document.documentElement.scrollWidth > window.innerWidth + 1);

  // A Claude chat running a long turn, with two of the person's messages queued (pushed into its CLI).
  const worker = await chat("claude", "Worker");
  const tab = await open(worker, "claude");
  tab.send({ type: "message", content: "HOLD 600", clientMessageId: crypto.randomUUID() });
  await waitFor("the turn runs", () => tab.frames.some((f) => f.type === "phase_changed" && f.phase !== "idle"));
  for (const text of ["Please also check the phone layout.", "And the tablet one."]) tab.send({ type: "message", content: text, clientMessageId: crypto.randomUUID() });
  await waitFor("both queued", () => entry(tab, "phone layout") && entry(tab, "tablet one"));
  const first = entry(tab, "phone layout").id;
  const url = `${base}/project/alpha/chat/claude/${worker}`;

  // 1. Edit, seen on the editing tab and a second tab, then Cancel; at both widths.
  for (const [device, width, height] of [["desktop", 1440, 900], ["phone-390", 390, 844]]) {
    const a = await page(url, width, height), b = await page(url, width, height);
    await waitFor(device + ": the queue shows both", async () => (await stack(a.pg).locator("li").count()) === 2);
    await row(a.pg, "phone layout").locator('[aria-label="Edit queued message"]').click();
    await waitFor(device + ": the composer has its text", async () => (await composer(a.pg).inputValue()).includes("Please also check the phone layout."));
    await waitFor(device + ": held for the edit on the server", () => entry(tab, "phone layout")?.editing === true);
    assert.equal(await banner(a.pg).getAttribute("data-status"), "editing");
    assert.equal(lastQueue(tab).length, 2, device + ": still in the queue");
    for (const p of [a.pg, b.pg]) {
      await waitFor(device + ": marked on every tab", async () => (await row(p, "phone layout").locator('[data-testid="queued-being-edited"]').count()) === 1);
      assert.equal(await row(p, "phone layout").locator('[aria-label="Edit queued message"]').count(), 0, device + ": no second Edit on it");
      assert.equal(await overflow(p), false, device + ": no sideways scroll");
    }
    await a.pg.screenshot({ path: join(out, `edit-${device}-editing-tab.png`) });
    await b.pg.screenshot({ path: join(out, `edit-${device}-second-tab.png`) });
    await banner(a.pg).getByRole("button", { name: "Cancel edit" }).click();
    await waitFor(device + ": back to waiting", () => entry(tab, "phone layout") && !entry(tab, "phone layout").editing);
    assert.equal(entry(tab, "phone layout").content, "Please also check the phone layout.", device + ": unchanged");
    await waitFor(device + ": the composer is empty", async () => (await composer(a.pg).inputValue()) === "");
    await a.pg.waitForTimeout(1600); // the emptied draft's debounced save, so the next tab opens on no edit
    assert.deepEqual([...a.errors, ...b.errors], [], device + ": no page errors");
    await a.ctx.close(); await b.ctx.close();
    ok(device + ": Edit marks it on both tabs; Cancel leaves it as it was");
  }

  // 2. Edit only into an empty composer; then Send replaces it in place, with exactly the text typed, even typed at
  // once after pressing Edit, and leaves the composer empty.
  {
    const a = await page(url);
    await composer(a.pg).fill("half a thought");
    await row(a.pg, "phone layout").locator('[aria-label="Edit queued message"]').click();
    await waitFor("told why", async () => (await a.pg.getByText("Send or clear what you are typing first").count()) > 0);
    await a.pg.waitForTimeout(500);
    assert.ok(!entry(tab, "phone layout").editing, "no edit began");
    assert.equal(await composer(a.pg).inputValue(), "half a thought", "the typed text is untouched");
    await composer(a.pg).fill("");
    await a.pg.waitForTimeout(300);
    await row(a.pg, "phone layout").locator('[aria-label="Edit queued message"]').click();
    await composer(a.pg).fill("Please also check the phone layout at 390px.");
    await composer(a.pg).press("Enter");
    await waitFor("replaced", () => entry(tab, "at 390px"));
    const q = lastQueue(tab);
    assert.equal(q.length, 2, "one entry for it, not two: " + JSON.stringify(q));
    assert.equal(q.findIndex((e) => String(e.content).includes("at 390px")), 0, "in its place");
    assert.notEqual(entry(tab, "at 390px").id, first, "under a new id, which the CLI has not been told to cancel");
    assert.equal(entry(tab, "at 390px").content, "Please also check the phone layout at 390px.", "exactly the typed text");
    assert.ok(!entry(tab, "at 390px").editing);
    await waitFor("the banner is gone", async () => (await banner(a.pg).count()) === 0);
    await a.pg.waitForTimeout(2000);
    assert.equal(await composer(a.pg).inputValue(), "", "nothing comes back into the composer after Send");
    await a.ctx.close();
    ok("Edit waits for an empty composer; Send replaces with exactly the typed text and leaves the composer empty");
  }

  // 2b. A message with an image: the image stays with the edit (the composer gets only its marker line), once.
  {
    const marker = "[Attached image (contents included in this message): /uploads/shot.png]";
    const png = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNk+M9QDwADhgGAWjR9awAAAABJRU5ErkJggg==";
    tab.send({ type: "message", content: `${marker}

Check this screenshot.`, images: [{ data: png, mediaType: "image/png" }], imagePaths: ["/uploads/shot.png"], clientMessageId: crypto.randomUUID() });
    await waitFor("the image message is queued", () => entry(tab, "Check this screenshot") );
    const shot = entry(tab, "Check this screenshot");
    assert.equal(shot.imageCount, 1, JSON.stringify(shot));
    const a = await page(url);
    await row(a.pg, "Check this screenshot").locator('[aria-label="Edit queued message"]').click();
    await waitFor("held for the edit", () => entry(tab, "Check this screenshot")?.editing === true);
    await waitFor("the banner says the image stays", async () => (await banner(a.pg).textContent()).includes("1 image kept"));
    await a.pg.screenshot({ path: join(out, "edit-desktop-image-kept.png") });
    const text = await composer(a.pg).inputValue();
    assert.ok(text.includes(marker), "the composer has the image's line: " + text);
    await composer(a.pg).fill(text.replace("Check this screenshot.", "Check this screenshot, top left corner."));
    await composer(a.pg).press("Enter");
    await waitFor("replaced", () => entry(tab, "top left corner"));
    const edited = entry(tab, "top left corner");
    assert.notEqual(edited.id, shot.id, "under a new id");
    assert.equal(edited.imageCount, 1, "the image stays: " + JSON.stringify(edited));
    assert.equal(edited.content.split(marker).length - 1, 1, "its marker once, not doubled: " + edited.content);
    await a.ctx.close();
    ok("an edited message keeps its image, and its marker once");
  }

  // 3. The editing tab closing gives nothing up: the message stays held until Send, a Cancel from any tab, or the limit.
  {
    const a = await page(url);
    await row(a.pg, "tablet one").locator('[aria-label="Edit queued message"]').click();
    await waitFor("held for the edit", () => entry(tab, "tablet one")?.editing === true);
    await a.pg.waitForTimeout(1600); // the draft's debounced save
    await a.ctx.close();
    await new Promise((r) => setTimeout(r, 3000));
    assert.equal(entry(tab, "tablet one")?.editing, true, "still held after its tab went");
    const b = await page(url);
    await waitFor("the other tab shows the edit", async () => (await banner(b.pg).getAttribute("data-status").catch(() => null)) === "editing");
    await banner(b.pg).getByRole("button", { name: "Cancel edit" }).click();
    await waitFor("back to waiting on another tab's Cancel", () => entry(tab, "tablet one") && !entry(tab, "tablet one").editing);
    await b.pg.waitForTimeout(1600);
    await b.ctx.close();
    ok("closing the editing tab keeps the message held; another tab's Cancel puts it back");
  }

  // 4. A reload of the editing tab takes the edit back, with the edited text. (Opening the chat again may already
  // take back the edit the closed tab left in the draft; then there is no Edit to press.)
  {
    const a = await page(url);
    await a.pg.waitForTimeout(2000);
    const edit = row(a.pg, "tablet one").locator('[aria-label="Edit queued message"]');
    if (await edit.count()) await edit.click();
    await waitFor("held for the edit", () => entry(tab, "tablet one")?.editing === true);
    await waitFor("the composer has its text", async () => (await composer(a.pg).inputValue()).includes("And the tablet one."));
    await composer(a.pg).fill("And the tablet one, in landscape.");
    await a.pg.waitForTimeout(1600); // the draft's debounced save
    await a.pg.reload();
    await composer(a.pg).waitFor({ timeout: 30000 });
    await waitFor("the edit is taken back", async () => (await banner(a.pg).getAttribute("data-status").catch(() => null)) === "editing" && entry(tab, "tablet one")?.editing === true);
    assert.equal(await composer(a.pg).inputValue(), "And the tablet one, in landscape.");
    await a.pg.screenshot({ path: join(out, "edit-desktop-after-reload.png") });
    await banner(a.pg).getByRole("button", { name: "Cancel edit" }).click();
    await waitFor("back to waiting", () => !entry(tab, "tablet one").editing);
    await a.ctx.close();
    ok("a reload takes the edit back with its text");
  }

  // 5. Codex: the same, without the CLI step (PPM holds the queue).
  {
    const codex = await chat("codex", "Codex worker");
    const ctab = await open(codex, "codex");
    ctab.send({ type: "message", content: "HOLD", clientMessageId: crypto.randomUUID() });
    await waitFor("the Codex turn runs", () => ctab.frames.some((f) => f.type === "phase_changed" && f.phase !== "idle"));
    ctab.send({ type: "message", content: "Codex, also update the README.", clientMessageId: crypto.randomUUID() });
    await waitFor("queued on Codex", () => entry(ctab, "README"));
    const id = entry(ctab, "README").id;
    const a = await page(`${base}/project/alpha/chat/codex/${codex}`);
    await row(a.pg, "README").locator('[aria-label="Edit queued message"]').click();
    await waitFor("held for the edit on Codex", () => entry(ctab, "README")?.editing === true);
    await composer(a.pg).fill("Codex, also update the README and the CHANGELOG.");
    await composer(a.pg).press("Enter");
    await waitFor("replaced on Codex", () => entry(ctab, "CHANGELOG"));
    assert.notEqual(entry(ctab, "CHANGELOG").id, id);
    assert.equal(lastQueue(ctab).length, 1, "replaced, not added");
    await a.pg.screenshot({ path: join(out, "edit-codex-desktop-replaced.png") });
    await a.ctx.close();
    ok("Codex: the edit replaces the queued message in place");
  }

  // 6. A socket drop and reconnect while the chat is idle, at both widths: the message stays held (nothing is sent),
  // the tab that comes back takes the edit up, and the CLI then reads the edited text once and the original never.
  const inputs = () => (existsSync(join(cli, "inputs.jsonl")) ? readFileSync(join(cli, "inputs.jsonl"), "utf8").trim().split("\n").filter(Boolean).map((l) => JSON.parse(l)) : []);
  for (const [device, width, height] of [["desktop", 1440, 900], ["phone-390", 390, 844]]) {
    const idle = await chat("claude", "Idle " + device);
    const itab = await open(idle, "claude");
    const original = `The original words, ${device}.`, edited = `The edited words, ${device}.`;
    itab.send({ type: "message", content: "HOLD 6", clientMessageId: crypto.randomUUID() });
    await waitFor(device + ": the turn runs", () => itab.frames.some((f) => f.type === "phase_changed" && f.phase !== "idle"));
    itab.send({ type: "message", content: original, clientMessageId: crypto.randomUUID() });
    await waitFor(device + ": queued", () => entry(itab, original));
    const iurl = `${base}/project/alpha/chat/claude/${idle}`;
    const a = await page(iurl, width, height);
    await row(a.pg, original).locator('[aria-label="Edit queued message"]').click();
    await waitFor(device + ": held for the edit", () => entry(itab, original)?.editing === true);
    await waitFor(device + ": the chat is idle", () => itab.frames.filter((f) => f.type === "phase_changed").at(-1)?.phase === "idle", 30000);
    await a.pg.waitForTimeout(1600); // the draft's debounced save
    await a.ctx.close(); // the socket drops
    await new Promise((r) => setTimeout(r, 4000));
    assert.equal(entry(itab, original)?.editing, true, device + ": still held while idle");
    assert.ok(!inputs().some((i) => i.sid === idle && i.text.includes(original)), device + ": the original was not sent");
    const b = await page(iurl, width, height); // the reconnect
    await waitFor(device + ": the edit is taken up again", async () => (await banner(b.pg).getAttribute("data-status").catch(() => null)) === "editing");
    assert.equal(await composer(b.pg).inputValue(), original, device + ": the draft has the text");
    await b.pg.screenshot({ path: join(out, `edit-${device}-after-reconnect.png`) });
    await composer(b.pg).fill(edited);
    await composer(b.pg).press("Enter");
    await waitFor(device + ": the CLI reads the edit", () => inputs().some((i) => i.sid === idle && i.text.includes(edited)), 30000);
    await new Promise((r) => setTimeout(r, 2000));
    const read = inputs().filter((i) => i.sid === idle);
    assert.equal(read.filter((i) => i.text.includes(edited)).length, 1, device + ": the edit once");
    assert.ok(!read.some((i) => i.text.includes(original)), device + ": the original never");
    assert.equal(await composer(b.pg).inputValue(), "", device + ": the composer is empty after Send");
    await b.ctx.close();
    ok(device + ": a socket drop while idle keeps the edit; after the reconnect the CLI reads only the edit");
  }

  // 7. Only a person's browser tab starts an edit: a script's socket (`?origin=`) is refused, and nothing is held.
  {
    const waiting = entry(tab, "tablet one");
    const script = await open(worker, "claude", "&origin=script");
    script.send({ type: "queue_edit_start", id: waiting.id });
    const answer = await waitFor("the script's edit is answered", () => script.frames.find((f) => f.type === "queue_edit_started"));
    assert.ok(!("content" in answer) && /browser tab/.test(answer.error ?? ""), JSON.stringify(answer));
    await new Promise((r) => setTimeout(r, 500));
    assert.ok(!entry(tab, "tablet one").editing, "nothing held");
    ok("a script's socket cannot start an edit");
  }

  // 8. A tab that has not heard the edit ended (another tab cancelled it) sends its edit: refused before anything
  // accepts it, nothing is queued, and the text comes back to the composer.
  {
    const stale = await chat("claude", "Stale");
    const stab = await open(stale, "claude");
    stab.send({ type: "message", content: "HOLD 600", clientMessageId: crypto.randomUUID() });
    await waitFor("the turn runs", () => stab.frames.some((f) => f.type === "phase_changed" && f.phase !== "idle"));
    stab.send({ type: "message", content: "Waiting words.", clientMessageId: crypto.randomUUID() });
    await waitFor("queued", () => entry(stab, "Waiting words."));
    const hold = { queue: false };
    const a = await page(`${base}/project/alpha/chat/claude/${stale}`, 1440, 900, hold);
    await row(a.pg, "Waiting words.").locator('[aria-label="Edit queued message"]').click();
    await waitFor("held for the edit", () => entry(stab, "Waiting words.")?.editing === true);
    await waitFor("the tab shows it held", async () => (await row(a.pg, "Waiting words.").locator('[data-testid="queued-being-edited"]').count()) === 1);
    hold.queue = true; // the tab stops hearing about the queue
    stab.send({ type: "queue_edit_cancel", id: entry(stab, "Waiting words.").id });
    await waitFor("cancelled from another tab", () => !entry(stab, "Waiting words.").editing);
    await composer(a.pg).fill("A stale edit.");
    await composer(a.pg).press("Enter");
    await waitFor("the text comes back", async () => (await composer(a.pg).inputValue()).includes("A stale edit."), 20000);
    await a.pg.screenshot({ path: join(out, "edit-desktop-stale-refused.png") });
    assert.ok(!lastQueue(stab).some((e) => String(e.content).includes("A stale edit.")), "nothing was queued");
    assert.ok(!stab.frames.some((f) => f.type === "message_accepted" && String(f.content ?? "").includes("A stale edit.")), "never accepted");
    hold.queue = false;
    await a.ctx.close();
    ok("a stale tab's edit is refused before it is accepted, and its text comes back");
  }

  writeFileSync(join(out, "result.json"), JSON.stringify({ ok: true, passed: results }, null, 2));
  console.log(`ALL PASS (${results.length})`);
} catch (e) {
  writeFileSync(join(out, "result.json"), JSON.stringify({ ok: false, passed: results, error: String(e?.stack ?? e) }, null, 2));
  console.error(e);
  process.exitCode = 1;
} finally {
  for (const ws of sockets) { try { ws.close(); } catch { /* closed */ } }
  await browser?.close();
  stopServer();
}
