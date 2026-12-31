import { expect, test } from "bun:test";
import { ppmToolSummary } from "../../src/web/lib/ppm-tool-call";

test("work_notes_read says how many notes came back", () => {
  const detail = (notes: unknown[]) =>
    ppmToolSummary("mcp__ppm-sessions__work_notes_read", { work_ref: "login-page" }, { output: JSON.stringify({ notes }), isError: false })!.detail;
  expect(detail([{}])).toContain("1 note");
  expect(detail([{}, {}])).toContain("2 notes");
});

const summary = (tool: string, input: Record<string, unknown>, output: string, isError = false) =>
  ppmToolSummary(tool, input, { output, isError })!;

test("a task note opens the parent the server answered with", () => {
  const added = summary("mcp__ppm-sessions__work_note_add", { work_kind: "task", work_ref: "#2", kind: "finding", text: "x" }, JSON.stringify({ id: 1, task: "ppm/1" }));
  expect(added.label).toBe("Added work note");
  expect(added.detail).toBe("finding · #2 · x");
  expect(added.task).toBe("ppm/1");
});

test("a spec note opens its spec", () => {
  expect(summary("mcp__ppm-sessions__work_note_add", { work_kind: "spec", work_ref: "login-page" }, "{}").spec).toEqual({ slug: "login-page" });
});

test("a refused call keeps the link from what it asked, and counts nothing", () => {
  const got = summary("mcp__ppm-sessions__work_notes_read", { work_kind: "task", work_ref: "ppm/7" }, "Work notes are off for this project.", true);
  expect(got.task).toBe("ppm/7");
  expect(got.detail).toBe("ppm/7");
});

test("an answer that is not JSON has no count", () => {
  expect(summary("mcp__ppm-sessions__work_notes_read", { work_kind: "spec", work_ref: "login-page" }, "not json {").detail).toBe("login-page");
});

test("the Codex tool name reads the same", () => {
  const got = summary("ppm_sessions:work_notes_read", { server: "ppm_sessions", tool: "work_notes_read", arguments: { work_kind: "spec", work_ref: "login-page" } }, JSON.stringify({ notes: [{}] }));
  expect(got.detail).toBe("login-page · 1 note");
  expect(got.spec).toEqual({ slug: "login-page" });
});

test("a parent code the card cannot read falls back to what was asked", () => {
  expect(summary("mcp__ppm-sessions__work_note_add", { work_kind: "task", work_ref: "#2", kind: "finding", text: "x" }, JSON.stringify({ task: "my app/1" })).task).toBe("#2");
});
