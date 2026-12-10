// End-to-end check that a file on a "Waiting on you" card opens in PPM in a tab (or, on a
// desktop, a floating window), shown by the editor's own viewers rather than a full-screen page.
// A file still in its registered project opens there, in the project's own editor (editable, the
// latest version); a file that is gone opens PPM's copy, read-only but with the editor's toolbars
// (an HTML page with Code / Preview, the preview sandboxed as a project page's is):
//   1. A manager's needs_decision report attaches a Markdown note, a workbook, a CSV, a TypeScript
//      file, a picture and a .docx (a card holds six) — all generated here, no customer data. The
//      PDF tab is covered by `card-files.test.tsx` and `assistant-card-files-e2e.mjs`.
//   2. At 1440 and at 390: every row has its view button beside Download at the standard heights
//      (28 / 26 px), and the desktop also a window button (24 px) the phone does not show.
//      Read opens a tab: the Markdown rendered by the editor's preview in the cards' mode (no
//      script, no image loaded), the workbook in the editor's sheet viewer (its sheets as tabs,
//      cells from the server), the CSV as the editor's table (read-only), the .ts in Monaco
//      (read-only), the .docx converted; Open the picture. Pressing Read twice
//      keeps one tab. At 1440 the window button opens the workbook in a floating window while the
//      cards stay on screen. At 390 the Telegram link (`/card-file/<id>`) opens the tab.
//   3. Nothing is fetched from outside PPM and nothing in a file runs; Download still answers the
//      original bytes as an attachment.
//
// Usage:
//   PPM_ASSISTANT_WEB_DIR=<web build with Monaco staged> PPM_CARD_FILE_READ_SHOTS=<dir> \
//   node tests/e2e/assistant-card-file-read-e2e.mjs
//
// Playwright comes from PPM_PLAYWRIGHT_MODULE (preset in the ppm-e2e-chromium image).
import { createHash } from "node:crypto";
import { execFileSync } from "node:child_process";
import { existsSync, readdirSync, readFileSync, rmSync } from "node:fs";
import { mkdtemp, mkdir, writeFile } from "node:fs/promises";
import { createServer } from "node:net";
import { tmpdir, homedir } from "node:os";
import { join, resolve } from "node:path";
import { pathToFileURL } from "node:url";
import { deflateSync } from "node:zlib";
import assert from "node:assert/strict";
import { fixtureApi, phone, startChild, until } from "./assistant-telegram/harness.mjs";
import { loopKit } from "./assistant-manager-loop/loop-kit.mjs";

const sandbox = await mkdtemp(join(tmpdir(), "ppm-card-file-read-e2e-"));
const shotsDir = resolve(process.env.PPM_CARD_FILE_READ_SHOTS ?? join(sandbox, "shots"));
const logs = join(shotsDir, "logs");
const ppm = join(sandbox, "ppm"), home = join(sandbox, "home"), alpha = join(sandbox, "alpha");
await Promise.all([shotsDir, logs, ppm, home, alpha, join(alpha, "out"), join(alpha, "docs"), join(alpha, "src")].map((p) => mkdir(p, { recursive: true })));
for (const name of readdirSync(shotsDir)) if (name.endsWith(".png")) rmSync(join(shotsDir, name), { force: true });
const webDir = resolve(process.env.PPM_ASSISTANT_WEB_DIR ?? "dist/web");
assert(existsSync(join(webDir, "assets/monaco/vs/loader.js")), `no web build with Monaco at ${webDir}`);
const OWNER = 1001;
const checks = [];
const ok = (name) => { checks.push(name); console.log(`PASS ${name}`); };

const CRC_TABLE = Array.from({ length: 256 }, (_, n) => { let c = n; for (let k = 0; k < 8; k++) c = c & 1 ? 0xedb88320 ^ (c >>> 1) : c >>> 1; return c >>> 0; });
const crc32 = (buf) => { let c = 0xffffffff; for (const x of buf) c = CRC_TABLE[(c ^ x) & 0xff] ^ (c >>> 8); return (c ^ 0xffffffff) >>> 0; };

