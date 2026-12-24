// End-to-end check of the next-step box (ppm/155) in a real browser against a scratch ppm-rs server, with the real Claude
// CLI driven by the scripted fake Anthropic API (no account is spent):
//   1. the AI calls `next_step` (ppm-tabs): its card reads "Next step …", the box shows under the answer with the
//      recommendation first; Ctrl+Enter in the empty composer sends that label as the user's message and the box goes;
//   2. a reload keeps a box (the greeting carries it); clicking the second reply sends it;
//   3. an answer that ends on a question with no `next_step` call gets the fallback's box (the one-shot runs on the same
//      fake API, which answers the box's JSON);
//   4. the same box on a 390px phone (no shortcut hint), and the settings route's switches.
// Screenshots go to the out dir (desktop and phone).
//
//   PPM_RS_BINARY=<ppm-server> PPM_RS_WEB=<dist/web> PLAYWRIGHT_MODULE=<playwright-core>/index.mjs CHROME=<chrome> \
//   CLAUDE_CLI=<claude> PORT=<free odd port> node tests/e2e/next-step-e2e.mjs <out dir>
//
// Run it under `env -i` and inside a scope of its own; the scratch home is the out dir. Needs Node 22.5+.
import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import { chmodSync, copyFileSync, mkdirSync, symlinkSync } from "node:fs";
import { DatabaseSync } from "node:sqlite";
import { dirname, join, resolve } from "node:path";
import { fileURLToPath } from "node:url";

const out = resolve(process.argv[2] ?? assert.fail("out dir"));
const need = (k) => process.env[k] || assert.fail(k + " is not set");
const port = Number(need("PORT"));
assert.ok(port % 2 === 1 && ![3210, 8080, 8081, 8291, 3291].includes(port), "an odd scratch port");
const repo = resolve(dirname(fileURLToPath(import.meta.url)), "../..");
const { chromium } = await import(need("PLAYWRIGHT_MODULE"));

const home = join(out, "home"), rsHome = join(out, "rust"), app = join(out, "app"), bin = join(out, "bin");
for (const d of [home, rsHome, app, bin]) mkdirSync(d, { recursive: true });
copyFileSync(need("PPM_RS_BINARY"), join(bin, "ppm-server"));
chmodSync(join(bin, "ppm-server"), 0o755);
symlinkSync(need("PPM_RS_WEB"), join(bin, "web"));

const children = [];
const stop = () => { for (const c of children) { try { process.kill(c.pid, "SIGTERM"); } catch { /* gone */ } } };
process.on("exit", stop);

// The scripted fake Anthropic API; a side port reads the prompts it got and queues text replies.
const fake = spawn("bun", ["-e", `
  const {startBashScriptApi}=await import(${JSON.stringify(join(repo, "tests/e2e/fixtures/bash-script-anthropic-api.ts"))});
  const a=startBashScriptApi();
  const side=Bun.serve({hostname:"127.0.0.1",port:0,async fetch(req){
    if(req.method==="POST"){a.nextReplies.push(await req.json());return Response.json({ok:true});}
    return Response.json({prompts:a.prompts,systems:a.requests.map((r)=>r.system),results:a.requests.flatMap((r)=>r.results.map((x)=>x.text))});
  }});
  console.log(a.url+" "+side.url.href);`], { stdio: ["ignore", "pipe", "inherit"] });
children.push(fake);
const [apiUrl, sideUrl] = await new Promise((ok, no) => {
  let buf = "";
  fake.stdout.on("data", (d) => { buf += d; if (buf.includes("\n")) ok(buf.trim().split("\n")[0].split(" ")); });
  fake.on("exit", () => no(Error("fake API exited")));
});
const side = async () => (await fetch(sideUrl)).json();
const queueReply = (match, text) => fetch(sideUrl, { method: "POST", body: JSON.stringify({ match, text }) });

