/**
 * A shell command as a terminal block on a timeline (ppm/152, the look of Claude's desktop app):
 * a status dot and the tool's name, then one rounded block holding `$ command` and, under a thin
 * rule, its output. Long output folds to its first lines with "N more lines" and "Open in editor".
 *
 * The title beside the tool's name is the AI's `description`, as bright as body text and up to three lines
 * (Claude Code's VS Code extension, ppm/188). Without one it is named from the command (`command-title.ts`).
 */
import { useEffect, useMemo, useRef, type ReactNode } from "react";
import { ChevronDown } from "@/lib/icons";
import { cn } from "@/lib/utils";
import { useIsMobile } from "@/hooks/use-is-mobile";
import { useChatViewMode } from "@/stores/chat-view-mode-store";
import { useToolChoice } from "@/lib/tool-choices";
import { TERMINAL_PREVIEW_LINES, moreLinesLabel, previewLines, tailLines } from "@/lib/tool-row";
import { commandTitle } from "@/lib/command-title";
import type { ToolStatus } from "@/lib/tool-status";
import { ShellCommand } from "../shell-command";
import { statusLabel, statusWord } from "../tool-line";
import { openOutputInTab } from "../tool-output";

const DOT: Record<ToolStatus, string> = {
  running: "bg-warning motion-safe:animate-pulse",
  done: "bg-success",
  error: "bg-error",
  stopped: "bg-text-3",
  "no-result": "border border-text-3",
};

export function BashBlock({ toolName, command, description, background, output, streaming, status, exitCode, note, toolUseId, projectName, moving, onMove }: {
  toolName: string;
  command: string;
  /** The AI's own words for the command, shown beside the tool's name. */
  description?: string;
  /** The AI started the command in the background itself. */
  background?: boolean;
  output?: string;
  /** The output so far, while the command runs. */
  streaming?: string;
  status: ToolStatus;
  exitCode?: number;
  note?: ReactNode;
  toolUseId?: string;
  projectName?: string;
  /** "Moving…" while the CLI has not answered; `onMove` is absent where nothing can move the command. */
  moving: boolean;
  onMove?: () => void;
}) {
  const verbose = useChatViewMode((s) => s.mode === "verbose");
  const phone = useIsMobile();
  const [open, choose] = useToolChoice(toolUseId && `classic:${toolUseId}:out`, verbose);
  const firstMode = useRef(true);
  useEffect(() => {
    if (firstMode.current) { firstMode.current = false; return; }
    choose(undefined);
  }, [verbose, choose]);

  const limit = phone ? TERMINAL_PREVIEW_LINES.phone : TERMINAL_PREVIEW_LINES.desktop;
  const text = output ?? "";
  const preview = text.trim() ? previewLines(text, limit) : null;
  const live = streaming && !output && streaming.trim() ? tailLines(streaming, limit) : null;
  const prompt = toolName === "PowerShell" ? "PS>" : "$";
  const said = description?.trim();
  const title = useMemo(() => said || commandTitle(command), [said, command]);
  const word = statusWord(status);

  return (
    <div
      data-bash-block={toolName}
      data-tool-ref={toolUseId}
      data-tool-status={status}
      className="relative pb-2 pl-5 text-xs"
    >
      {/* The timeline: a dot per call, a line down to the next one. */}
      <span aria-hidden className="absolute bottom-0 left-[4.5px] top-[18px] w-px bg-border" />
      <span
        role="img"
        aria-label={statusLabel(status)}
        className={cn("absolute left-[1px] top-[7px] size-2 rounded-full", DOT[status])}
      />
      <div className="flex min-w-0 items-baseline gap-2 pb-1 pt-0.5">
        <span className="line-clamp-3 min-w-0 flex-1 text-pretty text-[12px] text-text-2 [overflow-wrap:anywhere]">
          {toolName}
          {title && (
            <>
              {" "}
              <span
                className="font-medium text-text"
                data-bash-title={said ? "description" : "command"}
                title={said ? undefined : "Named by PPM from the command: the AI gave no description"}
              >
                {title}
              </span>
            </>
          )}
        </span>
        {background && <span className="shrink-0 text-[10px] text-text-3">in background</span>}
        {word && <span className="shrink-0 text-[10px] text-text-3">{word}</span>}
        {onMove && (
          <button
            type="button"
            disabled={moving}
            onClick={onMove}
            className="h-6 shrink-0 text-[11px] text-primary hover:underline disabled:text-text-3 disabled:no-underline max-md:h-[22px]"
            data-bash-background=""
          >
            {moving ? "Moving to background…" : "Run in background"}
          </button>
        )}
        {exitCode != null && exitCode !== 0 && (
          <span className="shrink-0 font-mono text-[10px] text-error">exit {exitCode}</span>
        )}
      </div>
      {note}
      <div className="overflow-hidden rounded-lg border border-border-soft bg-panel-2 font-mono text-[11.5px] leading-[1.55] max-md:text-[11px]">
        <div className="flex max-h-60 gap-[1ch] overflow-auto px-3 py-2 select-text" data-bash-command="">
          <span className="shrink-0 select-none text-text-3">{prompt}</span>
          <code className="min-w-0 whitespace-pre-wrap text-text [overflow-wrap:anywhere]">
            <ShellCommand command={command} />
          </code>
        </div>
        {live && (
          <pre className="border-t border-border-soft px-3 py-2 whitespace-pre-wrap text-text-2 [overflow-wrap:anywhere] select-text" data-bash-streaming="">
            {live}
          </pre>
        )}
        {preview && (
          <div className="border-t border-border-soft px-3 py-2" data-tool-output="">
            <pre
              className={cn(
                "whitespace-pre-wrap text-text-2 [overflow-wrap:anywhere] select-text",
                status === "error" && "text-error-ink",
                open && "max-h-96 overflow-auto",
              )}
            >
              {open ? text : preview.shown}
            </pre>
            {/* An open block keeps its Show less while a narrower window would fold it, so a window grown
                after opening cannot strand it open; an output no width folds has nothing to hide. */}
            {(preview.more > 0 || (open && preview.total > TERMINAL_PREVIEW_LINES.phone)) && (
              <div className="mt-1.5 flex items-center justify-between gap-2 font-sans text-[11px] text-text-3">
                <button
                  type="button"
                  onClick={() => choose(!open)}
                  aria-expanded={open}
                  className="flex h-6 items-center gap-0.5 hover:text-text-2 max-md:h-[22px]"
                >
                  {open ? "Show less" : moreLinesLabel(preview.more)}
                  <ChevronDown className={cn("size-3 transition-transform", open && "rotate-180")} />
                </button>
                <button
                  type="button"
                  onClick={() => openOutputInTab(`${toolName} output`, text, projectName)}
                  className="h-6 underline underline-offset-2 hover:text-text-2 max-md:h-[22px]"
                >
                  Open in editor
                </button>
              </div>
            )}
          </div>
        )}
      </div>
    </div>
  );
}
