// Ported from f53d8e13f: these are the old look's tests, now run against the "Claude Code" look (ppm/313).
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
const realShellStyle = useSettingsStore.getState().shellCommandStyle;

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
    expect(commandTitle("find . -name '*.tmp' -delete")).toBe("Delete files");
  });

  it("does not read a heredoc's body or a quoted string as commands", () => {
    expect(commandTitle("cat > run.sh <<'EOF'\nrm -rf build\nEOF\nls")).toBe("Write run.sh and list files");
    expect(commandTitle("python3 - <<'PY'\nimport os\ngit = 1\nPY")).toBe("Run a python3 script");
    expect(commandTitle('git commit -m "fix: rm -rf && git push"')).toBe("Commit changes");
  });

  const honest: [string, string | undefined][] = [
    // Names every object has are ordinary words here.
    ["ls; constructor", "List files and run constructor"],
    ["ls; __proto__", "List files and run __proto__"],
    ["git constructor", "Run git constructor"],
    ["git status && git toString", "Check git status and run git toString"],
    // A filter or a reader that writes.
    ["ls | sort > list", "List files and write list"],
    ["ls | sort -o list", undefined],
    ["cat input | sed -i s/a/b/ file", "Read input and edit file"],
    ["sed --in-place s/a/b/ file", "Edit file"],
    ["sed '-i' s/a/b/ file", "Edit file"],
    ["sed -n 'w copy' file", undefined],
    ["cat a; > file", "Read a and write file"],
    ["{ ls; pwd; } > out.txt", "List files and write out.txt"],
    ["cat a >| b", "Write b"],
    ["ls >& all.txt", "Write all.txt"],
    ["ls 2> err.txt", "Write err.txt"],
    ["echo hi >&2; ls 2>&1 >/dev/null", "List files"],
    ["cargo test > run.log", "Run tests and write run.log"],
    ["git diff --output=a.patch", undefined],
    ["find . -fprint list", undefined],
    ["fd tmp -x rm", undefined],
    ["ls > 1", "Write files"],
    ["ls >& 2", "List files"],
    ["cat a | uniq - b", undefined],
    ["ls; trap 'rm a' EXIT", undefined],
    ["ls | awk '{ print > \"out\" }'", undefined],
    ["perl -pi -e s/a/b/ file", undefined],
    ["curl -so app.zip https://example.com/a", "Download files"],
    ["curl -s -o /dev/null https://example.com/a", "Run curl"],
    ["eval \"$X\"; ls", undefined],
    // The same subcommand, doing something else.
    ["git push -u origin main", "Push commits"],
    ["git push --force-with-lease origin HEAD:main", "Push commits"],
    ["git push origin --delete old", undefined],
    ["git push -d origin old", undefined],
    ["git push -fd origin old", undefined],
    ["git push origin :old", undefined],
    ["git push origin +:old", undefined],
    ["git push --mirror", undefined],
    ["git push --dry-run origin main", undefined],
    ["git push -n origin main", undefined],
    ["git commit -nm 'fix: a'", "Commit changes"],
    ["git commit --dry-run", "Run git commit"],
    ["git commit --short", "Run git commit"],
    ["git add -A", "Stage files"],
    ["git add -- a.ts", "Stage files"],
    ["git add -n .", "Run git add"],
    ["git add -An", "Run git add"],
    ["git fetch --prune", "Run git fetch"],
    ["git pull --dry-run", "Run git pull"],
    ["git add --help", "Run git add"],
    ["rm --help", "Run rm"],
    ["cargo test --no-run", "Run cargo test"],
    ["pytest --collect-only", "Run pytest"],
    ["cargo test -- --nocapture", "Run tests"],
    ["wget https://example.com/a.zip", "Download files"],
    ["wget -O a.zip https://example.com/a", "Download files"],
    ["wget -qO- https://example.com/a", "Run wget"],
    ["wget -q -O - https://example.com/a", "Run wget"],
    ["curl -so/dev/null https://example.com/a", "Run curl"],
    ["curl -o - https://example.com/a", "Run curl"],
    ["curl -fsSLO https://example.com/a", "Download files"],
    // After `--` a dash starts a file name.
    ["git diff | tee -- -patch", undefined],
    ["git diff | tee -- patch", "Read the diff and write patch"],
    ["git diff | tee -", undefined],
    ["grep -- -foo src", undefined],
    ["rm -- -old", undefined],
    // The delete is named, not counted in "and 2 more".
    ["ls; cat a; grep foo b; rm c", "Delete files, list files and 2 more"],
    ["cat a; ls; cp a b; rm c", "Delete files, copy files and 2 more"],
    // A wrapper's own flags.
    ["sudo -n rm file", "Delete files"],
    ["sudo -u app rm file", "Delete files"],
    ["ls | xargs -n 1 rm", "List files and delete files"],
    ["sudo --unknown x rm file", undefined],
    ["command -v rm", undefined],
    // Quotes, comments and heredocs.
    ['git status; echo "<<EOF"\nrm file', "Check git status and delete files"],
    ["git status # it's fine\nrm file", "Check git status and delete files"],
    ["git status; r'm' file", "Check git status and delete files"],
    ["cat <<A <<B > out\nls\nA\nls\nB\nrm file", "Write out and delete files"],
    ["cat <<EOF > out\n$(rm file)\nEOF", undefined],
    ['ls "$(rm file)"', undefined],
    ["ls 'unclosed", undefined],
    // Substitutions, functions, arrays, tests.
    ["cat $(rm file) a", "Delete files and read files"],
    ["ls `rm file`", "Delete files and list files"],
    ["f() { rm file; }; ls", "Delete files and list files"],
    ["A=(rm file); ls", "List files"],
    ["if [[ $a > b && -f c ]]; then rm file; fi", "Delete files"],
    ["ls; $TOOL rm", undefined],
    ["ls; source deploy.sh", "List files and run deploy.sh"],
  ];
  for (const [command, title] of honest) it(`does not mislead on ${JSON.stringify(command)}`, () => expect(commandTitle(command)).toBe(title as string));

  it("never throws, and answers text or nothing, whatever the command", () => {
    const parts = ["ls", "rm", "sed", "git", "cat", "bash", "-c", "-i", "-n", "xargs", "sudo", "constructor", "__proto__", "hasOwnProperty", "toString", "'", '"', "`", "$", "$(", "${", "(", ")", "((", "))",
      "{", "}", "[[", "]]", "<<EOF", "<<-'A B'", "EOF", "<<<", "<", ">", ">>", ">&", "&>", "2>&1", ">|", "|", "||", "&&", "&", ";", ";;", "\\", "\n", "\r", "\t", " ", " ", " ", "#", "=", "A=(", "*", "~", "/", "é", "漢", "\u{1f600}", "\ud800", "\0", "\u2028"];
    let seed = 188;
    const next = (n: number) => { seed = (seed * 1103515245 + 12345) % 2147483648; return seed % n; };
    for (let i = 0; i < 20_000; i += 1) {
      const command = Array.from({ length: 1 + next(14) }, () => parts[next(parts.length)]).join("");
      const title = commandTitle(command);
      if (title !== undefined && (typeof title !== "string" || title === "" || title.includes("\n"))) throw new Error(JSON.stringify([command, title]));
    }
    for (const part of parts) commandTitle(part.repeat(Math.floor(20_000 / part.length)));
  });

  it("stays silent when no step is worth naming", () => {
    for (const c of ["", "cd src", "echo done", "$TOOL --x", "X=1", "x".repeat(20_001)]) expect(commandTitle(c)).toBeUndefined();
  });
});

describe("the title on the card", () => {
  let view: Mounted | null = null;
  beforeEach(() => useSettingsStore.setState({ shellCommandStyle: "terminal" }));
  afterEach(async () => { await view?.unmount(); view = null; useSettingsStore.setState({ shellCommandStyle: realShellStyle }); });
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
    expect(document.querySelector("[data-bash-block]")!.textContent).toBe("BashStopped$cd src"); // the call has no result
  });

  it("keeps a compact row's argument bright", async () => {
    view = await mount(call("WebSearch", { query: "rust axum sse" }));
    const line = document.querySelector("[data-tool-row] .truncate > span")!;
    expect(line.className).toContain("[&>span]:text-text-primary");
    expect(line.querySelector(":scope > span")!.textContent).toBe("rust axum sse");
  });
});
