/**
 * A report card's files on Telegram, against the fake Bot API: grouped (documents together, audio
 * together, ten at most per group), audio as audio and everything else as a document (the original,
 * byte for byte), every group a silent reply to the card's message, captions with no link of their
 * own; a video over 50 MB compressed first (once, however many chats) and captioned "compressed
 * from", or named in one "too large" message; a group whose upload may have arrived sent again once
 * at most, and never the groups before it; and the card's own text listing the files with links.
 */
import { afterAll, beforeAll, describe, expect, it } from "bun:test";
import { mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { TelegramBotClient, MAX_TELEGRAM_UPLOAD_BYTES } from "../../../src/services/telegram/telegram-bot-client.ts";
import { TELEGRAM_API_BASE_ENV } from "../../../src/services/telegram/telegram-api-base.ts";
import { AssistantTelegramSendQueue, MAYBE_SENT_RESEND_MS } from "../../../src/services/assistant-telegram/assistant-telegram-send-queue.ts";
import { cardFileSends } from "../../../src/services/assistant-telegram/assistant-telegram-card-files.ts";
import { formatManagerCard } from "../../../src/services/assistant-telegram/assistant-telegram-card-kinds.ts";
import { removeCardFile, storeCardFile, cardFileOf } from "../../../src/services/assistant-cards/card-files-store.ts";
import type { AssistantCard, CardFile } from "../../../src/shared/assistant-cards.ts";
import { startFakeTelegram, type FakeTelegram } from "../../helpers/fake-telegram-bot-api.ts";

const MB = 1024 * 1024;
const PNG = Buffer.from([0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0, 0, 0, 13, 73, 72, 68, 82]);
const MP4 = Buffer.from([0, 0, 0, 0x18, ...Buffer.from("ftypisom"), 0, 0, 2, 0, ...Buffer.from("isomiso2")]);
const M4A = Buffer.from([0, 0, 0, 0x18, ...Buffer.from("ftypM4A "), 0, 0, 2, 0, ...Buffer.from("M4A isom"), ...Buffer.from("audio")]);
const MP3 = Buffer.from([...Buffer.from("ID3"), 4, 0, 0, 0, 0, 0, 0, ...Buffer.from("frames")]);
/** The first page of an Ogg/Opus file, laid out as a TTS voice clip's is. */
const OGG_OPUS = Buffer.from([...Buffer.from("OggS"), 0, 2, ...Array(20).fill(0), 1, 19, ...Buffer.from("OpusHead"), 1, 1, 0x38, 1, 0x80, 0xbb, 0, 0, 0, 0, 0]);
const BASE = "https://ppm.example.com";
const viewLink = (id: string) => `${BASE}/card-file/${id}`;

let fake: FakeTelegram;
let client: TelegramBotClient;
let dir: string;
const savedBase = process.env[TELEGRAM_API_BASE_ENV];
const stored: string[] = [];

async function keep(name: string, bytes: Buffer): Promise<CardFile> {
  const src = join(dir, name);
  writeFileSync(src, bytes);
  const s = await storeCardFile(src, name, dir);
  stored.push(s.id);
  return cardFileOf(s);
}

const cardWith = (files: CardFile[]): AssistantCard => ({
  id: "card-1", kind: "done", projectName: "api", title: "Clip ready", body: "Here it is.", payload: { files },
} as unknown as AssistantCard);

const newQueue = () => new AssistantTelegramSendQueue(client, { canSend: () => true, scaleDelay: () => 1 });

/** Sends a card's files to `chat` behind a card message; returns that message's id. */
async function sendCardFiles(chat: number, files: CardFile[], deps: Partial<Parameters<typeof cardFileSends>[2]> = {}): Promise<number> {
  const card = await client.sendMessage(chat, "<b>Card</b>");
  if (!card.ok) throw new Error("card not sent");
  const queue = newQueue();
  for (const { task, ready } of cardFileSends(String(chat), cardWith(files), { replyTo: () => card.result.message_id, viewLink, ...deps })) {
    if (ready) await ready;
    queue.enqueue(String(chat), task);
  }
  await queue.whenIdle();
  return card.result.message_id;
}

beforeAll(() => {
  fake = startFakeTelegram();
  process.env[TELEGRAM_API_BASE_ENV] = fake.url;
  client = new TelegramBotClient(fake.token, { sleep: async () => {} });
  dir = mkdtempSync(join(tmpdir(), "tg-card-files-"));
});
afterAll(async () => {
  fake.stop();
  if (savedBase === undefined) delete process.env[TELEGRAM_API_BASE_ENV];
  else process.env[TELEGRAM_API_BASE_ENV] = savedBase;
  for (const id of stored) await removeCardFile(id);
  rmSync(dir, { recursive: true, force: true });
});

describe("a card's files on Telegram", () => {
  it("go as one document group (pictures and videos too), replying to the card, silent, with no link per file", async () => {
    const chat = 101;
    const files = [
      await keep("shot.png", PNG),
      await keep("clip.mp4", Buffer.concat([MP4, Buffer.from("frames")])),
      await keep("spec.pdf", Buffer.from("%PDF-1.7 body")),
      await keep("build.zip", Buffer.from("PK\x03\x04 zip")),
    ];
    const cardId = await sendCardFiles(chat, files);
    const sent = fake.sent(chat).slice(1);
    expect(sent.map((m) => m.file?.method)).toEqual(["sendDocument", "sendDocument", "sendDocument", "sendDocument"]);
    expect(new Set(sent.map((m) => m.file?.album)).size).toBe(1);
    expect(sent[0]!.file?.album).toBeDefined();
    expect(sent.every((m) => m.reply_to === cardId && m.silent)).toBe(true);
    expect(sent.map((m) => m.file?.filename)).toEqual(["shot.png", "clip.mp4", "spec.pdf", "build.zip"]);
    expect(sent[1]!.text).toContain("2/4. clip.mp4");
    expect(sent.some((m) => /Open in PPM|https?:\/\//.test(m.text))).toBe(false);
    expect(fake.calls.filter((c) => c.method === "sendMediaGroup" && String(c.body.chat_id) === String(chat))).toHaveLength(1);
  });

  it("send audio as one audio group the player plays, apart from the documents", async () => {
    const chat = 108;
    const files = [
      await keep("01-declare-food.m4a", M4A),
      await keep("brief.pdf", Buffer.from("%PDF-1.7 brief")),
      await keep("02-customs.mp3", MP3),
    ];
    await sendCardFiles(chat, files);
    const sent = fake.sent(chat).slice(1);
    const audio = sent.filter((m) => m.file?.method === "sendAudio");
    expect(audio.map((m) => m.file!.filename)).toEqual(["01-declare-food.m4a", "02-customs.mp3"]);
    expect(audio[0]!.file!.album).toBe(audio[1]!.file!.album!);
    // Uploaded as audio (Bun's multipart names the .m4a part audio/x-m4a; either is audio).
    expect(audio.every((m) => m.file!.type.startsWith("audio/"))).toBe(true);
    // One document alone goes by sendDocument, not as a group of one.
    const doc = sent.find((m) => m.file?.method === "sendDocument")!;
    expect(doc.file!.album).toBeUndefined();
    expect(doc.text).toContain("2/3. brief.pdf");
  });

  it("send audio Telegram refuses as documents instead, at once", async () => {
    const chat = 109;
    const files = [await keep("a.m4a", M4A), await keep("b.mp3", MP3)];
    fake.failNext("sendMediaGroup", { code: 400, description: "Bad Request: AUDIO_INVALID" });
    await sendCardFiles(chat, files);
    expect(fake.sent(chat).slice(1).map((m) => m.file?.method)).toEqual(["sendDocument", "sendDocument"]);
  });

  it("send Ogg/Opus clips as one document group, never as an audio group Telegram refuses", async () => {
    // What a card of four TTS clips carried on 08-09/12/2026: Telegram refused the audio group
    // ("failed to send message #1 ... Wrong file identifier/HTTP URL specified") every time.
    const chat = 112;
    const files = [await keep("07-long.ogg", OGG_OPUS), await keep("05-version-date.ogg", OGG_OPUS)];
    const callsBefore = fake.calls.length;
    await sendCardFiles(chat, files);
    const groups = fake.calls.slice(callsBefore).filter((c) => c.method === "sendMediaGroup");
    expect(groups.map((c) => (JSON.parse(String(c.body.media)) as Array<{ type: string }>).map((m) => m.type)))
      .toEqual([["document", "document"]]);
    expect(groups.every((c) => c.failed === undefined)).toBe(true);
    const sent = fake.sent(chat).slice(1);
    expect(sent.map((m) => m.file?.method)).toEqual(["sendDocument", "sendDocument"]);
    expect(sent.map((m) => m.file?.filename)).toEqual(["07-long.ogg", "05-version-date.ogg"]);
    expect(sent[0]!.file!.album).toBe(sent[1]!.file!.album!);
  });

  it("split more than ten files into groups of ten at most", async () => {
    const twelve = await Promise.all(Array.from({ length: 12 }, (_, i) => keep(`n${i}.pdf`, Buffer.from(`%PDF-1.7 ${i}`))));
    const chat = 110;
    await sendCardFiles(chat, twelve);
    const sent = fake.sent(chat).slice(1);
    expect(sent.map((m) => m.file?.filename)).toEqual(twelve.map((f) => f.name));
    const albums = sent.map((m) => m.file?.album);
    expect(albums.slice(0, 10).every((a) => a !== undefined && a === albums[0])).toBe(true);
    expect(albums.slice(10).every((a) => a !== undefined && a === albums[10] && a !== albums[0])).toBe(true);
  });

  it("name every file Telegram cannot take in one message, with no link of its own", async () => {
    const chat = 102;
    const big = { ...(await keep("render.mov", Buffer.concat([MP4, Buffer.from("x")]))), size: 120 * MB };
    const archive = { ...(await keep("assets.zip", Buffer.from("PK zip"))), size: 300 * MB };
    await sendCardFiles(chat, [big, archive], { canCompress: () => false });
    const after = fake.sent(chat).slice(1);
    expect(after).toHaveLength(1);
    expect(after[0]!.text).toContain("These 2 files are too large to send here");
    expect(after[0]!.text).toContain("render.mov (120.0 MB): it is over Telegram's 50 MB limit for bots, and ffmpeg is not installed");
    expect(after[0]!.text).toContain("assets.zip (300.0 MB)");
    expect(after[0]!.text).toContain("Tap its name on the card above");
    expect(after[0]!.html ?? "").not.toContain("href=");
    expect(fake.calls.some((c) => c.method === "sendDocument" && String(c.body.chat_id) === String(chat))).toBe(false);
  });

  it("compress an oversized video once, without holding up the card's other files, and say what it was compressed from", async () => {
    const [chatA, chatB] = [103, 104];
    const big = { ...(await keep("long.mov", Buffer.concat([MP4, Buffer.from("x")]))), size: 83 * MB };
    const note = await keep("note.pdf", Buffer.from("%PDF-1.7 note"));
    let compressions = 0;
    let finish: () => void = () => {};
    const gate = new Promise<void>((r) => { finish = r; });
    const compress = async (_input: string, output: string) => {
      compressions++;
      await gate;
      await writeFile(output, Buffer.concat([MP4, Buffer.alloc(2048)]));
      return { ok: true as const, size: 2048 + MP4.length };
    };
    const queue = newQueue();
    const deps = { replyTo: () => 9, viewLink, canCompress: () => true, compress };
    const readies: Array<Promise<unknown>> = [];
    for (const chat of [chatA, chatB]) {
      for (const { task, ready } of cardFileSends(String(chat), cardWith([big, note]), deps)) {
        if (ready) readies.push(ready.then(() => queue.enqueue(String(chat), task)));
        else queue.enqueue(String(chat), task);
      }
    }
    // The PDF goes while ffmpeg works.
    await fake.waitFor(() => fake.sent(chatA).some((m) => m.file?.filename === "note.pdf"));
    expect(fake.sent(chatA).some((m) => m.file?.filename === "long.mp4")).toBe(false);
    finish();
    await Promise.all(readies);
    await queue.whenIdle();
    expect(compressions).toBe(1);
    for (const chat of [chatA, chatB]) {
      const copy = fake.sent(chat).find((m) => m.file?.filename === "long.mp4");
      expect(copy?.file).toMatchObject({ method: "sendDocument" });
      expect(copy?.text).toContain("1/2. long.mov");
      expect(copy?.text).toContain("compressed from 83.0 MB");
    }
  });

  it("say why when a video could not be compressed", async () => {
    const chat = 105;
    const big = { ...(await keep("huge.mp4", Buffer.concat([MP4, Buffer.from("x")]))), size: 900 * MB };
    await sendCardFiles(chat, [big], {
      canCompress: () => true,
      compress: async () => ({ ok: false as const, why: "the video is too long to fit in 50 MB at a watchable quality" }),
    });
    expect(fake.lastText(chat)).toContain("could not be made smaller: the video is too long");
  });

  it("send a group whose upload may have arrived once more, never more; the other groups are tasks of their own", async () => {
    const files = [await keep("one.pdf", Buffer.from("%PDF-1.7 a")), await keep("two.pdf", Buffer.from("%PDF-1.7 b")), await keep("song.mp3", MP3), await keep("tune.mp3", MP3)];
    const sends = cardFileSends("106", cardWith(files), { replyTo: () => undefined });
    expect(sends).toHaveLength(2);
    const calls: string[] = [];
    const timedOut = { ok: false as const, errorCode: null, description: "timed out", maybeSent: true as const };
    const stub = {
      sendMediaGroup: async (_chat: string, items: Array<{ as: string }>) => {
        calls.push(items[0]!.as);
        return items[0]!.as === "audio" ? timedOut : { ok: true as const, result: [] };
      },
    };
    const c = stub as unknown as TelegramBotClient;
    const [docs, audio] = sends.map((s) => s.task);
    expect(await docs!.run(c)).toEqual({ kind: "done" });
    expect(await audio!.run(c)).toEqual({ kind: "retry", afterMs: MAYBE_SENT_RESEND_MS, why: "timed out" });
    expect((await audio!.run(c)).kind).toBe("failed");
    // The document group once; the audio group twice (the one resend); nothing a third time.
    expect(calls).toEqual(["document", "audio", "audio"]);
  });

  it("send nothing more to a chat that stopped receiving after the first group", async () => {
    const chat = 111;
    const files = [await keep("p1.pdf", Buffer.from("%PDF-1.7 p1")), await keep("p2.pdf", Buffer.from("%PDF-1.7 p2")), await keep("s1.mp3", MP3), await keep("s2.mp3", MP3)];
    let allowed = true;
    const queue = new AssistantTelegramSendQueue(client, { canSend: () => allowed, scaleDelay: () => 1 });
    const before = fake.calls.length;
    const sends = cardFileSends(String(chat), cardWith(files), { replyTo: () => undefined });
    // The chat is disconnected as soon as the first group has gone.
    const first = sends[0]!.task;
    queue.enqueue(String(chat), { ...first, run: async (c) => { const out = await first.run(c); allowed = false; return out; } });
    for (const { task } of sends.slice(1)) queue.enqueue(String(chat), task);
    await queue.whenIdle();
    expect(fake.calls.slice(before).filter((c) => c.method === "sendMediaGroup")).toHaveLength(1);
    expect(fake.sent(chat).map((m) => m.file?.method)).toEqual(["sendDocument", "sendDocument"]);
  });

  it("refuse an upload over the Bot API's limit before sending anything", async () => {
    const before = fake.calls.length;
    const res = await client.sendFile(107, { method: "sendDocument", bytes: new Uint8Array(MAX_TELEGRAM_UPLOAD_BYTES + 1), filename: "x.bin", mime: "application/octet-stream" });
    expect(res.ok).toBe(false);
    const mixed = await client.sendMediaGroup(107, [
      { as: "audio", bytes: new Uint8Array(4), filename: "a.mp3", mime: "audio/mpeg" },
      { as: "document", bytes: new Uint8Array(4), filename: "b.pdf", mime: "application/pdf" },
    ]);
    expect(mixed.ok).toBe(false);
    expect(fake.calls.length).toBe(before);
  });
});

describe("the card's own text", () => {
  const files: CardFile[] = [
    { id: "a".repeat(32), name: "clip.mp4", size: 27 * MB, kind: "video", mime: "video/mp4", sha256: "" },
    { id: "b".repeat(32), name: "render.mov", size: 83 * MB, kind: "video", mime: "video/quicktime", sha256: "" },
    { id: "c".repeat(32), name: "assets.zip", size: 300 * MB, kind: "other", mime: "application/octet-stream", sha256: "" },
  ];
  const card = { kind: "done", projectName: "api", provenance: null, title: "Clip ready", body: "", payload: { files }, okOffered: false };

  it("lists its files, each linked to the PPM page that plays the original", () => {
    const { html } = formatManagerCard({ ...card, fileLinkBase: BASE } as never, "full");
    expect(html).toContain("3 files: tap a name to watch the original in PPM. Copies follow this card.");
    expect(html).toContain(`📎 <a href="${viewLink("a".repeat(32))}">clip.mp4</a> · 27.0 MB`);
    expect(html).toContain("render.mov</a> · 83.0 MB <i>(over Telegram's 50 MB limit: a compressed copy follows if PPM can make one; the original is in PPM)</i>");
    expect(html).toContain("assets.zip</a> · 300.0 MB <i>(over Telegram's 50 MB limit: open it in PPM)</i>");
  });

  it("names them without links when PPM has no address, and not at all for a title-only project", () => {
    expect(formatManagerCard(card as never, "full").html).toContain("📎 clip.mp4 · 27.0 MB");
    expect(formatManagerCard({ ...card, fileLinkBase: BASE } as never, "title").html).not.toContain("clip.mp4");
  });
});