/** A zip of `files`, every entry stored (no compression): enough for a workbook or a .docx. */
function zip(files) {
  const locals = [], centrals = [];
  let offset = 0;
  for (const [name, text] of Object.entries(files)) {
    const data = Buffer.from(text, "utf8"), nameBuf = Buffer.from(name, "utf8"), crc = crc32(data);
    const local = Buffer.alloc(30);
    local.writeUInt32LE(0x04034b50, 0); local.writeUInt16LE(20, 4); local.writeUInt16LE(0x0800, 6);
    local.writeUInt32LE(crc, 14); local.writeUInt32LE(data.length, 18); local.writeUInt32LE(data.length, 22); local.writeUInt16LE(nameBuf.length, 26);
    const central = Buffer.alloc(46);
    central.writeUInt32LE(0x02014b50, 0); central.writeUInt16LE(20, 4); central.writeUInt16LE(20, 6); central.writeUInt16LE(0x0800, 8);
    central.writeUInt32LE(crc, 16); central.writeUInt32LE(data.length, 20); central.writeUInt32LE(data.length, 24); central.writeUInt16LE(nameBuf.length, 28);
    central.writeUInt32LE(offset, 42);
    locals.push(local, nameBuf, data);
    centrals.push(central, nameBuf);
    offset += 30 + nameBuf.length + data.length;
  }
  const dir = Buffer.concat(centrals), count = Object.keys(files).length;
  const end = Buffer.alloc(22);
  end.writeUInt32LE(0x06054b50, 0); end.writeUInt16LE(count, 8); end.writeUInt16LE(count, 10); end.writeUInt32LE(dir.length, 12); end.writeUInt32LE(offset, 16);
  return Buffer.concat([...locals, dir, end]);
}

const REL = "http://schemas.openxmlformats.org/officeDocument/2006/relationships";
const esc = (s) => s.replace(/&/g, "&amp;").replace(/</g, "&lt;").replace(/>/g, "&gt;");
/** A made-up budget: a summary (a formula's saved value, markup as text) and a long detail sheet. */
function workbook() {
  const cell = (ref, v) => typeof v === "number" ? `<c r="${ref}"><v>${v}</v></c>` : `<c r="${ref}" t="inlineStr"><is><t>${esc(v)}</t></is></c>`;
  const col = (i) => String.fromCharCode(65 + i);
  const sheet = (rows) => `<worksheet><sheetData>${rows.map((r, i) => `<row r="${i + 1}">${r.map((v, c) => cell(`${col(c)}${i + 1}`, v)).join("")}</row>`).join("")}</sheetData></worksheet>`;
  const summary = sheet([["Khoản mục", "Số lượng", "Đơn giá", "Thành tiền", "Ghi chú"], ["Bút bi", 12, 5000, 60000, "<b>not bold</b>"], ["Giấy A4", 3, 65000, 195000, "ok"]])
    .replace('<c r="D2"><v>60000</v></c>', '<c r="D2"><f>B2*C2</f><v>60000</v></c>');
  const detail = sheet([["Mã", "Khách", "Tổng"], ...Array.from({ length: 300 }, (_, i) => [`A-${String(i + 1).padStart(3, "0")}`, `Khách ${i + 1}`, (i + 1) * 1000])]);
  return zip({
    "[Content_Types].xml": `<?xml version="1.0"?><Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types"/>`,
    "_rels/.rels": `<Relationships><Relationship Id="rId1" Type="${REL}/officeDocument" Target="xl/workbook.xml"/></Relationships>`,
    "xl/workbook.xml": `<workbook xmlns:r="${REL}"><sheets><sheet name="Tổng hợp" sheetId="1" r:id="rId1"/><sheet name="Chi tiết" sheetId="2" r:id="rId2"/></sheets></workbook>`,
    "xl/_rels/workbook.xml.rels": `<Relationships><Relationship Id="rId1" Type="${REL}/worksheet" Target="worksheets/sheet1.xml"/><Relationship Id="rId2" Type="${REL}/worksheet" Target="worksheets/sheet2.xml"/></Relationships>`,
    "xl/worksheets/sheet1.xml": summary,
    "xl/worksheets/sheet2.xml": detail,
  });
}
/** A one-paragraph .docx with a heading. */
function docx() {
  return zip({
    "[Content_Types].xml": `<?xml version="1.0"?><Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types"><Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/><Default Extension="xml" ContentType="application/xml"/><Override PartName="/word/document.xml" ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.document.main+xml"/></Types>`,
    "_rels/.rels": `<?xml version="1.0"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="${REL}/officeDocument" Target="word/document.xml"/></Relationships>`,
    "word/document.xml": `<?xml version="1.0"?><w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body><w:p><w:r><w:t>Brief for the sample budget</w:t></w:r></w:p></w:body></w:document>`,
  });
}
/** A plain PNG with a darker band. */
function png(w, h, [r, g, b]) {
  const chunk = (type, data) => {
    const len = Buffer.alloc(4); len.writeUInt32BE(data.length);
    const td = Buffer.concat([Buffer.from(type), data]);
    const c = Buffer.alloc(4); c.writeUInt32BE(crc32(td));
    return Buffer.concat([len, td, c]);
  };
  const ihdr = Buffer.alloc(13); ihdr.writeUInt32BE(w, 0); ihdr.writeUInt32BE(h, 4); ihdr[8] = 8; ihdr[9] = 2;
  const rows = [];
  for (let y = 0; y < h; y++) {
    const band = y > h * 0.7;
    const row = Buffer.alloc(1 + w * 3);
    for (let x = 0; x < w; x++) { row[1 + x * 3] = band ? r / 2 : r; row[2 + x * 3] = band ? g / 2 : g; row[3 + x * 3] = band ? b / 2 : b; }
    rows.push(row);
  }
  return Buffer.concat([Buffer.from([137, 80, 78, 71, 13, 10, 26, 10]), chunk("IHDR", ihdr), chunk("IDAT", deflateSync(Buffer.concat(rows))), chunk("IEND", Buffer.alloc(0))]);
}
async function freePort() {
  const l = createServer();
  await new Promise((r) => l.listen(0, "127.0.0.1", r));
  const p = l.address().port;
  await new Promise((r) => l.close(r));
  return p;
}

