import { useState, type ReactNode } from "react";
import { toast } from "sonner";
import { Eye, FileCode } from "@/lib/icons";
import type { ToolStatus } from "@/lib/tool-status";
import { ToolLine, statusWord } from "./tool-line";
import { basename } from "@/lib/utils";
import { openAiTab, resolveToolCallTarget } from "@/lib/open-ai-tab";
import { openExplorer } from "@/components/os-explorer/open-explorer";
import { previewProblemCount, tabToolResultText, type TabToolCall } from "@/lib/tab-tool-call";
import { useAgentSessionContext } from "./agent-session-context";

/**
 * The card for the AI's tab tools: what was opened, what the page check found, and an Open
 * button that brings the tab back — from the chat's history, after the tab was closed, or on
 * a device that was not the one the AI opened it on. The screenshot the AI received is not in
 * the chat's history (images are stripped from tool results), so the button shows the live
 * page instead.
 */
export function TabToolCard({ call, toolUseId, output, status, below, projectName }: {
  call: TabToolCall;
  toolUseId?: string;
  /** The tool result's raw output, once there is one. */
  output?: string;
  status: ToolStatus;
  below?: ReactNode;
  projectName?: string;
}) {
  const [expanded, setExpanded] = useState(false);
  const session = useAgentSessionContext();
  const text = output === undefined ? "" : tabToolResultText(output);
  const isError = status === "error";
  const problems = call.tool === "open_preview" && !isError ? previewProblemCount(text) : null;
  const name = basename(call.path);
  const Icon = call.tool === "open_preview" ? Eye : FileCode;

  const open = async () => {
    const chatProject = session?.projectName || projectName;
    try {
      const target = await resolveToolCallTarget(call, chatProject);
      if ("folder" in target) await openExplorer(target.folder);
      else openAiTab(target, { sessionId: session?.sessionId ?? "", projectName: chatProject });
    } catch (e) {
      toast.error(`Could not open ${name}`, { description: e instanceof Error ? e.message : String(e) });
    }
  };

  const word = statusWord(status);
  const meta = [
    problems !== null ? (
      <span key="problems" className={problems > 0 ? "text-warning-ink" : undefined}>
        {problems === 0 ? "no problems" : `${problems} ${problems === 1 ? "problem" : "problems"}`}
      </span>
    ) : null,
    isError ? <span key="failed">Failed</span> : null,
    word ? <span key="word">{word}</span> : null,
  ].filter(Boolean);

  return (
    <ToolLine
      icon={Icon}
      name={<>{call.tool === "open_preview" ? "Preview" : "Opened"} <span>{name}{call.line ? `:${call.line}` : ""}</span></>}
      meta={meta.length > 0 ? meta : undefined}
      status={status}
      open={expanded}
      onToggle={() => setExpanded(!expanded)}
      toolUseId={toolUseId}
      below={below ? <div className="tl-mark">{below}</div> : undefined}
      actions={
        <button type="button" onClick={() => void open()} title={`Open ${name} in a tab`} className="tl-act">
          Open
        </button>
      }
    >
      <div className="tl-section">
        <p className="text-text-subtle font-mono break-all">{call.path}</p>
      </div>
      {text && (
        <div className="tl-section">
          <pre className="max-h-60 overflow-auto whitespace-pre-wrap break-words text-text-subtle font-mono">{text}</pre>
        </div>
      )}
    </ToolLine>
  );
}
