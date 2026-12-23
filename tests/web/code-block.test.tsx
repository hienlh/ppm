/**
 * ppm/286: a chat's code block with a header bar. What the bar names, which buttons it offers, what
 * stays outside it, and that a reader's choice outlives the block being drawn again.
 */
import { afterAll, afterEach, describe, expect, it, spyOn } from "bun:test";
import { click, installDom, mount, uninstallDom, type Mounted } from "./helpers/react-dom";

installDom();
afterAll(uninstallDom);
const { MarkdownRenderer } = await import("../../src/web/components/shared/markdown-renderer");
const { useSettingsStore } = await import("../../src/web/stores/settings-store");
const { diffRows, fenceClosed, fenceInfo, languageLabel } = await import("../../src/web/lib/code-block-info");

const views: Mounted[] = [];
const realMinimal = useSettingsStore.getState().minimalMode;
afterEach(async () => {
  for (const view of views.splice(0)) await view.unmount();
  useSettingsStore.setState({ minimalMode: realMinimal });
});

type Props = Partial<Parameters<typeof MarkdownRenderer>[0]>;
async function show(content: string, props: Props = {}) {
  const view = await mount(<MarkdownRenderer content={content} projectName="ppm" codeActions {...props} />);
  views.push(view);
  return view;
}
const fence = (info: string, body: string) => `\`\`\`${info}\n${body}\n\`\`\``;
const blocks = (root: Element) => [...root.querySelectorAll("[data-code-block]")];
const titles = (root: Element) => [...root.querySelectorAll(".code-block-bar button")].map((b) => b.getAttribute("title"));
const barName = (root: Element) => root.querySelector(".code-block-file, .code-block-lang")?.textContent;

describe("what the bar names", () => {
  it("a file only when the block writes one", () => {
    expect(fenceInfo("ts:src/a.ts", "x")).toEqual({ lang: "ts", file: "src/a.ts" });
    expect(fenceInfo("src/a.ts", "x")).toEqual({ lang: "ts", file: "src/a.ts" });
    expect(fenceInfo("diff", "--- a/x.ts\n+++ b/x.ts\n@@ -1 +1 @@")).toEqual({ lang: "diff", file: "x.ts" });
    expect(fenceInfo("diff", "- a\n+ b").file).toBeUndefined();
    expect(fenceInfo("ts", "// src/a.ts\nconst a = 1").file).toBeUndefined();
    expect(fenceInfo("ts:*.ts", "x").file).toBeUndefined();
  });

  it("else the language, else Plain text, guessing nothing from the prose or the code", async () => {
    expect([languageLabel("ts"), languageLabel("sh"), languageLabel("rust"), languageLabel("nim"), languageLabel("")])
      .toEqual(["TypeScript", "Shell", "Rust", "nim", "Plain text"]);
    const { container } = await show(`Trong \`src/a.ts\`:\n\n${fence("", "const a = 1")}`);
    expect(barName(container)).toBe("Plain text");
  });

  it("a written file opens on a click, except in Assistant content", async () => {
    const own = await show(fence("ts:src/a.ts", "const a = 1"));
    expect(own.container.querySelector("button.code-block-file")?.textContent).toBe("src/a.ts");
    const assistant = await show(fence("ts:src/a.ts", "const a = 1"), { assistantContent: true });
    expect(assistant.container.querySelector("button.code-block-file")).toBeNull();
    expect(barName(assistant.container)).toBe("src/a.ts");
  });
});

describe("which buttons the bar offers", () => {
  const shell = fence("bash", "ls");

  it("a shell block in a project chat: all of them", async () => {
    const { container } = await show(shell);
    expect(titles(container)).toEqual(["Run (output below)", "Run in terminal", "Send to terminal", "Copy", "More actions"]);
  });

  it("while it is being written: no Run", async () => {
    const { container } = await show("```bash\nls", { isStreaming: true });
    expect(titles(container)).toEqual(["Send to terminal", "Copy", "More actions"]);
  });

  it("in minimal mode, Assistant content, or another language: Copy alone", async () => {
    expect(titles((await show(shell, { assistantContent: true })).container)).toEqual(["Copy"]);
    expect(titles((await show(fence("python", "print(1)"))).container)).toEqual(["Copy"]);
    useSettingsStore.setState({ minimalMode: true });
    expect(titles((await show(shell)).container)).toEqual(["Copy"]);
  });

  it("no bar at all where code actions are off", async () => {
    const { container } = await show(shell, { codeActions: false });
    expect(blocks(container)).toHaveLength(0);
    expect(container.querySelectorAll("button")).toHaveLength(0);
    expect(container.querySelector("pre, .shiki-block")?.textContent).toContain("ls");
  });
});

