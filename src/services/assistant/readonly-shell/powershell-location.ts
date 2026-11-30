import { isAbsolute, resolve } from "node:path";
import { isNode, str, type PsNode, type PsValue } from "./powershell-ast-types.ts";
import type { PsScope, Refusal } from "./powershell-judge-scope.ts";
import { judgeReadPath } from "./readonly-path-check.ts";

/**
 * `Set-Location` under Smart approvals: the commands a Smart chat writes start with one almost
 * every time (`Set-Location D:\Projects\app\backend; git diff …`). It changes only the folder the
 * rest of the script runs in, so it is accepted when its target is one literal folder the path
 * rule would let the chat read, and that folder becomes the working directory every later path
 * and `git` call is judged from. A computed target, a target outside the projects, or one given
 * by a pipe asks, exactly as a later command reading there would.
 */

export const LOCATION_COMMANDS = new Set(["set-location", "cd", "sl", "chdir", "pushd", "push-location"]);

function literalText(n: PsValue | undefined): string | undefined {
  if (!isNode(n)) return undefined;
  if (n.t !== "StringConstantExpressionAst") return undefined;
  const type = str(n, "StringConstantType");
  return type === "BareWord" || type === "SingleQuoted" || type === "DoubleQuoted" ? str(n, "Value") : undefined;
}

export function judgeLocation(args: readonly PsValue[], s: PsScope): Refusal {
  let target: string | undefined;
  if (args.length === 1) target = literalText(args[0]);
  else if (args.length === 2 && isNode(args[0]) && (args[0] as PsNode).t === "CommandParameterAst"
    && /^(path|literalpath)$/i.test(str(args[0] as PsNode, "ParameterName") ?? "") && !(args[0] as PsNode).Argument) {
    target = literalText(args[1]);
  }
  if (!target) return "Set-Location to a folder PPM cannot spell out";
  if (target.includes("`") || /[*?[\]]/.test(target) || /^[^\\/:]{2,}:/.test(target)) return `Set-Location ${target}: not a plain folder`;
  const base = s.ctx.cwd;
  const abs = isAbsolute(target) || /^[A-Za-z]:[\\/]/.test(target) ? target : base ? resolve(base, target) : undefined;
  if (!abs) return "Set-Location relative to a folder PPM cannot vouch for";
  const verdict = judgeReadPath(abs, { ...s.ctx, platform: s.platform }, { recursive: true });
  if (verdict.verdict === "ask") return verdict.reason;
  s.ctx = { ...s.ctx, cwd: abs };
  return null;
}