const onboardingDone = () => {
  if (window.top !== window) return;
  localStorage.setItem("ppm-onboarding-v1", JSON.stringify({ version: 1, status: "dismissed", familiarity: null, goal: null, currentStep: null, completed: [], skipped: [], projectName: null, sessionId: null }));
};

const MD = "for-sample.md", XL = "budget-sample.xlsx", CSV = "orders-sample.csv", HTML = "activity-log-gap-audit.html", PNG = "poster.png", DOCX = "brief-sample.docx";
await writeFile(join(alpha, "README.md"), "# Alpha\n");
await writeFile(join(alpha, "docs", MD), [
  "# Notes for the sample budget", "", "Bản nháp cho **ngân sách mẫu**.", "",
  "| Khoản | Tiền |", "|---|---|", "| Bút | 60.000 |", "",
  "```ts", "export const total = 255_000;", "```", "",
].join("\n"));
await writeFile(join(alpha, "out", XL), workbook());
await writeFile(join(alpha, "out", CSV), "Mã,Khách,Tổng\nA-001,\"Công ty Mẫu, chi nhánh 1\",1250000\nA-002,<i>Mẫu</i>,0012\n");
// A report page with its own script: it runs inside the preview's sandbox, never on PPM's origin.
await writeFile(join(alpha, "out", HTML), [
  "<!doctype html><html><head><title>Gap audit</title></head><body>",
  "<h1>Activity log gap audit</h1>",
  "<p>3 gaps found between 02:00 and 04:00.</p>",
  "<script>document.body.dataset.ran = 'yes'; try { window.top.__cardFileRan = 1 } catch (e) {}</script>",
  "</body></html>", "",
].join("\n"));
await writeFile(join(alpha, "out", PNG), png(900, 1600, [99, 102, 241]));
await writeFile(join(alpha, "docs", DOCX), docx());
{
  const git = (...args) => execFileSync("git", args, { cwd: alpha, stdio: "pipe" });
  git("init", "-q");
  git("-c", "user.email=e2e@example.invalid", "-c", "user.name=e2e", "add", "README.md");
  git("-c", "user.email=e2e@example.invalid", "-c", "user.name=e2e", "commit", "-q", "-m", "init");
}

