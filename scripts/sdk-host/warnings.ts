// The Claude Agent SDK warns (`process.emitWarning`, code CLAUDE_SDK_CAN_USE_TOOL_SHADOWED) on every query it opens with
// `canUseTool` set under `bypassPermissions`, or with bare `allowedTools` entries: the CLI approves those calls before
// the callback is asked. PPM hands `canUseTool` to every chat on purpose: under Bypass the CLI still asks it for
// AskUserQuestion (measured, CLI 2.x: with no callback the tool is "disabled for this session"), and Rust's hard-limit
// PreToolUse hook is what gates Bypass, not the callback. The warning is then the same multi-line stack on every open,
// so this drops that one code and nothing else: any other warning still reaches stderr.
export const SHADOWED_CODE = "CLAUDE_SDK_CAN_USE_TOOL_SHADOWED";

type Emit = (warning: string | Error, ...rest: unknown[]) => void;

/** The `code` of an `emitWarning` call: `(warning, type?, code?, ctor?)`, `(warning, options)`, or the Error's own. */
export function warningCode(warning: string | Error, rest: unknown[]): string | undefined {
  const [first, second] = rest;
  if (first && typeof first === "object") return (first as { code?: string }).code;
  if (typeof second === "string") return second;
  return typeof warning === "object" ? (warning as { code?: string }).code : undefined;
}

/** Wraps `target.emitWarning` so the shadowed-`canUseTool` warning is not emitted. Returns the original. */
export function silenceShadowedCanUseTool(target: { emitWarning: Emit }): Emit {
  const original = target.emitWarning;
  target.emitWarning = function (this: unknown, warning, ...rest) {
    if (warningCode(warning, rest) === SHADOWED_CODE) return;
    return original.call(target, warning, ...rest);
  };
  return original;
}
