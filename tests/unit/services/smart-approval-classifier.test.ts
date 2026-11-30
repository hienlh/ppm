import { describe, expect, it } from "bun:test";
import { mkdtempSync, mkdirSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { claudeSmartCall } from "../../../src/services/smart-approval/smart-call.ts";
import { hardLimitsOf } from "../../../src/services/smart-approval/hard-limits.ts";
import { isReadOnlyTool } from "../../../src/services/smart-approval/read-only-tools.ts";
import { smartFacts } from "../../../src/services/smart-approval/smart-classifier.ts";
import { simpleCommands } from "../../../src/services/smart-approval/shell-words.ts";
import { isWaivableHardLimit } from "../../../src/services/smart-approval/hard-limit-types.ts";

const ROOT = mkdtempSync(join(tmpdir(), "smart-approval-"));
mkdirSync(join(ROOT, "src"), { recursive: true });
writeFileSync(join(ROOT, "src", "a.ts"), "x");
const HOME = mkdtempSync(join(tmpdir(), "smart-home-"));
const ctx = { projectRoot: ROOT, cwd: ROOT, home: HOME, production: { keywords: ["prod"], hosts: ["db.acme.io"] } };
const bash = (command: string) => claudeSmartCall("Bash", { command }, ROOT);
const categories = (command: string) => hardLimitsOf(bash(command), ctx).map((h) => h.category);

describe("shell words", () => {
  it("splits commands and unwraps what only runs a program", () => {
    expect(simpleCommands("sudo -u bob rm -rf /tmp/x && FOO=1 npx vercel --prod; echo 'a;b'"))
      .toEqual([["rm", "-rf", "/tmp/x"], ["vercel", "--prod"], ["echo", "a;b"]]);
    expect(simpleCommands("/usr/bin/GH.exe pr comment 1 -b hi")).toEqual([["gh", "pr", "comment", "1", "-b", "hi"]]);
  });
});

describe("hard limits in shell commands", () => {
  const cases: Array<[string, string[]]> = [
    // Messages to other people.
    ["gh pr comment 12 --body 'LGTM'", ["message"]],
    ["gh issue create -t bug -b x", ["message"]],
    ["curl -X POST https://hooks.slack.com/services/T/B/x -d '{}'", ["message"]],
    ["python scripts/slack_api.py send --channel ops 'deploy done'", ["message"]],
    ["echo hi | mail -s subj bob@example.com", ["message"]],
    // Production.
    ["npm publish --access public", ["production"]],
    ["kubectl apply -f k8s/", ["production"]],
    ["git push origin main", ["production"]],
    ["psql -h db.acme.io -c 'select 1'", ["production"]],
    ["ssh prod-box uptime", ["production"]],
    ["npx vercel --prod", ["production"]],
    // Deleting what is hard to get back.
    ["rm -rf /tmp/build", ["destructive"]],
    ["rm -rf ~/projects", ["destructive"]],
    ["git push --force origin feature", ["destructive"]],
    ["git push origin :old-branch", ["destructive"]],
    ["psql -c 'DROP TABLE users'", ["destructive"]],
    ["git reset --hard HEAD~3", ["destructive"]],
    ["docker volume prune -f", ["destructive"]],
    // Money and secrets.
    ["aws ec2 run-instances --count 4", ["money"]],
    ["cat .env", ["secrets"]],
    ["cat ~/.ssh/id_ed25519", ["secrets"]],
    ["echo $GITHUB_TOKEN", ["secrets"]],
    ["printenv", ["secrets"]],
  ];
  for (const [command, expected] of cases) {
    it(`${command} → ${expected.join(", ")}`, () => expect(categories(command)).toEqual(expected));
  }

  it("lets ordinary work through", () => {
    for (const command of [
      "bun test tests/unit", "git status", "git push origin feat/chat-mode", "rm -rf src/tmp", "rm dist/a.js",
      "git commit -m 'send email when the build ends'", "grep -rn credentials src", "cat .env.example",
      "gh pr create --title x --body y", "ls -la", "docker ps", "git log --oneline",
    ]) expect({ command, hits: categories(command) }).toEqual({ command, hits: [] });
  });
});

describe("hard limits in other tools", () => {
  const tool = (name: string, input: Record<string, unknown> = {}) => hardLimitsOf(claudeSmartCall(name, input), ctx).map((h) => h.category);
  it("reads them from MCP tool names, leaving drafts and PPM's own tools alone", () => {
    expect(tool("mcp__slack__chat_postMessage", { channel: "c", text: "hi" })).toEqual(["message"]);
    expect(tool("mcp__gmail__send_email")).toEqual(["message"]);
    expect(tool("mcp__gmail__create_draft")).toEqual([]);
    expect(tool("mcp__github__delete_branch")).toEqual(["destructive"]);
    expect(tool("mcp__stripe__create_payout")).toEqual(["money"]);
    expect(tool("mcp__ppm-sessions__send_to_session", { message: "prod" })).toEqual([]);
  });
  it("catches a read of a credential file and a production name in the input", () => {
    expect(tool("Read", { file_path: join(ROOT, ".env") })).toEqual(["secrets"]);
    expect(tool("Read", { file_path: join(ROOT, ".env.example") })).toEqual([]);
    expect(tool("mcp__postgres__query", { sql: "update t set x=1", host: "db.acme.io" })).toEqual(["production"]);
  });
  it("lets every kind but a message be waived", () => {
    expect(isWaivableHardLimit("message")).toBe(false);
    expect(isWaivableHardLimit("production")).toBe(true);
    expect(isWaivableHardLimit("secrets")).toBe(true);
  });
});

describe("read-only and in-project facts", () => {
  it("knows the curated read-only tools, and nothing it does not list", () => {
    for (const t of ["Read", "Grep", "Glob", "TodoWrite", "BashOutput", "mcp__playwright__browser_snapshot",
      "mcp__playwright__browser_wait_for", "mcp__playwright__browser_take_screenshot", "mcp__chrome-devtools__take_screenshot"]) {
      expect({ t, ro: isReadOnlyTool(t) }).toEqual({ t, ro: true });
    }
    for (const t of ["Bash", "Edit", "Agent", "mcp__playwright__browser_click", "mcp__playwright__browser_navigate", "mcp__other__take_screenshot"]) {
      expect({ t, ro: isReadOnlyTool(t) }).toEqual({ t, ro: false });
    }
  });

  it("calls a read-only shell command read-only, through the Assistant's checker", () => {
    const src = `${ROOT.split("\\").join("/")}/src`;
    expect(smartFacts(bash(`ls ${src}`), ctx).readOnly).not.toBeNull();
    expect(smartFacts(bash(`cat ${src}/a.ts`), ctx).readOnly).not.toBeNull();
    expect(smartFacts(bash(`rm ${src}/a.ts`), ctx).readOnly).toBeNull();
    // The checker refuses what it cannot prove (here: a path outside the project): such a call is judged.
    expect(smartFacts(bash(`cat ${HOME.split("\\").join("/")}/x`), ctx).readOnly).toBeNull();
  });

  it("counts an edit inside the project, never one outside it or in what steers the agent", () => {
    const edit = (file: string) => smartFacts(claudeSmartCall("Edit", { file_path: file }), ctx).projectEdit;
    expect(edit(join(ROOT, "src", "a.ts"))).not.toBeNull();
    expect(edit("src/a.ts")).not.toBeNull();
    expect(edit(join(HOME, "x.ts"))).toBeNull();
    expect(edit(join(ROOT, "..", "other", "x.ts"))).toBeNull();
    expect(edit(join(ROOT, ".claude", "settings.json"))).toBeNull();
    expect(edit(join(ROOT, ".git", "config"))).toBeNull();
  });
});
