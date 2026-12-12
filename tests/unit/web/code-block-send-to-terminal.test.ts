import { describe, expect, test } from "bun:test";
import { readFileSync } from "node:fs";
import { join } from "node:path";
import { isMainShellBlock, sendToTerminalShown } from "../../../src/web/lib/code-block-send-to-terminal";

/** A chat's shell block offers "Send to terminal" exactly as TS main did: typed into the terminal, not run. */
describe("code block Send to terminal", () => {
  const base = { lang: "bash", text: "ls -la", minimalMode: false, projectName: "ppm", assistantContent: false };

  test("a shell-tagged block, or an untagged one starting with $, as main tells them", () => {
    for (const lang of ["bash", "sh", "shell", "zsh"]) expect(isMainShellBlock(lang, "ls")).toBe(true);
    expect(isMainShellBlock(undefined, "$ git status")).toBe(true);
    expect(isMainShellBlock("", "$ git status")).toBe(true);
    expect(isMainShellBlock(undefined, "git status")).toBe(false);
    expect(isMainShellBlock("ts", "$ not shell")).toBe(false);
    expect(isMainShellBlock("console", "ls")).toBe(false);
  });

  test("shown in a project chat, hidden in minimal mode, without a project and in the Assistant's own content", () => {
    expect(sendToTerminalShown(base)).toBe(true);
    expect(sendToTerminalShown({ ...base, minimalMode: true })).toBe(false);
    expect(sendToTerminalShown({ ...base, projectName: null })).toBe(false);
    expect(sendToTerminalShown({ ...base, projectName: "" })).toBe(false);
    expect(sendToTerminalShown({ ...base, assistantContent: true })).toBe(false);
    expect(sendToTerminalShown({ ...base, lang: "python", text: "print(1)" })).toBe(false);
  });

  test("the block renders it beside Run, not gated on streaming, and it types without pressing Enter", () => {
    const src = readFileSync(join(import.meta.dir, "../../../src/web/components/shared/markdown-code-block.tsx"), "utf8");
    const canSend = src.match(/const canSend = (.*);/)?.[1] ?? "";
    expect(canSend).toContain("sendToTerminalShown(");
    expect(canSend).not.toContain("isStreaming");
    expect(src).toContain('<ActionBtn title="Send to terminal" icon={<SendToTerminalIcon />} onClick={() => runInTerminal(text, projectName)} />');
    // Run and Run in terminal are still there, beside it.
    expect(src.indexOf('title="Send to terminal"')).toBeLessThan(src.indexOf('title="Run (output below)"'));
    expect(src).toContain('title="Run in terminal"');
  });
});
