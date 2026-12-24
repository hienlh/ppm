/**
 * Reading aloud with the browser's own voice (ppm/156): which voice, how an answer is cut into
 * utterances, Pause / Resume / Stop on a fake `speechSynthesis` (pausing must re-read the sentence
 * it was on: Android ignores `pause()`), and when Auto-listen reads with it.
 */
import { afterEach, beforeEach, describe, expect, it } from "bun:test";
import {
  answerLanguage, pickVoice, speakSentences, spokenSentences, voiceScore, voicesFor, type VoiceLike,
} from "../../src/web/lib/browser-voice.ts";

const v = (name: string, lang: string, extra: Partial<VoiceLike> = {}): VoiceLike => ({ name, lang, voiceURI: `${name}|${lang}`, ...extra });

const DESKTOP = [
  v("Microsoft An - Vietnamese (Vietnam)", "vi-VN"),
  v("Microsoft HoaiMy Online (Natural) - Vietnamese (Vietnam)", "vi-VN"),
  v("Google US English", "en-US"),
  v("Google UK English Female", "en-GB"),
  v("Microsoft Aria Online (Natural) - English (United States)", "en-US"),
  v("eSpeak English", "en", { default: true }),
  v("Google français", "fr-FR"),
];

describe("which voice reads", () => {
  it("takes the natural voice of the answer's language over the old system one", () => {
    expect(pickVoice(DESKTOP, "vi", "vi-VN")?.name).toBe("Microsoft HoaiMy Online (Natural) - Vietnamese (Vietnam)");
    expect(pickVoice(DESKTOP, "en", "en-US")?.name).toBe("Microsoft Aria Online (Natural) - English (United States)");
  });

  it("prefers the page's region among voices of the same kind", () => {
    const two = [v("Google US English", "en-US"), v("Google UK English Female", "en-GB")];
    expect(pickVoice(two, "en", "en-GB")?.lang).toBe("en-GB");
    expect(pickVoice(two, "en", "vi-VN")?.lang).toBe("en-US");
  });

  it("keeps this device's pick while it still has that voice, for that language only", () => {
    expect(pickVoice(DESKTOP, "vi", "", "Microsoft An - Vietnamese (Vietnam)|vi-VN")?.name).toBe("Microsoft An - Vietnamese (Vietnam)");
    expect(pickVoice(DESKTOP, "en", "", "Microsoft An - Vietnamese (Vietnam)|vi-VN")?.lang.startsWith("en")).toBe(true);
    expect(pickVoice(DESKTOP, "vi", "", "gone|vi-VN")?.name).toContain("HoaiMy");
  });

  it("has no voice for a language the device lacks, and lists only that language's voices", () => {
    expect(pickVoice([v("Google US English", "en-US")], "vi")).toBeNull();
    expect(voiceScore(v("Google français", "fr-FR"), "en")).toBeNull();
    expect(voiceScore(v("Android vi", "vi_VN"), "vi")).not.toBeNull();
    expect(voicesFor(DESKTOP, "vi").map((x) => x.lang)).toEqual(["vi-VN", "vi-VN"]);
    expect(voicesFor(DESKTOP, "en")[0]!.name).toContain("Aria");
  });

  it("reads Vietnamese by its letters, anything else as English", () => {
    expect(answerLanguage("Dạ anh, em đã sửa xong.")).toBe("vi");
    expect(answerLanguage("All done, the tests pass.")).toBe("en");
  });
});

describe("what is read", () => {
  it("is the whole answer stripped for speech, cut at sentence ends", () => {
    const md = "## Kết quả\nDạ anh, em đã sửa xong. Test chạy xanh!\n\n```ts\nconst x = 1;\n```\n| a | b |\n|---|---|\n- Còn một việc: xem lại `src/x.ts`.";
    expect(spokenSentences(md)).toEqual(["Kết quả", "Dạ anh, em đã sửa xong.", "Test chạy xanh!", "Còn một việc: xem lại ."]);
  });

  it("cuts a long sentence at a comma or a space, never past the limit", () => {
    const long = `${"một hai ba bốn năm, ".repeat(30)}xong.`;
    const parts = spokenSentences(long, 120);
    expect(parts.length).toBeGreaterThan(4);
    for (const p of parts) expect(p.length).toBeLessThanOrEqual(120);
    expect(parts.join(" ").replace(/\s+/g, " ")).toBe(long.trim().replace(/\s+/g, " "));
  });

  it("reads nothing from an answer that is only code", () => {
    expect(spokenSentences("```sh\nls -la\n```")).toEqual([]);
  });
});

