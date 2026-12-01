// Runs a photo/voice scenario through the pinned TypeScript Telegram bridge (b22b8718 at ~/Projects/ppm) and prints the trace:
// what the bot said to the phone (sends, edits, toasts) and what reached the Assistant (text, images), step by step.
// Usage: PPM_HOME=$(mktemp -d) bun voice-trace.ts voice-traces/<name>.json > voice-traces/<name>.golden.json
// The Rust inbound router (ppm-server/src/assistant/telegram/voice_trace.rs) replays the same scenario against its fake Bot API and
// must print the same trace. The fake Bot API, the stub provider and the stand-in for Whisper + Haiku are the ones the TS tests use
// (tests/integration/assistant-telegram-voice.test.ts); nothing here reaches a real Telegram, Whisper or model.
import { readFileSync } from "node:fs";

const REF = "/home/thawngho/Projects/ppm";
await import(`${REF}/tests/test-setup.ts`);
const { providerRegistry } = await import(`${REF}/src/providers/registry.ts`);
const { getDb, upsertApprovedPairing } = await import(`${REF}/src/services/db.service.ts`);
const { configService } = await import(`${REF}/src/services/config.service.ts`);
const { TELEGRAM_API_BASE_ENV } = await import(`${REF}/src/services/telegram/telegram-api-base.ts`);
const { AssistantTelegramBridge } = await import(`${REF}/src/services/assistant-telegram/assistant-telegram.service.ts`);
const { getUploadsDir } = await import(`${REF}/src/services/chat-upload-storage.service.ts`);
const { startFakeTelegram } = await import(`${REF}/tests/helpers/fake-telegram-bot-api.ts`);

const scenario = JSON.parse(readFileSync(process.argv[2]!, "utf8")) as { steps: Array<Record<string, any>> };

const fake = startFakeTelegram();
process.env[TELEGRAM_API_BASE_ENV] = fake.url;

const P = "stub-telegram-voice-trace";
const received: Array<{ message: string; images: Array<{ mediaType: string; bytes: number }> }> = [];
providerRegistry.register({
  id: P, name: "Voice stub", supportsAssistantSessions: true, supportsSharedContext: true,
  async createSession() { return { id: `tgv-${crypto.randomUUID()}`, providerId: P, title: "", createdAt: new Date().toISOString() }; },
  async resumeSession(id: string) { return { id, providerId: P, title: "", createdAt: "" }; },
  async listSessions() { return []; },
  async deleteSession() {},
  // Answers with nothing, so the mirror says nothing: the trace holds what the inbound router did.
  async *sendMessage(sessionId: string, message: string, opts?: any) {
    received.push({ message, images: (opts?.images ?? []).map((i: any) => ({ mediaType: i.mediaType, bytes: Buffer.from(i.data, "base64").byteLength })) });
    yield { type: "done", sessionId };
  },
  resolveApproval() {},
  abortQuery() {},
} as any);

// ── The stand-in for Whisper + Haiku, held at a gate when the scenario says so ─────────────
let enabled = true;
let review = true;
let whisperReady = true;
let result: any = { raw: "deploy the hono app", text: "Deploy the Hono app.", cleaned: true, transcribeMs: 5, cleanupMs: 5 };
let failure: any = null;
let gate: Promise<void> = Promise.resolve();
let openGate: () => void = () => {};
let processed = 0;
const learned: any[] = [];
const voice = {
  enabled: () => enabled,
  reviewBeforeSend: () => review,
  whisperReady: () => whisperReady,
  enable: () => { enabled = true; },
  async process(_input: any) {
    processed++;
    await gate;
    if (failure) throw Object.assign(new Error(failure.message), failure.code ? { code: failure.code } : {});
    return result;
  },
  async learn(input: any) {
    learned.push(input);
    return [{ word: "Hono", from: "hô nô", at: new Date().toISOString() }];
  },
};

getDb().query("DELETE FROM config WHERE key = 'assistant_telegram_state'").run();
configService.set("assistant", { ...configService.get("assistant"), default_provider: P });
await import(`${REF}/src/server/ws/chat.ts`);
const bridge = new AssistantTelegramBridge();
await bridge.start({
  token: fake.token, client: { editIntervalMs: 0, sleep: async () => {} }, debounceMs: 30, pollTimeoutS: 1,
  scaleDelay: (ms: number) => ms / 1000, voice,
  sessionLink: async (providerId: string, sessionId: string) => `http://localhost:8080/assistant?session=${providerId}/${sessionId}`,
});

const chat = 8_400_000;
upsertApprovedPairing(String(chat), String(chat), `Phone ${chat}`);

const uploads = getUploadsDir();
// The paths and the clock time of "the photo sent at 16:10" differ between runs.
const clean = (text: string) => text.split(uploads).join("<uploads>").replace(/\/[0-9a-f]{8}-telegram-/g, "/<id>-telegram-").replace(/photo sent at \d\d:\d\d/g, "photo sent at <time>").replace(/^Sent at \d\d:\d\d /, "Sent at <time> ");

/** The newest message the bot sent that shows buttons. */
const withButtons = () => [...fake.sent(chat)].reverse().find((m) => fake.buttons(chat, m.message_id).length);
const labels = (markup: any) => (markup?.inline_keyboard ?? []).map((row: any[]) => row.map((b) => b.text));

