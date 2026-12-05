// A file sent to the PPM Assistant's Telegram bot, end to end: the production web bundle against a
// disposable server (tests/e2e/fixtures/assistant-server.ts with PPM_ASSISTANT_FAKE_TELEGRAM=1) and
// the fake Telegram Bot API (tests/e2e/fixtures/fake-telegram-server.ts) playing the phone. No real
// Telegram, no real model, no real PPM data: PPM_HOME and HOME are scratch folders.
//
//   PPM_PLAYWRIGHT_MODULE=/path/to/playwright/index.mjs node tests/e2e/telegram-documents-e2e.mjs
//
// Checks: a real PDF sent with a caption lands in PPM's uploads folder byte for byte, the
// Assistant's turn gets the composer's file marker and a note that the file is data, the bot says
// "Received file …", and the chat in PPM shows the file (desktop and phone screenshots). A file
// declared over 20 MB is refused with the reason and nothing is saved. Needs Node, Bun and a web
// build with Monaco staged (PPM_ASSISTANT_WEB_DIR, default dist/web). Screenshots go to
// PPM_TG_DOCS_SHOTS (default plans/reports/ppm-170-shots).
import { existsSync, readFileSync, readdirSync, rmSync } from "node:fs";
import { mkdtemp, mkdir, writeFile } from "node:fs/promises";
import { createServer } from "node:net";
import { homedir, tmpdir } from "node:os";
import { dirname, join, resolve } from "node:path";
import { pathToFileURL } from "node:url";
import assert from "node:assert/strict";
import { browserKit, fixtureApi, phone, startChild, until } from "./assistant-telegram/harness.mjs";

const sandbox = await mkdtemp(join(tmpdir(), "ppm-tg-docs-e2e-"));
const shotsDir = resolve(process.env.PPM_TG_DOCS_SHOTS ?? "plans/reports/ppm-170-shots");
const logs = join(sandbox, "logs");
const ppm = join(sandbox, "ppm"), home = join(sandbox, "home"), alpha = join(sandbox, "alpha");
await Promise.all([shotsDir, logs, ppm, home, alpha].map((p) => mkdir(p, { recursive: true })));
await writeFile(join(alpha, "README.md"), "# Alpha\n");
const webDir = resolve(process.env.PPM_ASSISTANT_WEB_DIR ?? "dist/web");
assert(existsSync(join(webDir, "assets/monaco/vs/loader.js")), `no web build with Monaco at ${webDir}`);

/** A real one-page PDF, its cross-reference offsets counted from the bytes (as tests/helpers/minimal-pdf.ts). */
function realPdf(line) {
  const stream = `BT /F1 24 Tf 72 720 Td (${line}) Tj ET`;
  const objects = [
    "<< /Type /Catalog /Pages 2 0 R >>",
    "<< /Type /Pages /Kids [3 0 R] /Count 1 >>",
    "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents 4 0 R /Resources << /Font << /F1 5 0 R >> >> >>",
    `<< /Length ${Buffer.byteLength(stream, "latin1")} >>\nstream\n${stream}\nendstream`,
    "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>",
  ];
  let body = "%PDF-1.4\n%\xe2\xe3\xcf\xd3\n";
  const offsets = [];
  objects.forEach((obj, i) => { offsets.push(Buffer.byteLength(body, "latin1")); body += `${i + 1} 0 obj\n${obj}\nendobj\n`; });
  const xref = Buffer.byteLength(body, "latin1");
  body += `xref\n0 ${objects.length + 1}\n0000000000 65535 f \n`;
  for (const at of offsets) body += `${String(at).padStart(10, "0")} 00000 n \n`;
  body += `trailer\n<< /Size ${objects.length + 1} /Root 1 0 R >>\nstartxref\n${xref}\n%%EOF\n`;
  return Buffer.from(body, "latin1");
}

async function freePort() {
  const l = createServer();
  await new Promise((r) => l.listen(0, "127.0.0.1", r));
  const port = l.address().port;
  await new Promise((r) => l.close(r));
  return port;
}

const OWNER = 1001;
const results = [];
const failures = [];
const pass = (name, detail = {}) => { results.push({ name, ...detail }); console.log(`PASS ${name}`); };
let fake, backend, browser, web;
const pids = {};

