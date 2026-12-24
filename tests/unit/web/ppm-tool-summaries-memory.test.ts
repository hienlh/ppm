/**
 * The memory tools' line in the chat, read from the text `ppm-server/src/tab_tools/memory.rs` answers:
 * real answers, a failure and odd input, under Claude's name and Codex's.
 */
import { describe, expect, it } from "bun:test";
import { ppmToolSummary } from "../../../src/web/lib/ppm-tool-call";

const line = (name: string, input: unknown, output?: string, isError = false) => {
  const s = ppmToolSummary(name, input, { output, isError })!;
  return `${s.label}${s.detail ? ` · ${s.detail}` : ""}`;
};

const SEARCH = `Search mode: keywords and meaning.
Memories (id · scope · source · score · name — description):
- m-1 · project · claude · 0.91 · deploy restart — how to restart after a deploy
- m-2 · global · codex · 0.55 · android emulator — the emulator flags that work`;

describe("memory tool lines", () => {
  it("a search names the query and how many memories it found", () => {
    expect(line("mcp__ppm-tabs__memory_search", { query: "deploy restart" }, SEARCH)).toBe('Searched memory · "deploy restart" · 2 memories');
    expect(line("ppm_tabs:memory_search", { server: "ppm_tabs", tool: "memory_search", arguments: { query: "x" } }, 'Search mode: keywords only (no key).\nNo memory matches "x".'))
      .toBe('Searched memory · "x" · nothing clear');
  });

  it("a read, a write and a forget name the memory", () => {
    expect(line("mcp__ppm-tabs__memory_read", { id: "m-1" }, "id: m-1\nscope: project\nname: deploy restart\n")).toBe("Read memory · deploy restart");
    expect(line("mcp__ppm-tabs__memory_write", { name: "deploy restart", description: "d" }, "Created memory m-9 (project) at revision 1; 0 secrets redacted."))
      .toBe("Created memory · deploy restart");
    expect(line("mcp__ppm-tabs__memory_forget", { id: "m-1" }, "Archived memory m-1 (project): it no longer appears in lists or searches, and its file is kept."))
      .toBe("Archived memory · m-1");
  });

  it("running, failed and odd input keep a line from the input, never 'undefined'", () => {
    expect(line("mcp__ppm-tabs__memory_search", { query: "deploy" })).toBe('Search memory · "deploy"');
    expect(line("mcp__ppm-tabs__memory_read", { id: "m-9" }, 'No memory "m-9" in the project store.', true)).toBe("Read memory · m-9");
    for (const tool of ["memory_search", "memory_read", "memory_write", "memory_forget"]) {
      expect(line(`mcp__ppm-tabs__${tool}`, { id: 7, query: 3, name: null }, "[1,2]")).not.toContain("undefined");
    }
  });
});
