import { homedir } from "node:os";
import type { SmartCall } from "./smart-call.ts";

/**
 * Smart approvals' read-only check for a shell command, the async half of the classifier: the
 * PPM Assistant's parsers (PowerShell's own AST in a long-lived helper, the bash lexer) under the
 * wider `policy: "smart"` rule, which judges side effects only. A command it shows only reads
 * runs in every mode, without the judge.
 *
 * `looksReadOnly` is the same check with every argument PPM cannot spell out (`$f`, `"$(…)"`)
 * taken as a plain operand. It never lets a call run by itself: it only decides that a judge
 * that timed out or could not be reached is no reason to show a card.
 */

export interface SmartShellVerdict {
  /** Why the command only reads, or null. */
  readOnly: string | null;
  /** Whether it would only read if its computed arguments were plain operands. */
  looksReadOnly: boolean;
}

const NONE: SmartShellVerdict = { readOnly: null, looksReadOnly: false };

/** Cmdlets that hand back live system objects, whose reflection reaches a process's command line. */
export const LIVE_OBJECTS = /(?<![\w$.-])(get-process|gps|ps|get-ciminstance|gcim|get-wmiobject|gwmi|get-service|gsv)(?![\w-])/i;

export async function smartShellVerdict(call: SmartCall, projectRoot: string | undefined, home = homedir()): Promise<SmartShellVerdict> {
  if (call.kind !== "shell" || !projectRoot || !call.command.trim()) return NONE;
  const base = {
    projectRoots: [projectRoot], home, cwd: call.cwd ?? projectRoot, policy: "smart" as const,
    smartReflection: !LIVE_OBJECTS.test(call.command),
  };
  try {
    if (call.tool === "PowerShell") {
      const { classifyPowerShellCommand } = await import("../assistant/readonly-shell/powershell-readonly-classifier.ts");
      const strict = await classifyPowerShellCommand(call.command, base);
      if (strict.verdict === "readonly") return { readOnly: `the command only reads (${strict.reason})`, looksReadOnly: true };
      const loose = await classifyPowerShellCommand(call.command, { ...base, placeholderArguments: true });
      return { readOnly: null, looksReadOnly: loose.verdict === "readonly" };
    }
    if (call.tool === "Bash") {
      const { classifyBashCommand } = await import("../assistant/readonly-shell/bash-readonly-classifier.ts");
      const verdict = classifyBashCommand(call.command, base);
      return verdict.verdict === "readonly" ? { readOnly: `the command only reads (${verdict.reason})`, looksReadOnly: true } : NONE;
    }
  } catch {
    // The parsers fail closed by themselves; anything else is simply no verdict.
  }
  return NONE;
}
