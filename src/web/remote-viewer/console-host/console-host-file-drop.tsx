/**
 * Sending files to the machine and fetching the files copied there. The console host itself
 * never moves files: PPM does, with the signed-in user's own rights. So this only hands the
 * request on — to PPM's page by `postMessage` on the direct path (the viewer is a frame there),
 * or to a callback on the relay path (the viewer runs inside PPM).
 *
 * Dropping files anywhere on the viewer works too; the overlay appears only while something is
 * being dragged over it. The two buttons (`ConsoleHostFileButtons`) live in the viewer's strip,
 * not over the picture, whose bottom right is the host's system tray.
 */
import { useRef, useState } from "react";
import { Download, Upload } from "@/lib/icons";
import { Button } from "@/components/ui/button";
import { TEXT_BUTTON } from "@/lib/control-size";
import { cn } from "@/lib/utils";

export interface ConsoleHostFileHandlers {
  onSendFiles: (files: File[]) => void;
  onPullCopiedFiles: () => void;
}

/** Catches files dragged over the picture, without taking clicks from it. */
export function ConsoleHostFileDrop({ onSendFiles }: Pick<ConsoleHostFileHandlers, "onSendFiles">) {
  const [dragging, setDragging] = useState(false);
  const depth = useRef(0);
  const hasFiles = (e: React.DragEvent) => Array.from(e.dataTransfer.types).includes("Files");

  return (
    <>
      <div
        className={cn("absolute inset-0 z-30", dragging ? "pointer-events-auto" : "pointer-events-none")}
        data-testid="console-host-drop-target"
        onDragEnter={(e) => { if (!hasFiles(e)) return; depth.current++; setDragging(true); }}
        onDragLeave={() => { depth.current = Math.max(0, depth.current - 1); if (depth.current === 0) setDragging(false); }}
        onDragOver={(e) => { if (hasFiles(e)) e.preventDefault(); }}
        onDrop={(e) => {
          e.preventDefault();
          depth.current = 0;
          setDragging(false);
          const files = Array.from(e.dataTransfer.files);
          if (files.length) onSendFiles(files);
        }}
      >
        {dragging && (
          <div className="flex h-full w-full items-center justify-center border-2 border-dashed border-primary bg-black/60 text-sm text-white">
            Drop to send to the machine's Downloads folder
          </div>
        )}
      </div>
    </>
  );
}

/** Send file and Get copied files, laid out by the viewer's strip. */
export function ConsoleHostFileButtons({ onSendFiles, onPullCopiedFiles, compact }: ConsoleHostFileHandlers & { compact?: boolean }) {
  const input = useRef<HTMLInputElement | null>(null);
  return (
    <>
      <div className="flex gap-1.5" data-testid="console-host-file-buttons">
        <Button variant="secondary" className={TEXT_BUTTON} onClick={() => input.current?.click()} data-testid="console-host-send-file">
          <Upload className="size-3.5" /> {compact ? "Send" : "Send file"}
        </Button>
        <Button variant="secondary" className={TEXT_BUTTON} onClick={onPullCopiedFiles} data-testid="console-host-pull-files">
          <Download className="size-3.5" /> {compact ? "Get copied" : "Get copied files"}
        </Button>
        <input
          ref={input}
          type="file"
          multiple
          hidden
          onChange={(e) => {
            const files = Array.from(e.target.files ?? []);
            e.target.value = "";
            if (files.length) onSendFiles(files);
          }}
          data-testid="console-host-file-input"
        />
      </div>
    </>
  );
}