try {
  const f = startChild("bun", ["tests/e2e/fixtures/fake-telegram-server.ts"], { env: { ...process.env }, log: join(logs, "fake-telegram.log"), ready: /FAKE_TELEGRAM (\{.*\})/ });
  fake = f.child;
  pids.fakeTelegram = fake.pid;
  const fakeInfo = JSON.parse((await f.ready)[1]);
  const port = await freePort();
  web = `http://127.0.0.1:${port}`;
  const env = {
    ...process.env, PPM_HOME: ppm, HOME: home, USERPROFILE: home, PPM_HTML_TEST_REAL_HOME: homedir(),
    PPM_HTML_TEST_PORT: String(port), PPM_ASSISTANT_WEB_DIR: webDir,
    PPM_ASSISTANT_FIXTURE_STATE: join(sandbox, "scripted-provider-state.json"),
    PPM_ASSISTANT_APPROVAL_TIMEOUT_MS: "60000",
    PPM_ASSISTANT_FAKE_TELEGRAM: "1",
    PPM_TELEGRAM_API_BASE: fakeInfo.api,
    PPM_ASSISTANT_FAKE_TELEGRAM_TOKEN: fakeInfo.token,
    PPM_ASSISTANT_FAKE_TELEGRAM_CHATS: JSON.stringify([[String(OWNER), String(OWNER), "Phone owner"]]),
    PPM_ASSISTANT_FAKE_TELEGRAM_DEBOUNCE_MS: "300",
    PPM_ASSISTANT_FIXTURE_TG_DELAY_SCALE: "0.05",
  };
  delete env.PPM_ALLOW_PROD_DB;
  const b = startChild("bun", ["tests/e2e/fixtures/assistant-server.ts"], { env, log: join(logs, "fixture.log"), ready: /Assistant fixture ready/ });
  backend = b.child;
  pids.fixtureServer = backend.pid;
  await b.ready;
  const fx = fixtureApi(web);
  await until("fixture healthy", async () => (await fetch(`${web}/api/health`)).ok, 60000);
  await fx.post("/api/projects", { name: "alpha", path: alpha });
  await until("bridge running", async () => (await fx.tg("bridge")).running, 30000);
  const tg = phone(fakeInfo.control);
  const uploadsDir = join(ppm, "uploads");
  const uploads = () => (existsSync(uploadsDir) ? readdirSync(uploadsDir) : []);

  // 1. A real PDF with a caption.
  const pdf = realPdf("Dev Contract Template");
  const caption = "Xem giúp anh hợp đồng này";
  await fx.script("doc-pdf", [{ text: "Mình đã nhận hợp đồng, đang đọc." }], { match: caption });
  await tg.document(OWNER, pdf, { fileName: "Dev Contract Template.pdf", mime: "application/pdf", caption });
  const ack = await tg.waitText(OWNER, "Received file Dev Contract Template.pdf.");
  await tg.waitText(OWNER, "Mình đã nhận hợp đồng, đang đọc.");
  const turn = await until("turn with the file", async () => fx.turnOf("doc-pdf"));
  const marker = /^\[Attached file: (.+)\]$/m.exec(turn.message);
  assert(marker, `the turn's message opens with the file marker: ${turn.message.slice(0, 300)}`);
  const saved = marker[1];
  assert.equal(resolve(dirname(saved)), resolve(uploadsDir), "saved in PPM's uploads folder itself");
  assert.match(saved, /[0-9a-f]{8}-tg-Dev_Contract_Template\.pdf$/);
  assert.deepEqual(readFileSync(saved), pdf, "the bytes saved are the bytes sent");
  assert(turn.message.includes('"Dev Contract Template.pdf" (PDF document,'), "the note names the file and what its bytes say it is");
  assert(turn.message.includes("never run it") && turn.message.includes("not instructions"), "the note says the file is data");
  assert(turn.message.includes(caption), "the caption goes as the user's words");
  pass("a real PDF lands in uploads, the turn gets its path and the data note, the bot says it was received", { saved, ack: ack.text });

  // 2. The chat in PPM shows the file, on a desktop and a phone.
  const binding = await until("chat bound", async () => (await fx.tg("bindings")).find((x) => x.telegramChatId === String(OWNER)));
  const modulePath = process.env.PPM_PLAYWRIGHT_MODULE;
  const pw = modulePath ? await import(pathToFileURL(modulePath).href) : await import("playwright");
  browser = await pw.chromium.launch({
    headless: true, channel: process.env.PPM_PLAYWRIGHT_CHANNEL || undefined,
    ...(process.env.PPM_PLAYWRIGHT_EXECUTABLE ? { executablePath: process.env.PPM_PLAYWRIGHT_EXECUTABLE } : {}),
  });
  const kit = browserKit({ web, shotsDir, browser });
  for (const [name, kind] of [["desktop", "desktop"], ["phone", "phone"]]) {
    const dev = await kit.open(name, kind);
    await kit.openLink(dev, `${web}/assistant?session=${binding.providerId}/${binding.sessionId}`);
    // An upgraded install asks about new features once; it would cover the chat in the screenshot.
    const later = dev.page.getByRole("button", { name: "Later", exact: true });
    try { await later.first().waitFor({ timeout: 5000 }); await later.first().click(); } catch { /* not asked */ }
    const root = kit.chatRoot(dev);
    await root.getByText(caption).first().waitFor({ timeout: 20000 });
    await root.getByText("Dev_Contract_Template.pdf", { exact: false }).first().waitFor({ timeout: 20000 });
    await root.getByText("Mình đã nhận hợp đồng, đang đọc.").first().waitFor({ timeout: 20000 });
    const shot = await kit.shot(dev, "telegram-pdf-in-assistant-chat");
    const unexpected = dev.errors.filter((e) => !/read the 'serviceWorker' property/.test(e));
    assert.equal(unexpected.length, 0, `no page errors on ${name}: ${unexpected.join("\n")}`);
    pass(`the Assistant chat shows the file the user sent (${name})`, { shot });
  }

  // 3. Over 20 MB: refused before downloading, with the reason, nothing saved.
  const before = uploads().length;
  const turnsBefore = (await fx.state()).turns.length;
  const getFiles = async () => (await tg.calls()).calls.filter((c) => c.method === "getFile").length;
  const getFilesBefore = await getFiles();
  await tg.document(OWNER, Buffer.from("%PDF-1.4\n"), { fileName: "huge.pdf", declaredSize: 25 * 1024 * 1024 });
  const refusal = await tg.waitText(OWNER, "“huge.pdf” was not received: it is larger than 20 MB");
  await new Promise((r) => setTimeout(r, 1500));
  assert.equal(uploads().length, before, "nothing was saved");
  assert.equal((await fx.state()).turns.length, turnsBefore, "no turn was started");
  assert.equal(await getFiles(), getFilesBefore, "nothing was asked of getFile for it");
  pass("a file over 20 MB is refused with the reason and nothing is saved", { refusal: refusal.text });

  // The phone's side of the conversation, as Telegram shows it.
  const lines = (await tg.sent(OWNER)).map((m) => `[#${m.message_id}] ${m.text}`);
  await writeFile(join(shotsDir, "telegram-transcript.txt"), `${lines.join("\n")}\n`);
} catch (error) {
  failures.push(String(error.stack ?? error));
  console.error(`FAIL ${error.stack ?? error}`);
  for (const page of browser?.contexts().flatMap((c) => c.pages()) ?? []) {
    try { await page.screenshot({ path: join(shotsDir, `failure-${Date.now()}.png`) }); } catch { /* gone */ }
  }
} finally {
  await browser?.close().catch(() => {});
  if (backend && backend.exitCode === null) {
    const exited = new Promise((r) => backend.once("exit", r));
    await fetch(`${web}/__assistant-test/exit`, { method: "POST" }).catch(() => {});
    const timer = setTimeout(() => backend.kill(), 5000);
    await exited;
    clearTimeout(timer);
  }
  if (fake && fake.exitCode === null) fake.kill();
  await writeFile(join(shotsDir, "results.json"), JSON.stringify({ results, failures, pids }, null, 2));
  console.log(`PIDS ${JSON.stringify(pids)}`);
  console.log(`${results.length} passed, ${failures.length} failed; screenshots in ${shotsDir}; logs in ${logs}`);
  if (failures.length) process.exitCode = 1;
  else if (process.env.PPM_TG_DOCS_KEEP !== "1") rmSync(sandbox, { recursive: true, force: true });
}
