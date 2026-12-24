/**
 * ppm/319: in the "Claude Code" look a sentence Claude writes for the user before a tool call stands
 * outside its thinking, marked "summary", and reasoning reads "Thought for Ns". The server marks the
 * blocks (`end`, with `narration` and `ms` when known): on the event itself from history, and with an
 * empty event that closes the streamed text while a turn runs. "Blocks" stays as it was.
 */
import { afterAll, afterEach, beforeEach, describe, expect, it } from "bun:test";
import type { ReactNode } from "react";
import { click, installDom, mount, uninstallDom, type Mounted } from "./helpers/react-dom";
import type { ChatEvent } from "../../src/types/chat";

installDom();
afterAll(uninstallDom);
const { InterleavedEvents } = await import("../../src/web/components/chat/message-events");
const { useSettingsStore } = await import("../../src/web/stores/settings-store");
const { useChatViewMode } = await import("../../src/web/stores/chat-view-mode-store");
const { forgetToolChoices } = await import("../../src/web/lib/tool-choices");
const { ToolCard } = await import("../../src/web/components/chat/tool-cards");
const { GroupTranscriptMessages } = await import("../../src/web/components/group-chat/group-transcript-messages");

const realStyle = useSettingsStore.getState().shellCommandStyle;
const realViewMode = useChatViewMode.getState().mode;
let view: Mounted | null = null;
beforeEach(() => {
  useSettingsStore.setState({ shellCommandStyle: "terminal" });
  useChatViewMode.setState({ mode: "normal" });
});
afterEach(async () => {
  await view?.unmount();
  view = null;
  forgetToolChoices();
  useSettingsStore.setState({ shellCommandStyle: realStyle });
  useChatViewMode.setState({ mode: realViewMode });
});

type Flags = { end?: boolean; narration?: boolean; ms?: number };
const delta = (content: string, flags: Flags = {}) => ({ type: "thinking", content, ...flags }) as ChatEvent;
/** A whole block, as history has it. */
const block = (content: string, flags: Flags = {}) => delta(content, { end: true, ...flags });
/** The empty event that closes the text streamed just before it. */
const mark = (flags: Flags = {}) => block("", flags);
const tool = { type: "tool_use", tool: "Read", toolUseId: "c1", input: { file_path: "/x/a.ts" } } as ChatEvent;

const REASON = "weighing two ways";
const SAY = "I will run the check now.";

const show = async (events: ChatEvent[], isStreaming = false) => {
  await view?.unmount();
  view = await mount(<InterleavedEvents events={events} isStreaming={isStreaming} />);
};
const text = () => view!.container.textContent ?? "";
const button = (label: RegExp) => [...view!.container.querySelectorAll("button")].find((b) => label.test(b.textContent ?? ""));
const thoughtRows = () => [...view!.container.querySelectorAll("[data-thinking-block]")];
/** The sentences drawn outside the thinking; their "· summary" is drawn by the stylesheet. */
const sentences = () => [...view!.container.querySelectorAll("[data-narration]")].map((n) => n.textContent);

