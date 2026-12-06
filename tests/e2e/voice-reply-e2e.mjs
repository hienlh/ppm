// Voice replies, end to end on the production Vite bundle, with the real speech engine:
//  S  Settings → Voice before the engine is installed: the license is shown before Install (desktop + phone).
//  R1 a voice message in PPM: the written answer, then a voice reply under it, read on the host by
//     sherpa-onnx + Supertonic 3 (installed through the real install path, from the pinned archives),
//     playing by itself in the tab that spoke; still there after a reload; on a phone too.
//  R2 a typed message with "after a voice message": no voice reply.
//  T  a voice note to the PPM Assistant's Telegram bot (fake Bot API): the written answer, then a
//     silent Ogg/Opus voice note under it, captioned as AI speech.
//
// Fake: Whisper (a stand-in whisper-cli), Claude Haiku (the fixture's scripted completeOnce answers
// the spoken version), the chat provider and Telegram. Real: the engine install, the speech process,
// ffmpeg's Ogg/Opus, the follower, the routes, the bridge and the browser.
//
// Run it in the capped e2e image, with the pinned archives mounted (their release file names):
//
//   docker run --rm --cpus=4 --memory=6g --ulimit core=0 -v <worktree>:/app:ro -v ppm-e2e-nm:/app/node_modules \
//     -v <archives>:/archives:ro -v <scratch-web>:/web -v <shots>:/out -w /app -e IS_SANDBOX=1 \
//     -e PPM_VOICE_WEB_DIR=/web -e PPM_VOICE_SHOTS=/out -e PPM_VOICE_REPLY_ARCHIVES=/archives ppm-e2e-chromium:latest \
//     sh -c 'apt-get update -qq && apt-get install -y -qq bzip2 >/dev/null && bun install --frozen-lockfile && node tests/e2e/voice-reply-e2e.mjs'
import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import { copyFile, mkdir, mkdtemp, readdir, readFile, writeFile } from "node:fs/promises";
import { existsSync } from "node:fs";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { pathToFileURL } from "node:url";
import {
  DESKTOP, PHONE, PROJECT, RAW_TRANSCRIPT, composer, current, gotoApp, makeMedia, openChat, run, sendButton, settle, startFixture,
  stopButton, tourDismissed, transcriptBox, until,
} from "./fixtures/voice-message-helpers.mjs";
import { openVoiceSettings, recordVoice } from "./fixtures/voice-message-steps-hints.mjs";

const sandbox = await mkdtemp(join(tmpdir(), "ppm-voice-reply-e2e-"));
const shots = resolve(process.env.PPM_VOICE_SHOTS ?? join(sandbox, "shots"));
await mkdir(shots, { recursive: true });
const webDir = resolve(process.env.PPM_VOICE_WEB_DIR ?? join(sandbox, "web"));
const archives = process.env.PPM_VOICE_REPLY_ARCHIVES;
if (!archives || !existsSync(archives)) throw new Error("PPM_VOICE_REPLY_ARCHIVES must name the folder of pinned archives");
const started = Date.now();
const results = [];
const failures = [];
const measures = {};

const kit = {
  until,
  record(name, detail = {}) {
    results.push({ name, passed: true, ...detail });
    console.log(`PASS ${name}${Object.keys(detail).length ? ` ${JSON.stringify(detail)}` : ""}`);
  },
  async scenario(label, fn) {
    try {
      await fn();
    } catch (e) {
      const message = String(e?.stack ?? e);
      failures.push({ scenario: label, error: message });
      results.push({ name: `scenario ${label}`, passed: false, error: message });
      console.log(`FAIL scenario ${label}: ${message}`);
      try { await current.page?.screenshot({ path: join(shots, `FAIL-${label.replace(/[^a-z0-9]+/gi, "-").slice(0, 60)}.png`) }); } catch { /* gone */ }
    }
  },
};
const shot = (page, name) => page.screenshot({ path: join(shots, `${name}.png`) });
const ANSWER = "Dạ anh, em đã sửa xong lỗi **middleware** cho `Bun.serve` rồi ạ.\n\n| Việc | Trạng thái |\n|---|---|\n| ppm/161 | xong |\n\nCòn 3 việc nhỏ, chi tiết ở PR #128.";
/** The Listen button of the newest answer, and its state: idle, making, ready or playing. */
const lastListen = (page) => page.locator("[data-listen-state]").last();
const listenState = (page) => lastListen(page).getAttribute("data-listen-state");
/** Waits until the newest answer's Listen button is in one of `states`; answers the state. */
const listenReaches = (page, states, label, timeout = 120000) =>
  until(label, async () => { const s = await listenState(page).catch(() => null); return states.includes(s) ? s : null; }, timeout, 100);