// The bridge's mirror answers every message to the Assistant with a "…" draft that it edits into the turn's text: that is not the
// inbound router's, so those messages are left out and the others are numbered in the order they were sent. Calls of one step are
// kept in order per message (a send always comes before its edits) and as a sorted list otherwise: the toast of a button and the
// edit it caused are separate lanes of one chat, and their relative order is the speed of the chat layer, not the contract.
let seen = 0;
let sendCalls = 0;
let kept = 0;
let seenReceived = 0;
const label = new Map<number, number>();
const mirror = new Set<number>();
const normalise = () => {
  const messages: Record<string, any[]> = {};
  const other: any[] = [];
  const onMessage = (id: number, entry: any) => {
    if (mirror.has(id)) return;
    const n = label.get(id)!;
    (messages[`m${n}`] ??= []).push({ ...entry });
  };
  for (const call of fake.calls.slice(seen)) {
    const b = call.body as any;
    switch (call.method) {
      case "sendMessage": {
        const real = fake.sent(chat)[sendCalls++]!.message_id;
        if (b.text === "…" || b.text === "<i>(no answer)</i>") { mirror.add(real); break; }
        label.set(real, ++kept);
        onMessage(real, { m: "send", text: clean(b.text), ...(b.reply_markup ? { buttons: labels(b.reply_markup) } : {}) });
        break;
      }
      case "editMessageText":
        onMessage(b.message_id, { m: "edit", text: clean(b.text), ...(b.reply_markup ? { buttons: labels(b.reply_markup) } : {}) });
        break;
      case "answerCallbackQuery": other.push({ m: "toast", text: b.text ?? null }); break;
      case "editMessageReplyMarkup":
        if (!mirror.has(b.message_id)) other.push({ m: "unbutton", n: label.get(b.message_id) });
        break;
      case "getFile": other.push({ m: "getFile" }); break;
      default: break;
    }
  }
  seen = fake.calls.length;
  const key = (v: any) => JSON.stringify(v);
  other.sort((a, b) => (key(a) < key(b) ? -1 : key(a) > key(b) ? 1 : 0));
  return { messages, other };
};

// The poller asks Telegram again every 250 ms while a voice waits at the gate: polls are not activity.
const signature = () => `${fake.calls.filter((c: any) => c.method !== "getUpdates").length}/${received.length}/${processed}/${learned.length}`;
const settle = async () => {
  let last = "";
  let stableSince = Date.now();
  for (;;) {
    await Bun.sleep(40);
    const now = signature();
    if (now !== last) { last = now; stableSince = Date.now(); if (process.env.TRACE_DEBUG) console.error(`  signature ${now}`); }
    else if (Date.now() - stableSince > 700) return;
  }
};

const out: any[] = [];
for (const [n, step] of scenario.steps.entries()) {
  console.error(`step ${n} ${step.op}`);
  switch (step.op) {
    case "cfg":
      if ("enabled" in step) enabled = step.enabled;
      if ("review" in step) review = step.review;
      if ("whisperReady" in step) whisperReady = step.whisperReady;
      if (step.result) result = { raw: step.result.text.toLowerCase(), cleaned: true, transcribeMs: 5, cleanupMs: 5, ...step.result };
      if ("failure" in step) failure = step.failure;
      if (step.hold) gate = new Promise((resolve) => { openGate = resolve; });
      break;
    case "open": openGate(); gate = Promise.resolve(); break;
    case "voice": {
      const u = fake.pushVoice(chat, chat, { duration: step.duration ?? 3, ...(step.forwarded ? { extra: { forward_origin: { type: "user", date: 1, sender_user: { id: 1, is_bot: false, first_name: "Ann" } } } } : {}) });
      if (step.old) u.message!.date -= 3600;
      break;
    }
    case "audio": fake.pushAudio(chat, chat, { duration: step.duration ?? 3, mime: step.mime, fileName: step.fileName }); break;
    case "photo": {
      for (let i = 0; i < (step.count ?? 1); i++) {
        const u = fake.pushPhoto(chat, chat, {
          ...(step.caption ? { caption: step.caption } : {}),
          ...(step.forwarded ? { extra: { forward_origin: { type: "user", date: 1, sender_user: { id: 1, is_bot: false, first_name: "Ann" } } } } : {}),
        });
        if (step.old) u.message!.date -= 3600;
      }
      break;
    }
    case "text": {
      const u = fake.pushText(chat, chat, step.repeat ? String(step.text).repeat(step.repeat) : step.text);
      if (step.replyToButtons) {
        const target = withButtons()!;
        (u.message as any).reply_to_message = { message_id: target.message_id, from: fake.bot, chat: { id: chat, type: "private" }, date: Math.floor(Date.now() / 1000), text: target.text };
      }
      if (step.old) u.message!.date -= 3600;
      break;
    }
    case "press": {
      const target = withButtons()!;
      const button = fake.buttons(chat, target.message_id).flat().find((b: any) => b.text === step.label)!;
      fake.pressButton(chat, chat, target.message_id, button.callback_data!);
      break;
    }
    case "wait": await Bun.sleep(step.ms); break;
    default: throw new Error(`unknown op ${step.op}`);
  }
  await settle();
  const { messages, other } = normalise();
  const receipts = received.slice(seenReceived).map((r) => ({ text: clean(r.message), images: r.images }));
  seenReceived = received.length;
  out.push({ step: n, op: step.op, messages, other, received: receipts, learned: learned.length });
}
await bridge.stop();
fake.stop();
console.log(JSON.stringify(out, null, 1));
process.exit(0);
