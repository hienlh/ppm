/**
 * One thing the AI did, as one line (ppm/289): icon, name, what it was about, how it went. Every
 * tool, agent and thinking block is drawn on it; what a call sent and got back opens under it.
 * Styles are `.tool-line` in `globals.css`.
 */
import type { ReactNode } from "react";
import { ArrowUpRight, Check, ChevronRight, CircleHelp, Loader2, Square, XCircle } from "@/lib/icons";
import type { ToolStatus } from "@/lib/tool-status";

const STATUS: Record<ToolStatus, { Icon: React.ElementType; word: string }> = {
  running: { Icon: Loader2, word: "Running" },
  done: { Icon: Check, word: "Done" },
  error: { Icon: XCircle, word: "Failed" },
  stopped: { Icon: Square, word: "Stopped" },
  "no-result": { Icon: CircleHelp, word: "No result" },
};

/** What a state's icon or dot is called. */
export function statusLabel(status: ToolStatus): string {
  return STATUS[status].word;
}

/** The word a line writes beside its icon: only what a tick or a spinner does not already say. */
export function statusWord(status: ToolStatus): string | null {
  return status === "stopped" || status === "no-result" ? STATUS[status].word : null;
}

export function ToolLine({
  icon: Icon, name, meta, status, open, onToggle, opens, title, actions, error, below, children, toolUseId, attrs,
}: {
  icon: React.ElementType;
  /** The tool's name and what it was about; spans in it are the brighter part. */
  name: ReactNode;
  meta?: ReactNode;
  status: ToolStatus;
  /** Absent on a line that does not open in place. */
  open?: boolean;
  onToggle: () => void;
  /** The line leads somewhere else: an arrow in place of the chevron. */
  opens?: boolean;
  title?: string;
  /** Buttons beside the line. */
  actions?: ReactNode;
  /** Why it failed, shown while the line is closed too. */
  error?: ReactNode;
  /** Shown whether or not the line is open. */
  below?: ReactNode;
  children?: ReactNode;
  toolUseId?: string;
  attrs?: Record<`data-${string}`, string | undefined>;
}) {
  const { Icon: StatusIcon, word } = STATUS[status];
  return (
    <div {...attrs} className="tool-line" data-tool-ref={toolUseId} data-tool-status={status} data-open={open ? "" : undefined}>
      <div className="tl-head">
        <button type="button" className="tl-row" onClick={onToggle} aria-expanded={opens ? undefined : !!open} title={title}>
          <Icon className="tl-icon" aria-hidden="true" />
          <span className="tl-what">{name}</span>
          {meta && <span className="tl-meta">{meta}</span>}
          <span className="tl-st" role="img" aria-label={word}>
            <StatusIcon className={status === "running" ? "animate-spin motion-reduce:animate-none" : undefined} aria-hidden="true" />
          </span>
          {opens ? <ArrowUpRight className="tl-chev" aria-hidden="true" /> : <ChevronRight className="tl-chev" aria-hidden="true" />}
        </button>
        {actions && <span className="tl-acts">{actions}</span>}
      </div>
      {error && !(open && children) && <p className="tl-err">{error}</p>}
      {below}
      {open && children && <div className="tl-body">{children}</div>}
    </div>
  );
}