const putReplySettings = (install, patch) => fetch(`${install.web}/api/speech/voice-reply-settings`, {
  method: "PUT", headers: { "Content-Type": "application/json" }, body: JSON.stringify(patch),
}).then((r) => { assert.ok(r.ok, `settings: ${r.status}`); });

function startFakeTelegram() {
  return new Promise((resolveStart, reject) => {
    const child = spawn("bun", ["tests/e2e/fixtures/fake-telegram-server.ts"], { cwd: process.cwd(), env: process.env, stdio: ["ignore", "pipe", "pipe"] });
    let out = "";
    const timer = setTimeout(() => reject(new Error(`fake Telegram did not start: ${out.slice(-800)}`)), 30000);
    child.stdout.on("data", (chunk) => {
      out += chunk;
      const m = /FAKE_TELEGRAM (\{[^\n]*\})/.exec(out);
      if (m) { clearTimeout(timer); resolveStart({ child, info: JSON.parse(m[1]) }); }
    });
    child.stderr.on("data", (chunk) => { out += chunk; });
    child.on("exit", (code) => { clearTimeout(timer); reject(new Error(`fake Telegram exited ${code}: ${out.slice(-800)}`)); });
  });
}

/** Waits for the engine to finish installing; answers how long it took from the fixture's start. */
async function engineReady(install) {
  const t0 = Date.now();
  const state = await until("the voice engine installed", async () => {
    const s = await install.test("/voice-reply");
    if (s.installError) throw new Error(`install failed: ${s.installError}`);
    return s.status.installed ? s : null;
  }, 240000, 500);
  return { state, waitedMs: Date.now() - t0 };
}

/** The voice reply audio files the fixture stored, newest first. */
async function storedReplies(install) {
  const dir = join(install.ppm, "uploads");
  const names = existsSync(dir) ? (await readdir(dir)).filter((n) => /-voice-reply\.(ogg|wav)$/.test(n)) : [];
  return names.map((n) => join(dir, n));
}

/** "voice reply ready in N ms (text … , speech M ms, D s, vi)" lines from the fixture's log. */
function readyLines(log) {
  return [...log.matchAll(/voice reply ready in (\d+) ms \(text (\d+) ms via (\w+), speech (\d+) ms, ([\d.]+) s, (\w+)\)/g)]
    .map((m) => ({ totalMs: +m[1], textMs: +m[2], via: m[3], speechMs: +m[4], audioSec: +m[5], lang: m[6] }));
}

