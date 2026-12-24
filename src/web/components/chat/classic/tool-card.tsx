/** The bordered card: every call that is neither a shell command nor a compact row. */
import { useState, type ReactNode } from "react";
import { ChevronDown, ChevronRight } from "@/lib/icons";
import type { ToolStatus } from "@/lib/tool-status";
import { DB_EXECUTE_TOOL } from "../../../../shared/db-ai-tools";
import { OPEN_URL_TOOL, OPEN_BRANCH_REVIEW_TOOL } from "../../../../shared/tab-open-protocol";
import { dbToolOf } from "@/lib/db-tool-call";
import { deviceToolOf } from "@/lib/tab-tool-call";
import { CardChevron, CardStatusIcon } from "./status";

/** The tint of a card's icon chip, per tool family. The icon itself is `toolIcon`'s. */
export function toolChipClass(name: string, isError: boolean, isAddressableAgent: boolean): string {
  if (isError && (name === "Bash" || name === "PowerShell")) return "bg-error/15 text-error";
  // A named teammate gets its own chip so it is not mistaken for a throwaway subagent.
  if (isAddressableAgent) return "bg-accent-2/15 text-accent-2";
  const dbTool = dbToolOf(name);
  if (dbTool) return dbTool === DB_EXECUTE_TOOL ? "bg-warning/15 text-warning" : "bg-info/15 text-info";
  const deviceTool = deviceToolOf(name);
  if (deviceTool) return deviceTool === OPEN_URL_TOOL || deviceTool === OPEN_BRANCH_REVIEW_TOOL ? "bg-info/15 text-info" : "bg-panel-2 text-text-2";
  switch (name) {
    case "Read": case "Glob": case "LS":
    case "Grep": case "Search": case "WebSearch": case "ToolSearch":
    case "Task": case "Agent":
    case "AskUserQuestion": case "ExitPlanMode":
      return "bg-accent-wash text-primary";
    case "WebFetch": case "Fetch": case "SendMessage":
      return "bg-info/15 text-info";
    case "Edit": case "MultiEdit": case "NotebookEdit":
    case "Skill": case "ImageGen":
      return "bg-accent-2/15 text-accent-2";
    case "Write":
      return "bg-success/15 text-success";
    case "TodoWrite":
      return "bg-warning/15 text-warning";
    default:
      return "bg-panel-2 text-text-2";
  }
}

export function ClassicToolCard({
  icon: Icon, chipClass, name, extras, status, open, onToggle, toolUseId, ppmTool, links, interactive, errorLine, note, children,
}: {
  icon: React.ElementType;
  chipClass: string;
  name: ReactNode;
  /** The small words before the status icon. */
  extras?: ReactNode;
  status: ToolStatus;
  open: boolean;
  onToggle: () => void;
  toolUseId?: string;
  /** Set for a PPM tool's card. */
  ppmTool?: string;
  /** The buttons a PPM tool's card opens what it named with. */
  links?: ReactNode;
  interactive: boolean;
  errorLine?: string;
  note?: ReactNode;
  children?: ReactNode;
}) {
  const header = (
    <button
      onClick={onToggle}
      aria-expanded={ppmTool ? open : undefined}
      className={`flex items-center gap-2.5 px-2.5 py-2 text-left hover:bg-panel-2/40 transition-colors min-w-0 ${ppmTool ? "flex-1" : "w-full"}`}
    >
      <span className={`inline-flex items-center justify-center size-6 rounded-[7px] shrink-0 ${chipClass}`}>
        <Icon className="size-3.5" />
      </span>
      <span className="truncate text-text font-medium">{name}</span>
      <span className="ml-auto flex items-center gap-2 shrink-0">
        {extras}
        <CardStatusIcon status={status} />
        <CardChevron open={open} />
      </span>
    </button>
  );

  return (
    <div
      data-tool-ref={toolUseId}
      data-tool-status={status}
      {...(ppmTool ? { "data-ppm-tool-card": ppmTool } : {})}
      className={`rounded-[11px] border overflow-hidden text-xs bg-panel ${interactive ? "border-accent-wash-border" : "border-border"}`}
    >
      {ppmTool ? <div className="flex items-center min-w-0">{header}{links}</div> : header}
      {errorLine && <p className="px-2.5 pb-2 text-error break-words line-clamp-2 select-text" data-ppm-tool-error="">{errorLine}</p>}
      {note}
      {open && <div className="px-2 pb-2 space-y-1.5 select-text">{children}</div>}
    </div>
  );
}

/** Collapsible raw output — collapsed by default if > 3 lines */
export function CollapsibleOutput({ output }: { output: string }) {
  const lineCount = output.split("\n").length;
  const isLong = lineCount > 3 || output.length > 200;
  const [collapsed, setCollapsed] = useState(isLong);

  return (
    <div className="border-t border-border pt-1.5">
      {isLong && (
        <button
          type="button"
          onClick={() => setCollapsed(!collapsed)}
          className="flex items-center gap-1 text-[10px] text-text-subtle hover:text-text-secondary transition-colors mb-1"
        >
          {collapsed ? <ChevronRight className="size-3" /> : <ChevronDown className="size-3" />}
          Output ({lineCount} lines)
        </button>
      )}
      <pre className={`overflow-x-auto text-text-subtle font-mono whitespace-pre-wrap break-all ${
        collapsed ? "max-h-16 overflow-hidden" : "max-h-60"
      }`}>
        {output}
      </pre>
    </div>
  );
}