const env = {
  HOME: home, PPM_RS_HOME: rsHome, PPM_RS_PORT: String(port), SHELL: "/bin/bash", LANG: "C.UTF-8",
  PATH: [dirname(process.execPath), "/usr/bin", "/bin"].join(":"),
  PPM_RS_CLAUDE_CLI: need("CLAUDE_CLI"), ...(process.env.PPM_LOG_LEVEL && { PPM_LOG_LEVEL: process.env.PPM_LOG_LEVEL }),
  ANTHROPIC_BASE_URL: apiUrl, ANTHROPIC_API_KEY: "fixture-only-key", CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC: "1",
};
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
assert.equal((await call("POST", "/api/projects", { path: app, name: "app" }))[0], 201);
for (const intro of (await call("GET", "/api/feature-intros"))[1]?.data?.pending ?? []) {
  await call("POST", "/api/feature-intros/" + encodeURIComponent(intro.id) + "/answer", { answer: "off" });
}

// The settings route: defaults, a change, and back.
{
  const [st, body] = await call("GET", "/api/settings/next-step");
  assert.equal(st, 200);
  const s = body.data ?? body;
  // A new install takes the introductions' recommended answers: the tool on, the fallback (it spends) off.
  assert.deepEqual([s.tool, s.fallback, s.daily_budget_usd], [true, false, 0.25], JSON.stringify(s));
  const answers = (await call("GET", "/api/feature-intros"))[1]?.data?.newInSettingsAnswers ?? {};
  assert.deepEqual([answers["next-step-box-2026-12"], answers["next-step-fallback-2026-12"]], ["on", "off"], JSON.stringify(answers));
  const [st2, b2] = await call("PUT", "/api/settings/next-step", { fallback: false, daily_budget_usd: 1 });
  assert.equal(st2, 200);
  assert.deepEqual([(b2.data ?? b2).fallback, (b2.data ?? b2).daily_budget_usd], [false, 1]);
  assert.equal((await call("PUT", "/api/settings/next-step", { nope: 1 }))[0], 400);
  await call("PUT", "/api/settings/next-step", { fallback: true, daily_budget_usd: 0.25 });
  console.log("PASS settings route");
}

const [cs, cb] = await call("POST", "/api/project/app/chat/sessions", { providerId: "claude", title: "Next step" });
assert.equal(cs, 201, JSON.stringify(cb));
const id = cb.data.id;
const url = `${base}/project/app/chat/claude/${id}`;

