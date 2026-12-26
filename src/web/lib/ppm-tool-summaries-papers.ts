/**
 * The header lines of the signed-paper tools (ppm/482, `ppm-server/src/papers/tools.rs`): on the PPM Assistant's
 * server `paper_propose` (the user signs on a card), `paper_use`, `paper_list` and `paper_revoke`; on every chat's
 * session server `paper_use` (a paper presented for the next call) and `blind_check_submit` (a chat's own check of
 * a pull request). Each line names the paper (P-…) and what it allows, or the PR and the verdict, read from the
 * answer when there is one and from the arguments otherwise; a refusal still gives a line from the arguments.
 */
import { isObj, joinParts, jsonAnswer, labelFor, oneLine, plural, str, type PpmToolContext, type PpmToolSummary } from "./ppm-tool-summary-types";

export const PAPER_TOOLS = ["paper_propose", "paper_use", "paper_list", "paper_revoke", "blind_check_submit"] as const;

const VERDICTS: Record<string, string> = { match: "matches", differs: "differs", unsure: "unsure" };

const ACTIONS: Record<string, string> = {
  claude_limit_reset: "Claude limit reset",
  codex_reset_credit: "Codex reset credit",
};

/** What a proposal asks the user to sign, from its arguments: "Claude limit reset · account a-1". */
function proposed(args: Record<string, unknown>): string | undefined {
  const call = isObj(args.call) ? args.call : {};
  const action = str(call.action);
  return joinParts(action ? (ACTIONS[action] ?? oneLine(action, 30)) : undefined, str(call.accountId) ? `account ${oneLine(str(call.accountId)!, 24)}` : undefined);
}

export function paperToolSummary(ctx: PpmToolContext): PpmToolSummary | null {
  const answer = ctx.ok ? jsonAnswer(ctx.text) : null;
  const paper = str(answer?.paper) ?? str(ctx.args.paper);
  const allows = str(answer?.allows);
  const left = answer?.usesLeft;
  const usesLeft = typeof left === "number" && Number.isInteger(left) && left >= 0 ? left : undefined;
  switch (ctx.tool) {
    case "paper_propose":
      return {
        label: labelFor(ctx, "Ask to sign a paper", "Paper signed"),
        detail: joinParts(paper, allows ? oneLine(allows, 70) : proposed(ctx.args)),
      };
    case "paper_use":
      return {
        label: labelFor(ctx, "Present a paper", "Paper presented"),
        detail: joinParts(paper, allows ? oneLine(allows, 70) : undefined),
        badge: usesLeft !== undefined ? `${plural(usesLeft, "use")} left` : undefined,
      };
    case "paper_list": {
      const list = answer?.papers;
      const papers = Array.isArray(list) ? list.length : undefined;
      return {
        label: labelFor(ctx, "Read the paper book", "Read the paper book"),
        detail: paper ?? (ctx.args.all === true ? "all papers" : undefined),
        badge: papers !== undefined ? plural(papers, "paper") : undefined,
      };
    }
    case "paper_revoke":
      return {
        label: labelFor(ctx, "Revoke a paper", "Paper revoked"),
        detail: joinParts(paper, allows ? oneLine(allows, 70) : undefined),
      };
    case "blind_check_submit": {
      const repo = str(ctx.args.repo);
      const pr = typeof ctx.args.pr === "number" && Number.isInteger(ctx.args.pr) && ctx.args.pr > 0 ? `#${ctx.args.pr}` : undefined;
      const verdict = str(ctx.args.verdict);
      const commit = str(ctx.args.commit);
      return {
        label: labelFor(ctx, "Record a blind check", "Blind check recorded"),
        detail: joinParts(repo && pr ? `${oneLine(repo, 40)} ${pr}` : repo ? oneLine(repo, 40) : pr, verdict ? (VERDICTS[verdict] ?? oneLine(verdict, 20)) : undefined, commit ? commit.slice(0, 7) : undefined),
      };
    }
    default:
      return null;
  }
}