let browser;
try {
  if (!existsSync(join(webDir, "index.html"))) {
    await writeFile(join(shots, "vite.log"), await run("bun", ["node_modules/vite/bin/vite.js", "build", "--outDir", webDir, "--emptyOutDir"]));
  }
  const media = await makeMedia(join(sandbox, "media"));
  const pw = await import(pathToFileURL(process.env.PPM_PLAYWRIGHT_MODULE ?? "playwright").href);
  const executablePath = process.env.PPM_PLAYWRIGHT_EXECUTABLE;
  browser = await pw.chromium.launch({
    headless: true,
    args: ["--use-fake-ui-for-media-stream", "--use-fake-device-for-media-stream", "--autoplay-policy=user-gesture-required"],
    ...(executablePath ? { executablePath } : {}),
  });

  await kit.scenario("S settings before install: the license comes before Install", async () => {
    // No archives for this install (the run's own env names them): the engine stays uninstalled.
    const install = await startFixture({
      sandbox, artifacts: shots, webDir, name: "fresh", mode: "web", feature: "on", kit,
      env: { PPM_VOICE_TRANSCRIPT_FIX: "hints", PPM_VOICE_REPLY_ARCHIVES: "" },
    });
    try {
      for (const [device, phone] of [[DESKTOP, false], [PHONE, true]]) {
        const { page, context } = await openChat({ browser, web: install.web, install, device, title: "Settings" });
        await openVoiceSettings(page, phone);
        const section = page.getByText("Voice replies", { exact: true }).first();
        await section.scrollIntoViewIfNeeded();
        await page.getByRole("button", { name: "Install…" }).first().click();
        await page.getByText("I agree to the model's license").first().waitFor({ timeout: 10000 });
        const install1 = page.getByRole("button", { name: "Install", exact: true }).first();
        assert.equal(await install1.isDisabled(), true, "Install is disabled until the license is agreed to");
        await page.getByText("BigScience OpenRAIL-M").first().scrollIntoViewIfNeeded();
        await settle(page, 400);
        await shot(page, `${phone ? "phone" : "desktop"}-01-settings-license`);
        await context.close();
      }
      const res = await fetch(`${install.web}/api/speech/tts/install`, { method: "POST", headers: { "Content-Type": "application/json" }, body: JSON.stringify({}) });
      assert.equal(res.status, 409, "installing without accepting the license is refused");
      kit.record("S: Settings shows the license and a disabled Install until agreed; the route refuses an install without it");
    } finally {
      await install.stop();
    }
  });

  await kit.scenario("I the new-features screen of an install in use asks about answers read aloud", async () => {
    // Voice messages already on, the voice-replies question left open, no engine: an upgraded install.
    const install = await startFixture({
      sandbox, artifacts: shots, webDir, name: "intro", mode: "web", feature: "on", kit,
      env: { PPM_VOICE_TRANSCRIPT_FIX: "hints", PPM_VOICE_REPLY_ARCHIVES: "", PPM_FIXTURE_LEAVE_INTROS: "voice-messages-2026-11,voice-replies-2026-12" },
    });
    try {
      const row = (page) => page.locator('[data-feature-intro-row="voice-replies-2026-12"]');
      for (const [device, phone] of [[DESKTOP, false], [PHONE, true]]) {
        // openChat records a chat before the app's first read, which is what makes the install "in use".
        const { page, context } = await openChat({ browser, web: install.web, install, device, title: "Intro" });
        await row(page).waitFor({ timeout: 30000 });
        assert.equal(await row(page).getByRole("switch").isChecked(), false, "the switch starts off, as recommended");
        assert.ok((await row(page).innerText()).includes("Auto-listen to answers"));
        await settle(page, 600);
        await shot(page, `${phone ? "phone" : "desktop"}-00-new-features-voice-replies`);
        if (phone) {
          await row(page).getByRole("switch").click();
          await page.getByRole("button", { name: "Save choices" }).click();
          await until("the answer saved", async () => (await install.test("/voice-reply")).settings.enabled === true, 15000);
          await row(page).waitFor({ state: "detached", timeout: 15000 });
        }
        await context.close();
      }
      kit.record("I: an install in use is asked on the one screen, switch off by default; turning it on and saving sets voice_reply.enabled");
    } finally {
      await install.stop();
    }
  });

  await kit.scenario("install web: voice replies", async () => {
    const install = await startFixture({
      sandbox, artifacts: shots, webDir, name: "web", mode: "web", feature: "on", kit,
      env: { PPM_VOICE_TRANSCRIPT_FIX: "hints", PPM_VOICE_REPLY_ARCHIVES: archives },
    });
    try {
      const { state, waitedMs } = await engineReady(install);
      measures.installWaitMs = waitedMs;
      assert.equal(state.settings.enabled, true);
      kit.record("engine installed through the real install path from the pinned archives", { waitedMs });

      await kit.scenario("R1 voice message with Auto-listen: written answer, then its reply, playing here, with no reload", async () => {
        await install.test("/reply", { text: ANSWER });
        const { page, context, errors } = await openChat({ browser, web: install.web, install, title: "Voice reply" });
        await recordVoice(page, 3);
        await stopButton(page).click();
        await transcriptBox(page).waitFor({ timeout: 60000 });
        await until("Whisper's text in the box", async () => (await transcriptBox(page).inputValue()) === RAW_TRANSCRIPT, 60000);
        const sentAt = Date.now();
        await sendButton(page).click();
        await page.getByText("Còn 3 việc nhỏ", { exact: false }).first().waitFor({ timeout: 30000 });
        const textAt = Date.now();
        // Listen is there as soon as the answer is written; Auto-listen may already be reading it.
        assert.ok(["idle", "making", "playing"].includes(await listenState(page)), "Listen is under the answer as soon as it is written");
        const reached = await listenReaches(page, ["ready", "playing"], "the reply reaches the answer on screen, no reload");
        const voiceAt = Date.now();
        measures.ppmTextMs = textAt - sentAt;
        measures.ppmVoiceAfterTextMs = voiceAt - textAt;
        const playing = reached === "playing" || await until("the reply plays by itself", async () => (await listenState(page)) === "playing" || null, 8000).catch(() => false);
        // The first answer of a new chat: its reply starts as the turn ends, before any Listen button
        // exists. It once went unheard, so it never played by itself.
        assert.ok(playing, "the first reply of a new chat plays by itself");
        await settle(page, 600);
        await shot(page, "desktop-02-chat-listen");
        const spoken = (await install.haikuCalls()).filter((c) => c.kind === "spoken");
        assert.equal(spoken.length, 1, "one Haiku call wrote the spoken version (the answer has numbers and a table)");
        const files = await storedReplies(install);
        assert.ok(files.length >= 1 && files[0].endsWith(".ogg"), `an Ogg reply was stored: ${files}`);
        const head = (await readFile(files[0])).subarray(0, 64).toString("latin1");
        assert.ok(head.startsWith("OggS") && head.includes("OpusHead"), "it is Ogg/Opus");
        await copyFile(files[0], join(shots, "sample-ppm-voice-reply.ogg"));
        assert.deepEqual(errors, [], "no page errors");
        kit.record("R1: answer text, then its reply on the answer's Listen button with no reload, stored as Ogg/Opus", { textMs: measures.ppmTextMs, voiceAfterTextMs: measures.ppmVoiceAfterTextMs, autoplayed: !!playing });
        if (await listenState(page) === "playing") await lastListen(page).click();

        await gotoApp(page);
        await listenReaches(page, ["ready", "playing"], "the reply found again after a reload", 30000);
        await page.waitForTimeout(1500);
        assert.equal(await listenState(page), "ready", "a reload does not play it again");
        kit.record("R1: after a reload the answer's Listen button still has its reply, and nothing plays by itself");

        // The same chat on a phone.
        const phone = await browser.newContext({ ...PHONE, serviceWorkers: "block" });
        await phone.addInitScript(tourDismissed);
        const phonePage = await phone.newPage();
        current.page = phonePage;
        await gotoApp(phonePage, page.url());
        await listenReaches(phonePage, ["ready"], "the Listen button on the phone", 30000);
        await lastListen(phonePage).scrollIntoViewIfNeeded();
        const box = await lastListen(phonePage).boundingBox();
        assert.ok(box && Math.round(box.height) === 26, `a 26 px text button on a phone (${box?.height})`);
        assert.equal(await lastListen(phonePage).innerText(), "Listen", "labelled, like Copy and Reply");
        assert.equal(await lastListen(phonePage).evaluate((el) => el.previousElementSibling?.getAttribute("aria-label")), "Reply", "right after Reply");
        await settle(phonePage, 600);
        await shot(phonePage, "phone-02-chat-listen");
        await phone.close();
        const desktopBox = await lastListen(page).boundingBox();
        assert.ok(desktopBox && Math.round(desktopBox.height) === 28, `a 28 px text button on a desktop (${desktopBox?.height})`);
        kit.record("R1: Listen after Reply with its label, 28 px on a desktop and 26 px on a 390 px phone");

        await kit.scenario("R2 typed message, Auto-listen after a voice message: nothing is made by itself", async () => {
          const before = (await storedReplies(install)).length;
          await install.test("/reply", { text: "Dạ, em ghi nhận rồi ạ." });
          await composer(page).fill("chỉ gõ chữ thôi");
          await sendButton(page).click();
          await page.getByText("em ghi nhận rồi").first().waitFor({ timeout: 30000 });
          await page.waitForTimeout(12000);
          assert.equal((await storedReplies(install)).length, before, "no reply made for a typed message");
          assert.equal(await listenState(page), "idle", "its Listen button waits for a press");
          kit.record("R2: a typed message gets no reply by itself under \"after a voice message\", only an idle Listen button");
        });

        await kit.scenario("A typed message, Auto-listen after every message: the reply reaches the answer with no reload and plays by itself", async () => {
          // The trial's cases: "after every message", typing. The reply was stored under the turn id
          // alone (an answer still on screen has none yet), and once found it never played, because
          // only a voice message marked the tab it should play in.
          await putReplySettings(install, { when: "always" });
          await install.test("/reply", { text: "Dạ anh, em đọc cho anh nghe đây ạ." });
          const url = page.url();
          await composer(page).fill("anh đang trên máy bay, đọc cho anh nghe");
          await sendButton(page).click();
          await page.getByText("em đọc cho anh nghe đây").first().waitFor({ timeout: 30000 });
          const t0 = Date.now();
          await listenReaches(page, ["playing"], "the typed message's reply plays by itself, without a reload", 120000);
          assert.equal(page.url(), url, "the page was not reloaded");
          kit.record("A: with Auto-listen after every message, a typed message's reply reaches its answer and plays by itself, no reload", { afterTextMs: Date.now() - t0 });
          await lastListen(page).click();
          await putReplySettings(install, { when: "voice" });
        });

        await kit.scenario("B a browser that will not play by itself: the button says Tap to listen, and a tap plays it", async () => {
          // What a phone browser does to sound started 10-20 s after the last tap: it refuses. Here
          // play() is refused unless a Listen button was just tapped, whatever the timing.
          const ctx = await browser.newContext({ ...PHONE, serviceWorkers: "block" });
          await ctx.addInitScript(tourDismissed);
          await ctx.addInitScript(() => {
            if (window.top !== window) return;
            let tapped = false;
            document.addEventListener("pointerdown", (e) => { if (e.target?.closest?.("[data-listen-state]")) tapped = true; }, true);
            const play = HTMLMediaElement.prototype.play;
            HTMLMediaElement.prototype.play = function () {
              if (this.src.startsWith("blob:") && !tapped) return Promise.reject(new DOMException("play() needs a tap", "NotAllowedError"));
              return play.call(this);
            };
            // A reply that plays as it is read goes through Web Audio: a context the browser keeps
            // suspended until a tap is what a phone does to sound started long after the last one.
            const Base = window.AudioContext;
            window.AudioContext = class extends Base {
              get state() { return tapped ? super.state : "suspended"; }
              resume() { return tapped ? super.resume() : Promise.resolve(); }
            };
          });
          const phonePage = await ctx.newPage();
          current.page = phonePage;
          await putReplySettings(install, { when: "always" });
          await install.test("/reply", { text: "Dạ, em đã ghi lại việc này rồi ạ." });
          await gotoApp(phonePage, page.url());
          await composer(phonePage).waitFor({ timeout: 30000 });
          await composer(phonePage).fill("ghi lại giúp anh");
          await sendButton(phonePage).click();
          await phonePage.getByText("em đã ghi lại việc này").first().waitFor({ timeout: 30000 });
          await listenReaches(phonePage, ["blocked"], "a refused autoplay shows on the button", 120000);
          assert.equal(await lastListen(phonePage).innerText(), "Tap to listen", "it asks for the tap instead of staying silent");
          await lastListen(phonePage).scrollIntoViewIfNeeded();
          await settle(phonePage, 400);
          await shot(phonePage, "phone-03-tap-to-listen");
          await lastListen(phonePage).click();
          await listenReaches(phonePage, ["playing"], "a tap plays it", 15000);
          kit.record("B: when the browser refuses to play by itself, Listen says Tap to listen, and a tap plays the reply");
          await ctx.close();
          await putReplySettings(install, { when: "voice" });
        });

        await kit.scenario("L Listen with Auto-listen off: pressed, made, played, kept", async () => {
          await putReplySettings(install, { enabled: false });
          await install.test("/reply", { text: "Dạ, em đã gửi bản tổng hợp cho anh rồi ạ. Anh xem khi rảnh nhé." });
          await composer(page).fill("gửi giúp anh bản tổng hợp");
          await sendButton(page).click();
          await page.getByText("bản tổng hợp cho anh").first().waitFor({ timeout: 30000 });
          const before = (await storedReplies(install)).length;
          await page.waitForTimeout(6000);
          assert.equal((await storedReplies(install)).length, before, "nothing is made until Listen is pressed");
          assert.equal(await listenState(page), "idle");
          const speak = page.waitForResponse((r) => r.url().endsWith("/api/speech/voice-replies/speak"), { timeout: 120000 });
          const pressedAt = Date.now();
          await lastListen(page).click();
          await listenReaches(page, ["making", "playing", "ready"], "Listen shows it is reading the answer aloud", 10000);
          const res = await speak;
          assert.equal(res.status(), 200, "the answer was read aloud on the host");
          // The first sentence plays as soon as it is read: time from the press to sound.
          await listenReaches(page, ["playing"], "Listen plays the first sentence while the rest is read", 20000);
          const madeAt = Date.now();
          await until("the whole reply stored", async () => (await storedReplies(install)).length === before + 1, 30000);
          assert.equal((await storedReplies(install)).length, before + 1, "one reply made");
          if (await listenState(page) === "playing") {
            await lastListen(page).click();
            await listenReaches(page, ["ready"], "pressing again stops it", 5000);
          }
          await gotoApp(page);
          await listenReaches(page, ["ready"], "after a reload the answer still has its reply", 30000);
          await lastListen(page).click();
          await page.waitForTimeout(1500);
          assert.equal((await storedReplies(install)).length, before + 1, "a second press plays the kept reply, it makes none");
          kit.record("L: with Auto-listen off, Listen plays the first sentence while the rest is read, stops it, and keeps the reply after a reload", { firstAudioMs: madeAt - pressedAt });
          await putReplySettings(install, { enabled: true });
        });

        // Settings with the engine installed.
        await openVoiceSettings(page, false);
        await page.getByRole("button", { name: "Listen" }).first().scrollIntoViewIfNeeded();
        await settle(page, 400);
        await shot(page, "desktop-03-settings-installed");
        await context.close();
      });
    } finally {
      await install.stop();
      const log = await readFile(join(shots, "server-web.log"), "utf8").catch(() => "");
      measures.ppmReady = readyLines(log);
    }
  });

  await kit.scenario("install telegram: voice reply as a voice note", async () => {
    const fake = await startFakeTelegram();
    try {
      const { api, control, token } = fake.info;
      const install = await startFixture({
        sandbox, artifacts: shots, webDir, name: "telegram", mode: "telegram", feature: "on", kit,
        env: {
          PPM_TELEGRAM_API_BASE: api, PPM_ASSISTANT_FAKE_TELEGRAM_TOKEN: token,
          PPM_ASSISTANT_FAKE_TELEGRAM_CHATS: JSON.stringify([["777", "777", "Victor"]]),
          PPM_ASSISTANT_FAKE_TELEGRAM_DEBOUNCE_MS: "300", PPM_VOICE_TRANSCRIPT_FIX: "hints", PPM_VOICE_REPLY_ARCHIVES: archives,
        },
      });
      try {
        await engineReady(install);
        await install.test("/review", { on: false });
        await install.test("/reply", { text: ANSWER });
        const post = (path, body) => fetch(control + path, { method: "POST", headers: { "Content-Type": "application/json" }, body: JSON.stringify(body) })
          .then(async (r) => { const j = await r.json(); assert.ok(r.ok, `${path}: ${JSON.stringify(j)}`); return j; });
        const sent = async () => (await (await fetch(`${control}/chat?id=777`)).json()).sent;
        const ogg = (await readFile(media.ogg)).toString("base64");
        const before = (await sent()).length;
        const t0 = Date.now();
        await post("/voice", { chatId: 777, userId: 777, duration: 2, mime: "audio/ogg", bytesBase64: ogg });
        const answer = await until("the written answer on Telegram", async () =>
          (await sent()).slice(before).find((m) => (m.text ?? "").includes("Còn 3 việc nhỏ")), 90000, 300);
        const textAt = Date.now();
        const voice = await until("the voice note on Telegram", async () => (await sent()).slice(before).find((m) => m.voice), 120000, 300);
        measures.telegramTextMs = textAt - t0;
        measures.telegramVoiceAfterTextMs = Date.now() - textAt;
        assert.equal(voice.voice.oggOpus, true, "an Ogg/Opus voice note");
        assert.equal(voice.silent, true, "sent without a sound (the text already rang)");
        assert.ok(voice.text.includes("Giọng đọc AI"), `captioned as AI speech: ${voice.text}`);
        assert.ok(voice.voice.duration > 0, "with its length");
        const answers = (await sent()).slice(before).filter((m) => !m.voice && (m.text ?? "").includes("Còn 3 việc nhỏ"));
        assert.equal(voice.reply_to, answers.at(-1).message_id, "a reply to the written answer");
        const files = await storedReplies(install);
        await copyFile(files[0], join(shots, "sample-telegram-voice-reply.ogg"));
        await writeFile(join(shots, "telegram-chat.json"), JSON.stringify((await sent()).slice(before), null, 2));
        kit.record("T: the written answer, then a silent Ogg/Opus voice note replying to it, captioned \"Giọng đọc AI\"", {
          textMs: measures.telegramTextMs, voiceAfterTextMs: measures.telegramVoiceAfterTextMs, bytes: voice.voice.bytes, duration: voice.voice.duration, replyTo: voice.reply_to, answerId: answer.message_id,
        });
      } finally {
        await install.stop();
        const log = await readFile(join(shots, "server-telegram.log"), "utf8").catch(() => "");
        measures.telegramReady = readyLines(log);
      }
    } finally {
      fake.child.kill("SIGTERM");
    }
  });
} catch (error) {
  console.error(`FAIL ${error.stack ?? error}`);
  failures.push({ scenario: "setup", error: String(error.stack ?? error) });
} finally {
  await browser?.close();
  await writeFile(join(shots, "results.json"), JSON.stringify({ results, measures }, null, 2));
  const passed = results.filter((r) => r.passed).length;
  console.log(`MEASURES ${JSON.stringify(measures)}`);
  console.log(`${passed} passed, ${results.length - passed} failed in ${Math.round((Date.now() - started) / 1000)} s; screenshots and logs in ${shots}`);
  if (failures.length) {
    process.exitCode = 1;
    console.log(`FAILED scenarios: ${failures.map((f) => f.scenario).join(", ")}`);
  }
}