const browser = await chromium.launch({ executablePath: need("CHROME"), headless: true });
const auth = (ctx) => ctx.addInitScript((t) => {
  try {
    localStorage.setItem("ppm-auth-token", t);
    localStorage.setItem("ppm-onboarding-v1", JSON.stringify({ version: 1, status: "dismissed", familiarity: null, goal: null, currentStep: null, completed: [], skipped: [], projectName: null, sessionId: null }));
  } catch { /* opaque origin */ }
}, token);
const answerFirstRun = async (pg) => {
  const no = pg.getByRole("button", { name: "Not yet" });
  for (let i = 0; i < 20; i++) {
    if (await no.isVisible().catch(() => false)) {
      await no.click();
      const close = pg.locator("button", { hasText: /^Close$/ });
      for (let j = 0; j < 20; j++) {
        if (await close.isVisible().catch(() => false)) { await close.click(); break; }
        await pg.waitForTimeout(100);
      }
      return;
    }
    await pg.waitForTimeout(100);
  }
};
const open = async (viewport, extra = {}) => {
  const ctx = await browser.newContext({ viewport, ...extra });
  await auth(ctx);
  const pg = await ctx.newPage();
  pg.on("pageerror", (e) => console.log("[page error]", e.message));
  await pg.goto(url);
  await pg.locator('textarea[aria-label="Message"]:visible').waitFor({ timeout: 30000 });
  await answerFirstRun(pg);
  return pg;
};
const composer = (pg) => pg.locator('textarea[aria-label="Message"]:visible');
const typeAndSend = async (pg, text) => { await composer(pg).click(); await composer(pg).fill(text); await composer(pg).press("Enter"); };
const waitFor = async (what, fn, ms = 45000) => {
  for (const until = Date.now() + ms; Date.now() < until;) {
    if (await fn()) return;
    await new Promise((r) => setTimeout(r, 200));
  }
  assert.fail("timed out: " + what);
};
const boxOf = (pg) => pg.locator('[data-testid="next-step-box"]');
// The scratch home has no extension host, so its "failed to activate" toast would sit over every picture.
const shot = (page, name) => page.screenshot({ path: join(out, name), style: "[data-sonner-toaster]{display:none !important}" });
const replies = async (pg) => (await boxOf(pg).locator("[data-next-step-reply] span").allTextContents()).map((s) => s.trim());
const lastPrompt = async () => (await side()).prompts.filter((p) => !p.includes("Fill the next-step box") && !p.includes("Decide for this one call.")).at(-1) ?? "";
// A real Claude calls next_step first and writes its answer after it (ppm/315): ECHO is that text. LEAD is an answer
// written before the call, in the same message, as Codex does.
const lines = (kind, text) => text.split("\n").map((l) => kind + ": " + l).join("\n");
const script = (step, answer) => `TABTOOL: ${JSON.stringify([["next_step", step]])}\n${lines("ECHO", answer)}`;
const STEP = { recap: "Fixed the parser; the unit tests pass.", ask: "Commit the fix?", replies: ["Commit", "Not yet"] };

// 1. The tool's box, then Ctrl+Enter.
const pg = await open({ width: 1440, height: 900 });
await typeAndSend(pg, script(STEP, "Fixed the parser.\nCommit the fix?"));
await waitFor("the box shows", async () => (await boxOf(pg).isVisible().catch(() => false)));
assert.deepEqual(await replies(pg), ["Commit", "Not yet"]);
assert.equal(await boxOf(pg).getAttribute("data-next-step-source"), "tool");
assert.ok((await boxOf(pg).innerText()).includes("Commit the fix?"));
assert.ok(await boxOf(pg).locator("[data-next-step-hint]").isVisible(), "the shortcut hint on a desktop");
await waitFor("the tool card reads its line", async () => (await pg.locator("[data-ppm-tool-summary]", { hasText: "Next step" }).first().innerText().catch(() => "")).includes("Commit the fix?"));
await shot(pg, "desktop-box.png");
await composer(pg).click();
await composer(pg).press("Control+Enter");
await waitFor("Ctrl+Enter sent the first reply", async () => (await lastPrompt()).trim() === "Commit");
await waitFor("the box went", async () => !(await boxOf(pg).isVisible().catch(() => false)));
await waitFor("the turn ended", async () => !(await pg.locator('[aria-label="Stop response"]').isVisible().catch(() => false)));
console.log("PASS tool box + Ctrl+Enter");

// 2. A reload keeps the box; a click on the second reply sends it.
await typeAndSend(pg, script({ ...STEP, ask: "Push it too?", replies: ["Push", "Not now", "Open a PR"] }, "Committed.\nPush it too?") + "\nLEAD: Committed, as asked.");
await waitFor("the second box shows", async () => (await replies(pg)).join("|") === "Push|Not now|Open a PR");
await pg.reload();
await pg.locator('textarea[aria-label="Message"]:visible').waitFor({ timeout: 30000 });
await waitFor("the box is back after a reload", async () => (await replies(pg)).join("|") === "Push|Not now|Open a PR");
await shot(pg, "desktop-box-after-reload.png");
// Typing does not hide it.
await composer(pg).fill("my own words");
await pg.waitForTimeout(500);
assert.ok(await boxOf(pg).isVisible(), "a draft leaves the box up");
await composer(pg).fill("");
await boxOf(pg).locator("[data-next-step-reply]", { hasText: "Not now" }).click();
await waitFor("the click sent its label", async () => (await lastPrompt()).trim() === "Not now");
await waitFor("the box went", async () => !(await boxOf(pg).isVisible().catch(() => false)));
await waitFor("the turn ended", async () => !(await pg.locator('[aria-label="Stop response"]').isVisible().catch(() => false)));
console.log("PASS reload + click");

