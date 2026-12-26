/**
 * The signed-paper tools' line in the chat (ppm/482), read from what `ppm-server/src/papers/tools.rs` answers:
 * real answers, a refusal and odd input, under Claude's name and Codex's.
 */
import { describe, expect, it } from "bun:test";
import { ppmToolHasOwnLine, ppmToolSummary } from "../../../src/web/lib/ppm-tool-call";
import { PAPER_TOOLS } from "../../../src/web/lib/ppm-tool-summaries-papers";

const line = (name: string, input: unknown, output?: string, isError = false) => {
  const s = ppmToolSummary(name, input, { output, isError })!;
  return `${s.label}${s.detail ? ` · ${s.detail}` : ""}${s.badge ? ` [${s.badge}]` : ""}`;
};

const PAPER = "P-7F3K2M9QXA";
const ALLOWS = "Accounts → Claude → Use a free limit reset (account a-1)";
const PROPOSE = { tool: "settings_run", call: { action: "claude_limit_reset", accountId: "a-1" }, validUntil: "2026-12-26T08:00:00Z", reason: "reset at 07:30" };

describe("signed paper tool lines", () => {
  it("a proposal names what it asks to sign, then the paper the user signed", () => {
    expect(line("mcp__ppm-assistant__paper_propose", PROPOSE)).toBe("Ask to sign a paper · Claude limit reset · account a-1");
    const signed = JSON.stringify({ outcome: "signed", paper: PAPER, allows: ALLOWS, usesLeft: 1, state: "active" });
    expect(line("mcp__ppm-assistant__paper_propose", PROPOSE, signed)).toBe(`Paper signed · ${PAPER} · ${ALLOWS}`);
    expect(line("mcp__ppm-assistant__paper_propose", PROPOSE, JSON.stringify({ outcome: "declined", reason: "The user declined." }), true))
      .toBe("Ask to sign a paper · Claude limit reset · account a-1");
  });

  it("presenting a paper says what it allows and how many uses are left, under Codex's name too", () => {
    const held = JSON.stringify({ outcome: "held", paper: PAPER, allows: ALLOWS, usesLeft: 1 });
    expect(line("ppm_assistant:paper_use", { server: "ppm_assistant", tool: "paper_use", arguments: { paper: PAPER } }, held))
      .toBe(`Paper presented · ${PAPER} · ${ALLOWS} [1 use left]`);
    expect(line("mcp__ppm-assistant__paper_use", { paper: PAPER }, `Paper ${PAPER} cannot be used: the paper has expired.`, true))
      .toBe(`Present a paper · ${PAPER}`);
  });

  it("the book and a revocation name their paper", () => {
    expect(line("mcp__ppm-assistant__paper_list", {}, JSON.stringify({ papers: [{ paper: PAPER }, { paper: "P-0000000000" }] }))).toBe("Read the paper book [2 papers]");
    expect(line("mcp__ppm-assistant__paper_list", { all: true })).toBe("Read the paper book · all papers");
    expect(line("mcp__ppm-assistant__paper_revoke", { paper: PAPER }, JSON.stringify({ outcome: "revoked", paper: PAPER, allows: ALLOWS })))
      .toBe(`Paper revoked · ${PAPER} · ${ALLOWS}`);
  });

  it("a chat presents a paper and records a blind check on the session server, under both names", () => {
    const held = JSON.stringify({ outcome: "held", paper: PAPER, allows: "Merge PR #412 in nxsys/nxsys-backend", usesLeft: 0 });
    expect(line("mcp__ppm-sessions__paper_use", { paper: PAPER }, held)).toBe(`Paper presented · ${PAPER} · Merge PR #412 in nxsys/nxsys-backend [0 uses left]`);
    const check = { repo: "nxsys/nxsys-backend", pr: 412, commit: "0123456789abcdef0123456789abcdef01234567", verdict: "match", cases: [{}], sources: ["HMRC"] };
    expect(line("mcp__ppm-sessions__blind_check_submit", check)).toBe("Record a blind check · nxsys/nxsys-backend #412 · matches · 0123456");
    expect(line("ppm_sessions:blind_check_submit", { server: "ppm_sessions", tool: "blind_check_submit", arguments: { ...check, verdict: "differs" } }, JSON.stringify({ outcome: "recorded", id: 3 })))
      .toBe("Blind check recorded · nxsys/nxsys-backend #412 · differs · 0123456");
  });

  it("every paper tool has a line of its own, and odd input or output never shows 'undefined'", () => {
    for (const tool of PAPER_TOOLS) {
      expect(ppmToolHasOwnLine(tool)).toBe(true);
      for (const name of [`mcp__ppm-assistant__${tool}`, `ppm_assistant:${tool}`, `mcp__ppm-sessions__${tool}`, `ppm_sessions:${tool}`]) {
        for (const output of [undefined, "[1,2]", JSON.stringify({ paper: 7, allows: null, usesLeft: -1, papers: "x" }), "Error: refused"]) {
          const text = line(name, { id: 7, paper: 3, call: 5, all: "yes" }, output, output === "Error: refused");
          expect(text).not.toContain("undefined");
          expect(text).not.toContain(name);
        }
      }
    }
  });
});
