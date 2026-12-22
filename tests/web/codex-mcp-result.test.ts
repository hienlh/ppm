/**
 * A Codex MCP card reads the call's text. The outputs below are the ones ppm-rs sends, pinned by
 * `an_mcp_result_reaches_the_card_as_its_text` in `ppm-server/src/chat/codex_events.rs` (ppm/255).
 */
import { expect, it } from "bun:test";
import { ppmToolErrorLine } from "../../src/web/lib/ppm-tool-call";
import { sessionCollabToolResult } from "../../src/web/lib/session-collab-tool-call";

it("names the chat a Codex create_session opened", () => {
  expect(sessionCollabToolResult('{"sessionId":"s-1","title":"Docs"}')).toMatchObject({ sessionId: "s-1" });
});

it("says why a Codex PPM tool failed, not the wrapper around it", () => {
  expect(ppmToolErrorLine('{"message":"No memory m-9"}')).toBe("No memory m-9");
  expect(ppmToolErrorLine("No memory m-9")).toBe("No memory m-9");
});
