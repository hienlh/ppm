/**
 * The "Claude Code" look's reasoning (ppm/319): a dot and "Thinking…", then "Thought for Ns" over muted
 * text with no frame; and the sentence Claude writes for the user inside a thinking block, as prose. A group
 * chat's transcript keeps its small box (with the brain icon). Like the line of the "Blocks" look it never
 * opens or folds by itself; the Thinking and Verbose view modes keep every block open.
 */
import { useEffect, useRef } from "react";
import { Brain, ChevronRight } from "@/lib/icons";
import { cn } from "@/lib/utils";
import { useChatViewMode } from "@/stores/chat-view-mode-store";
import { useToolChoice } from "@/lib/tool-choices";
import { MarkdownRenderer } from "@/components/shared/markdown-renderer";
import { MarkdownContent } from "../message-markdown";
import { CHAT_MESSAGE_TEXT } from "@/lib/chat-message-text";

/** The dot that starts a row of the timeline. */
const DOT = "size-1.5 shrink-0 rounded-full bg-text-subtle/70";

function thoughtLabel(running: boolean, ms: number | undefined): string {
  if (running) return "Thinking…";
  // No duration on record: no number is made up.
  return ms === undefined ? "Thought" : `Thought for ${Math.max(1, Math.round(ms / 1000))}s`;
}

export function ThinkingBlock({ content, ms, projectName, isStreaming = false }: { content: string; ms?: number; projectName?: string; isStreaming?: boolean }) {
  const keepOpen = useChatViewMode((s) => s.mode !== "normal");
  // A block has no id of its own: it is known by how it starts, which a redraw under another message id keeps.
  const [expanded, choose] = useToolChoice(`classic:thinking:${content.slice(0, 80)}`, keepOpen);
  // A change of view mode opens or folds every block, whatever was clicked before.
  const lastMode = useRef(keepOpen);
  useEffect(() => {
    if (lastMode.current === keepOpen) return;
    lastMode.current = keepOpen;
    choose(undefined);
  }, [keepOpen, choose]);

  const scrollRef = useRef<HTMLDivElement>(null);
  useEffect(() => {
    if (isStreaming && expanded && scrollRef.current) scrollRef.current.scrollTop = scrollRef.current.scrollHeight;
  }, [content, isStreaming, expanded]);

  return (
    <div className="text-xs" data-thinking-block="" data-expanded={expanded ? "" : undefined}>
      <button
        type="button"
        onClick={() => choose(!expanded)}
        aria-expanded={expanded}
        className="flex min-h-6 items-center gap-2 rounded text-left text-text-subtle hover:text-text-secondary"
      >
        <span aria-hidden className={cn(DOT, isStreaming && "animate-pulse")} />
        <span>{thoughtLabel(isStreaming, ms)}</span>
        <ChevronRight className={cn("size-3 transition-transform", expanded && "rotate-90")} />
      </button>
      {expanded && (
        <div ref={scrollRef} className="max-h-60 overflow-y-auto pl-3.5">
          <div className="py-0.5 text-[11px] leading-relaxed text-text-subtle select-text">
            <MarkdownContent content={content} projectName={projectName} isStreaming={isStreaming} />
          </div>
        </div>
      )}
    </div>
  );
}

/** A sentence for the user that came as a thinking block: an answer's text, marked "summary". */
export function NarrationText({ content, projectName }: { content: string; projectName?: string }) {
  return (
    <div className={cn(CHAT_MESSAGE_TEXT, "flex gap-2 text-text-primary select-text")} data-narration="">
      <span aria-hidden className={cn(DOT, "mt-[0.55em]")} />
      {/* "· summary" closes the sentence from globals.css, so it is not selected or copied with it. */}
      <div className="min-w-0 flex-1">
        <MarkdownContent content={content} projectName={projectName} />
      </div>
    </div>
  );
}

export function TranscriptThinkingBlock({ content }: { content: string }) {
  const [open, choose] = useToolChoice(`classic:thinking:transcript:${content.slice(0, 80)}`, false);
  return (
    <div className="rounded-md border border-border bg-surface-elevated/40" data-thinking-block="">
      <button
        type="button"
        onClick={() => choose(!open)}
        className="flex w-full items-center gap-1.5 px-2.5 py-1.5 text-xs text-text-subtle hover:text-text-secondary"
      >
        <ChevronRight className={cn("size-3.5 transition-transform", open && "rotate-90")} />
        <Brain className="size-3.5" />
        <span>Thinking</span>
      </button>
      {open && (
        <div className="border-t border-border px-3 py-2 text-xs leading-relaxed text-text-secondary">
          <MarkdownRenderer content={content} />
        </div>
      )}
    </div>
  );
}
