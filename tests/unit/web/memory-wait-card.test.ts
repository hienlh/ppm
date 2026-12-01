import { describe, expect, it } from "bun:test";
import { ppmToolSummary } from "../../../src/web/lib/ppm-tool-call";

const blocks = (text: string) => JSON.stringify([{ type: "text", text }]);
const CLAUDE = "mcp__ppm-sessions__memory_wait";

describe("memory_wait's card", () => {
  it("says what the chat waits for and what is free now", () => {
    const answer = JSON.stringify({ status: "waiting", free_gb: 12, free_now_gb: 10.4, wake_by: "2026-12-01T09:00:00.000Z", message: "…" });
    expect(ppmToolSummary(CLAUDE, { free_gb: 12 }, { output: blocks(answer), isError: false }))
      .toMatchObject({ label: "Waiting for memory", detail: "wake at 12 GB free · 10.4 GB now" });
  });

  it("reads the other answers: free already, cancelled, nothing to cancel", () => {
    const free = JSON.stringify({ status: "free_now", free_now_gb: 14.2, message: "…" });
    expect(ppmToolSummary(CLAUDE, { free_gb: 12 }, { output: blocks(free), isError: false }))
      .toMatchObject({ label: "Memory already free", detail: "14.2 GB free · asked 12 GB" });
    expect(ppmToolSummary(CLAUDE, { free_gb: 0 }, { output: blocks(JSON.stringify({ status: "cancelled" })), isError: false })?.label)
      .toBe("Memory wait cancelled");
    expect(ppmToolSummary(CLAUDE, { free_gb: 0 }, { output: blocks(JSON.stringify({ status: "not_waiting" })), isError: false })?.label)
      .toBe("No memory wait to cancel");
  });

  it("falls back to the asked amount while running, on an error and on odd output, under Codex's name too", () => {
    expect(ppmToolSummary(CLAUDE, { free_gb: 12 }, { isError: false })).toMatchObject({ label: "Wait for memory", detail: "12 GB free" });
    expect(ppmToolSummary(CLAUDE, { free_gb: 12 }, { output: blocks("`hours` must be more than 0"), isError: true }))
      .toMatchObject({ label: "Wait for memory", detail: "12 GB free" });
    expect(ppmToolSummary(CLAUDE, { free_gb: 12 }, { output: blocks("not json"), isError: false })).toMatchObject({ label: "Waited for memory" });
    const codex = ppmToolSummary("ppm_sessions:memory_wait", { server: "ppm_sessions", tool: "memory_wait", arguments: { free_gb: 16 } }, { isError: false });
    expect(codex).toMatchObject({ label: "Wait for memory", detail: "16 GB free" });
  });
});
