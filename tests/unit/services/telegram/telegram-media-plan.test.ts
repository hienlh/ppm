/**
 * Which call carries each file, and how files are split into the groups Telegram accepts: picture
 * sizes read from the bytes, the photo-or-document rule, audio read from the bytes, and the group
 * rules (one family per group, ten at most, 50 MB at most).
 */
import { describe, expect, it } from "bun:test";
import { pictureSendAs, pictureSize, telegramAudio } from "../../../../src/services/telegram/telegram-media-kind.ts";
import { MEDIA_GROUP_MAX_BYTES, groupTelegramMedia, type TelegramMediaAs } from "../../../../src/services/telegram/telegram-media-groups.ts";

const MB = 1024 * 1024;

function pngHead(w: number, h: number): Uint8Array {
  const b = new Uint8Array(33);
  b.set([0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0, 0, 0, 13, 0x49, 0x48, 0x44, 0x52]);
  new DataView(b.buffer).setUint32(16, w);
  new DataView(b.buffer).setUint32(20, h);
  return b;
}

function jpegHead(w: number, h: number): Uint8Array {
  // SOI, an APP0 segment of 16 bytes, then SOF0 with height and width.
  const app0 = [0xff, 0xe0, 0, 16, ...new Array(14).fill(0)];
  const sof = [0xff, 0xc0, 0, 17, 8, h >> 8, h & 0xff, w >> 8, w & 0xff, 3, ...new Array(9).fill(0)];
  return new Uint8Array([0xff, 0xd8, ...app0, ...sof]);
}

const ascii = (s: string) => [...s].map((c) => c.charCodeAt(0));

describe("picture sizes from the bytes", () => {
  it("reads PNG, JPEG, GIF and WebP", () => {
    expect(pictureSize(pngHead(1280, 4000))).toEqual({ width: 1280, height: 4000 });
    expect(pictureSize(jpegHead(4032, 3024))).toEqual({ width: 4032, height: 3024 });
    expect(pictureSize(new Uint8Array([...ascii("GIF89a"), 0x40, 0x01, 0xf0, 0x00]))).toEqual({ width: 320, height: 240 });
    const vp8x = new Uint8Array(30);
    vp8x.set([...ascii("RIFF"), 0, 0, 0, 0, ...ascii("WEBP"), ...ascii("VP8X")]);
    vp8x.set([0x7f, 0x07, 0x00, 0xff, 0x04, 0x00], 24); // 1920 - 1, 1280 - 1
    expect(pictureSize(vp8x)).toEqual({ width: 1920, height: 1280 });
  });

  it("answers null when the bytes do not say", () => {
    expect(pictureSize(new Uint8Array(64).fill(1))).toBeNull();
    expect(pictureSize(new Uint8Array([0xff, 0xd8, 0xff]))).toBeNull();
  });
});

describe("photo or document", () => {
  it("sends a picture Telegram would not shrink as a photo", () => {
    expect(pictureSendAs({ width: 1280, height: 900 }, 300_000)).toBe("photo");
    expect(pictureSendAs({ width: 800, height: 1280 }, 300_000)).toBe("photo");
  });

  it("sends a very tall or very wide picture as a document, however small", () => {
    // The eVisa page: a full-page screenshot.
    expect(pictureSendAs({ width: 1280, height: 4000 }, 900_000)).toBe("document");
    expect(pictureSendAs({ width: 400, height: 1000 }, 50_000)).toBe("document");
    expect(pictureSendAs({ width: 1000, height: 390 }, 50_000)).toBe("document");
    expect(pictureSendAs({ width: 400, height: 999 }, 50_000)).toBe("photo");
  });

  it("sends a picture Telegram would shrink (a side over 1280 px, so also over 2560 px) as a document", () => {
    expect(pictureSendAs({ width: 1281, height: 900 }, 300_000)).toBe("document");
    expect(pictureSendAs({ width: 3000, height: 2000 }, 2 * MB)).toBe("document");
  });

  it("sends a picture over 10 MB, or of unknown size, as a document", () => {
    expect(pictureSendAs({ width: 1000, height: 800 }, 10 * MB + 1)).toBe("document");
    expect(pictureSendAs(null, 1000)).toBe("document");
  });
});

