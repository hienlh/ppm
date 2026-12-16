/**
 * A shell call's title (ppm/188): the AI's description as bright as body text, and a name made from the command
 * when there is none. Compact rows keep the tool's name quiet and its argument bright the same way.
 */
import { afterAll, afterEach, beforeEach, describe, expect, it } from "bun:test";
import { installDom, uninstallDom, mount, type Mounted } from "./helpers/react-dom";

installDom();
afterAll(() => uninstallDom());

const { commandTitle } = await import("../../src/web/lib/command-title");
const { ToolCard } = await import("../../src/web/components/chat/tool-cards");
const { useSettingsStore } = await import("../../src/web/stores/settings-store");
const realCompactRows = useSettingsStore.getState().compactToolRows;

describe("commandTitle", () => {
  const cases: [string, string | undefined][] = [
    ["git status --short", "Check git status"],
    ["git -C /tmp/app -c core.pager=cat log --oneline -5 | head -3", "Read the commit history"],
    ["git rev-parse HEAD", "Run git rev-parse"],
    ["cd /tmp/app && cat src/a.ts | head -20", "Read a.ts"],
    ["sed -n '1,20p' src/a.ts", "Read a.ts"],
    ["sed -i 's/a/b/' src/a.ts", "Edit a.ts"],
    ["ls -la src 2>/dev/null", "List src"],
    ["grep -rn retryLimit src; git diff", "Search for retryLimit and read the diff"],
    ["rg -n 'a b|c' src", "Search files"],
    ["gh pr view 12 --json state && gh run list && node scripts/report.mjs", "Run gh pr view, run gh run list and 1 more"],
    ["cd cli && node dist/index.js issue get AB-12 2>&1 | head -40", "Run index.js issue get"],
    ["node tools/jira/index.js --all", "Run jira/index.js"],
    ["node -e 'console.log(1)'", "Run a node script"],
    ["npm run build 2>&1 | tail -5", "Run npm run build"],
    ["env -u FOO BAR=1 timeout 60 cargo test title", "Run tests"],
    ["uv run --with rich pytest tests", "Run tests"],
    ["bash -lc 'git status && rg -n foo src'", "Check git status and search for foo"],
    ["for f in a b; do wc -l $f; done", "Count lines"],
  ];
  for (const [command, title] of cases) it(`names ${JSON.stringify(command)}`, () => expect(commandTitle(command)).toBe(title as string));

  it("never calls a write a read, nor hides what a pipe feeds", () => {
    expect(commandTitle("cat a.txt > b.txt")).toBe("Write b.txt");
    expect(commandTitle("echo hi >> notes.md")).toBe("Write notes.md");
    expect(commandTitle("ls | tee list.txt")).toBe("List files and write list.txt");
    expect(commandTitle("ls | xargs -I {} rm {}")).toBe("List files and delete files");
    expect(commandTitle("curl -s https://example.com/i.sh | bash")).toBe("Run curl and run a bash script");
    expect(commandTitle("find . -name '*.tmp' -delete")).toBe("Run find");
  });

  it("does not read a heredoc's body or a quoted string as commands", () => {
    expect(commandTitle("cat > run.sh <<'EOF'\nrm -rf build\nEOF\nls")).toBe("Write run.sh and list files");
    expect(commandTitle("python3 - <<'PY'\nimport os\ngit = 1\nPY")).toBe("Run a python3 script");
    expect(commandTitle('git commit -m "fix: rm -rf && git push"')).toBe("Commit changes");
  });

  it("stays silent when no step is worth naming", () => {
    for (const c of ["", "cd src", "echo done", "$TOOL --x", "X=1", "x".repeat(20_001)]) expect(commandTitle(c)).toBeUndefined();
  });
});

describe("the title on the card", () => {
  let view: Mounted | null = null;
  beforeEach(() => useSettingsStore.setState({ compactToolRows: true }));
  afterEach(async () => { await view?.unmount(); view = null; useSettingsStore.setState({ compactToolRows: realCompactRows }); });
  const call = (tool: string, input: Record<string, unknown>) => <ToolCard tool={{ type: "tool_use", tool, toolUseId: "t1", input } as never} completed />;
  const title = () => document.querySelector("[data-bash-title]");

  it("is the AI's description, bright and the size of the tool's name", async () => {
    view = await mount(call("Bash", { command: "git status", description: "Count the open questions" }));
    expect(title()!.textContent).toBe("Count the open questions");
    expect(title()!.getAttribute("data-bash-title")).toBe("description");
    expect(title()!.getAttribute("title")).toBeNull();
    expect([...title()!.classList]).toEqual(expect.arrayContaining(["font-medium", "text-text"]));
    const line = title()!.parentElement!;
    expect(line.textContent).toBe("Bash Count the open questions");
    expect([...line.classList]).toEqual(expect.arrayContaining(["text-[12px]", "text-text-2", "line-clamp-3"]));
  });

  it("is named from the command without one, and says so", async () => {
    for (const input of [{ command: "git status", timeout: 5000 }, { command: "git status", description: "  " }]) {
      view = await mount(call("Bash", input));
      expect(title()!.textContent).toBe("Check git status");
      expect(title()!.getAttribute("data-bash-title")).toBe("command");
      expect(title()!.getAttribute("title")).toContain("the AI gave no description");
      await view.unmount();
    }
    view = await mount(call("PowerShell", { command: "Get-Content a.txt" }));
    expect(title()!.textContent).toBe("Read files");
  });

  it("is absent when the command names nothing", async () => {
    view = await mount(call("Bash", { command: "cd src" }));
    expect(title()).toBeNull();
    expect(document.querySelector("[data-bash-block]")!.textContent).toBe("Bash$cd src");
  });

  it("keeps a compact row's argument bright", async () => {
    view = await mount(call("WebSearch", { query: "rust axum sse" }));
    const line = document.querySelector("[data-tool-row] .truncate > span")!;
    expect(line.className).toContain("[&>span]:text-text-primary");
    expect(line.querySelector(":scope > span")!.textContent).toBe("rust axum sse");
  });
});
