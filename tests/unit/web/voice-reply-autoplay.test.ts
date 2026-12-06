import { describe, expect, it } from "bun:test";
import { autoListenReady, noteAutoListenOn, noteMessageSent, takeAutoplay, voiceEngineChanged } from "../../../src/web/lib/voice-reply-client";

describe("which tab an Auto-listen reply plays in", () => {
  it("plays the reply to a typed message sent from this tab, once", () => {
    // The trial: Auto-listen after every message, "Test" typed. Only a voice message used to mark
    // the tab, so the reply was made on the host and never played.
    noteMessageSent("typed-session", 1_000);
    expect(takeAutoplay("typed-session", 5_000)).toBe(true);
    expect(takeAutoplay("typed-session", 6_000)).toBe(false);
  });

  it("does not play in a tab that sent nothing, or ten minutes after it sent", () => {
    expect(takeAutoplay("never-sent", 1_000)).toBe(false);
    noteMessageSent("old", 0);
    expect(takeAutoplay("old", 11 * 60_000)).toBe(false);
  });
});

describe("when a Send or mic tap unlocks audio", () => {
  it("only once Auto-listen is known to be on, and again after Settings switches it", () => {
    voiceEngineChanged();
    expect(autoListenReady()).toBe(false);
    // A reply Auto-listen made arrived (it may have been switched on by the Assistant, not Settings).
    noteAutoListenOn();
    expect(autoListenReady()).toBe(true);
    voiceEngineChanged();
    expect(autoListenReady()).toBe(false);
  });
});
