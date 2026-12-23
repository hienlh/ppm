/**
 * Listen with the browser's voice on a device that has no voice able to read (ppm/211): the browser only says
 * "synthesis-failed", once per sentence. The page shows one plain message that names Settings → Voice Input and
 * opens it, and keeps the browser's own word for any other error.
 */
import { afterAll, afterEach, beforeEach, describe, expect, it, spyOn } from "bun:test";
import { createElement } from "react";
import { installDom, uninstallDom, mount, click, type Mounted } from "./helpers/react-dom.tsx";

installDom();
afterAll(uninstallDom);

const { toast } = await import("sonner");
const { api } = await import("../../src/web/lib/api-client");
const settings = await import("../../src/web/components/settings/open-settings");
const { voiceEngineChanged } = await import("../../src/web/lib/voice-reply-client");
const { stopVoiceReply } = await import("../../src/web/lib/voice-reply-store");
const { ListenButton } = await import("../../src/web/components/chat/message-listen-button");
const { act } = await import("react");

type Utterance = { text: string; onend?: () => void; onerror?: (e: { error: string }) => void };
const g = globalThis as unknown as Record<string, unknown>;
const w = window as unknown as Record<string, unknown>;
let refuse = "synthesis-failed";
let saved: unknown[] = [];
let view: Mounted | null = null;
const spies: Array<{ mockRestore(): void }> = [];
const shown: Array<{ title: string; options: Record<string, any> }> = [];
const opened: unknown[] = [];

beforeEach(() => {
  shown.length = 0;
  opened.length = 0;
  saved = [g.SpeechSynthesisUtterance, w.SpeechSynthesisUtterance, w.speechSynthesis];
  g.SpeechSynthesisUtterance = w.SpeechSynthesisUtterance = class { constructor(public text: string) {} };
  w.speechSynthesis = {
    speaking: false, pending: false, paused: false,
    getVoices: () => [{ lang: "xx", name: "none", voiceURI: "none" }],
    speak: (u: Utterance) => queueMicrotask(() => u.onerror?.({ error: refuse })),
    cancel: () => {}, resume: () => {},
  };
  voiceEngineChanged();
  spies.push(spyOn(api, "get").mockImplementation((async () => ({ installed: false, settings: { engine: "browser", enabled: false, speed: 1 } })) as never));
  spies.push(spyOn(toast, "error").mockImplementation(((title: string, options: Record<string, any>) => { shown.push({ title, options }); return "t"; }) as never));
  spies.push(spyOn(settings, "openSettings").mockImplementation(((category?: unknown) => { opened.push(category); }) as never));
});
afterEach(async () => {
  stopVoiceReply();
  await view?.unmount();
  view = null;
  for (const s of spies.splice(0)) s.mockRestore();
  [g.SpeechSynthesisUtterance, w.SpeechSynthesisUtterance, w.speechSynthesis] = saved;
  voiceEngineChanged();
});

async function listen(): Promise<void> {
  view = await mount(createElement(ListenButton, { target: { sessionId: "s-211", text: "First sentence. Second sentence." } }));
  await act(async () => { await new Promise((r) => setTimeout(r, 0)); });
  await click(view.container.querySelector("button") as HTMLButtonElement);
  await act(async () => { await new Promise((r) => setTimeout(r, 10)); });
}

describe("Listen on a device with no voice that can read", () => {
  it("says so once, names Settings → Voice Input and opens it", async () => {
    refuse = "synthesis-failed";
    await listen();
    expect(shown.length).toBeGreaterThan(0);
    // One toast however many sentences were refused: sonner replaces a toast with the same id.
    expect(new Set(shown.map((t) => t.options.id)).size).toBe(1);
    expect(shown[0]!.options.id).toBeDefined();
    expect(shown[0]!.options.description).toContain("Settings → Voice Input");
    expect(shown[0]!.options.description).not.toContain("synthesis-failed");
    shown[0]!.options.action.onClick();
    expect(opened).toEqual(["voice"]);
  });

  it("keeps the browser's own word for another error", async () => {
    refuse = "audio-busy";
    await listen();
    expect(shown[0]!.options.description).toBe("audio-busy");
    expect(shown[0]!.options.action).toBeUndefined();
  });
});