describe("audio from the bytes", () => {
  it("knows MP3 and M4A, the formats Telegram plays as audio", () => {
    expect(telegramAudio(new Uint8Array([...ascii("ID3"), 4, 0]))).toEqual({ mime: "audio/mpeg" });
    expect(telegramAudio(new Uint8Array([0xff, 0xfb, 0x90, 0x64]))).toEqual({ mime: "audio/mpeg" });
    expect(telegramAudio(new Uint8Array([0, 0, 0, 0x20, ...ascii("ftypM4A "), 0, 0, 0, 0]))).toEqual({ mime: "audio/mp4" });
  });

  it("leaves Ogg Opus/Vorbis, FLAC and WAV to go as documents, which Telegram does not group as audio", () => {
    const ogg = new Uint8Array(40);
    ogg.set(ascii("OggS"));
    ogg.set(ascii("OpusHead"), 28);
    expect(telegramAudio(ogg)).toBeNull();
    ogg.set([1, ...ascii("vorbis"), 0], 28);
    expect(telegramAudio(ogg)).toBeNull();
    expect(telegramAudio(new Uint8Array(ascii("fLaC")))).toBeNull();
    expect(telegramAudio(new Uint8Array([...ascii("RIFF"), 0, 0, 0, 0, ...ascii("WAVE")]))).toBeNull();
  });

  it("does not take a video, a picture, Theora or AAC-in-MP4 video for audio", () => {
    expect(telegramAudio(new Uint8Array([0, 0, 0, 0x18, ...ascii("ftypisom")]))).toBeNull();
    expect(telegramAudio(pngHead(10, 10))).toBeNull();
    const theora = new Uint8Array(40);
    theora.set(ascii("OggS"));
    theora.set([0x80, ...ascii("theora")], 28);
    expect(telegramAudio(theora)).toBeNull();
    expect(telegramAudio(new Uint8Array([...ascii("%PDF-1.7")]))).toBeNull();
  });
});

describe("groups Telegram accepts", () => {
  const item = (as: TelegramMediaAs, name: string, size = 1000) => ({ as, name, size });
  const names = (groups: Array<Array<{ name: string }>>) => groups.map((g) => g.map((i) => i.name));

  it("puts photos and videos in one album, documents in one group, audio in one group, in order of first appearance", () => {
    const groups = groupTelegramMedia([
      item("document", "brief.pdf"), item("photo", "a.png"), item("audio", "1.m4a"),
      item("video", "clip.mp4"), item("audio", "2.m4a"), item("document", "shot.png"),
    ]);
    expect(names(groups)).toEqual([["brief.pdf", "shot.png"], ["a.png", "clip.mp4"], ["1.m4a", "2.m4a"]]);
  });

  it("keeps six audio files in one group, and splits past ten", () => {
    expect(groupTelegramMedia(Array.from({ length: 6 }, (_, i) => item("audio", `${i}`)))).toHaveLength(1);
    const split = groupTelegramMedia(Array.from({ length: 23 }, (_, i) => item("document", `${i}`)));
    expect(split.map((g) => g.length)).toEqual([10, 10, 3]);
  });

  it("starts a new group before 20 MB in all, and sends a file larger than that alone", () => {
    const groups = groupTelegramMedia([
      item("document", "a", 12 * MB), item("document", "b", 8 * MB), item("document", "c", 1 * MB),
      item("document", "clip", 45 * MB), item("document", "d", 1 * MB),
    ]);
    expect(groups.every((g) => g.length === 1 || g.reduce((n, i) => n + i.size, 0) <= MEDIA_GROUP_MAX_BYTES)).toBe(true);
    expect(names(groups)).toEqual([["a", "b"], ["c"], ["clip"], ["d"]]);
  });
});
