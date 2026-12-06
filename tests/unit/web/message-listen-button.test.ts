import { describe, expect, it } from "bun:test";
import { voicePathBefore } from "../../../src/web/components/chat/message-listen-button";
import { encodeVoicePart } from "../../../src/shared/voice-message";
import type { ChatMessage } from "../../../src/types/chat";

const msg = (role: ChatMessage["role"], content: string): ChatMessage => ({ id: `${role}-${content.length}-${Math.random()}`, role, content, timestamp: "" }) as ChatMessage;

describe("voicePathBefore", () => {
  const path = "/home/u/.ppm/uploads/ab12cd34-voice.webm";

  it("names the recording of the voice message an answer replies to, past its other segments", () => {
    const rows = [msg("user", encodeVoicePart({ path, durationSec: 3, transcript: "xem giúp anh" })), msg("assistant", "Dạ."), msg("assistant", "Xong rồi ạ.")];
    expect(voicePathBefore(rows, 2)).toBe(path);
  });

  it("names nothing for a typed message, or a path PPM did not store", () => {
    expect(voicePathBefore([msg("user", "gõ tay"), msg("assistant", "Dạ.")], 1)).toBeUndefined();
    const foreign = encodeVoicePart({ path: "/etc/passwd", durationSec: 3, transcript: "x" });
    expect(voicePathBefore([msg("user", foreign), msg("assistant", "Dạ.")], 1)).toBeUndefined();
  });
});