describe("a block in a reply still arriving", () => {
  it("is done once its fence closes, whatever the rest of the reply does", async () => {
    expect([fenceClosed("```ts\na\n```"), fenceClosed("```ts\na"), fenceClosed("````\n```"), fenceClosed("    a")])
      .toEqual([true, false, false, false]);
    const { container } = await show(`${fence("ts", "const a = 1")}\n\nAnd then\n\n\`\`\`ts\nconst b`, { isStreaming: true });
    expect(blocks(container).map((b) => b.hasAttribute("data-streaming"))).toEqual([false, true]);
  });

  it("can turn into a Mermaid diagram once its first word is complete", async () => {
    const view = await show("```\ngrap", { isStreaming: true });
    expect(blocks(view.container)).toHaveLength(1);
    await view.rerender(<MarkdownRenderer content={"```\ngraph TD\n  A-->B"} projectName="ppm" codeActions isStreaming />);
    expect(blocks(view.container)).toHaveLength(0);
    expect(view.container.textContent).toContain("A-->B");
  });
});

describe("long, wide and diff blocks", () => {
  const long = fence("ts", Array.from({ length: 30 }, (_, i) => `const v${i} = ${i};`).join("\n"));

  it("folds past the cap and remembers it was opened when the message is drawn anew", async () => {
    const first = await show(long);
    const more = first.container.querySelector(".code-block-more")!;
    expect(more.textContent).toContain("Show 10 more lines");
    await click(more);
    await first.unmount();
    views.splice(views.indexOf(first), 1);
    const again = await show(long);
    expect(blocks(again.container)[0]!.hasAttribute("data-expanded")).toBe(true);
    expect(again.container.querySelector(".code-block-more")!.textContent).toBe("Show less");
  });

  it("hides the button on desktop for a block only a phone folds", async () => {
    const { container } = await show(fence("ts", Array.from({ length: 16 }, (_, i) => `a${i}`).join("\n")));
    const more = container.querySelector(".code-block-more")!;
    // `.code-block-more { display: flex }` is unlayered CSS, which beats a plain Tailwind utility.
    expect(more.className).toContain("md:!hidden");
    expect(more.textContent).toContain("Show 2 more lines");
  });

  it("a block still being written stores no choice of its own, pushing no other block's out", async () => {
    const lines = (name: string, n: number) => Array.from({ length: n }, (_, i) => `${name}${i}`).join("\n");
    const kept = fence("ts", lines("kept", 30));
    const first = await show(kept);
    await click(first.container.querySelector(".code-block-more"));

    const writing = (n: number) => `\`\`\`ts\n${lines("live", n)}`;
    const live = await show(writing(30), { isStreaming: true });
    await click(live.container.querySelector(".code-block-more"));
    for (let n = 31; n <= 140; n++) {
      await live.rerender(<MarkdownRenderer content={writing(n)} projectName="ppm" codeActions isStreaming />);
    }
    const again = await show(kept);
    expect(blocks(again.container)[0]!.hasAttribute("data-expanded")).toBe(true);

    // Its own choice is stored once it is written.
    await live.rerender(<MarkdownRenderer content={`${writing(140)}\n\`\`\``} projectName="ppm" codeActions />);
    const done = await show(fence("ts", lines("live", 140)));
    expect(blocks(done.container)[0]!.hasAttribute("data-expanded")).toBe(true);
  });

  it("names no file from a removed line that looks like a header", () => {
    expect(fenceInfo("diff", " select 1\n--- old note about v1.2\n+-- new note").file).toBeUndefined();
    expect(fenceInfo("diff", "--- a/gone.ts\n+++ /dev/null").file).toBe("gone.ts");
  });

  it("a short block has nothing to fold", async () => {
    const { container } = await show(fence("ts", "a\nb"));
    expect(container.querySelector(".code-block-more")).toBeNull();
  });

  it("marks a diff's lines, counts them, and copies the signs back", async () => {
    expect(diffRows("@@ -1 +1 @@\n keep\n-old\n+new\n\\ No newline at end of file").map((r) => [r.kind, r.text]))
      .toEqual([["meta", "@@ -1 +1 @@"], ["same", "keep"], ["del", "old"], ["add", "new"], ["meta", "\\ No newline at end of file"]]);
    const clip = spyOn(navigator.clipboard, "writeText").mockImplementation(() => Promise.resolve());
    try {
      const { container } = await show(fence("diff", " keep\n-old\n+new"));
      expect([...container.querySelectorAll("[data-diff-line]")].map((l) => l.getAttribute("data-diff-line"))).toEqual(["same", "del", "add"]);
      expect(container.querySelector(".code-block-count")!.textContent).toBe("+1 −1");
      await click(container.querySelector('button[title="Copy"]'));
      expect(clip).toHaveBeenCalledWith(" keep\n-old\n+new\n");
    } finally {
      clip.mockRestore();
    }
  });
});
