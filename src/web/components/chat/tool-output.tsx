/**
 * What a call answered, inside its open line: the first lines, the rest one click away, and a
 * read-only tab for the whole of it. While a command runs it shows the last lines instead, in the
 * same space, so the line does not change height when the command ends.
 */
import { useEffect, useMemo, useRef, useState } from "react";
import { ChevronDown, ExternalLink } from "@/lib/icons";
import { cn } from "@/lib/utils";
import { useIsMobile } from "@/hooks/use-is-mobile";
import { useChatViewMode } from "@/stores/chat-view-mode-store";
import { useToolChoice } from "@/lib/tool-choices";
import { PREVIEW_CHARS, TERMINAL_PREVIEW_LINES, moreLinesLabel, previewLines, tailLines, openInTabContent, textBlocksOf } from "@/lib/tool-row";
import { useTabStore } from "@/stores/tab-store";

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

export function ToolOutput({ output, live, error, title, projectName, choiceKey }: {
  output?: string;
  /** A running command's output so far. */
  live?: string;
  error?: boolean;
  /** The tab's title when the output is opened in one. */
  title: string;
  projectName?: string;
  /** Remembers "show all" for this call. */
  choiceKey?: string;
}) {
  const verbose = useChatViewMode((s) => s.mode === "verbose");
  const phone = useIsMobile();
  const [full, choose] = useToolChoice(choiceKey && `${choiceKey}:full`, verbose);
  const [raw, setRaw] = useState(false);
  const firstMode = useRef(true);
  useEffect(() => {
    if (firstMode.current) { firstMode.current = false; return; }
    choose(undefined);
  }, [verbose, choose]);

  const limit = phone ? TERMINAL_PREVIEW_LINES.phone : TERMINAL_PREVIEW_LINES.desktop;
  const answer = output ?? "";
  // An MCP block array reads as its text; "Show raw" brings the JSON back.
  const unwrapped = useMemo(() => textBlocksOf(answer), [answer]);
  const running = !answer && !!live?.trim();
  const text = running ? live! : unwrapped != null && !raw ? unwrapped : answer;
  if (!text.trim()) return null;

  const preview = previewLines(text, limit);
  const maxChars = phone ? PREVIEW_CHARS.phone : PREVIEW_CHARS.desktop;
  const cutByChars = preview.shown.length > maxChars;
  const cut = preview.more > 0 || cutByChars;
  // An open block keeps its Show less while a narrower window would fold it, so a window grown after
  // opening cannot strand it open; an output no width folds has nothing to hide.
  const foldable = cut || (full && (preview.total > TERMINAL_PREVIEW_LINES.phone || text.length > PREVIEW_CHARS.phone));
  const shown = running
    ? tailLines(text, limit).slice(-maxChars)
    : full ? text : cutByChars ? `${preview.shown.slice(0, maxChars)}…` : preview.shown;
  const openInTab = () => openOutputInTab(title, text, projectName);

  return (
    <div className="tl-out" data-tool-output="">
      <pre
        className={cn("tl-pre select-text", error && "text-error-ink", full && !running && "max-h-96 overflow-auto")}
        data-bash-streaming={running ? "" : undefined}
      >
        {shown}
      </pre>
      {(foldable || unwrapped != null) && (
        <div className="tl-foot">
          {running ? (
            <span className="tl-foot-note">{preview.total - limit > 0 ? `${(preview.total - limit).toLocaleString("en-US")} earlier lines` : ""}</span>
          ) : foldable ? (
            <button type="button" onClick={() => choose(!full)} aria-expanded={full} className="tl-act">
              {full ? "Show less" : preview.more > 0 ? moreLinesLabel(preview.more) : `Show all (${text.length.toLocaleString("en-US")} characters)`}
              <ChevronDown className={cn("size-3", full && "rotate-180")} />
            </button>
          ) : <span />}
          {/* Kept in place while running, so the footer does not grow when the command ends. */}
          <span className={cn("flex items-center gap-1", running && "invisible")}>
            {unwrapped != null && (
              <button type="button" onClick={() => setRaw((r) => !r)} aria-pressed={raw} className="tl-act">
                {raw ? "Show text" : "Show raw"}
              </button>
            )}
            {foldable && (
              <button type="button" onClick={openInTab} className="tl-act">
                <ExternalLink className="size-3" /> Open in tab
              </button>
            )}
          </span>
        </div>
      )}
    </div>
  );
}
