import { mcpParts, type SmartCall } from "./smart-call.ts";
import { simpleCommands } from "./shell-words.ts";

/**
 * Opening a pull request and commenting on one or on an issue. These are the project's own work,
 * and the user chose not to be asked about them (decisions.md, "After build": "ko hỏi"). They are
 * not a hard limit, and Smart runs them without asking the judge. Every other message to other
 * people (an email, Slack, Telegram to someone else, a new issue) still always asks.
 *
 * Only a command that does nothing else counts. A comment chained to anything (`&&`, `|`, `;`) is
 * checked like any other command, so the exemption cannot carry a second program with it.
 */

/** `gh pr create|comment|review|edit`, `gh issue comment`. */
function isPrDiscussionCommand(command: string): boolean {
  const commands = simpleCommands(command);
  if (commands.length !== 1) return false;
  const [prog, sub, verb] = commands[0]!;
  if (prog !== "gh") return false;
  // `gh api … repos/o/r/pulls/12/comments/34/replies`, `…/issues/12/comments`: the same comments,
  // through the API. Creating an issue (`repos/o/r/issues`) is not one of them.
  if (sub === "api") return commands[0]!.slice(2).some((a) => /(^|\/)(pulls|issues)\/\d+\/comments(\/\d+\/replies)?$|(^|\/)pulls\/comments\/\d+\/replies$/.test(a));
  return (sub === "pr" && /^(create|comment|review|edit)$/.test(verb ?? "")) || (sub === "issue" && verb === "comment");
}

/** A GitHub MCP server's tools that open a pull request or comment on one or on an issue. */
const GITHUB_PR_TOOLS = /^(create_pull_request|update_pull_request|add_issue_comment|add_pull_request_review_comment|add_comment_to_pending_review|add_reply_to_pull_request_comment|create_pending_pull_request_review|submit_pending_pull_request_review|create_and_submit_pull_request_review|pull_request_review_write)$/;

export function isPrDiscussionTool(tool: string): boolean {
  const mcp = mcpParts(tool);
  return !!mcp && /github/i.test(mcp.server) && GITHUB_PR_TOOLS.test(mcp.name);
}

/** Why the call is one of these, or null. */
export function prDiscussionReason(call: SmartCall): string | null {
  if (call.kind === "shell" && isPrDiscussionCommand(call.command)) {
    return "it opens or comments on a pull request or issue";
  }
  if (call.kind === "tool" && isPrDiscussionTool(call.tool)) return "it opens or comments on a pull request or issue";
  return null;
}