// 3. No call, an answer ending on a question: the fallback fills the box.
await queueReply("Step one is done.\nShall I go on to step two?", JSON.stringify({ ask: "Go on to step two?", replies: ["Go on", "Stop here"] }));
await typeAndSend(pg, "ECHO: Step one is done.\nECHO: Shall I go on to step two?");
await waitFor("the fallback's box shows", async () => (await replies(pg)).join("|") === "Go on|Stop here");
assert.equal(await boxOf(pg).getAttribute("data-next-step-source"), "fallback");
assert.ok((await side()).systems.some((s) => s.includes("You fill PPM's next-step box")), "the one-shot ran on the fake API");
await shot(pg, "desktop-fallback-box.png");
console.log("PASS fallback box");

// 4. The phone: the same box, no shortcut hint.
const phone = await open({ width: 390, height: 844 }, { isMobile: true, hasTouch: true, deviceScaleFactor: 3 });
await waitFor("the phone shows the box", async () => (await replies(phone)).join("|") === "Go on|Stop here");
assert.equal(await boxOf(phone).locator("[data-next-step-hint]").isVisible(), false, "no shortcut hint on a phone");
const wide = await phone.evaluate(() => document.documentElement.scrollWidth <= window.innerWidth);
assert.ok(wide, "nothing overflows the phone's width");
await shot(phone, "phone-box.png");
await boxOf(phone).locator("[data-next-step-reply]", { hasText: "Go on" }).tap();
await waitFor("the tap sent its label", async () => (await lastPrompt()).trim() === "Go on");
await waitFor("the box went on the desktop page too", async () => !(await boxOf(pg).isVisible().catch(() => false)));
console.log("PASS phone");

// 5. Ctrl+Enter with a draft sends the draft, not the recommendation.
await waitFor("the turn ended", async () => !(await pg.locator('[aria-label="Stop response"]').isVisible().catch(() => false)));
await queueReply("Step two is done.\nShall I run the tests?", JSON.stringify({ ask: "Run the tests?", replies: ["Run them", "Skip"] }));
await typeAndSend(pg, "ECHO: Step two is done.\nECHO: Shall I run the tests?");
await waitFor("a fallback box shows", async () => (await replies(pg)).join("|") === "Run them|Skip");
await composer(pg).fill("my own words");
await composer(pg).press("Control+Enter");
await waitFor("Ctrl+Enter sent the draft", async () => (await lastPrompt()).trim() === "my own words");
assert.ok(!(await side()).prompts.some((p) => p.trim() === "Run them"), "the recommendation was not sent");
console.log("PASS Ctrl+Enter with a draft");

