/**
 * The reasoning summary as a small box: in the chat ("Thinking", its size once done) and in a group
 * chat's transcript (with the brain icon). Like the line of the "Blocks" look it never opens or folds
 * by itself; the Thinking and Verbose view modes keep every block open.
 */
import { useEffect, useRef } from "react";
import { Brain, ChevronRight, Loader2 } from "@/lib/icons";
import { cn } from "@/lib/utils";
import { useChatViewMode } from "@/stores/chat-view-mode-store";
import { useToolChoice } from "@/lib/tool-choices";
import { MarkdownRenderer } from "@/components/shared/markdown-renderer";
import { MarkdownContent } from "../message-markdown";

export function ThinkingBlock({ content, projectName, isStreaming = false }: { content: string; projectName?: string; isStreaming?: boolean }) {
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
    <div className="rounded border border-border/50 bg-surface/30 text-xs" data-thinking-block="" data-expanded={expanded ? "" : undefined}>
      <button
        onClick={() => choose(!expanded)}
        className="flex items-center gap-2 px-2 py-1.5 w-full text-left hover:bg-surface transition-colors text-text-subtle"
      >
        {isStreaming ? <Loader2 className="size-3 animate-spin" /> : <ChevronRight className={`size-3 transition-transform ${expanded ? "rotate-90" : ""}`} />}
        <span>Thinking{isStreaming ? "..." : ""}</span>
        {!isStreaming && <span className="text-text-subtle/50 ml-auto">{content.length > 100 ? `${Math.round(content.length / 4)} tokens` : ""}</span>}
      </button>
      {expanded && (
        <div ref={scrollRef} className="max-h-60 overflow-y-auto">
          <div className="px-2 pb-2 text-text-subtle/80 text-[11px] leading-relaxed">
            <MarkdownContent content={content} projectName={projectName} isStreaming={isStreaming} />
          </div>
        </div>
      )}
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