/** A `speechSynthesis` that records what it was asked to say and ends each utterance on demand. */
class FakeSynth {
  said: string[] = [];
  queue: Array<{ text: string; onend?: () => void; onerror?: (e: { error: string }) => void; rate: number; lang: string }> = [];
  paused = false;
  speak(u: { text: string; onend?: () => void; onerror?: (e: { error: string }) => void; rate: number; lang: string }) {
    this.said.push(u.text);
    this.queue.push(u);
  }
  cancel() {
    const q = this.queue;
    this.queue = [];
    for (const u of q) u.onerror?.({ error: "interrupted" });
  }
  resume() { this.paused = false; }
  /** The utterance being read ends. */
  end() { const u = this.queue.shift(); u?.onend?.(); }
}

class FakeUtterance {
  voice: unknown = null;
  lang = "";
  rate = 1;
  volume = 1;
  onend?: () => void;
  onerror?: (e: { error: string }) => void;
  constructor(public text: string) {}
}

describe("reading, pausing and stopping", () => {
  const g = globalThis as Record<string, unknown>;
  let saved: unknown;
  beforeEach(() => { saved = g.SpeechSynthesisUtterance; g.SpeechSynthesisUtterance = FakeUtterance; });
  afterEach(() => { g.SpeechSynthesisUtterance = saved; });

  it("reads one sentence at a time, in order, at the voice reply speed", () => {
    const synth = new FakeSynth();
    let done = 0;
    speakSentences(["Một.", "Hai.", "Ba."], { voice: null, lang: "vi", rate: 1.2, onDone: () => done++ }, synth as unknown as SpeechSynthesis);
    expect(synth.said).toEqual(["Một."]);
    expect(synth.queue[0]!.rate).toBe(1.2);
    expect(synth.queue[0]!.lang).toBe("vi-VN");
    synth.end();
    synth.end();
    expect(synth.said).toEqual(["Một.", "Hai.", "Ba."]);
    expect(done).toBe(0);
    synth.end();
    expect(done).toBe(1);
  });

  it("pauses by cancelling and resumes by reading the interrupted sentence again", () => {
    const synth = new FakeSynth();
    let done = 0;
    const h = speakSentences(["Một.", "Hai.", "Ba."], { voice: null, lang: "vi", rate: 1, onDone: () => done++ }, synth as unknown as SpeechSynthesis);
    synth.end();
    h.pause();
    expect(synth.queue).toEqual([]);
    expect(synth.said).toEqual(["Một.", "Hai."]);
    h.resume();
    expect(synth.said).toEqual(["Một.", "Hai.", "Hai."]);
    synth.end();
    synth.end();
    expect(done).toBe(1);
  });

  it("stops for good: nothing more is read and the end is not reported", () => {
    const synth = new FakeSynth();
    let done = 0;
    const h = speakSentences(["Một.", "Hai."], { voice: null, lang: "vi", rate: 1, onDone: () => done++ }, synth as unknown as SpeechSynthesis);
    h.stop();
    h.resume();
    synth.end();
    expect(synth.said).toEqual(["Một."]);
    expect(done).toBe(0);
  });

  it("skips a sentence the browser refused and gives up when speech is not allowed at all", () => {
    const synth = new FakeSynth();
    const errors: string[] = [];
    let done = 0;
    speakSentences(["Một.", "Hai.", "Ba."], { voice: null, lang: "vi", rate: 1, onDone: () => done++, onError: (e) => errors.push(e) }, synth as unknown as SpeechSynthesis);
    synth.queue.shift()!.onerror!({ error: "synthesis-failed" });
    expect(synth.said).toEqual(["Một.", "Hai."]);
    synth.queue.shift()!.onerror!({ error: "not-allowed" });
    expect(synth.said).toEqual(["Một.", "Hai."]);
    expect(errors).toEqual(["synthesis-failed", "not-allowed"]);
    expect(done).toBe(1);
  });
});
