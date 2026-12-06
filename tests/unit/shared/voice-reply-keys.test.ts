import { describe, expect, it } from "bun:test";
import {
  answerTextHash, voiceReplyKeyForText, voiceReplyKeysOf,
} from "../../../src/shared/voice-reply-events.ts";

describe("voice reply keys", () => {
  it("finds the same reply for the answer as streamed and as the chat joins it", () => {
    // Server: the stream's text pieces run together. Chat: one message per segment, joined by a blank line.
    const streamed = "Dạ anh, em đã kiểm xong.Còn một việc nữa:\n- đăng nhập Claude";
    const onScreen = "Dạ anh, em đã kiểm xong.\n\nCòn một việc nữa:\n\n- đăng nhập Claude";
    expect(answerTextHash(streamed)).toBe(answerTextHash(onScreen));
    expect(voiceReplyKeyForText(streamed)).toBe(voiceReplyKeyForText(onScreen));
  });

  it("tells different answers apart, accents included", () => {
    expect(answerTextHash("Dạ anh")).not.toBe(answerTextHash("Da anh"));
    expect(answerTextHash("em xong rồi")).not.toBe(answerTextHash("em xong rồi."));
  });

  it("treats composed and decomposed Vietnamese letters as one text", () => {
    expect(answerTextHash("rồi".normalize("NFD"))).toBe(answerTextHash("rồi".normalize("NFC")));
  });

  it("lists the most specific key first and always the text key", () => {
    expect(voiceReplyKeysOf({ text: "Xong.", voicePath: "/p/uploads/a-voice.ogg", turnId: "t1" }))
      .toEqual(["voice:/p/uploads/a-voice.ogg", "turn:t1", voiceReplyKeyForText("Xong.")]);
    expect(voiceReplyKeysOf({ text: "Xong." })).toEqual([voiceReplyKeyForText("Xong.")]);
    expect(voiceReplyKeysOf({ text: "  " })).toEqual([]);
  });
});
