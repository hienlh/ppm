/** What a shell call's line shares: the command's colouring, and moving a running one to the background. */
import { createContext, useMemo } from "react";
import { tokenizeShell, type ShellTokenKind } from "@/lib/shell-highlight";

/**
 * Moves a running shell call to the background, by its tool_use id; null where nothing can. A Claude
 * chat's live CLI answers `background_tool`; another provider or an agent's window has no such action.
 */
export const ShellBackgroundContext = createContext<((toolUseId: string) => void) | null>(null);

const TOKEN_CLASS: Partial<Record<ShellTokenKind, string>> = {
  command: "font-semibold text-text",
  string: "text-text-2",
  flag: "text-text-2",
  var: "text-info",
  operator: "text-text-3",
};

/** The command with its program names in bold. */
export function ShellCommand({ command }: { command: string }) {
  const tokens = useMemo(() => tokenizeShell(command), [command]);
  return (
    <>
      {tokens.map((t, i) => {
        const cls = TOKEN_CLASS[t.kind];
        return cls ? <span key={i} className={cls} data-shell-token={t.kind}>{t.text}</span> : t.text;
      })}
    </>
  );
}
