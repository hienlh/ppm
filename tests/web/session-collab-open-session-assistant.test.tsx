/**
 * The card of a send_to_session that is still waiting, in the PPM Assistant's window (project `__assistant__`),
 * which sends to another project's manager chat by id alone: the tool has answered nothing that names the
 * project yet, so the card asks PPM which project, provider and title the id belongs to. Open session then
 * opens that chat in its own project; when PPM does not know the chat the button is off and says why. It is
 * never a button that does nothing when pressed.
 */
import { afterAll, afterEach, describe, expect, it, spyOn } from "bun:test";
import { click, installDom, mount, uninstallDom } from "./helpers/react-dom";

installDom();
afterAll(uninstallDom);

const { api } = await import("../../src/web/lib/api-client");
const client = await import("../../src/web/lib/session-collab-client");
const { resetChatLookupForTest } = await import("../../src/web/lib/chat-lookup");
const { SessionCollabToolCard } = await import("../../src/web/components/chat/session-collab-tool-card");
const { AgentSessionProvider } = await import("../../src/web/components/chat/agent-session-context");
const { useSettingsStore } = await import("../../src/web/stores/settings-store");
type Call = import("../../src/web/lib/session-collab-tool-call").SessionCollabToolCall;

const TARGET = "213a63e0-1111-4222-8333-444455556666";
const call: Call = { tool: "send_to_session", sessionId: TARGET, message: "Miu: anh vừa hỏi, nguyên văn: \"andy mới nhắn gì nữa á\".\nSecond line", wait: true };
const listed = { sessions: [{ sessionId: TARGET, providerId: "claude", projectName: "nxsys", title: "QL Nxsys", phase: "idle" }] };

const realShellStyle = useSettingsStore.getState().shellCommandStyle;
afterEach(() => {
  resetChatLookupForTest();
  useSettingsStore.setState({ shellCommandStyle: realShellStyle });
});

async function waitingCardIn(project: string) {
  const { act } = await import("react");
  const view = await mount(
    <AgentSessionProvider value={{ projectName: project, providerId: "claude", sessionId: "own-chat" }}>
      <SessionCollabToolCard call={call} output={undefined} isError={false} done={false} status="running" projectName={project} toolUseId="t1" />
    </AgentSessionProvider>,
  );
  // The lookup settles after the first render.
  await act(async () => { await new Promise((r) => setTimeout(r, 20)); });
  return view;
}

const openButtons = (root: HTMLElement) => [...root.querySelectorAll<HTMLButtonElement>("button")].filter((b) => b.textContent?.trim() === "Open session");

describe("waiting send card in the PPM Assistant", () => {
  it("names the chat, its project and the question, and Open session opens that chat in its own project", async () => {
    const get = spyOn(api, "get").mockResolvedValue(listed as never);
    const open = spyOn(client, "openLinkedSession").mockResolvedValue(undefined);
    const view = await waitingCardIn("__assistant__");
    const root = view.container;
    expect(root.querySelector("[data-collab-target-title]")?.textContent).toBe("QL Nxsys");
    expect(root.querySelector("[data-collab-target-project]")?.textContent).toContain("nxsys");
    expect(root.querySelector("[data-collab-target-excerpt]")?.textContent).toBe("Miu: anh vừa hỏi, nguyên văn: \"andy mới nhắn gì nữa á\".");
    expect(root.textContent).not.toContain("Chat 213a63e0");
    expect(root.querySelector("[data-collab-open-blocked]")).toBeNull();
    const buttons = openButtons(root);
    expect(buttons.length).toBe(1);
    expect(buttons[0]!.disabled).toBe(false);
    await click(buttons[0]!);
    expect(open).toHaveBeenCalledTimes(1);
    expect(open.mock.calls[0]![0]).toMatchObject({ projectName: "nxsys", sessionId: TARGET, providerId: "claude", title: "QL Nxsys" });
    // The title block opens it too.
    await click(root.querySelector("[data-collab-target]"));
    expect(open).toHaveBeenCalledTimes(2);
    await view.unmount();
    open.mockRestore();
    get.mockRestore();
  });

  it("a chat PPM does not list: the button is off, the reason is in the card, and a press does nothing silently wrong", async () => {
    const get = spyOn(api, "get").mockResolvedValue({ sessions: [] } as never);
    const open = spyOn(client, "openLinkedSession").mockResolvedValue(undefined);
    const view = await waitingCardIn("__assistant__");
    const root = view.container;
    const blocked = root.querySelector("[data-collab-open-blocked]");
    expect(blocked?.getAttribute("data-collab-open-blocked")).toBe("unknown");
    expect(blocked?.textContent).toContain("cannot be opened");
    const [button] = openButtons(root);
    expect(button!.disabled).toBe(true);
    expect(button!.title).toContain("cannot be opened");
    // The title block is not a button either: nothing is offered that cannot work.
    expect(root.querySelector("button[data-collab-target]")).toBeNull();
    await click(button!);
    expect(open).not.toHaveBeenCalled();
    await view.unmount();
    open.mockRestore();
    get.mockRestore();
  });

  it("while the lookup is out the button says it is looking, and the block does not claim a chat id as a name", async () => {
    const get = spyOn(api, "get").mockReturnValue(new Promise(() => {}) as never);
    const view = await mount(
      <AgentSessionProvider value={{ projectName: "__assistant__", providerId: "claude", sessionId: "own-chat" }}>
        <SessionCollabToolCard call={call} output={undefined} isError={false} done={false} status="running" projectName="__assistant__" toolUseId="t1" />
      </AgentSessionProvider>,
    );
    const root = view.container;
    expect(root.querySelector("[data-collab-open-blocked]")?.getAttribute("data-collab-open-blocked")).toBe("loading");
    expect(root.querySelector("[data-collab-target-title]")?.textContent).toContain("Looking up");
    expect(openButtons(root)[0]!.disabled).toBe(true);
    await view.unmount();
    get.mockRestore();
  });

  it("the classic look gets the same rule", async () => {
    useSettingsStore.setState({ shellCommandStyle: "terminal" });
    const get = spyOn(api, "get").mockResolvedValue({ sessions: [] } as never);
    const view = await waitingCardIn("__assistant__");
    const [button] = openButtons(view.container);
    expect(button!.disabled).toBe(true);
    expect(view.container.querySelector("[data-collab-open-blocked]")).not.toBeNull();
    await view.unmount();
    get.mockRestore();
  });
});

describe("waiting send card in a project's own chat", () => {
  it("opens the chat in the chat's project without asking PPM to look it up", async () => {
    const get = spyOn(api, "get").mockResolvedValue(listed as never);
    const open = spyOn(client, "openLinkedSession").mockResolvedValue(undefined);
    const { useSessionListStore } = await import("../../src/web/stores/session-list-store");
    useSessionListStore.setState({ byProject: { p: { project: { name: "alpha", path: "/a" }, sessions: [{ id: TARGET, title: "Worker S", providerId: "claude" }] } } as never });
    const view = await waitingCardIn("alpha");
    expect(view.container.querySelector("[data-collab-target-title]")?.textContent).toBe("Worker S");
    await click(openButtons(view.container)[0]!);
    expect(open.mock.calls[0]![0]).toMatchObject({ projectName: "alpha", sessionId: TARGET });
    expect(get).not.toHaveBeenCalled();
    useSessionListStore.setState({ byProject: {} });
    await view.unmount();
    open.mockRestore();
    get.mockRestore();
  });
});
