/**
 * PPM's own strip above the service's viewer, outside its frame: which way the session goes and
 * a "…" menu for what PPM does on the machine itself (files copied there, restart). Kept outside
 * the frame on purpose: the frame takes no instruction from PPM, and these two act with the
 * signed-in user's rights, not through the service.
 */
import { useState } from "react";
import { Download, MoreHorizontal, Power } from "@/lib/icons";
import {
  DropdownMenu, DropdownMenuContent, DropdownMenuItem, DropdownMenuTrigger,
} from "@/components/ui/dropdown-menu";
import { ICON_CONTROL_SIZE } from "@/lib/control-size";
import { cn } from "@/lib/utils";
import { CopiedFilesDialog, RestartMachineDialog } from "./console-host-machine-dialogs";

export function ConsoleHostBar({ label, filesOpen, onFilesOpenChange }: {
  label: string;
  /** Lifted so the framed page's "fetch copied files" button can open the same list. */
  filesOpen: boolean;
  onFilesOpenChange: (open: boolean) => void;
}) {
  const [restartOpen, setRestartOpen] = useState(false);
  return (
    <div className="flex h-7 shrink-0 items-center gap-2 border-b border-white/10 bg-neutral-900 px-2 text-[11.5px] text-white/80" data-testid="console-host-bar">
      <span className="min-w-0 flex-1 truncate">{label}</span>
      <DropdownMenu>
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
      </DropdownMenu>
      <CopiedFilesDialog open={filesOpen} onClose={() => onFilesOpenChange(false)} />
      <RestartMachineDialog open={restartOpen} onClose={() => setRestartOpen(false)} />
    </div>
  );
}
