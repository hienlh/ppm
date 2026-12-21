/**
 * What a report card plays inline: which files get an audio player, which videos play on the card,
 * what type the first bytes of an audio file say, and which clip follows when one ends.
 */
import { describe, expect, it } from "bun:test";
import {
  CARD_AUDIO_PREVIEW_MAX_BYTES, CARD_VIDEO_INLINE_MAX_BYTES, cardAudioPlan, cardVideoInline, formatClock, nextAudioId, sniffAudioMime,
} from "../../src/web/lib/card-file-media";

const bytes = (...v: number[]) => new Uint8Array(v);
const text = (s: string) => Uint8Array.from(s, (c) => c.charCodeAt(0));
const file = (name: string, kind: "image" | "video" | "pdf" | "other" = "other", size = 1000, id = name) => ({ id, name, kind, size });

describe("cardAudioPlan", () => {
  it.each(["a.wav", "a.mp3", "a.m4a", "a.ogg", "TRIAL.WAV", "dir/clip.Mp3"])("plays %s", (name) => {
    expect(cardAudioPlan(file(name))).toEqual({ play: true });
  });
  it("gives other files no player", () => {
    for (const name of ["a.txt", "a.pdf", "wav", ".wav", "a.wav.txt", "a.flac"]) expect(cardAudioPlan(file(name))).toEqual({ play: false, tooLarge: false });
  });
  it("leaves a real picture, PDF or video alone even with an audio name", () => {
    expect(cardAudioPlan(file("a.wav", "image")).play).toBe(false);
    expect(cardAudioPlan(file("a.mp3", "pdf")).play).toBe(false);
    expect(cardAudioPlan(file("a.mp3", "video")).play).toBe(false);
  });
  it("plays an .m4a the server sniffed as an MP4 video", () => {
    expect(cardAudioPlan(file("voice.m4a", "video"))).toEqual({ play: true });
  });
  it("is Download only above the cap, and says why", () => {
    expect(cardAudioPlan(file("a.wav", "other", CARD_AUDIO_PREVIEW_MAX_BYTES))).toEqual({ play: true });
    expect(cardAudioPlan(file("a.wav", "other", CARD_AUDIO_PREVIEW_MAX_BYTES + 1))).toEqual({ play: false, tooLarge: true });
  });
});

describe("cardVideoInline", () => {
  it("plays videos up to the cap on the card", () => {
    expect(cardVideoInline({ kind: "video", size: 5_000_000 })).toBe(true);
    expect(cardVideoInline({ kind: "video", size: CARD_VIDEO_INLINE_MAX_BYTES })).toBe(true);
    expect(cardVideoInline({ kind: "video", size: CARD_VIDEO_INLINE_MAX_BYTES + 1 })).toBe(false);
  });
  it("is for videos only", () => {
    expect(cardVideoInline({ kind: "image", size: 10 })).toBe(false);
    expect(cardVideoInline({ kind: "other", size: 10 })).toBe(false);
  });
});

describe("sniffAudioMime", () => {
  it("reads WAV, Ogg, MP3 (ID3 tag or frame sync) and the MP4 audio box", () => {
    expect(sniffAudioMime(text("RIFF\0\0\0\0WAVEfmt "))).toBe("audio/wav");
    expect(sniffAudioMime(text("OggS\0\x02\0\0\0\0\0\0"))).toBe("audio/ogg");
    expect(sniffAudioMime(text("ID3\x04\0\0\0\0\0\0\0\0"))).toBe("audio/mpeg");
    expect(sniffAudioMime(bytes(0xff, 0xfb, 0x90, 0x44, 0, 0, 0, 0, 0, 0, 0, 0))).toBe("audio/mpeg");
    expect(sniffAudioMime(text("\0\0\0\x20ftypM4A \0\0\0\0"))).toBe("audio/mp4");
  });
  it("says nothing for what is not audio, whatever the name was", () => {
    expect(sniffAudioMime(text("<!doctype html><html>"))).toBeNull();
    expect(sniffAudioMime(text("RIFF\0\0\0\0WEBPVP8 "))).toBeNull();
    expect(sniffAudioMime(bytes(0xff, 0xf1, 0x50, 0x80, 0, 0, 0, 0, 0, 0, 0, 0))).toBeNull(); // AAC ADTS: layer bits 00
    expect(sniffAudioMime(bytes(0xff, 0xe9, 0x90, 0x44, 0, 0, 0, 0, 0, 0, 0, 0))).toBeNull(); // reserved MPEG version
    expect(sniffAudioMime(new Uint8Array(0))).toBeNull();
    expect(sniffAudioMime(bytes(0xff))).toBeNull();
  });
});

describe("formatClock", () => {
  it("shows minutes and seconds, hours when there are any", () => {
    expect(formatClock(0)).toBe("0:00");
    expect(formatClock(7.9)).toBe("0:07");
    expect(formatClock(65)).toBe("1:05");
    expect(formatClock(3729)).toBe("1:02:09");
  });
  it("shows a placeholder while the length is unknown", () => {
    for (const v of [NaN, Infinity, -1]) expect(formatClock(v)).toBe("--:--");
  });
});

describe("nextAudioId", () => {
  const files = [file("a.wav", "other", 10, "A"), file("notes.md", "other", 10, "N"), file("b.mp3", "other", 10, "B"), file("c.png", "image", 10, "C")];
  it("moves to the next audio file, skipping what is not audio", () => {
    expect(nextAudioId(files, "A")).toBe("B");
  });
  it("stops after the last one", () => {
    expect(nextAudioId(files, "B")).toBeNull();
    expect(nextAudioId(files, "C")).toBeNull();
  });
  it("is null for an id the card does not carry", () => {
    expect(nextAudioId(files, "Z")).toBeNull();
  });
});
