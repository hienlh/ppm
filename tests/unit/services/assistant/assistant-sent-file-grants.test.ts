/**
 * A file the user sends the PPM Assistant from Telegram is readable at once by the session it was
 * delivered to, and by nothing else: one exact file, never its folder, never another upload (a
 * composer attachment, another chat's file, a path the AI makes up), never in another session.
 */
import "../../../test-setup.ts";
import { afterEach, describe, expect, it } from "bun:test";
import { rmSync, symlinkSync, writeFileSync } from "node:fs";
import { setSessionMigratedTo } from "../../../../src/services/db.service.ts";
import { join } from "node:path";
import { ensureUploadsDir } from "../../../../src/services/chat-upload-storage.service.ts";
import { sentFileGrants } from "../../../../src/services/assistant/assistant-sent-file-grants.ts";
import { assistantToolDecision, assistantToolTouchesPrivate } from "../../../../src/services/assistant/assistant-tool-policy.ts";
import { assistantClaudeDecision, assistantCommandApprovalVerdict } from "../../../../src/services/assistant/assistant-shell-decision.ts";
import { judgeReadPath } from "../../../../src/services/assistant/readonly-shell/readonly-path-check.ts";
import { canonicalPath } from "../../../../src/services/design/design-tool-policy.ts";

let n = 0;
/** A file saved the way the Telegram bridge saves one. */
function telegramFile(name = "contract.pdf"): string {
  const path = join(ensureUploadsDir(), `${(0xa0000000 + n++).toString(16)}-tg-${name}`);
  writeFileSync(path, "%PDF-1.4\n");
  return path;
}
/** A composer upload: same folder, not one of the bridge's names. */
function composerUpload(): string {
  const path = join(ensureUploadsDir(), `${(0xb0000000 + n++).toString(16)}-notes.pdf`);
  writeFileSync(path, "%PDF-1.4\n");
  return path;
}

const ctxFor = (sessionId: string) => ({ projectRoots: [] as string[], installRoot: null, grantedFiles: sentFileGrants.forSessions([sessionId]) });

afterEach(() => sentFileGrants.clear());

describe("a file sent from Telegram, in the session it reached", () => {
  it("is read with no card", async () => {
    const file = telegramFile();
    sentFileGrants.grant("asst-a", [file]);
    expect(assistantToolDecision("Read", { file_path: file }, ctxFor("asst-a"))).toBe("allow");
    // The decision the Claude provider asks for, built the way it builds it.
    expect(await assistantClaudeDecision("asst-a", "Read", { file_path: file }, ctxFor("asst-a"))).toEqual({ decision: "allow", via: "policy" });
    expect(assistantToolTouchesPrivate("Read", { file_path: file }, ctxFor("asst-a"))).toBe(false);
  });

  it("is read by a read-only command with no card (Claude's shell, Codex's commands)", async () => {
    const file = telegramFile("report.txt");
    sentFileGrants.grant("asst-b", [file]);
    const ctx = { projectRoots: [], home: "/nonexistent-home", installRoot: null, grantedFiles: sentFileGrants.forSessions(["asst-b"]) };
    expect(judgeReadPath(file, ctx, { recursive: false }).verdict).toBe("readonly");
    const command = process.platform === "win32"
      ? { shell: "powershell" as const, script: `Get-Content -LiteralPath '${file}'` }
      : { shell: "bash" as const, script: `cat ${file}` };
    expect(await assistantCommandApprovalVerdict(command, ctx)).toMatchObject({ accept: true });
    // The same command in a session the file was not sent to asks.
    expect(await assistantCommandApprovalVerdict(command, { ...ctx, grantedFiles: [] })).toMatchObject({ accept: false });
  });
});

describe("a session Codex renamed", () => {
  it("keeps the grant made under its first id, and lends it to no other chat", () => {
    const file = telegramFile();
    const first = `codex-first-${n}`, renamed = `codex-renamed-${n}`;
    sentFileGrants.grant(first, [file]);
    setSessionMigratedTo(first, renamed);
    expect(assistantToolDecision("Read", { file_path: file }, ctxFor(renamed))).toBe("allow");
    expect(assistantToolDecision("Read", { file_path: file }, ctxFor(`codex-unrelated-${n}`))).toBe("ask");
  });

  it("loses a grant taken back after a failed send", () => {
    const file = telegramFile();
    sentFileGrants.grant("asst-revoked", [file]);
    sentFileGrants.revoke("asst-revoked", [file]);
    expect(assistantToolDecision("Read", { file_path: file }, ctxFor("asst-revoked"))).toBe("ask");
  });
});

