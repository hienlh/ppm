/**
 * The AI's reasoning summary as one line of its work (ppm/289): the latest line while it runs, its
 * size once done, the whole text when opened. It never opens or folds by itself; the Thinking and
 * Verbose view modes keep every block open.
 */
import { useEffect, useRef } from "react";
import { Brain } from "@/lib/icons";
import { useChatViewMode } from "@/stores/chat-view-mode-store";
import { useToolChoice } from "@/lib/tool-choices";
import { MarkdownContent } from "./message-markdown";
import { ToolLine } from "./tool-line";

/** The last line written, without the Markdown marks around its words. */
function latestLine(content: string): string {
  const text = content.trimEnd();
  return text.slice(text.lastIndexOf("\n") + 1).replace(/^[#>\s-]+|[*`]+/g, "");
}

export function ThinkingLine({ content, projectName, isStreaming = false }: { content: string; projectName?: string; isStreaming?: boolean }) {
  const keepOpen = useChatViewMode((s) => s.mode !== "normal");
  // A block has no id of its own: it is known by how it starts, which a redraw under another message id keeps.
  const [open, choose] = useToolChoice(`thinking:${content.slice(0, 80)}`, keepOpen);
  // A change of view mode opens or folds every block, whatever was clicked before.
  const lastMode = useRef(keepOpen);
  useEffect(() => {
    if (lastMode.current === keepOpen) return;
    lastMode.current = keepOpen;
    choose(undefined);
  }, [keepOpen, choose]);

  const bodyRef = useRef<HTMLDivElement>(null);
  useEffect(() => {
    if (isStreaming && bodyRef.current) bodyRef.current.scrollTop = bodyRef.current.scrollHeight;
  }, [content, isStreaming, open]);

  const latest = isStreaming ? latestLine(content) : "";
  return (
    <ToolLine
      icon={Brain}
      name={latest ? <>Thinking <span>{latest}</span></> : "Thinking"}
      meta={!isStreaming && content.length > 100 ? <span>{Math.round(content.length / 4)} tokens</span> : undefined}
      status={isStreaming ? "running" : "done"}
      open={open}
      onToggle={() => choose(!open)}
      attrs={{ "data-thinking-block": "" }}
    >
      <div ref={bodyRef} className="tl-thought select-text">
        <MarkdownContent content={content} projectName={projectName} isStreaming={isStreaming} />
      </div>
    </ToolLine>
  );
}