// 6. A rough turn (three failed tool calls, ppm/154's scorecard) that also leaves a box: the run-outcome line and the
// box both show under the last answer, one above the other, on a desktop and on a phone.
await waitFor("the turn ended", async () => !(await pg.locator('[aria-label="Stop response"]').isVisible().catch(() => false)));
const bad = { recap: "" };
await typeAndSend(pg, `TABTOOL: ${JSON.stringify([["next_step", bad], ["next_step", bad], ["next_step", bad], ["next_step", { recap: "Tried three times.", ask: "Retry with logs?", replies: ["Retry", "Leave it"] }]])}\nLEAD: That took a few tries.\nLEAD: Retry with logs?\nECHO: That took a few tries.\nECHO: Retry with logs?`);
const outcome = (page) => page.locator('[data-testid="run-outcome-line"]:visible');
await waitFor("the box shows", async () => (await replies(pg)).join("|") === "Retry|Leave it");
await waitFor("the run-outcome line shows", async () => (await outcome(pg).count()) === 1);
const apart = async (page) => {
  const [a, b] = [await outcome(page).boundingBox(), await boxOf(page).boundingBox()];
  return a && b && (a.y + a.height <= b.y + 0.5 || b.y + b.height <= a.y + 0.5);
};
assert.ok(await apart(pg), "the line and the box do not overlap on a desktop");
await shot(pg, "desktop-box-with-run-outcome.png");
const phone2 = await open({ width: 390, height: 844 }, { isMobile: true, hasTouch: true, deviceScaleFactor: 3 });
await waitFor("the phone shows both", async () => (await replies(phone2)).join("|") === "Retry|Leave it" && (await outcome(phone2).count()) === 1);
assert.ok(await apart(phone2), "the line and the box do not overlap on a phone");
assert.ok(await phone2.evaluate(() => document.documentElement.scrollWidth <= window.innerWidth), "nothing overflows the phone");
await shot(phone2, "phone-box-with-run-outcome.png");
console.log("PASS run-outcome line beside the box");

// 7. The call is never refused for want of an answer; the end of the turn decides (ppm/315). Work after the call drops
// the box (reading the journal here): no buttons, no red card, and the call's own line stays in the chat. The next turn
// calls after its work and gets its box.
await waitFor("the turn ended", async () => !(await pg.locator('[aria-label="Stop response"]').isVisible().catch(() => false)));
const draftStep = { recap: "Drafted the message; nothing sent.", ask: "Send it to Alden?", replies: ["Send", "Not yet"] };
const DRAFT = "Here is the draft: hi Alden, can I take the draft part?";
const toolLines = (page) => page.locator("[data-ppm-tool-summary]", { hasText: "Send it to Alden?" });
await typeAndSend(pg, `TABTOOL: ${JSON.stringify([["next_step", draftStep], ["journal_read", {}]])}\nECHO: ${DRAFT} (one)`);
await waitFor("the answer shows", async () => (await pg.getByText(`${DRAFT} (one)`).count()) >= 2);
await waitFor("the turn ended", async () => !(await pg.locator('[aria-label="Stop response"]').isVisible().catch(() => false)));
await pg.waitForTimeout(1500);
assert.equal(await boxOf(pg).count(), 0, "work after the call drops the box");
assert.ok((await side()).results.some((r) => r.includes("Held, not shown yet: the user has not seen your answer")), "the AI is told to write its answer");
await shot(pg, "desktop-box-dropped.png");
const phone3 = await open({ width: 390, height: 844 }, { isMobile: true, hasTouch: true, deviceScaleFactor: 3 });
await waitFor("the phone shows the answer", async () => (await phone3.getByText(`${DRAFT} (one)`).count()) >= 2);
await shot(phone3, "phone-box-dropped.png");
for (const page of [pg, phone3]) {
  assert.equal(await boxOf(page).count(), 0, "no buttons");
  await waitFor("the call's own line", async () => (await toolLines(page).count()) === 1);
  assert.equal(await page.locator("[data-ppm-tool-error]").filter({ hasText: "answer text" }).count(), 0, "nothing was refused");
}
await typeAndSend(pg, `TABTOOL: ${JSON.stringify([["journal_read", {}], ["next_step", draftStep]])}\nECHO: ${DRAFT} (two)`);
await waitFor("the box shows under the answer", async () => (await replies(pg)).join("|") === "Send|Not yet");
assert.ok((await pg.getByText(`${DRAFT} (two)`).count()) >= 2, "the draft is in the chat");
await waitFor("the phone too", async () => (await replies(phone3)).join("|") === "Send|Not yet");
await shot(pg, "desktop-box-after-draft.png");
console.log("PASS held until the answer is in the chat");

await browser.close();
stop();
console.log("ALL PASS");
process.exit(0);
