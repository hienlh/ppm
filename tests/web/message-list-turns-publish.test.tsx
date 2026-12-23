/**
 * ppm/298: a list publishes its turns before the frame it drew them in is painted. A prompt's Rewind
 * button is drawn from them and takes a second line of actions on a phone, so published after paint
 * it grew an older page's row under the reader one frame late.
 */
import { afterAll, afterEach, describe, expect, it } from "bun:test";
import { useLayoutEffect } from "react";
import { installDom, installGlobal, uninstallDom, mount, type Mounted } from "./helpers/react-dom.tsx";

installDom();
installGlobal("MutationObserver", window.MutationObserver);
afterAll(uninstallDom);

const { MessageList } = await import("../../src/web/components/chat/message-list.tsx");
const { useSessionTurnsStore } = await import("../../src/web/stores/session-turns-store.ts");
type ChatMessage = import("../../src/types/chat.ts").ChatMessage;

installGlobal("fetch", async () => new Response(JSON.stringify({ ok: true, data: {} }), { headers: { "Content-Type": "application/json" } }));

const messages: ChatMessage[] = [{ id: "u1", role: "user", content: "hello", timestamp: "2026-12-24T01:00:00.000Z" }];
const list = (key: string) => (
  <MessageList key={key} messages={messages} pendingApproval={null} onApprovalResponse={() => {}}
    isStreaming={false} projectName="demo" sessionId="s-298" providerId="claude" />
);

let view: Mounted | null = null;
afterEach(async () => {
  await view?.unmount();
  view = null;
  useSessionTurnsStore.setState({ bySession: {} });
});

describe("<MessageList> session turns", () => {
  it("has published them by the time anything later in the same commit lays out", async () => {
    const seen: (number | undefined)[] = [];
    function Probe() {
      useLayoutEffect(() => { seen.push(useSessionTurnsStore.getState().bySession["s-298"]?.turns.length); }, []);
      return null;
    }
    view = await mount(<>{list("a")}<Probe /></>);
    expect(seen).toEqual([1]);
  });

  it("stays live when the list is mounted again for the same session", async () => {
    view = await mount(list("a"));
    await view.rerender(list("b"));
    expect(useSessionTurnsStore.getState().bySession["s-298"]?.live).toBe(true);
  });
});
