/**
 * The line a create_session or send_to_session call draws, laid out as one row: a hand-off nobody
 * waits on says "sent · awaiting reply" beside the title on a wide screen and draws nothing under
 * the row there (an empty block under it pushed the row off centre), says it under the row on a
 * phone, shows the new chat's model by its short name, and sets the provider logo in the text.
 */
import { afterAll, afterEach, describe, expect, it } from "bun:test";
import { installDom, mount, uninstallDom } from "./helpers/react-dom";

installDom();
afterAll(uninstallDom);

const { SessionCollabToolCard } = await import("../../src/web/components/chat/session-collab-tool-card");
const { useSettingsStore } = await import("../../src/web/stores/settings-store");
type Call = import("../../src/web/lib/session-collab-tool-call").SessionCollabToolCall;

const realWidth = window.innerWidth;
const realShellStyle = useSettingsStore.getState().shellCommandStyle;
afterEach(() => {
  Object.defineProperty(window, "innerWidth", { value: realWidth, configurable: true });
  useSettingsStore.setState({ shellCommandStyle: realShellStyle });
});

function at(width: number, classic = false) {
  Object.defineProperty(window, "innerWidth", { value: width, configurable: true });
  useSettingsStore.setState({ shellCommandStyle: classic ? "terminal" : "card" });
}

const create: Call = { tool: "create_session", title: "w2-t5-pstack", task: "Do the thing", provider: "claude", model: "claude-opus-5-5", effort: "high", wait: false };
const created = JSON.stringify({ sessionId: "s-1", title: "w2-t5-pstack", providerId: "claude", model: "claude-opus-5-5", effort: "high" });

async function render(call: Call, output: string | undefined, opts: { isError?: boolean; done?: boolean; status?: "done" | "error" | "stopped" | "running" } = {}) {
  const view = await mount(
    <SessionCollabToolCard call={call} output={output} isError={!!opts.isError} done={opts.done ?? output !== undefined}
      status={opts.status ?? "done"} projectName="ppm" toolUseId="t1" />,
  );
  return view;
}

describe("a create nobody waits on, new look", () => {
  it("on a wide screen: one row, nothing under it, the state beside the title", async () => {
    at(1440);
    const view = await render(create, created);
    const line = view.container.querySelector(".tool-line")!;
    expect(line).not.toBeNull();
    expect(line.querySelector(".tl-below")).toBeNull();
    expect(line.querySelector("[data-collab-sent]")?.textContent).toBe("sent · awaiting reply");
    expect(line.textContent).not.toContain("Its answer comes in as a message");
    await view.unmount();
  });

  it("on a phone: the state is said under the row", async () => {
    at(390);
    const view = await render(create, created);
    const below = view.container.querySelector(".tool-line .tl-below");
    expect(below?.textContent).toContain("Sent · awaiting reply. Its answer comes in as a message.");
    await view.unmount();
  });

  it("names the model by its short name and sets the logo in the text", async () => {
    at(1440);
    const view = await render(create, created);
    const what = view.container.querySelector(".tl-what")!;
    expect(what.querySelector("[data-collab-pick]")?.textContent?.trim()).toBe("Opus 5.5 · high");
    expect(what.textContent).not.toContain("claude-opus");
    expect(what.querySelector(".tl-badge")).not.toBeNull();
    await view.unmount();
  });

  it("keeps a model id it does not know as given", async () => {
    at(1440);
    const view = await render({ ...create, provider: "codex", model: "gpt-6-astra" }, JSON.stringify({ sessionId: "s-2", title: "x", providerId: "codex", model: "gpt-6-astra" }));
    expect(view.container.querySelector("[data-collab-pick]")?.textContent?.trim()).toBe("gpt-6-astra · high");
    await view.unmount();
  });

  it("still draws what is under the row for every other state", async () => {
    at(1440);
    const waiting = await render({ ...create, wait: true }, undefined, { done: false, status: "running" });
    expect(waiting.container.querySelector(".tl-below [data-collab-waiting]")).not.toBeNull();
    await waiting.unmount();

    const stopped = await render({ ...create, wait: true }, undefined, { done: true, status: "stopped" });
    expect(stopped.container.querySelector(".tl-below [data-collab-no-reply='cancelled']")).not.toBeNull();
    await stopped.unmount();

    const failed = await render(create, "Session limit reached", { isError: true, status: "error" });
    expect(failed.container.querySelector(".tl-below")?.textContent).toContain("Session limit reached");
    await failed.unmount();

    const replied = await render({ ...create, wait: true }, JSON.stringify({ sessionId: "s-1", title: "w2", providerId: "claude", reply: { replied: true, text: "All done", turnId: "u1" } }));
    expect(replied.container.querySelector(".tl-below [data-collab-reply]")).not.toBeNull();
    await replied.unmount();
  });
});

describe("a create nobody waits on, classic look", () => {
  it("on a wide screen: no empty block under the header", async () => {
    at(1440, true);
    const view = await render(create, created);
    const card = view.container.querySelector("[data-session-collab-card]")!;
    // The header row, then nothing: no padded block holding only a phone-only sentence.
    expect(card.children.length).toBe(1);
    expect(card.textContent).toContain("Opus 5.5 · high");
    await view.unmount();
  });

  it("on a phone: the state is said under the header", async () => {
    at(390, true);
    const view = await render(create, created);
    expect(view.container.textContent).toContain("Sent · awaiting reply. Its answer comes in as a message.");
    await view.unmount();
  });
});
