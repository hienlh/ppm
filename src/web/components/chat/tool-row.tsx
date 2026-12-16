/**
 * A tool call as one quiet row with the first lines of its answer under it (ppm/152, Claude Code
 * 2.1.346's new look). The input waits behind "Request"; "N more lines" opens the rest in place
 * and "Open in tab" puts the whole answer in a read-only editor tab.
 * Settings → General → "Compact tool rows" off brings back the card (`ToolCard`'s own layout).
 */
import { useEffect, useMemo, useRef, useState, type ReactNode } from "react";
import { ChevronDown, ChevronRight, ExternalLink } from "@/lib/icons";
import { cn } from "@/lib/utils";
import { useIsMobile } from "@/hooks/use-is-mobile";
import { useTabStore } from "@/stores/tab-store";
import { useChatViewMode } from "@/stores/chat-view-mode-store";
import {
  PREVIEW_CHARS, PREVIEW_LINES, mcpLabel, mcpToolName, moreLinesLabel, openInTabContent, previewLines, tailLines, textBlocksOf,
} from "@/lib/tool-row";

export type ToolRowStatus = "running" | "done" | "error" | "stopped";

/** A tool's whole output in a read-only editor tab (JSON highlighted as JSON), cut at a megabyte. */
export function openOutputInTab(title: string, text: string, projectName?: string): void {
  const trimmed = text.trimStart();
  useTabStore.getState().openTab({
    type: "editor",
    title,
    projectId: null,
    closable: true,
    metadata: {
      inlineContent: openInTabContent(text),
      inlineLanguage: trimmed.startsWith("{") || trimmed.startsWith("[") ? "json" : "plaintext",
      ...(projectName ? { projectName } : {}),
    },
  });
}

const DOT: Record<ToolRowStatus, string> = {
  running: "bg-primary motion-safe:animate-pulse",
  done: "bg-success",
  error: "bg-error",
  stopped: "bg-warning",
};
const STATUS_LABEL: Record<ToolRowStatus, string> = { running: "Running", done: "Done", error: "Failed", stopped: "Stopped" };