describe("the Claude Code look", () => {
  it("shows the sentence outside the thinking, marked summary", async () => {
    await show([block(REASON, { ms: 2400 }), block(SAY, { narration: true, ms: 1 }), tool]);
    expect(sentences()).toEqual([SAY]);
    expect(text()).not.toContain(REASON);
    expect(text()).toContain("Thought for 2s");
    expect(thoughtRows()).toHaveLength(1);
    // Above its call, below the thinking.
    expect(text().indexOf("Thought for 2s")).toBeLessThan(text().indexOf(SAY));
    expect(text().indexOf(SAY)).toBeLessThan(text().indexOf("a.ts"));
  });

  it("labels that sentence summary from the stylesheet, outside its copyable text", async () => {
    const css = await Bun.file(new URL("../../src/web/styles/globals.css", import.meta.url)).text();
    expect(css).toMatch(/\[data-narration\] \.markdown-content > p:last-child::after,[^{]*\{\s*content: " · summary";/);
  });

  it("opens the thinking on a press, and keeps it open in the Thinking view mode", async () => {
    await show([block(REASON, { ms: 2400 })]);
    await click(button(/Thought for 2s/)!);
    expect(text()).toContain(REASON);
    forgetToolChoices();
    useChatViewMode.setState({ mode: "thinking" });
    await show([delta(REASON)], true);
    expect(text()).toContain(REASON);
  });

  it("says Thinking… while a block streams, and keeps its text back until its kind is known", async () => {
    const streamed = [delta("I will run "), delta("the check now.")];
    await show(streamed, true);
    expect(text()).toContain("Thinking…");
    expect(text()).not.toContain(SAY);
    await show([...streamed, mark({ narration: true, ms: 1 })], true);
    expect(sentences()).toEqual([SAY]);
    expect(thoughtRows()).toHaveLength(0);
    expect(text()).not.toContain("Thinking…");
  });

  it("says how long a block took once it has ended, though the turn still runs", async () => {
    await show([delta(REASON), mark({ ms: 2400 })], true);
    expect(text()).toContain("Thought for 2s");
    expect(text()).not.toContain("Thinking…");
  });

  it("never shows the thinking a streamed sentence follows, with or without a duration", async () => {
    for (const reasoned of [mark({ ms: 2400 }), mark()]) {
      await show([delta(REASON), reasoned, delta(SAY), mark({ narration: true }), tool]);
      expect(text()).toContain(SAY);
      expect(text()).not.toContain(REASON);
      expect(thoughtRows()).toHaveLength(1);
    }
  });

  it("never shows thinking that history's sentence follows", async () => {
    // A block still open (its mark never came) and then a whole one.
    await show([delta(REASON), block(SAY, { narration: true }), tool]);
    expect(text()).toContain(SAY);
    expect(text()).not.toContain(REASON);
  });

  it("draws nothing for a mark with nothing open", async () => {
    await show([mark({ narration: true }), tool, mark({ ms: 900 })]);
    expect(thoughtRows()).toHaveLength(0);
    expect(sentences()).toEqual([]);
  });

  it("gives each block its own row, and rounds a short one up to 1s", async () => {
    await show([block("one", { ms: 2400 }), block("two", { ms: 20 })]);
    expect(thoughtRows().map((r) => r.textContent)).toEqual(["Thought for 2s", "Thought for 1s"]);
  });

  it("invents no number when a duration is missing", async () => {
    for (const events of [
      // Codex and Antigravity send no mark at all, nor does a block cut off by Stop.
      [delta(REASON)],
      // An older Claude Code saved no duration.
      [block(REASON)],
    ]) {
      await show(events);
      expect(text()).toContain("Thought");
      expect(text()).not.toContain("Thought for");
      expect(text()).not.toContain("Thinking");
    }
  });
});

describe("where the look stays as it was", () => {
  const marked = [block(REASON, { ms: 2400 }), block(SAY, { narration: true, ms: 1 }), tool];
  const streamed = [delta(REASON), mark({ ms: 2400 }), delta(SAY), mark({ narration: true, ms: 1 }), tool];
  const plain = [delta(REASON), delta(SAY), tool];
  const html = async (node: ReactNode) => {
    await view?.unmount();
    forgetToolChoices();
    view = await mount(node);
    // Open every block: a closed one hides what it holds.
    for (const row of thoughtRows()) await click(row.querySelector("button"));
    return view.container.innerHTML;
  };

  it("draws Blocks the same whatever the server marked", async () => {
    useSettingsStore.setState({ shellCommandStyle: "card" });
    const before = await html(<InterleavedEvents events={plain} isStreaming={false} />);
    expect(await html(<InterleavedEvents events={marked} isStreaming={false} />)).toBe(before);
    expect(await html(<InterleavedEvents events={streamed} isStreaming={false} />)).toBe(before);
  });

  it("draws an agent's card and a group chat's transcript the same", async () => {
    const card = (children: ChatEvent[]) => <ToolCard completed tool={{ type: "tool_use", tool: "Agent", toolUseId: "a1", input: { description: "look", prompt: "p" }, children } as ChatEvent} />;
    const transcript = (events: ChatEvent[]) => <GroupTranscriptMessages messages={[{ id: "m", role: "assistant", content: "", events, timestamp: "2026-12-24T00:00:00Z" }]} />;
    for (const draw of [card, transcript]) {
      const before = await html(draw(plain));
      expect(await html(draw(marked))).toBe(before);
      expect(await html(draw(streamed))).toBe(before);
    }
  });
});