describe("everything else in uploads still asks", () => {
  it("another session's file", () => {
    const file = telegramFile();
    sentFileGrants.grant("asst-c", [file]);
    expect(assistantToolDecision("Read", { file_path: file }, ctxFor("asst-other"))).toBe("ask");
  });

  it("another Telegram file the session was never sent", () => {
    const mine = telegramFile();
    const other = telegramFile("other.pdf");
    sentFileGrants.grant("asst-d", [mine]);
    expect(assistantToolDecision("Read", { file_path: other }, ctxFor("asst-d"))).toBe("ask");
  });

  it("a composer upload, which the bridge never grants even when asked to", () => {
    const upload = composerUpload();
    sentFileGrants.grant("asst-e", [upload]);
    expect(sentFileGrants.forSessions(["asst-e"])).toEqual([]);
    expect(assistantToolDecision("Read", { file_path: upload }, ctxFor("asst-e"))).toBe("ask");
  });

  it("a path the AI makes up, and PPM's database beside the uploads", () => {
    const file = telegramFile();
    sentFileGrants.grant("asst-f", [file, "/etc/passwd", join(ensureUploadsDir(), "..", "ppm.db")]);
    expect(sentFileGrants.forSessions(["asst-f"])).toEqual([canonicalPath(file)!]);
    expect(assistantToolDecision("Read", { file_path: join(ensureUploadsDir(), "..", "ppm.db") }, ctxFor("asst-f"))).toBe("ask");
  });

  it("a search over the uploads folder, even with a file granted in it", () => {
    const file = telegramFile();
    sentFileGrants.grant("asst-g", [file]);
    expect(assistantToolDecision("Glob", { pattern: "*", path: ensureUploadsDir() }, ctxFor("asst-g"))).toBe("ask");
    expect(assistantToolDecision("Grep", { pattern: "x", path: ensureUploadsDir() }, ctxFor("asst-g"))).toBe("ask");
    expect(assistantToolDecision("Grep", { pattern: "x", path: file }, ctxFor("asst-g"))).toBe("ask");
    const ctx = { projectRoots: [], home: "/nonexistent-home", installRoot: null, grantedFiles: sentFileGrants.forSessions(["asst-g"]) };
    expect(judgeReadPath(file, ctx, { recursive: true }).verdict).toBe("ask");
  });

  it("a write to the granted file", () => {
    const file = telegramFile();
    sentFileGrants.grant("asst-h", [file]);
    expect(assistantToolDecision("Write", { file_path: file, content: "x" }, ctxFor("asst-h"))).toBe("ask");
    expect(assistantToolTouchesPrivate("Write", { file_path: file }, ctxFor("asst-h"))).toBe(true);
  });

  it("a link swapped in for the granted file after the grant", () => {
    if (process.platform === "win32") return; // symlinks need a privilege on Windows
    const file = telegramFile();
    sentFileGrants.grant("asst-i", [file]);
    const secret = join(ensureUploadsDir(), "..", "link-test-secret.txt");
    writeFileSync(secret, "secret");
    rmSync(file);
    symlinkSync(secret, file);
    expect(assistantToolDecision("Read", { file_path: file }, ctxFor("asst-i"))).toBe("ask");
  });

  it("a program that parses the file rather than printing it (sqlite3, file)", async () => {
    if (process.platform === "win32") return; // bash commands are judged on POSIX hosts
    const db = telegramFile("data.db");
    sentFileGrants.grant("asst-j", [db]);
    const ctx = { projectRoots: [], home: "/nonexistent-home", installRoot: null, grantedFiles: sentFileGrants.forSessions(["asst-j"]) };
    expect(await assistantCommandApprovalVerdict({ shell: "bash", script: `cat ${db}` }, ctx)).toMatchObject({ accept: true });
    expect(await assistantCommandApprovalVerdict({ shell: "bash", script: `sqlite3 -readonly ${db} 'SELECT 1'` }, ctx)).toMatchObject({ accept: false });
    expect(await assistantCommandApprovalVerdict({ shell: "bash", script: `file ${db}` }, ctx)).toMatchObject({ accept: false });
  });

  it("parsing is judged as never granted by the path rule itself", () => {
    const file = telegramFile("data.db");
    sentFileGrants.grant("asst-k", [file]);
    const ctx = { projectRoots: [], home: "/nonexistent-home", installRoot: null, grantedFiles: sentFileGrants.forSessions(["asst-k"]) };
    expect(judgeReadPath(file, ctx, { recursive: false }).verdict).toBe("readonly");
    expect(judgeReadPath(file, ctx, { recursive: false, parses: true }).verdict).toBe("ask");
  });

  it("anything at all once no file was granted", () => {
    const file = telegramFile();
    expect(assistantToolDecision("Read", { file_path: file }, { projectRoots: [], installRoot: null })).toBe("ask");
  });
});
