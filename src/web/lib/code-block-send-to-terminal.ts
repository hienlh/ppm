/**
 * When a chat's code block offers "Send to terminal": it types the command into the project's terminal and waits for
 * the person's Enter, so they can read or edit it first (`runInTerminal` without `execute`). Kept exactly as TS main
 * shows it, beside the Run buttons: a block tagged as shell, or an untagged one starting with `$`, in a project chat
 * that is not the Assistant's own content, outside minimal mode. Unlike Run it is offered while the reply still
 * streams, since it runs nothing.
 */
export interface SendToTerminalInput {
  lang?: string | null;
  text: string;
  minimalMode: boolean;
  projectName?: string | null;
  assistantContent: boolean;
}

/** TS main's shell test for this button (`markdown-code-block.tsx` before the Run buttons). */
export function isMainShellBlock(lang: string | null | undefined, text: string): boolean {
  return /^(bash|sh|shell|zsh)$/.test(lang || "") || (!lang && text.startsWith("$"));
}

export function sendToTerminalShown(input: SendToTerminalInput): boolean {
  return !input.minimalMode && isMainShellBlock(input.lang, input.text) && !!input.projectName && !input.assistantContent;
}