export function ToolRow({ toolName, summary, request, output, streaming, status, exitCode, note, toolUseId, projectName }: {
  toolName: string;
  /** The built-in tool's one-line summary; an MCP tool's line is built here. */
  summary: ReactNode;
  /** The call's input, as the card's details draw it. */
  request: ReactNode;
  /** What the tool answered; absent while it runs. */
  output?: string;
  /** A shell command's output so far, while it runs. */
  streaming?: { content: string; lineCount: number };
  status: ToolRowStatus;
  exitCode?: number;
  /** A line under the row (ran read-only without asking). */
  note?: ReactNode;
  toolUseId?: string;
  projectName?: string;
}) {
  const verbose = useChatViewMode((s) => s.mode === "verbose");
  const phone = useIsMobile();
  const [requestOpen, setRequestOpen] = useState(verbose);
  const [outputOpen, setOutputOpen] = useState(verbose);
  const [raw, setRaw] = useState(false);
  const firstMode = useRef(true);
  useEffect(() => {
    if (firstMode.current) { firstMode.current = false; return; }
    setRequestOpen(verbose);
    setOutputOpen(verbose);
  }, [verbose]);

  const mcp = mcpToolName(toolName);
  const label = mcp ? mcpLabel(mcp) : null;
  const limit = phone ? PREVIEW_LINES.phone : PREVIEW_LINES.desktop;
  const rawText = output ?? "";
  // An MCP block array reads as its text; "Show raw" brings the JSON back.
  const unwrapped = useMemo(() => textBlocksOf(rawText), [rawText]);
  const text = unwrapped != null && !raw ? unwrapped : rawText;
  const preview = text.trim() ? previewLines(text, limit) : null;
  const maxChars = phone ? PREVIEW_CHARS.phone : PREVIEW_CHARS.desktop;
  const cutByChars = preview != null && preview.shown.length > maxChars;
  const expandable = preview != null && (preview.more > 0 || cutByChars);
  // An open row keeps its Show less while a narrower window would fold it, so a window grown after opening
  // cannot strand it open; an output no width folds has nothing to hide.
  const foldable = expandable || (preview != null && outputOpen && (preview.total > PREVIEW_LINES.phone || text.length > PREVIEW_CHARS.phone));
  const shownText = preview == null ? "" : cutByChars ? `${preview.shown.slice(0, maxChars)}…` : preview.shown;

  const openInTab = () => openOutputInTab(label ? `${label.tool} output` : `${toolName} output`, text, projectName);

  return (
    <div data-tool-row={toolName} data-tool-ref={toolUseId} data-tool-status={status} className="text-xs">
      <div className="flex min-w-0 items-center gap-2 py-1">
        <span
          role="img"
          aria-label={STATUS_LABEL[status]}
          className={cn("size-1.5 shrink-0 rounded-full", DOT[status])}
        />
        <span className="min-w-0 flex-1 truncate text-text-secondary">
          {label ? (
            <>{label.server} MCP · <span className="font-medium text-text-primary">{label.tool}</span></>
          ) : (
            // A built-in tool's line keeps its name quiet and its argument bright, like the MCP line above.
            <span className="[&>span]:font-medium [&>span]:text-text-primary">{summary}</span>
          )}
        </span>
        {exitCode != null && exitCode !== 0 && (
          <span className="shrink-0 font-mono text-[10px] text-error">exit {exitCode}</span>
        )}
        {streaming && (
          <span className="shrink-0 text-[10px] text-warning">
            {streaming.lineCount} line{streaming.lineCount !== 1 ? "s" : ""} streaming…
          </span>
        )}
        <button
          type="button"
          onClick={() => setRequestOpen((o) => !o)}
          aria-expanded={requestOpen}
          className="flex shrink-0 items-center gap-0.5 rounded px-1 text-[11px] text-text-subtle hover:bg-surface-hover hover:text-text-secondary max-md:h-[22px] h-6"
        >
          Request
          {requestOpen ? <ChevronDown className="size-3" /> : <ChevronRight className="size-3" />}
        </button>
      </div>
      {note}
      {requestOpen && (
        <div className="mb-1.5 ml-3.5 space-y-1.5 rounded-md border border-border bg-panel px-2 py-1.5 select-text" data-tool-request="">
          {request}
        </div>
      )}
      {streaming && !output && (
        <pre className="ml-3.5 mb-1 rounded-md border border-border bg-panel-2/50 px-2.5 py-1.5 font-mono text-[11px] text-text-subtle whitespace-pre-wrap break-words select-text">
          {tailLines(streaming.content, limit)}
        </pre>
      )}
      {preview && (
        <div
          className={cn(
            "ml-3.5 mb-1 rounded-md border px-2.5 py-1.5",
            status === "error" ? "border-error/30 bg-error/5" : "border-border bg-panel-2/50",
          )}
          data-tool-output=""
        >
          <pre
            className={cn(
              "font-mono text-[11px] whitespace-pre-wrap break-words select-text",
              status === "error" ? "text-error" : "text-text-secondary",
              outputOpen && "max-h-80 overflow-auto",
            )}
          >
            {outputOpen ? text : shownText}
          </pre>
          {(expandable || outputOpen || unwrapped != null) && (
            <div className="mt-1 flex items-center justify-between gap-2 text-[11px] text-text-subtle">
              {foldable ? (
                <button
                  type="button"
                  onClick={() => setOutputOpen((o) => !o)}
                  aria-expanded={outputOpen}
                  className="flex items-center gap-0.5 hover:text-text-secondary"
                >
                  {outputOpen ? "Show less" : preview.more > 0 ? moreLinesLabel(preview.more) : `Show all (${text.length.toLocaleString("en-US")} characters)`}
                  <ChevronDown className={cn("size-3 transition-transform", outputOpen && "rotate-180")} />
                </button>
              ) : <span />}
              <span className="flex items-center gap-3">
                {unwrapped != null && (
                  <button type="button" onClick={() => setRaw((r) => !r)} aria-pressed={raw} className="underline-offset-2 hover:text-text-secondary hover:underline">
                    {raw ? "Show text" : "Show raw"}
                  </button>
                )}
                {(expandable || outputOpen) && (
                  <button type="button" onClick={openInTab} className="flex items-center gap-1 underline-offset-2 hover:text-text-secondary hover:underline">
                    <ExternalLink className="size-3" /> Open in tab
                  </button>
                )}
              </span>
            </div>
          )}
        </div>
      )}
    </div>
  );
}
