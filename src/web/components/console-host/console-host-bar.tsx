/**
 * PPM's own strip above the service's viewer, outside its frame: which way the session goes, a
 * short note (a file sent, a restart asked for), and PPM's own actions on the machine (files
 * copied there, restart). Kept outside the frame on purpose: the frame takes no instruction from
 * PPM, and these act with the signed-in user's rights, not through the service.
 *
 * The actions are plain buttons rather than a menu: a menu would open over the frame, and while
 * anything of PPM's is drawn over it the viewer's click guard holds every click (see
 * `console-host-frame-presence.ts`). Their names are native `title`s for the same reason —
 * PPM's tooltips are hidden while the frame is on screen.
 */
import { useState } from "react";
import { ArrowLeft, Download, ExternalLink, Power, X } from "@/lib/icons";
import { ICON_CONTROL_SIZE, TEXT_CONTROL_HEIGHT } from "@/lib/control-size";
import { cn } from "@/lib/utils";
import { CopiedFilesDialog, RestartMachineDialog } from "./console-host-machine-dialogs";

export interface BarNote { text: string; tone: "info" | "error" }

const ICON_BUTTON = cn(ICON_CONTROL_SIZE, "inline-flex shrink-0 items-center justify-center rounded-md hover:bg-white/10");

export function ConsoleHostBar({ label, actions, note, filesOpen, onFilesOpenChange, onClose, onOpenWindow, onBackToOrdinary }: {
  label: string;
  /** Files and restart, once a session can be opened (they make no sense before that). */
  actions: boolean;
  note?: BarNote | null;
  /** Lifted so the framed page's "fetch copied files" button can open the same list. */
  filesOpen: boolean;
  onFilesOpenChange: (open: boolean) => void;
  /** Shown on the phone, where the box has no window title bar to close it from. */
  onClose?: () => void;
  /** Moves the session to a browser window of its own (absent in that window itself). */
  onOpenWindow?: () => void;
  /** Given on the admin door: closes it and returns to PPM's own viewer. */
  onBackToOrdinary?: () => void;
}) {
  const [restartOpen, setRestartOpen] = useState(false);
  return (
    // `max-md:pr-10`: on a phone the app's BETA ribbon sits in the top-right 40px square (app.tsx);
    // it is hidden while a frame is shown, and kept clear of the rest of the time.
    <div className="flex h-7 shrink-0 items-center pt-[env(safe-area-inset-top,0px)] box-content gap-2 border-b border-white/10 bg-neutral-900 px-2 max-md:pr-10 text-[11.5px] text-white/80" data-testid="console-host-bar">
      <span className="shrink-0">{label}</span>
      {onBackToOrdinary && (
        // Text, because an arrow alone does not say back to what.
        <button type="button" onClick={onBackToOrdinary} data-testid="console-host-back-to-ordinary"
          className={cn(TEXT_CONTROL_HEIGHT, "inline-flex shrink-0 items-center gap-1 rounded-full bg-white/10 px-2.5 text-[11.5px] text-white hover:bg-white/20")}>
          <ArrowLeft className="size-3.5" />Back to normal view
        </button>
      )}
      <span
        className={cn("min-w-0 flex-1 truncate", note?.tone === "error" ? "text-red-300" : "text-white/60")}
        role="status"
        data-testid="console-host-bar-note"
      >
        {note?.text ?? ""}
      </span>
      {actions && (
        <>
          <button type="button" className={ICON_BUTTON} title="Files copied on this machine" aria-label="Files copied on this machine"
            data-testid="console-host-copied" onClick={() => onFilesOpenChange(true)}>
            <Download className="size-4" />
          </button>
          <button type="button" className={ICON_BUTTON} title="Restart this machine…" aria-label="Restart this machine"
            data-testid="console-host-restart" onClick={() => setRestartOpen(true)}>
            <Power className="size-4" />
          </button>
        </>
      )}
      {onOpenWindow && (
        <button type="button" className={ICON_BUTTON} title="Open in new window" aria-label="Open in new window"
          data-testid="console-host-open-new-window" onClick={onOpenWindow}>
          <ExternalLink className="size-4" />
        </button>
      )}
      {onClose && (
        <button type="button" aria-label="Close Remote Desktop" title="Close" data-testid="console-host-close" onClick={onClose}
          className={cn(ICON_BUTTON, "md:hidden")}>
          <X className="size-4" />
        </button>
      )}
      <CopiedFilesDialog open={filesOpen} onClose={() => onFilesOpenChange(false)} />
      <RestartMachineDialog open={restartOpen} onClose={() => setRestartOpen(false)} />
    </div>
  );
}
