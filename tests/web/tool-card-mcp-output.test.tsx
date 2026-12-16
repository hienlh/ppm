/**
 * An MCP tool answers a block array. TS sends it to the chat as text (`stringifyToolResultContent`); ppm-rs sent the
 * array itself, the tool card's `output.split` threw, and the message's error boundary replaced the whole streaming
 * answer — thinking and tool cards — with its plain text (ppm/56). The server now sends what TS sends
 * (`tool_result_output` in `ppm-server/src/basic/jsonl_parse.rs`); this is the card that text has to draw, inside the
 * same boundary the chat puts around every message (`message-rows.tsx`).
 */
import { afterAll, afterEach, beforeEach, expect, it, spyOn } from "bun:test";
import { click, installDom, mount, uninstallDom, type Mounted } from "./helpers/react-dom";

installDom();
afterAll(uninstallDom);
const { ToolCard } = await import("../../src/web/components/chat/tool-cards");
const { RenderErrorBoundary } = await import("../../src/web/components/shared/markdown-error-boundary");

/** What the server sends for Slack's `[{type:"text",…},{type:"text",…}]`, byte for byte as TS does. */
const BLOCKS = [{ type: "text", text: "MsgID,UserID\n1,U1" }, { type: "text", text: "two" }];
const MCP_OUTPUT = JSON.stringify(BLOCKS);

const { useChatViewMode } = await import("../../src/web/stores/chat-view-mode-store");
const { useSettingsStore } = await import("../../src/web/stores/settings-store");

// Stores are process-wide under `bun test tests/web`: pin what this file's cards read (the row look, normal view mode),
// whatever a file that ran before it left, and put back what it found.
const realCompactRows = useSettingsStore.getState().compactToolRows;
const realViewMode = useChatViewMode.getState().mode;
let view: Mounted | null = null;
beforeEach(() => {
  useSettingsStore.setState({ compactToolRows: true });
  useChatViewMode.setState({ mode: "normal" });
});
afterEach(async () => {
  await view?.unmount();
  view = null;
  useSettingsStore.setState({ compactToolRows: realCompactRows });
  useChatViewMode.setState({ mode: realViewMode });
});

/** The card in the message boundary, opened the way a person opens it. */
async function openCard(output: unknown) {
  view = await mount(
    <RenderErrorBoundary fallback={<p data-testid="boundary-fallback" />}>
      <ToolCard
        tool={{ type: "tool_use", tool: "mcp__slack__conversations_replies", input: { channel_id: "C1" }, toolUseId: "t1" }}
        result={{ type: "tool_result", output: output as string, toolUseId: "t1" }}
      />
    </RenderErrorBoundary>,
  );
  await click(view.container.querySelector("button"));
  return view.container;
}

it("opens an MCP tool's block array, sent as text, without tripping the message's boundary", async () => {
  const shown = await openCard(MCP_OUTPUT);
  expect(shown.querySelector('[data-testid="boundary-fallback"]')).toBeNull();
  // The last block is the result; the input comes first. The row draws the blocks' text (ppm/175), not their JSON.
  expect([...shown.querySelectorAll("pre")].at(-1)?.textContent).toBe("MsgID,UserID\n1,U1\n\ntwo");
});

it("the array itself, as 6b2b97cf sent it, is what tripped it", async () => {
  // React reports the render error it caught; it is the point of this case, not noise.
  const quiet = spyOn(console, "error").mockImplementation(() => {});
  try {
    const shown = await openCard(BLOCKS);
    // Guards the crash path itself: this card still throws on a raw array (`output.split`), and the boundary is what keeps
    // that from replacing the whole answer. If the card is ever made to accept an array, delete this case with that change;
    // while it fails, the server must keep sending the text form the first case draws (`tool_result_output`).
    expect(shown.querySelector('[data-testid="boundary-fallback"]')).not.toBeNull();
  } finally {
    quiet.mockRestore();
  }
});