let fake, backend, browser;
let failure = null;
try {
  const f = startChild("bun", ["tests/e2e/fixtures/fake-telegram-server.ts"], { env: { ...process.env }, log: join(logs, "fake-telegram.log"), ready: /FAKE_TELEGRAM (\{.*\})/ });
  fake = f.child;
  const fakeInfo = JSON.parse((await f.ready)[1]);
  const port = await freePort();
  const web = `http://127.0.0.1:${port}`;
  const env = {
    ...process.env, PPM_HOME: ppm, HOME: home, USERPROFILE: home, PPM_HTML_TEST_REAL_HOME: homedir(),
    PPM_HTML_TEST_PORT: String(port), PPM_ASSISTANT_WEB_DIR: webDir,
    PPM_ASSISTANT_FIXTURE_STATE: join(sandbox, "scripted-provider-state.json"),
    PPM_ASSISTANT_APPROVAL_TIMEOUT_MS: "180000",
    PPM_ASSISTANT_MANAGER_LOOP: "1",
    PPM_ASSISTANT_FAKE_TELEGRAM: "1", PPM_TELEGRAM_API_BASE: fakeInfo.api, PPM_ASSISTANT_FAKE_TELEGRAM_TOKEN: fakeInfo.token,
    PPM_ASSISTANT_FAKE_TELEGRAM_CHATS: JSON.stringify([[String(OWNER), String(OWNER), "Phone"]]),
    PPM_ASSISTANT_FAKE_TELEGRAM_DEBOUNCE_MS: "200", PPM_ASSISTANT_FIXTURE_TG_DELAY_SCALE: "0.05",
  };
  delete env.PPM_ALLOW_PROD_DB;
  delete env.PPM_ASSISTANT_FIXTURE_RESUME;
  const b = startChild("bun", ["tests/e2e/fixtures/assistant-server.ts"], { env, log: join(logs, "fixture.log"), ready: /Assistant fixture ready/ });
  backend = b.child;
  await b.ready;
  console.log(`fixture server pid=${backend.pid} port=${port}; fake telegram pid=${fake.pid}`);
  const fx = fixtureApi(web);
  const tg = phone(fakeInfo.control);
  await fx.post("/api/projects", { name: "alpha", path: alpha });
  await until("bridge running", async () => (await fx.tg("bridge")).running, 30000);
  const main = (await fx.post("/api/project/__assistant__/chat/sessions", { providerId: "claude", title: "Assistant" })).data.id;
  await fx.post("/api/assistant/telegram/bind", { sessionId: main, chatId: String(OWNER) });
  const settings = async () => (await fx.api("/api/assistant/settings")).data.settings;
  await fx.api("/api/assistant/settings", { method: "PUT", body: JSON.stringify({ ...(await settings()), timezone: "UTC", digest: { enabled: false, time: "08:00" } }) });
  const aChat = (await fx.post("/api/project/alpha/chat/sessions", { providerId: "claude", title: "Alpha lead" })).data.id;
  await fx.api("/api/assistant/managers/alpha", { method: "PUT", body: JSON.stringify({ sessionId: aChat }) });

  const modulePath = process.env.PPM_PLAYWRIGHT_MODULE;
  const pw = modulePath ? await import(pathToFileURL(modulePath).href) : await import("playwright");
  browser = await pw.chromium.launch({
    headless: true, args: ["--disable-dev-shm-usage"],
    ...(process.env.PPM_PLAYWRIGHT_EXECUTABLE ? { executablePath: process.env.PPM_PLAYWRIGHT_EXECUTABLE } : {}),
    ...(process.env.PPM_PLAYWRIGHT_CHANNEL ? { channel: process.env.PPM_PLAYWRIGHT_CHANNEL } : {}),
  });
  const desk = await browser.newContext({ viewport: { width: 1440, height: 900 }, serviceWorkers: "block" });
  await desk.addInitScript(onboardingDone);
  const page = await desk.newPage();
  const k = loopKit({ web, fx, tg, page, shotsDir, owner: OWNER, record: (id, name) => ok(`setup ${id}: ${name}`) });

  // 1. The report puts six files on a "Waiting on you" card.
  const TITLE = "Budget sample: approve the numbers?";
  const files = [`docs/${MD}`, `out/${XL}`, `out/${CSV}`, `out/${HTML}`, `out/${PNG}`, `docs/${DOCX}`];
  await k.managerTurn("alpha", aChat, "f-read", [{ session: "report_to_assistant", args: {
    kind: "needs_decision", title: TITLE, body: "The files are attached. Approve to file them.", files,
  } }], `Report: ${TITLE}`);
  const [filed] = await k.answered("f-read", 1);
  assert.equal(filed.isError, false, filed.text);
  await k.idle(aChat);
  const card = await k.cardOf("needs_decision", "Budget sample");
  assert.deepEqual(card.payload.files.map((x) => [x.name, x.kind]),
    [[MD, "other"], [XL, "other"], [CSV, "other"], [HTML, "other"], [PNG, "image"], [DOCX, "other"]]);
  const idOf = (name) => card.payload.files.find((x) => x.name === name).id;
  // The Markdown stays in the project; every other file is gone, so its card opens PPM's copy.
  const xlHash = createHash("sha256").update(readFileSync(join(alpha, "out", XL))).digest("hex");
  for (const gone of [`out/${XL}`, `out/${CSV}`, `out/${HTML}`, `out/${PNG}`, `docs/${DOCX}`]) rmSync(join(alpha, gone));
  ok("a needs_decision card carries Markdown, .xlsx, .csv, .html, a picture and a .docx; all but the Markdown then leave the project");

  // Nothing may be fetched from outside PPM while a card file is read.
  const outside = [];
  const watch = (pg) => pg.on("request", (r) => { if (!r.url().startsWith(web) && /^https?:/.test(r.url())) outside.push(r.url()); });
  watch(page);

  const pxOf = (loc) => loc.evaluateAll((els) => els.map((b) => Math.round(b.getBoundingClientRect().height)).filter((h) => h > 0));
  const row = (rows, name) => rows.locator("[data-card-file]").filter({ hasText: name }).first();
  const cardTab = (pg, mode) => pg.locator(`[data-card-file-tab=${mode}]:visible`).first();
  /** A project file's editor tab, by its path in the project. */
  const projectTab = (pg, path) => pg.locator(`[data-tab-pool-id="editor:${path}"]:visible`).first();

  /** Reads each file on the card in `pg` from a tab and screenshots it; `tag` is 1440 or 390. */
  async function readAll(pg, tag, px, tap) {
    const press = (loc) => (tap ? loc.tap() : loc.click());
    const cardRows = async () => {
      await pg.goto(`${web}/project/alpha/assistant`);
      const rows = pg.locator("[data-card-files]:visible").first();
      await rows.waitFor({ timeout: 30000 });
      await rows.scrollIntoViewIfNeeded();
      return rows;
    };
    const rows = await cardRows();
    const labels = await rows.locator("[data-card-file]").evaluateAll((els) => els.map((el) => ({
      open: el.querySelector("[data-card-file-open]")?.textContent ?? null,
      download: Boolean(el.querySelector("[data-card-file-download]")),
    })));
    assert.deepEqual(labels, [
      { open: "Read", download: true }, { open: "Read", download: true }, { open: "Read", download: true }, { open: "Read", download: true },
      { open: "Open", download: true }, { open: "Read", download: true },
    ], `${tag}: every file has its view button beside Download`);
    const hs = await pxOf(rows.locator("[data-card-file-open], [data-card-file-download]"));
    assert.ok(hs.length === 12 && hs.every((h) => h === px), `${tag}: buttons are ${px}px (${hs})`);
    const windowButtons = await pxOf(rows.locator("[data-card-file-window]"));
    if (tap) assert.equal(windowButtons.length, 0, `${tag}: a phone offers no window`);
    else assert.ok(windowButtons.length === 6 && windowButtons.every((h) => h === 24), `${tag}: window buttons are 24px (${windowButtons})`);
    await pg.waitForTimeout(400);
    await rows.screenshot({ path: join(shotsDir, `${tag}-card-files.png`) });

    // Markdown still in the project: the project's own editor tab, not PPM's copy.
    await press(row(rows, MD).locator("[data-card-file-open]"));
    const md = projectTab(pg, `docs/${MD}`);
    await md.locator("h1").first().waitFor({ timeout: 30000 });
    assert.equal(await md.locator("h1").first().textContent(), "Notes for the sample budget");
    assert.ok(await md.locator("table").count() >= 1, `${tag}: its table is a table`);
    assert.equal(await pg.locator("[data-card-file-tab]:visible").count(), 0, `${tag}: no card-file tab for a file still in its project`);
    if (!tap) {
      // The project editor's own toolbar: Edit / Preview, and the file is editable and saved.
      await md.getByRole("button", { name: "Edit" }).click();
      const lines = md.locator(".monaco-editor .view-lines");
      await lines.waitFor({ timeout: 60000 });
      await lines.click();
      await pg.keyboard.press("Control+End");
      await pg.keyboard.type("\nEdited from the card.");
      await until(`${tag}: the edit is saved to the project file`, async () => readFileSync(join(alpha, "docs", MD), "utf8").includes("Edited from the card."), 15000, 200);
      await md.getByRole("button", { name: "Preview" }).click();
      await md.locator("p").filter({ hasText: "Edited from the card." }).waitFor({ timeout: 15000 });
    }
    await pg.waitForTimeout(500);
    await pg.screenshot({ path: join(shotsDir, `ppm-249-${tag}-project-md.png`) });

    // The workbook: the editor's sheet viewer, cells read by the server.
    await press(row(await cardRows(), XL).locator("[data-card-file-open]"));
    const xl = cardTab(pg, "sheet");
    await xl.locator("[data-cell=A1]").waitFor({ timeout: 30000 });
    assert.equal(await xl.locator("[data-cell=A1]").textContent(), "Khoản mục");
    assert.equal(await xl.locator("[data-cell=D2]").textContent(), "60000", `${tag}: a formula shows its saved value`);
    assert.equal(await xl.locator("[data-cell=E2]").textContent(), "<b>not bold</b>", `${tag}: markup in a cell is text`);
    assert.deepEqual(await xl.locator("[role=tab]").allTextContents(), ["Tổng hợp", "Chi tiết"], `${tag}: one tab per sheet`);
    await pg.waitForTimeout(400);
    await pg.screenshot({ path: join(shotsDir, `${tag}-read-xlsx.png`) });
    await press(xl.locator("[role=tab]").nth(1));
    await xl.locator("[data-cell=A2]").filter({ hasText: "A-001" }).waitFor({ timeout: 15000 });
    await pg.waitForTimeout(300);
    await pg.screenshot({ path: join(shotsDir, `${tag}-read-xlsx-second-sheet.png`) });

    // The CSV: the editor's table, read-only.
    await press(row(await cardRows(), CSV).locator("[data-card-file-open]"));
    const csv = cardTab(pg, "code");
    const table = csv.locator("table");
    await table.waitFor({ timeout: 30000 });
    assert.deepEqual(await table.locator("thead th").allTextContents(), ["Mã", "Khách", "Tổng"]);
    const cells = await table.locator("tbody tr").evaluateAll((trs) => trs.map((tr) => [...tr.querySelectorAll("td")].map((td) => td.textContent)));
    assert.deepEqual(cells, [["A-001", "Công ty Mẫu, chi nhánh 1", "1250000"], ["A-002", "<i>Mẫu</i>", "0012"]]);
    await press(table.locator("tbody td").first());
    assert.equal(await table.locator("textarea").count(), 0, `${tag}: a cell does not turn into an editor`);
    await pg.waitForTimeout(300);
    await pg.screenshot({ path: join(shotsDir, `${tag}-read-csv.png`) });

    // HTML, PPM's copy: the editor's HTML toolbar, the page in the preview's sandbox.
    await press(row(await cardRows(), HTML).locator("[data-card-file-open]"));
    const page249 = cardTab(pg, "code");
    const bar = page249.locator('[role=toolbar][aria-label="HTML preview"]');
    await bar.waitFor({ timeout: 30000 });
    const frameEl = page249.locator('iframe[title="HTML preview"]');
    await frameEl.waitFor({ timeout: 30000 });
    assert.equal(await frameEl.getAttribute("sandbox"), "allow-scripts", `${tag}: the page is sandboxed`);
    assert.match(await frameEl.getAttribute("src"), /^\/api\/html-preview\/content\//, `${tag}: served by the preview, never as a card download`);
    const frame = page249.frameLocator('iframe[title="HTML preview"]');
    await frame.locator("h1").filter({ hasText: "Activity log gap audit" }).waitFor({ timeout: 30000 });
    await frame.locator("body[data-ran=yes]").waitFor({ timeout: 15000 });
    assert.equal(await pg.evaluate(() => window.__cardFileRan), undefined, `${tag}: the page's script ran in its sandbox, not on PPM's origin`);
    await pg.waitForTimeout(500);
    await pg.screenshot({ path: join(shotsDir, `ppm-249-${tag}-card-html-preview.png`) });
    if (!tap) {
      await bar.getByRole("button", { name: "More HTML actions" }).click();
      const openBrowser = pg.locator("[data-html-open-browser]");
      await openBrowser.waitFor({ timeout: 10000 });
      assert.match(await openBrowser.getAttribute("href"), /^\/api\/html-preview\/content\//, `${tag}: Open in browser goes to the sandboxed preview`);
      assert.equal(await openBrowser.getAttribute("target"), "_blank");
      await pg.keyboard.press("Escape");
    }
    await press(bar.getByRole("button", { name: "Code" }));
    const code = page249.locator(".monaco-editor .view-lines");
    await code.waitFor({ timeout: 60000 });
    // Monaco draws spaces as no-break spaces.
    const codeText = async () => (await code.textContent()).replace(/\u00a0/g, " ");
    await until(`${tag}: the page's source is in the editor`, async () => /<h1>Activity log gap audit<\/h1>/.test(await codeText()), 30000, 200);
    await press(code);
    await pg.keyboard.type("XYZ");
    assert.ok(!/XYZ/.test(await codeText()), `${tag}: the copy is read-only`);
    await pg.waitForTimeout(300);
    await pg.screenshot({ path: join(shotsDir, `ppm-249-${tag}-card-html-code.png`) });
    await press(bar.getByRole("button", { name: "Preview" }));
    await frameEl.waitFor({ timeout: 30000 });

    // Read twice keeps one tab.
    const before = await pg.locator(`[data-tab-id="card-file:${idOf(HTML)}"]`).count();
    await press(row(await cardRows(), HTML).locator("[data-card-file-open]"));
    await cardTab(pg, "code").locator('[role=toolbar][aria-label="HTML preview"]').waitFor({ timeout: 30000 });
    assert.equal(await pg.locator(`[data-tab-id="card-file:${idOf(HTML)}"]`).count(), before, `${tag}: one tab per file`);

    // .docx and picture.
    await press(row(await cardRows(), DOCX).locator("[data-card-file-open]"));
    await cardTab(pg, "document").locator(".docx-preview").filter({ hasText: "Brief for the sample budget" }).waitFor({ timeout: 30000 });
    await press(row(await cardRows(), PNG).locator("[data-card-file-open]"));
    await cardTab(pg, "image").locator("img").waitFor({ timeout: 15000 });
    await pg.waitForTimeout(400);
    await pg.screenshot({ path: join(shotsDir, `${tag}-view-picture.png`) });

    assert.equal(await pg.evaluate(() => window.__cardFileRan), undefined, `${tag}: nothing in the files ran`);

    // Download still answers the original, as an attachment.
    const href = await row(await cardRows(), XL).locator("[data-card-file-download]").getAttribute("href");
    const res = await pg.evaluate(async (u) => {
      const r = await fetch(u);
      const buf = new Uint8Array(await r.arrayBuffer());
      const hash = [...new Uint8Array(await crypto.subtle.digest("SHA-256", buf))].map((x) => x.toString(16).padStart(2, "0")).join("");
      return { status: r.status, disposition: r.headers.get("content-disposition"), type: r.headers.get("content-type"), hash };
    }, href);
    assert.equal(res.status, 200);
    assert.match(res.disposition, /^attachment;/);
    assert.equal(res.type, "application/octet-stream");
    assert.equal(res.hash, xlHash);
  }

  await readAll(page, "1440", 28, false);
  ok("1440: Read opens the Markdown still in its project in the project's editor (Edit / Preview, an edit saved to the file); the copies in a tab with the editor's viewers — HTML with Code / Preview (sandboxed, Open in browser, read-only code), workbook, CSV table (read-only), .docx, picture; one tab per file; buttons 28 px, window buttons 24 px; Download gives the original");

  // 1440: the window button opens the workbook in a floating window, and the cards stay in view.
  {
    await page.goto(`${web}/project/alpha/assistant`);
    const rows = page.locator("[data-card-files]:visible").first();
    await rows.waitFor({ timeout: 30000 });
    await row(rows, XL).locator("[data-card-file-window]").click();
    const win = page.locator("[aria-roledescription=window]").filter({ has: page.locator("[data-card-file-tab=sheet]") }).first();
    await win.locator("[data-cell=A1]").waitFor({ timeout: 30000 });
    const box = await win.boundingBox();
    assert.ok(box && box.width < 1440 && box.height < 900, `the window is smaller than the screen (${JSON.stringify(box)})`);
    assert.ok(await page.locator("[data-card-files]:visible").count() > 0, "the cards are still on screen");
    // The cards live in the Assistant's side panel; the window layer is the editor area beside it.
    const cards = await page.locator("[data-card-files]:visible").first().boundingBox();
    assert.ok(cards && box.x + box.width <= cards.x, `the file's window opens beside the cards, not over them (${JSON.stringify({ box, cards })})`);
    await page.waitForTimeout(500);
    await page.screenshot({ path: join(shotsDir, "1440-xlsx-in-window.png") });
    ok("1440: the window button opens the workbook in a floating window, the cards still on screen");
  }

  const phoneCtx = await browser.newContext({ viewport: { width: 390, height: 844 }, deviceScaleFactor: 2, isMobile: true, hasTouch: true, serviceWorkers: "block" });
  await phoneCtx.addInitScript(onboardingDone);
  const mob = await phoneCtx.newPage();
  watch(mob);
  await mob.goto(`${web}/`);
  await mob.evaluate((t) => localStorage.setItem("ppm-auth-token", t), await page.evaluate(() => localStorage.getItem("ppm-auth-token") ?? ""));
  await readAll(mob, "390", 26, true);
  ok("390: the same in tabs (project Markdown, HTML copy with Code / Preview), buttons 26 px, no window button");

  // 390: the Telegram link opens the file where it is: the Markdown in its project's editor.
  await mob.goto(`${web}/card-file/${idOf(MD)}`);
  await projectTab(mob, `docs/${MD}`).locator("h1").first().waitFor({ timeout: 30000 });
  await mob.waitForTimeout(400);
  await mob.screenshot({ path: join(shotsDir, "390-telegram-link-opens-tab.png") });
  ok("390: a Telegram card's /card-file/<id> link opens the Markdown in its project's editor");

  assert.deepEqual(outside, [], "nothing was fetched from outside PPM");
  ok("no request left PPM while the files were read");
} catch (e) {
  failure = e;
  console.error(`FAIL ${e?.stack ?? e}`);
  for (const [i, ctx] of (browser?.contexts() ?? []).entries()) await ctx.pages()[0]?.screenshot({ path: join(shotsDir, `failure-${i}.png`) }).catch(() => {});
} finally {
  await browser?.close().catch(() => {});
  for (const child of [backend, fake]) {
    if (!child?.pid) continue;
    try { process.kill(child.pid); console.log(`stopped pid ${child.pid}`); } catch { /* already gone */ }
  }
  console.log(`\n${checks.length} checks passed; shots in ${shotsDir}; logs in ${logs}`);
}
if (failure) process.exit(1);
