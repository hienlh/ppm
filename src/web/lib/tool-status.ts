/**
 * What state a tool call is in, read from what was recorded (ppm/289): "Stopped" comes from the
 * CLI's own note or from a turn that ended without an answer, never from how long nothing happened.
 */
import type { ChatEvent } from "../../types/chat";

export type ToolStatus = "running" | "done" | "error" | "stopped" | "no-result";

/**
 * What the Claude CLI writes as the result of a call it did not let finish. The same list as
 * `INTERRUPTS` in `ppm-server/src/chat/claude_messages.rs`; a test keeps the two equal.
 */
export const CLI_INTERRUPT_NOTES: readonly string[] = [
  "[Request interrupted by user]",
  "[Request interrupted: the session ended before this agent finished. Nobody asked it to stop.]",
  "[Agent call interrupted: the process running this conversation stopped before this agent finished, so it returned no result. Nobody asked it to stop.]",
  "[Request interrupted by user for tool use]",
  "[Tool call did not complete: the turn was ended to deliver the message that follows. Nothing refused it; re-run it if still needed.]",
  "[Tool call interrupted: the session ended before this call's result was recorded, so its outcome is unknown. Check whether it took effect before relying on it or running it again.]",
  "[Tool call result not in this copy: this session was copied from another session before that session recorded this call's result. The call may have finished there, may still be running there, or may never have run. Check whether it took effect before relying on it or running it again.]",
  "The user doesn't want to take this action right now. STOP what you are doing and wait for the user to tell you how to proceed.",
  "[Tool call skipped: the turn was stopped before this call ran, by the check whose denial is on another call in this batch. Nothing refused this call and it had no effects; re-run it if still needed.]",
  "[Tool call skipped: the turn ended to deliver the message that follows before this call ran. Nothing refused it; re-run it if still needed.]",
];

/** Not an interruption: the call's outcome is simply not in this copy of the session. */
const NOT_IN_COPY = "[Tool call result not in this copy";

/** A command the CLI killed on its way out: it keeps the kill's exit code and says so after the output. */
const CUT_OFF = "\n\nThis command was cut off: it was killed while Claude Code was shutting down";

function interruption(output: string): ToolStatus | null {
  if (output.startsWith("Exit code ") && output.includes(CUT_OFF)) return "stopped";
  if (output.startsWith(NOT_IN_COPY)) return "no-result";
  // A refusal is the reader's own answer to the call, so it stays a failure.
  if (output.startsWith("The user doesn't want")) return null;
  return CLI_INTERRUPT_NOTES.some((note) => output.startsWith(note)) ? "stopped" : null;
}

/**
 * The status a Codex item PPM has no card for carries itself. Such an item is listed only once it
 * ran, as a call with no result, so a missing result says nothing about it.
 */
function codexItemStatus(tool: ChatEvent): ToolStatus | null {
  if (tool.type !== "tool_use") return null;
  const input = tool.input as { type?: unknown; id?: unknown; status?: unknown } | null | undefined;
  if (!input || input.type !== tool.tool || input.id !== tool.toolUseId) return null;
  const status = typeof input.status === "string" ? input.status : "";
  if (status === "failed" || status === "declined") return "error";
  return status === "inProgress" || status === "in_progress" ? null : "done";
}

export function toolStatus({ tool, result, running, impliedDone, answered, bgStatus }: {
  tool: ChatEvent;
  result?: ChatEvent;
  /** The turn that made the call is still running. */
  running: boolean;
  /** Something later could only have happened once this call finished. */
  impliedDone?: boolean;
  /** A question the reader answered, or a request they allowed: it has no result of its own. */
  answered?: boolean;
  /** A background agent's own report. */
  bgStatus?: string;
}): ToolStatus {
  if (bgStatus === "stopped") return "stopped";
  if (bgStatus === "failed") return "error";
  if (result?.type === "tool_result") {
    if (!result.isError) return "done";
    return interruption(String(result.output ?? "")) ?? "error";
  }
  if (answered || impliedDone) return "done";
  return codexItemStatus(tool) ?? (running ? "running" : "stopped");
}
