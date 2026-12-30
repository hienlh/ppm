import { expect, test } from "bun:test";
import { ppmToolSummary } from "../../src/web/lib/ppm-tool-call";

test("work_notes_read says how many notes came back", () => {
  const detail = (notes: unknown[]) =>
    ppmToolSummary("mcp__ppm-sessions__work_notes_read", { work_ref: "login-page" }, { output: JSON.stringify({ notes }), isError: false })!.detail;
  expect(detail([{}])).toContain("1 note");
  expect(detail([{}, {}])).toContain("2 notes");
});
