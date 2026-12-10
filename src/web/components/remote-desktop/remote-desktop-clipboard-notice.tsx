/**
 * PPM's clipboard notice: the shared one, plus the host's install command for a missing
 * clipboard tool, run in PPM's own terminal. The console host page has no terminal, so the
 * shared notice only offers the button when it is given a way to run the command.
 */
import { runInTerminal } from "@/lib/run-in-terminal";
import {
  RemoteDesktopClipboardNotice as SharedClipboardNotice,
  type RemoteDesktopClipboardNoticeProps as SharedProps,
} from "@/remote-viewer/remote-desktop-clipboard-notice";
import type { RequirementAction } from "./use-remote-desktop-readiness";

export interface RemoteDesktopClipboardNoticeProps extends Omit<SharedProps, "missingToolAction" | "onRunCommand"> {
  missingToolAction?: RequirementAction | null;
}

export function RemoteDesktopClipboardNotice({ missingToolAction, ...rest }: RemoteDesktopClipboardNoticeProps) {
  return (
    <SharedClipboardNotice
      {...rest}
      missingToolAction={missingToolAction ? hostFixCommand(missingToolAction) : missingToolAction}
      onRunCommand={runInTerminal}
    />
  );
}

/** Only a terminal action has something to run; any other kind is shown without a button. */
export function hostFixCommand(action: RequirementAction): { label: string; command?: string } {
  return action.kind === "terminal" ? { label: action.label, command: action.command } : { label: action.label };
}
