import { afterEach, describe, expect, it } from "bun:test";
import "../../../test-setup.ts";
import { configService } from "../../../../src/services/config.service.ts";
import { readVoiceReplySettings, updateVoiceReplySettings } from "../../../../src/services/voice-reply/voice-reply-settings.ts";

afterEach(() => {
  updateVoiceReplySettings({ enabled: false, when: "voice", speed: 1 });
});

describe("voice reply settings across a restart", () => {
  it("are read back from the database when the server starts again", () => {
    updateVoiceReplySettings({ enabled: true, when: "always", speed: 1.2, sid: 3, quality: "fast" });
    // A restart: the config is assembled from the stored rows again. Before `voice_reply` was in
    // DEFAULT_CONFIG its row was skipped, so every restart turned Auto-listen off, set the speed
    // back to 1 and "after every message" back to "after a voice message".
    configService.load();
    expect(readVoiceReplySettings()).toEqual({ enabled: true, when: "always", speed: 1.2, sid: 3, quality: "fast" });
  });

  it("start as not chosen on an install that never saved them", () => {
    configService.set("voice_reply", { when: "voice", sid: 0, speed: 1, quality: "high" });
    configService.load();
    expect(readVoiceReplySettings().enabled).toBeUndefined();
  });
});
