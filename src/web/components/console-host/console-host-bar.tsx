/**
 * PPM's own strip above the service's viewer, outside its frame: which way the session goes and
 * a "…" menu for what PPM does on the machine itself (files copied there, restart). Kept outside
 * the frame on purpose: the frame takes no instruction from PPM, and these two act with the
 * signed-in user's rights, not through the service.
 */
import { useState } from "react";
import { Download, MoreHorizontal, Power, X } from "@/lib/icons";
import {
  DropdownMenu, DropdownMenuContent, DropdownMenuItem, DropdownMenuTrigger,
} from "@/components/ui/dropdown-menu";
import { ICON_CONTROL_SIZE } from "@/lib/control-size";
import { cn } from "@/lib/utils";
import { CopiedFilesDialog, RestartMachineDialog } from "./console-host-machine-dialogs";

export function ConsoleHostBar({ label, menu, filesOpen, onFilesOpenChange, onClose }: {
  label: string;
  /** The "…" menu, once a session can be opened (files and restart make no sense before that). */
  menu: boolean;
  /** Lifted so the framed page's "fetch copied files" button can open the same list. */
  filesOpen: boolean;
  onFilesOpenChange: (open: boolean) => void;
  /** Shown on the phone, where the box has no window title bar to close it from. */
  onClose?: () => void;
}) {
  const [restartOpen, setRestartOpen] = useState(false);
  return (
    // `max-md:pr-10`: on a phone the app's BETA ribbon sits in the top-right 40px square (app.tsx),
    // so the close button stays on the right, just clear of it.
    <div className="flex h-7 shrink-0 items-center pt-[env(safe-area-inset-top,0px)] box-content gap-2 border-b border-white/10 bg-neutral-900 px-2 max-md:pr-10 text-[11.5px] text-white/80" data-testid="console-host-bar">
      <span className="min-w-0 flex-1 truncate">{label}</span>
      {menu && <DropdownMenu>
        <DropdownMenuTrigger
          aria-label="More"
          data-testid="console-host-more"
          className={cn(ICON_CONTROL_SIZE, "inline-flex items-center justify-center rounded-md hover:bg-white/10")}
        >
          <MoreHorizontal className="size-4" />
        </DropdownMenuTrigger>
        <DropdownMenuContent align="end">
          <DropdownMenuItem onSelect={() => onFilesOpenChange(true)}>
            <Download className="size-4" />Files copied on this machine
          </DropdownMenuItem>
          <DropdownMenuItem variant="destructive" onSelect={() => setRestartOpen(true)} data-testid="console-host-restart">
            <Power className="size-4" />Restart this machine…
          </DropdownMenuItem>
        </DropdownMenuContent>
      </DropdownMenu>}
      {onClose && (
        <button
          type="button"
          aria-label="Close Remote Desktop"
          data-testid="console-host-close"
          onClick={onClose}
          className={cn(ICON_CONTROL_SIZE, "inline-flex items-center justify-center rounded-md hover:bg-white/10 md:hidden")}
        >
          <X className="size-4" />
        </button>
      )}
      <CopiedFilesDialog open={filesOpen} onClose={() => onFilesOpenChange(false)} />
      <RestartMachineDialog open={restartOpen} onClose={() => setRestartOpen(false)} />
    </div>
  );
}
