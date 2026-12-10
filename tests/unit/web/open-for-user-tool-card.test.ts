/**
 * The chat card of a manager's `open_for_user` call, under Claude's name and Codex's: what it
 * opened (a chat by its title, a file by its path) and what came of it, the chat it named openable
 * from the card, and a line from the input when the answer is an error or cannot be read.
 */
import { describe, expect, it } from "bun:test";
import { ppmToolSummary } from "../../../src/web/lib/ppm-tool-call";

const CLAUDE = "mcp__ppm-sessions__open_for_user";
const CODEX = "ppm_sessions:open_for_user";
const answer = (body: Record<string, unknown>) => JSON.stringify(body);

describe("open_for_user card", () => {
  it("says which chat it opened, and links to it", () => {
    for (const name of [CLAUDE, CODEX]) {
      const s = ppmToolSummary(name, { chat: "s-1" }, { output: answer({ status: "opened", kind: "chat", chat: "s-1", title: "Fix the login" }), isError: false });
      expect(s).toEqual({ label: "Opened chat for you", detail: "“Fix the login”", session: { sessionId: "s-1" } });
    }
  });

  it("says which file it opened", () => {
    const s = ppmToolSummary(CLAUDE, { file: "src/app.ts" }, { output: answer({ status: "opened", kind: "file", file: "src/app.ts" }), isError: false });
    expect(s).toEqual({ label: "Opened file for you", detail: "src/app.ts" });
  });

  it("says a link went to Telegram, or that there was no device", () => {
    expect(ppmToolSummary(CLAUDE, { chat: "s-1" }, { output: answer({ status: "link_sent", chat: "s-1", title: "T" }), isError: false })?.label).toBe("Sent link on Telegram");
    expect(ppmToolSummary(CLAUDE, { chat: "s-1" }, { output: answer({ status: "no-device", chat: "s-1", title: "T" }), isError: false })?.label).toBe("No device to open on");
  });

  it("says why it was refused, from the answer", () => {
    const s = ppmToolSummary(CLAUDE, { file: "../x.ts" }, { output: answer({ status: "refused", message: "../x.ts is not a file inside demo" }), isError: true });
    expect(s?.label).toBe("Could not open file");
    expect(s?.detail).toBe("../x.ts · ../x.ts is not a file inside demo");
  });

  it("falls back to the input for a plain-text error, an odd answer, and while running", () => {
    expect(ppmToolSummary(CLAUDE, { chat: "s-1" }, { output: "Only a project's manager chat can open a tab for the user.", isError: true }))
      .toEqual({ label: "Open chat for you", detail: "s-1", session: { sessionId: "s-1" } });
    expect(ppmToolSummary(CLAUDE, { file: "a.md" }, { output: "[]", isError: false })).toEqual({ label: "Opened file for you", detail: "a.md" });
    expect(ppmToolSummary(CLAUDE, { chat: "s-1" }, { isError: false })?.label).toBe("Open chat for you");
    expect(ppmToolSummary(CLAUDE, {}, { isError: false })?.detail).toBeUndefined();
  });
});
