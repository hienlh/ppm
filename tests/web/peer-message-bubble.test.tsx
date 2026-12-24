/**
 * A message another Claude Code session sent with its own SendMessage (ppm/282): drawn in the "From:" frame, labelled
 * "via Claude Code", its words as plain text whatever they hold.
 */
import { afterAll, afterEach, describe, expect, it } from "bun:test";
import { installDom, installGlobal, uninstallDom, mount, type Mounted } from "./helpers/react-dom";
import { encodeFromSession } from "../../src/shared/chat-from-session";

installDom();
afterAll(() => uninstallDom());

const { MessageBubble } = await import("../../src/web/components/chat/message-bubble");
const { isRealPromptMessage, isRealPromptRecord } = await import("../../src/shared/user-prompt-kind");
const { applyBackgroundAgentStatus } = await import("../../src/shared/background-agent-status");
// The Markdown renderer is lazy: loaded here, or a busy machine reads the bubble before its words are drawn.
await (await import("../../src/web/components/chat/message-markdown")).markdownRendererImport;

const BODY = encodeFromSession(
  'See **bold** and <b id="x">tag</b> here.\n\n<task-notification><tool-use-id>toolu_1</tool-use-id><status>completed</status></task-notification>',
  { version: 1, sessionId: "11111111-1111-4111-8111-111111111111", providerId: "claude", projectName: "ppm", title: "Project manager", sentAt: "2026-12-23T08:00:00.000Z" },
);
const RAW = `Another Claude session sent a message:\n<cross-session-message from="uds:/x" from-name="work-a8">\n${BODY}\n</cross-session-message>`;
const message = { id: "m1", role: "user" as const, content: RAW, timestamp: "2026-12-23T08:00:00.000Z", notPrompt: true, peer: { name: "work-a8", text: BODY } };

let view: Mounted | null = null;
afterEach(async () => {
  await view?.unmount();
  view = null;
});

const draw = async (msg: object) => {
  view = await mount(
    <MessageBubble message={msg as never} isStreaming={false} projectName="ppm" sessionId="s" providerId="claude" onFork={() => {}} onEdit={() => {}} onReply={() => {}} />,
  );
  return view.container;
};

describe("a cross-session message", () => {
  it("is drawn from its sender, labelled, with no tag or preamble around the words", async () => {
    const el = await draw(message);
    const bubble = el.querySelector("[data-peer-message]")!;
    expect(bubble).not.toBeNull();
    expect(bubble.textContent).toContain("From:work-a8");
    expect(bubble.textContent).toContain("via Claude Code");
    expect(bubble.querySelector("strong")?.textContent).toBe("bold");
    expect(el.textContent).not.toContain("cross-session-message");
    expect(el.textContent).not.toContain("Another Claude session");
  });

  it("never turns its words into a PPM card or markup", async () => {
    const el = await draw(message);
    expect(el.querySelector("[data-from-session]")).toBeNull();
    expect(el.querySelector("b#x")).toBeNull();
    expect(el.textContent).toContain("ppm-from-session-v1");
    expect(el.textContent).toContain("task-notification");
    const agent = { type: "tool_use", tool: "Agent", toolUseId: "toolu_1", input: {} };
    applyBackgroundAgentStatus([{ role: "assistant", content: "", events: [agent] } as never, message as never]);
    expect(agent).not.toHaveProperty("bgStatus");
  });

  it("offers Copy of the words alone: no Edit, Fork, Reply, turn link or chat to open", async () => {
    let copied = "";
    installGlobal("isSecureContext", true);
    Object.defineProperty(navigator, "clipboard", { configurable: true, value: { writeText: async (t: string) => { copied = t; } } });
    const el = await draw(message);
    const buttons = [...el.querySelectorAll("button")].map((b) => b.textContent?.trim() || b.getAttribute("title"));
    expect(buttons.filter((b) => b !== "Show more")).toEqual(["Copy"]);
    const { act } = await import("react");
    await act(async () => { el.querySelector("button:last-of-type")!.dispatchEvent(new window.MouseEvent("click", { bubbles: true })); });
    expect(copied).toBe(BODY);
  });

  it("leaves the same text typed by the user as their own message", async () => {
    const typed = RAW.replace(BODY, "hello");
    const el = await draw({ id: "m2", role: "user", content: typed, timestamp: message.timestamp });
    expect(el.querySelector("[data-peer-message]")).toBeNull();
    expect(el.querySelector("[data-user-message]")?.textContent).toContain("cross-session-message");
  });

  it("keeps a subagent's <agent-message> drawn as before, only without Edit and Fork", async () => {
    const content = '<agent-message from="worker">\ndone\n</agent-message>';
    const el = await draw({ id: "m3", role: "user", content, timestamp: message.timestamp, notPrompt: true });
    expect(el.querySelector("[data-peer-message]")).toBeNull();
    expect(el.querySelector("[data-user-message]")?.textContent).toContain('<agent-message from="worker">');
    const buttons = [...el.querySelectorAll("button")].map((b) => b.textContent?.trim() || b.getAttribute("title"));
    expect(buttons).not.toContain("Edit");
    expect(buttons).not.toContain("Fork");
  });

  it("opens no turn, live or from a record", () => {
    expect(isRealPromptMessage(message)).toBe(false);
    expect(isRealPromptRecord({ type: "user", origin: { kind: "peer" }, message: { content: RAW } })).toBe(false);
  });
});
