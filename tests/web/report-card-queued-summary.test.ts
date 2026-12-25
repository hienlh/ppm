/**
 * A decision card PPM held behind another card of the same matter: the chat's tool card says it
 * waits in line, under Claude's and Codex's names, and odd output never reads "undefined".
 */
import { describe, expect, it } from "bun:test";
import { ppmToolSummary } from "../../src/web/lib/ppm-tool-call";

const input = { kind: "needs_decision", title: "HAL: ai dựng máy pilot?", task: "nxsys/508" };

describe("report_to_assistant held in the series queue", () => {
  for (const name of ["mcp__ppm-sessions__report_to_assistant", "ppm_sessions:report_to_assistant"]) {
    it(`says the card waits in line (${name})`, () => {
      const next = ppmToolSummary(name, input, { output: JSON.stringify({ queued: true, queueId: "q-1", position: 1, note: "Not shown yet" }), isError: false });
      expect(next?.label).toBe("Reported to Assistant");
      expect(next?.detail).toContain("HAL: ai dựng máy pilot?");
      expect(next?.detail).toContain("waits in line (next)");
      const third = ppmToolSummary(name, input, { output: JSON.stringify({ queued: true, queueId: "q-2", position: 3 }), isError: false });
      expect(third?.detail).toContain("waits in line (#3)");
    });
  }

  it("a filed card, a running call and odd output say nothing about a line", () => {
    const filed = ppmToolSummary("mcp__ppm-sessions__report_to_assistant", input, { output: JSON.stringify({ cardId: "c1", kind: "needs_decision" }), isError: false });
    expect(filed?.detail ?? "").not.toContain("waits in line");
    const running = ppmToolSummary("mcp__ppm-sessions__report_to_assistant", input, { isError: false });
    expect(running?.detail).toContain("HAL: ai dựng máy pilot?");
    const odd = ppmToolSummary("mcp__ppm-sessions__report_to_assistant", input, { output: JSON.stringify({ queued: true, position: "x" }), isError: false });
    expect(odd?.detail ?? "").not.toContain("undefined");
    expect(odd?.detail ?? "").not.toContain("waits in line");
  });
});
