// Paired contract: Voice parity — Slice 8a (web card voice upload receipt verification +
// Telegram LiveVoice::enable() parity, live Whisper + fake Haiku cleanup, review card, edit learning).
// Runs inside bwrap via run-p1.sh p8-voice-parity with fake Telegram API, fake whisper-cli, fake ffmpeg, fake claude CLI.
import assert from "node:assert/strict";
import { chmodSync, existsSync, mkdirSync, readFileSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { Database } from "bun:sqlite";
import { call, HOMES, PORTS, tokens as TOKENS } from "./basic-lib.mjs";

const PEERS = JSON.parse(readFileSync("/scratch/peers.json", "utf8"));
const BOT_TOKEN = "123456:AAFakeToken01234567890123456789012345";
const dbFileOf = (side) => (side === "ts" ? "ppm.db" : "ppm-rs.db");
const RECEIPT_RE = /^\d{1,15}\.[A-Za-z0-9_-]{43}$/;

async function waitFor(fn, label, timeoutMs = 20_000) {
  const deadline = Date.now() + timeoutMs;
  let last;
  while (Date.now() < deadline) {
    last = await fn();
    if (last) return last;
    await Bun.sleep(60);
  }
  throw new Error(`timed out waiting for ${label} (last=${JSON.stringify(last)})`);
}

function peerFor(side) {
  const peer = side === "ts" ? PEERS.ts : PEERS.rust;
  const api = `http://127.0.0.1:${peer.telegram}`;
  const requests = async () => (await fetch(`${api}/__requests`)).json();
  const outgoing = async () => (await requests()).filter((r) => r.method !== "getUpdates");
  return {
    outgoing,
    async file(file_id, file_path, bytes) {
      await fetch(`${api}/__file`, {
        method: "POST",
        body: JSON.stringify({ file_id, file_path, bytes_b64: Buffer.from(bytes).toString("base64") }),
      });
    },
    async push(msg) {
      await fetch(`${api}/__push`, { method: "POST", body: JSON.stringify(msg) });
    },
    async press(cb) {
      await fetch(`${api}/__push_callback`, { method: "POST", body: JSON.stringify(cb) });
    },
    async waitCall(since, pred, label, timeoutMs = 20_000) {
      try {
        return await waitFor(async () => (await outgoing()).slice(since).find(pred), `${side} tg ${label}`, timeoutMs);
      } catch (e) {
        const seen = (await outgoing()).slice(since).map((c) => ({ method: c.method, body: c.body }));
        const logFile = side === "ts" ? "/scratch/reference.log" : "/scratch/rust.log";
        const logTail = existsSync(logFile) ? readFileSync(logFile, "utf8").slice(-2000) : "";
        throw new Error(`${e.message}; seen=${JSON.stringify(seen)}; log=${logTail}`);
      }
    },
  };
}

function readPrompts() {
  if (!existsSync("/scratch/voice-prompts.jsonl")) return [];
  return readFileSync("/scratch/voice-prompts.jsonl", "utf8")
    .split("\n")
    .filter(Boolean)
    .map((line) => JSON.parse(line));
}

function stageFakeWhisper(side) {
  const binDir = join(HOMES[side], "whisper", "bin", "whisper-bin-ubuntu-x64");
  const modelDir = join(HOMES[side], "whisper", "models");
  mkdirSync(binDir, { recursive: true });
  mkdirSync(modelDir, { recursive: true });
  const binPath = join(binDir, "whisper-cli");
  const script = `#!/usr/bin/python3
import os, pathlib, sys
argv = sys.argv[1:]
if "--help" in argv:
    print("usage: whisper-cli [options]\\n  --carry-initial-prompt  always prepend initial prompt", flush=True)
    sys.exit(0)
if "-np" not in argv:
    sys.stderr.write("whisper_backend_init_gpu: no GPU found\\n")
    sys.exit(0)
wav = argv[argv.index("-f") + 1] if "-f" in argv else ""
raw = pathlib.Path(wav).read_bytes() if wav and os.path.isfile(wav) else b""
marker = (raw[44:] if len(raw) > 44 else raw).decode("utf-8", errors="ignore")
if "TG_VOICE_HAIKU" in marker:
    print("please check the hồ nô router in our gateway service now", flush=True)
else:
    print("plain voice test", flush=True)
`;
  writeFileSync(binPath, script);
  chmodSync(binPath, 0o755);
  writeFileSync(join(modelDir, "ggml-base-q5_1.bin"), "fake-base-model");
  writeFileSync(join(modelDir, "ggml-silero-v5.1.2.bin"), "fake-vad-model");
}

async function uploadFile(side, project, filename, bytes) {
  const fd = new FormData();
  fd.append("files", new Blob([bytes], { type: "audio/webm" }), filename);
  const res = await fetch(`http://127.0.0.1:${PORTS[side]}/api/project/${encodeURIComponent(project)}/chat/upload`, {
    method: "POST",
    headers: { Authorization: `Bearer ${TOKENS[side]}` },
    body: fd,
  });
  return { status: res.status, body: await res.json() };
}

function normCardHtml(html) {
  return String(html ?? "")
    .replace(/\b\d+\.\d+s\b/g, "X.Xs")
    .replace(/\b\d+ms\b/g, "Xms");
}

function normVoicePath(path) {
  return String(path ?? "").replace(/^\/scratch\/(reference|rust)\/uploads\/[0-9a-f]{8}-/, "/scratch/SIDE/uploads/UUID-");
}

async function runSide(side) {
  const tg = peerFor(side);
  const projDir = `/scratch/voice-proj-${side}`;
  mkdirSync(projDir, { recursive: true });
  assert.equal((await call(side, "/api/projects", "POST", { name: "voicedemo", path: projDir })).status, 201);

  // Create a project chat session (for Scenario A card forwarding) and an Assistant session (for Scenario B Telegram).
  const projSessRes = await call(side, "/api/project/voicedemo/chat/sessions", "POST", {
    providerId: "claude",
    title: "Voice Demo Chat",
  });
  assert.ok([200, 201].includes(projSessRes.status), `${side} create project session: ${JSON.stringify(projSessRes.body)}`);
  const projSid = projSessRes.body?.data?.id;
  assert.ok(projSid, `${side} missing project session id`);

  const asstRes = await call(side, "/api/project/__assistant__/chat/sessions", "POST", {
    providerId: "claude",
    title: "Assistant",
    assistant: true,
  });
  assert.ok([200, 201].includes(asstRes.status), `${side} create assistant: ${JSON.stringify(asstRes.body)}`);
  const asstSid = asstRes.body?.data?.id;
  assert.ok(asstSid, `${side} missing assistant session id`);

  // ---- Scenario A: Web card voice-reply upload receipt verification ----
  const upVoice = await uploadFile(side, "voicedemo", "voice-note.webm", Buffer.from("WEBM_VOICE_1"));
  assert.equal(upVoice.status, 201, `${side} upload voice-note: ${JSON.stringify(upVoice.body)}`);
  const voiceItem = upVoice.body?.data?.[0];
  assert.ok(voiceItem?.path && RECEIPT_RE.test(voiceItem.voiceReceipt ?? ""), `${side} bad voiceReceipt: ${JSON.stringify(voiceItem)}`);

  const upOther = await uploadFile(side, "voicedemo", "voice-other.webm", Buffer.from("WEBM_VOICE_2"));
  assert.equal(upOther.status, 201);
  const otherItem = upOther.body?.data?.[0];
  assert.ok(otherItem?.path && RECEIPT_RE.test(otherItem.voiceReceipt ?? ""), `${side} bad other voiceReceipt`);

  const upPlain = await uploadFile(side, "voicedemo", "plain-note.webm", Buffer.from("WEBM_PLAIN"));
  assert.equal(upPlain.status, 201);
  assert.equal(upPlain.body?.data?.[0]?.voiceReceipt, undefined, `${side} non-voice upload must not mint voiceReceipt`);

  // Insert an open needs_decision card targeting the project session.
  const cardId = `00000000-0000-4000-8000-${side === "ts" ? "000000000901" : "000000000902"}`;
  {
    const nowMs = Date.now();
    const wdb = new Database(join(HOMES[side], dbFileOf(side)));
    wdb.exec("PRAGMA busy_timeout=5000");
    wdb
      .query(
        "INSERT INTO assistant_cards(id,kind,project_key,session_id,title,body,status,payload_json,outbound,created_at,updated_at) VALUES(?,?,?,?,?,?,'open',?,'sent',?,?)",
      )
      .run(cardId, "needs_decision", projDir, projSid, "Web voice reply card", "Speak your reply", JSON.stringify({ projectName: "voicedemo" }), nowMs, nowMs);
    wdb.close();
  }

  const badMissing = await call(side, `/api/assistant/cards/${cardId}/reply`, "POST", {
    text: "spoken web reply",
    voice: { path: voiceItem.path, durationSec: 4 },
  });
  const badForged = await call(side, `/api/assistant/cards/${cardId}/reply`, "POST", {
    text: "spoken web reply",
    voice: { path: voiceItem.path, durationSec: 4, receipt: "1700000000000.AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA" },
  });
  const badMismatch = await call(side, `/api/assistant/cards/${cardId}/reply`, "POST", {
    text: "spoken web reply",
    voice: { path: voiceItem.path, durationSec: 4, receipt: otherItem.voiceReceipt },
  });
  const badOverlong = await call(side, `/api/assistant/cards/${cardId}/reply`, "POST", {
    text: "spoken web reply",
    voice: { path: voiceItem.path, durationSec: 126, receipt: voiceItem.voiceReceipt },
  });

  const promptsBeforeA = readPrompts().length;
  const goodReply = await call(side, `/api/assistant/cards/${cardId}/reply`, "POST", {
    text: "spoken web reply",
    voice: { path: voiceItem.path, durationSec: 125, receipt: voiceItem.voiceReceipt },
  });
  assert.equal(goodReply.status, 200, `${side} valid web voice reply failed: ${JSON.stringify(goodReply.body)}`);

  const promptA = await waitFor(
    () => readPrompts().slice(promptsBeforeA).find((p) => p.content.includes("spoken web reply")),
    `${side} forwarded web voice card reply prompt`,
  );

  const scenarioA = {
    hasReceiptOnVoiceUpload: RECEIPT_RE.test(voiceItem.voiceReceipt ?? ""),
    noReceiptOnPlainUpload: upPlain.body?.data?.[0]?.voiceReceipt === undefined,
    badMissing: { status: badMissing.status, error: badMissing.body?.error ?? null },
    badForged: { status: badForged.status, error: badForged.body?.error ?? null },
    badMismatch: { status: badMismatch.status, error: badMismatch.body?.error ?? null },
    badOverlong: { status: badOverlong.status, error: badOverlong.body?.error ?? null },
    goodStatus: goodReply.status,
    cardStatus: goodReply.body?.data?.card?.status ?? null,
    answerVoice: goodReply.body?.data?.card?.answer?.voice
      ? {
          path: normVoicePath(goodReply.body.data.card.answer.voice.path),
          durationSec: goodReply.body.data.card.answer.voice.durationSec,
        }
      : null,
    promptHasVoiceMarker: /\[Voice message \(2:05\), transcribed below; the audio needs no opening: .*voice-note\.webm\]/.test(promptA.content),
    promptHasTranscript: promptA.content.includes("spoken web reply"),
  };
  assert.equal(scenarioA.promptHasVoiceMarker, true, `${side} missing real voice marker in prompt: ${promptA.content}`);

  // ---- Scenario B: Telegram LiveVoice::enable() parity + Whisper + Haiku cleanup + review edit learning + Send ----
  stageFakeWhisper(side);

  // Check feature-intros BEFORE enabling via Telegram: voice-messages-2026-11 is pending.
  const introsBefore = await call(side, "/api/feature-intros", "GET");
  assert.equal(introsBefore.status, 200);
  const voiceIntroPendingBefore = (introsBefore.body?.data?.pending ?? []).some((i) => i.id === "voice-messages-2026-11");

  // Configure and connect Telegram bridge (quiet_while_in_ppm: false so replies are immediate).
  assert.equal((await call(side, "/api/settings/clawbot/telegram", "PUT", { bot_token: BOT_TOKEN })).status, 200);
  assert.equal(
    (await call(side, "/api/settings/clawbot", "PUT", { enabled: true, quiet_while_in_ppm: false, card_desk: false })).status,
    200,
  );
  await waitFor(async () => (await call(side, "/api/assistant/telegram")).body?.data?.running === true, `${side} tg running`);
  const conn = await call(side, "/api/settings/clawbot/telegram/connect", "POST", {});
  const startToken = /start=([A-Za-z0-9_-]+)/.exec(String(conn.body?.data?.url ?? ""))?.[1];
  assert.ok(startToken, `${side} missing connect token`);
  const owner = { id: 7, is_bot: false, first_name: "Owner" };
  const privateChat = { id: 7, type: "private", first_name: "Owner" };

  const tgBeforeConn = (await tg.outgoing()).length;
  await tg.push({ chat: privateChat, from: owner, text: `/start ${startToken}` });
  await tg.waitCall(
    tgBeforeConn,
    (c) => c.method === "sendMessage" && typeof c.body?.text === "string" && /connected/i.test(c.body.text),
    "connect confirmation",
  );
  const bind = await call(side, "/api/assistant/telegram/bind", "POST", {
    sessionId: asstSid,
    chatId: "7",
  });
  assert.equal(bind.status, 200, `${side} bind chat 7: ${JSON.stringify(bind.body)}`);

  // Upload fake audio to Telegram peer and send voice while feature is OFF -> prompt with "Turn voice messages on" button.
  await tg.file("vf-1", "voice/v1.ogg", Buffer.from("TG_VOICE_HAIKU"));
  const tgBeforeOff = (await tg.outgoing()).length;
  await tg.push({
    chat: privateChat,
    from: owner,
    voice: { file_id: "vf-1", file_unique_id: "vfu-1", duration: 4, mime_type: "audio/ogg" },
  });
  const offMsg = await tg.waitCall(
    tgBeforeOff,
    (c) => c.method === "sendMessage" && typeof c.body?.text === "string" && c.body.text.includes("Voice messages are turned off"),
    "voice off message",
  );
  const enableBtn = (offMsg.body?.reply_markup?.inline_keyboard ?? []).flat().find((b) => /Turn on voice messages/i.test(b.text));
  assert.ok(enableBtn?.callback_data, `${side} missing enable button: ${JSON.stringify(offMsg.body)}`);

  // Press "Turn voice messages on" button -> normalizes config + settles voice-messages-2026-11 feature intro!
  const tgBeforeEnable = (await tg.outgoing()).length;
  await tg.press({ from: owner, data: enableBtn.callback_data, message: { message_id: 700, chat: privateChat } });
  await tg.waitCall(
    tgBeforeEnable,
    (c) => c.method === "answerCallbackQuery" || (c.method === "editMessageText" && /Voice messages are on/i.test(String(c.body?.text ?? ""))),
    "enable button ack",
  );
  await waitFor(
    async () => (await call(side, "/api/speech/voice-settings", "GET")).body?.data?.enabled === true,
    `${side} voice enabled after button`,
  );

  const settingsAfterEnable = await call(side, "/api/speech/voice-settings", "GET");
  const introsAfterEnable = await call(side, "/api/feature-intros", "GET");
  const voiceIntroPendingAfter = (introsAfterEnable.body?.data?.pending ?? []).some((i) => i.id === "voice-messages-2026-11");

  // Switch Telegram transcriptFix to Haiku + reviewBeforeSend + selfLearning so live pipeline runs cleanup & edit learning.
  assert.equal(
    (
      await call(side, "/api/speech/voice-settings", "PUT", {
        enabled: true,
        reviewBeforeSend: true,
        selfLearning: true,
        transcriptFix: { composer: "hints", telegram: "haiku" },
      })
    ).status,
    200,
  );

  const tgBeforeVoice = (await tg.outgoing()).length;
  await tg.push({
    chat: privateChat,
    from: owner,
    voice: { file_id: "vf-1", file_unique_id: "vfu-1", duration: 4, mime_type: "audio/ogg" },
  });
  const reviewEdit = await tg.waitCall(
    tgBeforeVoice,
    (c) =>
      c.method === "editMessageText" &&
      typeof c.body?.text === "string" &&
      c.body.text.includes("Please check the Hono router in our gateway service now."),
    "voice review card after Haiku cleanup",
  );
  const reviewMsgId = reviewEdit.body.message_id;
  assert.ok(reviewMsgId, `${side} missing review message_id`);
  const sendBtn = (reviewEdit.body?.reply_markup?.inline_keyboard ?? []).flat().find((b) => /\bSend\b/i.test(b.text));
  assert.ok(sendBtn?.callback_data, `${side} missing Send button: ${JSON.stringify(reviewEdit.body)}`);

  // Reply to the review card with an edited transcript -> updates card and records edit for learning on Send.
  const tgBeforeEdit = (await tg.outgoing()).length;
  await tg.push({
    chat: privateChat,
    from: owner,
    text: "Please check the Hono router in our ZephyrGate service now.",
    reply_to_message: { message_id: reviewMsgId, date: Math.floor(Date.now() / 1000) },
  });
  const editedCard = await tg.waitCall(
    tgBeforeEdit,
    (c) =>
      c.method === "editMessageText" &&
      c.body?.message_id === reviewMsgId &&
      typeof c.body?.text === "string" &&
      c.body.text.includes("ZephyrGate"),
    "edited voice review card",
  );
  const sendBtnAfterEdit = (editedCard.body?.reply_markup?.inline_keyboard ?? []).flat().find((b) => /\bSend\b/i.test(b.text));
  assert.ok(sendBtnAfterEdit?.callback_data, `${side} missing Send button after edit`);

  // Press Send -> runs edit-learning (gateway -> ZephyrGate), delivers voice message to Assistant, answers on Telegram!
  const promptsBeforeB = readPrompts().length;
  const tgBeforeSend = (await tg.outgoing()).length;
  await tg.press({ from: owner, data: sendBtnAfterEdit.callback_data, message: { message_id: reviewMsgId, chat: privateChat } });

  const sentCard = await tg.waitCall(
    tgBeforeSend,
    (c) =>
      c.method === "editMessageText" &&
      c.body?.message_id === reviewMsgId &&
      typeof c.body?.text === "string" &&
      c.body.text.includes("ZephyrGate") &&
      c.body.text.includes("Learned"),
    "sent card with learned note",
  );
  await tg.waitCall(
    tgBeforeSend,
    (c) =>
      (c.method === "sendMessage" || c.method === "editMessageText") &&
      typeof c.body?.text === "string" &&
      c.body.text.includes("Voice parity ack."),
    "assistant answer on Telegram",
  );
  const promptB = await waitFor(
    () => readPrompts().slice(promptsBeforeB).find((p) => p.content.includes("ZephyrGate")),
    `${side} assistant prompt carrying Telegram voice transcript`,
  );

  const settingsAfterLearn = await call(side, "/api/speech/voice-settings?project=__assistant__", "GET");
  const learnedWords = (settingsAfterLearn.body?.data?.projectLearned ?? []).map((l) => ({
    word: l.word,
    from: l.from,
    source: l.source ?? null,
  }));

  const scenarioB = {
    voiceIntroPendingBefore,
    voiceIntroPendingAfter,
    enabledAfterButton: settingsAfterEnable.body?.data?.enabled ?? null,
    whisperReadyAfterButton: settingsAfterEnable.body?.data?.whisperReady ?? null,
    transcriptFixAfterButton: settingsAfterEnable.body?.data?.transcriptFix ?? null,
    reviewCardHtml: normCardHtml(reviewEdit.body?.text),
    editedCardHtml: normCardHtml(editedCard.body?.text),
    sentCardHtml: normCardHtml(sentCard.body?.text),
    learnedWords,
    promptHasTgVoiceMarker: /\[Voice message \(0:04\), transcribed below; the audio needs no opening: .*telegram-voice\.ogg\]/.test(promptB.content),
    promptHasEditedText: promptB.content.includes("Please check the Hono router in our ZephyrGate service now."),
  };
  assert.equal(scenarioB.promptHasTgVoiceMarker, true, `${side} missing real tg voice marker in prompt: ${promptB.content}`);

  return { scenarioA, scenarioB };
}

const ts = await runSide("ts");
const rust = await runSide("rs");

for (const key of ["scenarioA", "scenarioB"]) {
  assert.deepEqual(rust[key], ts[key], `TS != Rust on ${key}\nTS:   ${JSON.stringify(ts[key], null, 2)}\nRUST: ${JSON.stringify(rust[key], null, 2)}`);
  console.log(`PASS p8-voice-parity ${key} TS==Rust`);
}
console.log("SUMMARY p8-voice-parity: 2 pass, 0 fail");
