/**
 * Tool card components for chat message rendering.
 * Handles summary + details for all SDK tool types.
 */
import { useState, useEffect, useRef, useMemo, useContext, lazy, Suspense, type ReactNode } from "react";
import { OutcomeUnknownContext } from "./late-results-context";
import { useChatViewMode } from "@/stores/chat-view-mode-store";
import { ToolLine, statusWord } from "./tool-line";
import { ToolOutput } from "./tool-output";
import { ShellBackgroundContext, ShellCommand } from "./shell-command";
import { TaskRows } from "./task-tracker";
import { commandTitle } from "@/lib/command-title";
import { usesToolRow, mcpLabel, mcpToolName, textBlocksOf } from "@/lib/tool-row";
import { toolStatus, type ToolStatus } from "@/lib/tool-status";
import { useToolChoice } from "@/lib/tool-choices";
import { groupEvents, type ToolItem } from "@/lib/chat-run";
import type { BashPartialEntry } from "../../hooks/use-chat";
import { MiniMarkdown } from "./mini-markdown";
import {
  SendMessageSummary,
  SendMessageDetails,
  SendMessageOutcomeView,
} from "./send-message-card";
import { parseSendMessageResult } from "./send-message-parse";
import { isAssistantProject } from "../../../shared/assistant-project";
import {
  ChevronDown,
  ChevronRight,
  AlertCircle,
  Loader2,
  CheckCircle2,
  XCircle,
  ExternalLink,
  ListChecks,
  Search,
  FileSearch,
  FilePen,
  FilePlus2,
  Terminal,
  Sparkles,
  CircleHelp,
  ClipboardList,
  Bot,
  Globe,
  Code,
  Columns2,
  Clock,
  Send,
  Users,
  Database,
  DatabaseZap,
  FileDiff,
} from "@/lib/icons";
import { ImagePlus, ListTodo, ShieldCheck } from "@/lib/icons";

/** What a closed line says about a failure: the first line that is more than its exit code. */
function failureLine(output: string): string {
  const said = output.replace(/<\/?tool_use_error>/g, "").split("\n").find((line) => line.trim() && !/^exit code:? *\d+$/i.test(line.trim()));
  return firstLine(said ?? output);
}

/**
 * Handle of an agent that can be addressed later, or null for a one-shot subagent.
 *
 * Only a spawn that passed `name` stays reachable — that name is what SendMessage
 * takes as its `to`. Teammates therefore always carry one, so the handle is what
 * separates "a colleague working in the background" from "a scout that answers once".
 */
function addressableAgentName(toolName: string, input: Record<string, unknown>): string | null {
  if (toolName !== "Agent" && toolName !== "Task") return null;
  const name = input.name;
  return typeof name === "string" && name.trim() ? name.trim() : null;
}

/** One icon per tool family. */
function toolIcon(name: string, isAddressableAgent = false): React.ElementType {
  // A named teammate gets its own icon so it is not mistaken for a throwaway subagent.
  if (isAddressableAgent) return Users;
  const dbTool = dbToolOf(name);
  if (dbTool) {
    return dbTool === DB_EXECUTE_TOOL
      ? DatabaseZap
      : Database;
  }
  const deviceTool = deviceToolOf(name);
  if (deviceTool) {
    if (deviceTool === OPEN_URL_TOOL) return Globe;
    if (deviceTool === OPEN_BRANCH_REVIEW_TOOL) return FileDiff;
    return Terminal;
  }
  switch (name) {
    case "Read": case "Glob": case "LS":
      return FileSearch;
    case "Grep": case "Search": case "WebSearch": case "ToolSearch":
      return Search;
    case "WebFetch": case "Fetch":
      return Globe;
    case "Edit": case "MultiEdit": case "NotebookEdit":
      return FilePen;
    case "Write":
      return FilePlus2;
    case "Bash": case "PowerShell":
      return Terminal;
    case "TodoWrite":
      return ListChecks;
    case "Task": case "Agent":
      return Bot;
    case "SendMessage":
      return Send;
    case "AskUserQuestion":
      return CircleHelp;
    case "ExitPlanMode":
      return ClipboardList;
    case "Skill":
      return Sparkles;
    case "ImageGen":
      return ImagePlus;
    default:
      return Code;
  }
}
import type { ChatEvent } from "../../../types/chat";
import { useShallow } from "zustand/react/shallow";
import { useTabStore } from "@/stores/tab-store";
import { basename } from "@/lib/utils";
import { isImageExtension } from "../../../shared/image-extensions";
import { resultHasImagePlaceholder } from "../../../shared/tool-result-content";
import { isAsyncAgentLaunchAck } from "../../../shared/background-agent-status";
import { ToolImagePreview } from "./tool-image-preview";
import { TabToolCard } from "./tab-tool-card";
import { SessionCollabToolCard } from "./session-collab-tool-card";
import { sessionCollabToolCall } from "@/lib/session-collab-tool-call";
import { VaultToolCard } from "./vault-tool-card";
import { vaultToolCall } from "@/lib/vault-tool-call";
import { SettingsToolCard } from "./settings-tool-card";
import { settingsToolCall } from "@/lib/settings-tool-call";
import { DeviceToolDetails, DeviceToolSummary } from "./device-tool-card";
import { deviceToolCall, deviceToolOf, tabToolCall } from "@/lib/tab-tool-call";
import { DbToolSummary, DbToolDetails, firstLine } from "./db-tool-card";
import { DB_TOOL_LABELS, dbToolCall, dbToolOf } from "@/lib/db-tool-call";
import { dbRowsBadge, humanizeToolName, ppmToolErrorLine, ppmToolIcon, ppmToolSummary } from "@/lib/ppm-tool-call";
import { PpmToolLinks, PpmToolSummaryText, ppmToolChip } from "./ppm-tool-header";
import { DB_EXECUTE_TOOL } from "../../../shared/db-ai-tools";
import { OPEN_BRANCH_REVIEW_TOOL, OPEN_URL_TOOL } from "../../../shared/tab-open-protocol";
import { AgentCardSummary } from "./agent-card-summary";
import { useClaudeCodeLook } from "./classic/status";
import { BashBlock } from "./classic/bash-block";
import { ToolRow } from "./classic/tool-row";
import { ClassicToolCard, CollapsibleOutput, toolChipClass } from "./classic/tool-card";
import { ClassicTodoList } from "./classic/tasks";
import { useOpenAgentSession } from "./use-open-agent-session";
import { useAgentSessionContext, normalizeProviderId } from "./agent-session-context";
import { agentStepInfo, formatStepCount, mergeFallbackEvents } from "@/lib/agent-step-summary";

/** Extract tool name and input from a ChatEvent */
function extractToolInfo(tool: ChatEvent): { toolName: string; input: Record<string, unknown> } {
  const isApproval = tool.type === "approval_request";
  const toolName = tool.type === "tool_use"
    ? tool.tool
    : isApproval
      ? (tool as any).tool ?? "Tool"
      : "Tool";
  const input = tool.type === "tool_use"
    ? (tool.input as Record<string, unknown>)
    : isApproval
      ? ((tool as any).input as Record<string, unknown>) ?? {}
      : {};
  return { toolName, input };
}

/** Tools whose `file_path` names an image the card should render inline. */
const IMAGE_PATH_TOOLS = new Set([
  "Read",
  // Codex image generation. The picture it just wrote is the whole point of the
  // card, so it is previewed exactly like a Read of that same file.
  "ImageGen",
]);

/**
 * Path of the image a call targeted, or null when it is not a displayable image.
 * Only absolute paths qualify, matching what useBlobUrl can resolve to the external
 * raw-file endpoint — and what both Read and ImageGen always supply.
 */
function imageReadPath(tool: ChatEvent): string | null {
  if (tool.type !== "tool_use" || !IMAGE_PATH_TOOLS.has(tool.tool)) return null;
  const path = (tool.input as Record<string, unknown> | undefined)?.file_path;
  if (typeof path !== "string" || !/^(\/|[A-Za-z]:[/\\])/.test(path)) return null;
  return isImageExtension(path) ? path : null;
}

/** How long "Moving…" waits for the CLI's answer before the button comes back. */
const MOVE_WAIT_MS = 10_000;

/** Unified tool card: shows tool-specific summary + expandable details */
export const READONLY_UNASKED_NOTE = "Read-only · ran without asking";

export function ToolCard({
  tool,
  result,
  completed,
  impliedDone,
  mark,
  projectName,
  bashPartialOutput,
  variant = "chat",
}: {
  tool: ChatEvent;
  result?: ChatEvent;
  /** The turn that made the call is over. */
  completed?: boolean;
  /** No result, but a later call could only have run once this one finished. */
  impliedDone?: boolean;
  /** A line under the card, such as "AI-approved". */
  mark?: ReactNode;
  projectName?: string;
  bashPartialOutput?: React.RefObject<Map<string, BashPartialEntry>>;
  /** "window" inside an agent-session window: a nested Agent/Task card must keep expanding
   *  inline there (the window already *is* the live view of that work) rather than opening
   *  a second window — the chat's own one-line summary branch below only fires for the
   *  default `"chat"` variant. */
  variant?: "chat" | "window";
}) {
  const verbose = useChatViewMode((s) => s.mode === "verbose");
  const classic = useClaudeCodeLook();
  const moveToBackground = useContext(ShellBackgroundContext);
  const [moving, setMoving] = useState(false);
  useEffect(() => {
    if (!moving) return;
    const t = setTimeout(() => setMoving(false), MOVE_WAIT_MS);
    return () => clearTimeout(t);
  }, [moving]);
  const callKey = tool.type === "tool_use" ? tool.toolUseId : undefined;
  const shellRunning = tool.type === "tool_use" && (tool.tool === "Bash" || tool.tool === "PowerShell")
    && result?.type !== "tool_result" && !!callKey;
  const partial = shellRunning ? bashPartialOutput?.current?.get(callKey!) : undefined;
  const openByDefault = () => {
    // Edit/MultiEdit cards open by default so the inline diff is visible without
    // a click — unless the edit failed (diff was never applied, so it's noise).
    const t = tool.type === "tool_use" ? tool.tool : (tool as any).tool;
    const failed = result?.type === "tool_result" && !!(result as any).isError;
    if ((t === "Edit" || t === "MultiEdit") && !failed) return true;
    // Same reasoning for reading an image: the thumbnail is the point of the card,
    // so show it without requiring a click.
    return !!imageReadPath(tool);
  };
  // The Verbose view mode opens every card; a change of mode puts each back the way it starts.
  const lineChoice = useToolChoice(callKey, verbose || openByDefault());
  const cardChoice = useToolChoice(callKey && `classic:${callKey}`, verbose || openByDefault());
  const [expanded, choose, chosen] = classic ? cardChoice : lineChoice;
  const firstMode = useRef(true);
  useEffect(() => {
    if (firstMode.current) { firstMode.current = false; return; }
    lineChoice[1](undefined);
    cardChoice[1](undefined);
  }, [verbose, lineChoice[1], cardChoice[1]]);
  // A command opens once it starts printing and stays open when it ends, so nothing below it moves.
  useEffect(() => {
    if (partial && !chosen) choose(true);
  }, [!!partial]); // eslint-disable-line react-hooks/exhaustive-deps
  // Called unconditionally (Rules of Hooks) even for tool types that never reach the
  // subagent-summary branch below — cheap, and `variant`/tool type are stable for the
  // life of one ToolCard instance, same as the `tool.type === "error"` early return above.
  const openAgentSession = useOpenAgentSession();
  const outcomeUnknown = useContext(OutcomeUnknownContext);
  const agentSessionIdentity = useAgentSessionContext();

  if (tool.type === "error") {
    return (
      <div className="flex items-center gap-2 rounded bg-error/10 border border-error/20 px-2 py-1.5 text-xs text-error">
        <AlertCircle className="size-3" />
        <span>{tool.message}</span>
      </div>
    );
  }

  const { toolName, input } = extractToolInfo(tool);
  const hasResult = result?.type === "tool_result";
  // An approval request's own card (a question) carries its answer: declined reads as an error,
  // not as done — "answered" alone is not success.
  const approvalAnswer = tool.type === "approval_request" ? (tool as any).approved as boolean | undefined : undefined;
  const isError = (hasResult && !!(result as any).isError) || approvalAnswer === false;
  // Codex sends an exit code for shell tools. Keep it visible: output can contain
  // useful rows even when PowerShell recorded a non-terminating error and exited 1.
  const exitCode = hasResult && typeof (result as any).exitCode === "number"
    ? (result as any).exitCode as number
    : undefined;
  // A PPM Assistant command that ran with no card because PPM proved it only reads: say so, so
  // the user can see what ran unasked without opening every card.
  const ranReadOnlyUnasked = result?.type === "tool_result" && result.autoApproved === "readonly";
  const hasAnswers = toolName === "AskUserQuestion" && !!(input as any)?.answers;
  const wasApproved = approvalAnswer === true;
  const isSubagent = (toolName === "Agent" || toolName === "Task") && tool.type === "tool_use";
  const children = isSubagent ? (tool as any).children as ChatEvent[] | undefined : undefined;
  const hasChildren = children && children.length > 0;
  // A backgrounded subagent answers its tool call the instant it spawns ("Async agent
  // launched successfully"), then runs on past the end of the turn. Neither that ack nor
  // `completed` (which only means the parent turn stopped streaming) says the agent is
  // finished — only the <task-notification> the SDK reports as bgStatus does. Without this
  // the card showed a green check while its step count kept climbing.
  const bgStatus = isSubagent && tool.type === "tool_use" ? tool.bgStatus : undefined;
  const isBgAgent = isSubagent
    && (bgStatus != null || (hasResult && !isError && isAsyncAgentLaunchAck(String((result as any).output ?? ""))));
  const bgRunning = isBgAgent && bgStatus == null;
  const isDone = bgRunning ? false : (hasResult || hasAnswers || wasApproved || completed || impliedDone);
  const status: ToolStatus = bgRunning ? "running" : toolStatus({
    tool, result, running: !completed, unknown: outcomeUnknown, impliedDone, answered: hasAnswers || wasApproved, bgStatus,
  });
  const marked = (card: ReactNode) => (mark ? <div>{card}{mark}</div> : card);
  // File-mutation tools show their change via the inline diff/content preview — the SDK's
  // "file updated successfully" boilerplate is noise, so suppress it (but keep error output).
  const isFileMutation = ["Edit", "MultiEdit", "Write", "NotebookEdit"].includes(toolName);
  const imagePath = imageReadPath(tool);
  // Hide the text output only when the result really carried an image. Extension is not
  // enough: an SVG or an undecodable format comes back as text that must stay visible.
  const resultIsImage = hasResult && resultHasImagePlaceholder(String((result as any).output ?? ""));
  // When the card renders the picture, the preview below it already names the
  // file, so echoing the path as result text just prints it a second time.
  const previewIsTheResult = !!imagePath;

  // Read partial output for streaming Bash/PowerShell tools
  const toolUseId = tool.type === "tool_use" ? (tool as any).toolUseId as string | undefined : undefined;

  // The AI's tab tools get a card of their own, with an Open button beside the summary.
  const tabCall = tool.type === "tool_use" ? tabToolCall(toolName, input) : null;
  if (tabCall) {
    return (
      <TabToolCard call={tabCall} toolUseId={toolUseId} output={hasResult ? String((result as any).output ?? "") : undefined}
        status={status} below={mark} projectName={projectName} />
    );
  }

  // So do the session tools: the session they reached, its reply, and a way to open it.
  const collabCall = tool.type === "tool_use" ? sessionCollabToolCall(toolName, input) : null;
  if (collabCall) {
    return (
      <SessionCollabToolCard call={collabCall} toolUseId={toolUseId} output={hasResult ? String((result as any).output ?? "") : undefined}
        isError={isError} done={!!isDone} status={status} below={mark} projectName={projectName} />
    );
  }

  // The vault's tools: a locked read is drawn as a count, never as the values it returned.
  const vaultCall = tool.type === "tool_use" ? vaultToolCall(toolName, input) : null;
  if (vaultCall) {
    return marked(
      <VaultToolCard call={vaultCall} toolUseId={toolUseId} output={hasResult ? String((result as any).output ?? "") : undefined}
        isError={isError} done={!!isDone} />
    );
  }

  // The PPM Assistant's settings tools: before → after per setting, how it was allowed, and Undo.
  const settingsCall = tool.type === "tool_use" ? settingsToolCall(toolName, input) : null;
  if (settingsCall) {
    return marked(
      <SettingsToolCard call={settingsCall} toolUseId={toolUseId} output={hasResult ? String((result as any).output ?? "") : undefined}
        isError={isError} done={!!isDone} />
    );
  }

  // In chat, every Agent/Task card — named teammates included — is one line that opens the
  // live session window/sheet rather than expanding inline; `variant="window"` (the window's
  // own nested-card rendering) keeps today's inline expansion below instead.
  if (isSubagent && variant === "chat" && tool.type === "tool_use") {
    const handle = addressableAgentName(toolName, input);
    const description = handle ? "" : truncate(String((input as any).description ?? (input as any).prompt ?? ""), 60);
    const { stepCount, lastStep } = agentStepInfo(tool);
    const cardId = toolUseId ?? "";
    // No provider gave this card a real session identity (the group-chat transcript viewer
    // has none) — a synthetic id the hub can never resolve still lets the card open, just
    // straight into memory-only mode via the fallback events below.
    const identity = agentSessionIdentity ?? {
      projectName: projectName ?? "",
      providerId: normalizeProviderId(undefined),
      sessionId: `local:${cardId || "card"}`,
    };
    const fallbackEvents = mergeFallbackEvents(tool.children ?? [], tool.recentChildren ?? []);
    return (
      <AgentCardSummary
        handle={handle}
        description={description}
        stepCount={stepCount}
        lastStep={lastStep}
        status={status}
        bgRunning={bgRunning}
        toolUseId={toolUseId}
        below={mark}
        onOpen={() => openAgentSession({
          projectName: identity.projectName,
          providerId: identity.providerId,
          sessionId: identity.sessionId,
          source: { kind: "card", cardId },
          title: handle ? `Session — ${handle}` : (description || "Agent session"),
          prompt: String((input as any).prompt ?? (input as any).description ?? ""),
        }, fallbackEvents)}
      />
    );
  }

  // PPM's own tools (tasks, session history, schedules, reports, the Assistant's) get a readable
  // line read from their input and output, and buttons that open the task or chat they named.
  const rawOutput = hasResult ? String((result as any).output ?? "") : undefined;
  const ppmSummary = tool.type === "tool_use" ? ppmToolSummary(toolName, input, { output: rawOutput, isError }) : null;
  const ppmIcon = ppmSummary ? ppmToolIcon(toolName) : null;
  const dbBadge = !isError && dbToolOf(toolName) === "db_query" ? dbRowsBadge(rawOutput) : null;
  const readOnlyNote = ranReadOnlyUnasked ? (
    <p className="tl-note" data-testid="tool-ran-readonly">
      <ShieldCheck className="size-3 shrink-0" />{READONLY_UNASKED_NOTE}
    </p>
  ) : null;

  // A question or a plan put to the reader keeps its own card, apart from the lines of work.
  if (tool.type === "approval_request" || toolName === "AskUserQuestion" || toolName === "ExitPlanMode") {
    const AskIcon = toolIcon(toolName);
    return marked(
      <div data-tool-ref={toolUseId} className="rounded-[11px] border border-accent-wash-border overflow-hidden text-xs bg-panel">
        <button onClick={() => choose(!expanded)} className="flex w-full items-center gap-2.5 px-2.5 py-2 text-left hover:bg-panel-2/40 transition-colors min-w-0">
          <span className="inline-flex items-center justify-center size-6 rounded-[7px] shrink-0 bg-accent-wash text-primary">
            <AskIcon className="size-3.5" />
          </span>
          <span className="truncate text-text font-medium"><ToolSummary name={toolName} input={input} /></span>
          <span className="ml-auto flex items-center gap-2 shrink-0">
            {isError
              ? <XCircle className="size-3.5 text-error" />
              : isDone
                ? <CheckCircle2 className="size-3.5 text-success" />
                : <Loader2 className="size-3.5 text-primary animate-spin" />}
            {expanded ? <ChevronDown className="size-3 text-text-3" /> : <ChevronRight className="size-3 text-text-3" />}
          </span>
        </button>
        {expanded && (
          <div className="px-2 pb-2 space-y-1.5 select-text">
            <ToolDetails name={toolName} input={input} projectName={projectName} toolUseId={toolUseId} />
            {hasResult && <ToolResultView toolName={toolName} output={rawOutput ?? ""} projectName={projectName} classic={classic} />}
          </div>
        )}
      </div>
    );
  }

  // One gray line for a call the AI has to make again (`quiet`), opening to what it sent and what it was told.
  if (ppmSummary?.quiet) {
    return marked(
      <div data-tool-ref={toolUseId} data-ppm-tool-card={toolName} data-ppm-tool-quiet="" className="text-xs text-text-3">
        <button onClick={() => choose(!expanded)} aria-expanded={expanded} className="flex items-center gap-1 py-1 text-left hover:text-text-subtle">
          <span data-ppm-tool-summary="">{ppmSummary.label} · {ppmSummary.detail}</span>
          {expanded ? <ChevronDown className="size-3 shrink-0" /> : <ChevronRight className="size-3 shrink-0" />}
        </button>
        {expanded && (
          <div className="space-y-1.5 select-text">
            <ToolDetails name={toolName} input={input} projectName={projectName} toolUseId={toolUseId} />
            {hasResult && <ToolResultView toolName={toolName} output={rawOutput ?? ""} projectName={projectName} classic={classic} />}
          </div>
        )}
      </div>
    );
  }

  const isShell = toolName === "Bash" || toolName === "PowerShell";
  const shellInput = (isShell ? input ?? {} : {}) as { command?: unknown; description?: unknown; run_in_background?: unknown };
  const command = typeof shellInput.command === "string" ? shellInput.command : "";
  const said = typeof shellInput.description === "string" ? shellInput.description.trim() : "";
  const background = shellInput.run_in_background === true;
  const mcp = mcpToolName(toolName);
  const label = mcp ? mcpLabel(mcp) : null;
  const canMove = isShell && status === "running" && !background && !!toolUseId && !!moveToBackground;
  const shellTitle = isShell ? said || commandTitle(command) : undefined;

  const name = ppmSummary ? <PpmToolSummaryText summary={ppmSummary} />
    : isShell ? (
      <>
        {toolName}{" "}
        {shellTitle ? (
          <span
            data-bash-title={said ? "description" : "command"}
            title={said || "Named by PPM from the command: the AI gave no description"}
          >
            {shellTitle}
          </span>
        ) : <span className="font-mono">{command}</span>}
      </>
    )
      : label && !dbToolOf(toolName) && !deviceToolOf(toolName) ? <>{label.server} MCP <span>{label.tool}</span></>
        : <ToolSummary name={toolName} input={input} />;

  const badge = ppmSummary?.badge ?? dbBadge;
  const word = statusWord(status);
  const move = canMove ? () => { setMoving(true); moveToBackground!(toolUseId!); } : undefined;
  const meta = [
    badge && status !== "stopped" ? <span key="badge" data-ppm-tool-badge="">{badge}</span> : null,
    background ? <span key="background">in background</span> : null,
    partial ? <span key="lines">{partial.lineCount} line{partial.lineCount !== 1 ? "s" : ""} streaming…</span> : null,
    hasChildren ? <span key="steps">{formatStepCount(children!.length)}</span> : null,
    bgRunning ? <span key="agent">running…</span> : null,
    exitCode != null ? <span key="exit" className={exitCode === 0 ? undefined : "text-error-ink"}>exit {exitCode}</span> : null,
    status === "error" && !exitCode ? <span key="failed">Failed</span> : null,
    word ? <span key="word" data-ppm-tool-stopped={ppmSummary && status === "stopped" ? "" : undefined}>{word}</span> : null,
  ].filter(Boolean);

  const errorText = status === "error" && rawOutput
    ? ppmSummary ? ppmToolErrorLine(rawOutput) : failureLine(textBlocksOf(rawOutput) ?? rawOutput)
    : "";
  const outputTitle = `${label ? label.tool : toolName} output`;
  const answer = hasResult ? (result as any).output : undefined;
  const answerText = typeof answer === "string" ? answer
    : answer == null ? "" : textBlocksOf(JSON.stringify(answer)) ?? JSON.stringify(answer, null, 2);
  const showResult = hasResult && !(isFileMutation && !isError) && !(resultIsImage && !isError)
    && !(previewIsTheResult && !isError);

  if (classic) {
    const note = ranReadOnlyUnasked ? (spacing: string) => (
      <p className={`flex items-center gap-1 text-[10px] text-text-3 ${spacing}`} data-testid="tool-ran-readonly">
        <ShieldCheck className="size-3 shrink-0" />{READONLY_UNASKED_NOTE}
      </p>
    ) : undefined;
    // A shell command: the terminal block on a timeline.
    if (tool.type === "tool_use" && isShell) {
      return marked(
        <BashBlock toolName={toolName} command={command} description={said || undefined} background={background}
          output={rawOutput} streaming={partial?.content} status={status} exitCode={exitCode} note={note?.("-mt-0.5 mb-1")}
          toolUseId={toolUseId} projectName={projectName} moving={moving} onMove={move} />
      );
    }
    // MCP, web and Grep calls: one row and their output's first lines. Only text output: a raw block array gets the card.
    const textAnswer = answer == null || typeof answer === "string";
    if (textAnswer && tool.type === "tool_use" && !ppmSummary && !dbToolOf(toolName) && !deviceToolOf(toolName) && usesToolRow(toolName)) {
      return marked(
        <ToolRow toolName={toolName} summary={<ToolSummary name={toolName} input={input} />}
          request={<ToolDetails name={toolName} input={input} projectName={projectName} toolUseId={toolUseId} />}
          output={rawOutput} status={status} exitCode={exitCode} note={note?.("-mt-0.5 mb-1 ml-3.5")}
          toolUseId={toolUseId} projectName={projectName} />
      );
    }
    return marked(
      <ClassicToolCard
        icon={ppmIcon ? ppmToolChip(ppmIcon).Icon : toolIcon(toolName, !!addressableAgentName(toolName, input))}
        chipClass={ppmIcon ? ppmToolChip(ppmIcon).cls : toolChipClass(toolName, isError, !!addressableAgentName(toolName, input))}
        name={ppmSummary ? <PpmToolSummaryText summary={ppmSummary} /> : <ToolSummary name={toolName} input={input} />}
        extras={<>
          {badge && status !== "stopped" && <span className="text-[10px] text-text-3" data-ppm-tool-badge="">{badge}</span>}
          {word && <span className="text-[10px] text-warning" data-ppm-tool-stopped={ppmSummary && status === "stopped" ? "" : undefined}>{word}</span>}
          {hasChildren && <span className="text-[10px] text-text-3 font-mono">{formatStepCount(children!.length)}</span>}
          {bgRunning && <span className="text-[10px] text-primary">running…</span>}
          {exitCode != null && <span className={`text-[10px] font-mono ${exitCode === 0 ? "text-text-3" : "text-error"}`}>exit {exitCode}</span>}
        </>}
        status={status}
        open={expanded}
        onToggle={() => choose(!expanded)}
        toolUseId={toolUseId}
        ppmTool={ppmSummary ? toolName : undefined}
        links={ppmSummary ? <PpmToolLinks summary={ppmSummary} projectName={projectName} /> : undefined}
        interactive={!!isSubagent}
        errorLine={ppmSummary ? errorText : undefined}
        note={note?.("-mt-1 px-2.5 pb-1.5")}
      >
        <ToolDetails name={toolName} input={input} projectName={projectName} toolUseId={toolUseId} />
        {hasChildren && <SubagentChildren events={children!} projectName={projectName} variant={variant} running={status === "running"} />}
        {imagePath && <ToolImagePreview filePath={imagePath} projectName={projectName ?? ""} />}
        {showResult && <ToolResultView toolName={toolName} output={answerText} projectName={projectName} classic />}
      </ClassicToolCard>
    );
  }

  return (
    <ToolLine
      icon={ppmIcon ? ppmToolChip(ppmIcon).Icon : toolIcon(toolName, !!addressableAgentName(toolName, input))}
      name={name}
      meta={meta.length > 0 ? meta : undefined}
      status={status}
      open={expanded}
      onToggle={() => choose(!expanded)}
      toolUseId={toolUseId}
      attrs={{
        "data-ppm-tool-card": ppmSummary ? toolName : undefined,
        "data-bash-block": isShell ? toolName : undefined,
        "data-tool-row": toolName,
      }}
      actions={ppmSummary || canMove ? (
        <>
          {ppmSummary && <PpmToolLinks summary={ppmSummary} projectName={projectName} />}
          {canMove && (
            <button
              type="button"
              disabled={moving}
              onClick={move}
              className="tl-act"
              data-bash-background=""
            >
              {moving ? "Moving to background…" : "Run in background"}
            </button>
          )}
        </>
      ) : undefined}
      error={errorText ? <span data-ppm-tool-error={ppmSummary ? "" : undefined}>{errorText}</span> : undefined}
      below={readOnlyNote || mark ? <>{readOnlyNote}{mark && <div className="tl-mark">{mark}</div>}</> : undefined}
    >
      <div className="tl-section" data-tool-request="">
        {isShell ? (
          <>
            {!!said && <p className="text-text-subtle italic">{said}</p>}
            <div className="tl-cmd" data-bash-command="">
              <span className="tl-prompt">{toolName === "PowerShell" ? "PS>" : "$"}</span>
              <code><ShellCommand command={command} /></code>
            </div>
          </>
        ) : (
          <ToolDetails name={toolName} input={input} projectName={projectName} toolUseId={toolUseId} />
        )}
      </div>
      {partial && <ToolOutput live={partial.content} title={outputTitle} projectName={projectName} />}
      {/* Subagent children: render nested tool events */}
      {hasChildren && (
        <div className="tl-section">
          <SubagentChildren events={children!} projectName={projectName} variant={variant} running={status === "running"} />
        </div>
      )}
      {imagePath && (
        <div className="tl-section">
          <ToolImagePreview filePath={imagePath} projectName={projectName ?? ""} />
        </div>
      )}
      {showResult && (
        <ToolResultView toolName={toolName} output={answerText} isError={status === "error"} title={outputTitle}
          projectName={projectName} choiceKey={toolUseId} />
      )}
    </ToolLine>
  );
}

/** Render one-line summary per tool type */
function ToolSummary({ name, input }: { name: string; input: Record<string, unknown> }) {
  const s = (v: unknown) => String(v ?? "");
  const classic = useClaudeCodeLook();
  const icon = (Icon: React.ElementType) => classic ? <><Icon className="size-3 inline" />{" "}</> : null;
  const dbCall = dbToolCall(name, input);
  if (dbCall) return <DbToolSummary call={dbCall} />;
  const deviceCall = deviceToolCall(name, input);
  if (deviceCall) return <DeviceToolSummary call={deviceCall} />;
  // A database or device call whose input could not be read still says what it is, never its raw tool name.
  const dbTool = dbToolOf(name);
  if (dbTool) return <>{DB_TOOL_LABELS[dbTool]}</>;
  const deviceTool = deviceToolOf(name);
  if (deviceTool) return <>{humanizeToolName(deviceTool)}</>;
  switch (name) {
    case "Read":
    case "Write":
    case "Edit":
    case "MultiEdit":
    case "NotebookEdit":
      return <>{name} <span className="text-text-subtle">{basename(s(input.file_path))}</span></>;
    case "Bash":
    case "PowerShell": {
      const preview = input.description ? s(input.description) : s(input.command);
      return <>{name} <span className={`text-text-subtle${input.description ? "" : " font-mono"}`}>{truncate(preview, 60)}</span></>;
    }
    case "Glob":
      return <>{name} <span className="font-mono text-text-subtle">{s(input.pattern)}</span></>;
    case "Grep":
      return <>{name} <span className="font-mono text-text-subtle">{truncate(s(input.pattern), 40)}</span></>;
    case "WebSearch":
      return <>{icon(Search)}{name} <span className="text-text-subtle">{truncate(s(input.query), 50)}</span></>;
    case "WebFetch":
      return <>{icon(Globe)}{name} <span className="text-text-subtle">{truncate(s(input.url), 50)}</span></>;
    case "ToolSearch":
      return <>{icon(Search)}{name} <span className="text-text-subtle">{truncate(s(input.query), 50)}</span></>;
    case "ImageGen": {
      // The revised prompt codex generated is long and multi-line ("Use case:…
      // Subject:… Lighting:…"); its first line is the useful label. The
      // thumbnail below carries the actual result, so the header stays short.
      const firstLine = s(input.prompt).split("\n").find((l) => l.trim()) ?? "";
      const label = firstLine || basename(s(input.file_path));
      return (
        <>
          {icon(ImagePlus)}Image
          <span className="text-text-subtle"> {truncate(label, 50)}</span>
        </>
      );
    }
    case "Agent":
    case "Task": {
      // Lead with the handle when there is one: it is both the identity of the
      // teammate and the exact string SendMessage needs to reach it.
      const handle = addressableAgentName(name, input);
      const task = truncate(s(input.description || input.prompt), handle ? 44 : 60);
      return (
        <>
          {!handle && icon(Bot)}{name}{" "}
          {handle && <span className="text-text-primary font-medium">{handle}</span>}
          <span className="text-text-subtle">{handle ? ` · ${task}` : task}</span>
        </>
      );
    }
    case "SendMessage":
      return <SendMessageSummary name={name} input={input} />;
    case "TodoWrite": {
      const todos = Array.isArray(input.todos) ? input.todos as Array<{ content: string; status: string }> : [];
      const done = todos.filter((t) => t.status === "completed").length;
      return <>{icon(ListTodo)}{name} <span className="text-text-subtle">{done}/{todos.length} done</span></>;
    }
    case "AskUserQuestion": {
      const qs = Array.isArray(input.questions) ? input.questions as Array<{ question: string }> : [];
      const hasAns = !!(input.answers);
      return <>{name} <span className="text-text-subtle">{qs.length} question{qs.length !== 1 ? "s" : ""}{hasAns ? " ✓" : ""}</span></>;
    }
    case "ScheduleWakeup":
      return <>{icon(Clock)}{name} <span className="text-text-subtle">in {formatDelay(Number(input.delaySeconds))}{input.reason ? ` — ${truncate(s(input.reason), 50)}` : ""}</span></>;
    case "TaskCreate":
      return <>{icon(ListTodo)}{name} <span className="text-text-subtle">{truncate(s(input.subject), 60)}</span></>;
    case "TaskUpdate":
      return <>{icon(ListTodo)}{name} <span className="text-text-subtle">#{s(input.taskId)} → {s(input.status)}</span></>;
    case "TaskStop":
      return <>{icon(ListTodo)}{name} <span className="text-text-subtle">#{s(input.taskId)} stopped</span></>;
    default:
      return <>{name}</>;
  }
}

/** Render expanded details per tool type */
function ToolDetails({
  name,
  input,
  projectName,
  toolUseId,
}: {
  name: string;
  input: Record<string, unknown>;
  projectName?: string;
  /** Anchors each rendered edit so the change tray can jump to it. */
  toolUseId?: string;
}) {
  const s = (v: unknown) => String(v ?? "");
  const { openTab } = useTabStore(useShallow((state) => ({ openTab: state.openTab })));

  // The Assistant's virtual project owns no files and no grid: a tab stamped with it would be
  // hidden in every project. Its tools name absolute paths, which open on their own.
  const fileProject = isAssistantProject(projectName) ? undefined : projectName;

  /** Open a file in a new editor tab */
  const openFile = (filePath: string) => {
    if (!projectName) return;
    openTab({
      type: "editor",
      title: basename(filePath),
      metadata: fileProject ? { filePath, projectName: fileProject } : { filePath },
      projectId: fileProject ?? null,
      closable: true,
    });
  };

  /** Open inline diff tab for Edit tool changes */
  const openEditDiff = (filePath: string, oldStr: string, newStr: string) => {
    openTab({
      type: "git-diff",
      title: `Diff ${basename(filePath)}`,
      metadata: { filePath, projectName: fileProject, original: oldStr, modified: newStr },
      projectId: fileProject ?? null,
      closable: true,
    });
  };

  const dbCall = dbToolCall(name, input);
  if (dbCall) return <DbToolDetails call={dbCall} />;
  const deviceCall = deviceToolCall(name, input);
  if (deviceCall) return <DeviceToolDetails call={deviceCall} />;

  switch (name) {
    case "Bash":
    case "PowerShell":
      return (
        <div className="space-y-1">
          {!!input.description && <p className="text-text-subtle italic">{s(input.description)}</p>}
          <pre className="font-mono text-text-secondary overflow-x-auto whitespace-pre-wrap break-all">{s(input.command)}</pre>
        </div>
      );
    case "Read":
    case "Write":
    case "Edit":
    case "MultiEdit":
    case "NotebookEdit": {
      // NotebookEdit carries `notebook_path`; the other three carry `file_path`.
      const filePath = s(input.notebook_path || input.file_path);
      const hasEditDiff = name === "Edit" && (!!input.old_string || !!input.new_string);
      const editRef = (i: number) => (toolUseId ? `${toolUseId}-${i}` : undefined);
      return (
        <div className="space-y-1">
          <div className="flex items-start gap-3">
            <button
              type="button"
              className="font-mono text-text-secondary break-all hover:text-primary hover:underline text-left flex items-center gap-1 min-w-0"
              onClick={() => openFile(filePath)}
              title="Open file in editor"
            >
              <ExternalLink className="size-3 shrink-0" />
              {filePath}
            </button>
            {hasEditDiff && (
              <button
                type="button"
                className="text-text-subtle hover:text-primary hover:underline flex items-center gap-1 shrink-0 whitespace-nowrap"
                onClick={() => openEditDiff(filePath, s(input.old_string), s(input.new_string))}
                title="View diff in new tab"
              >
                <Columns2 className="size-3 shrink-0" />
                View Diff
              </button>
            )}
          </div>
          {hasEditDiff && (
            <div data-edit-ref={editRef(0)}>
              <EditDiffPreview oldStr={s(input.old_string)} newStr={s(input.new_string)} filePath={filePath} />
            </div>
          )}
          {name === "MultiEdit" && Array.isArray(input.edits) && (
            <div className="space-y-1.5">
              {(input.edits as Array<{ old_string?: string; new_string?: string }>).map((e, i) => (
                <div key={i} data-edit-ref={editRef(i)} className="space-y-0.5">
                  <p className="text-text-subtle text-[10px]">Edit {i + 1}</p>
                  <EditDiffPreview oldStr={s(e.old_string)} newStr={s(e.new_string)} filePath={filePath} />
                </div>
              ))}
            </div>
          )}
          {name === "Write" && !!input.content && (
            <pre data-edit-ref={editRef(0)} className="font-mono text-text-subtle overflow-x-auto max-h-32 whitespace-pre-wrap">{truncate(s(input.content), 300)}</pre>
          )}
        </div>
      );
    }
    case "Glob":
      return <p className="font-mono text-text-secondary">{s(input.pattern)}{input.path ? ` in ${s(input.path)}` : ""}</p>;
    case "Grep":
      return (
        <div className="space-y-0.5">
          <p className="font-mono text-text-secondary">/{s(input.pattern)}/</p>
          {!!input.path && <p className="text-text-subtle">in {s(input.path)}</p>}
        </div>
      );
    case "TodoWrite":
      return <TodoDetails todos={(input.todos as Array<{ content: string; status: string }>) ?? []} />;
    case "Agent":
    case "Task": {
      const handle = addressableAgentName(name, input);
      return (
        <div className="space-y-1">
          {!!handle && (
            <p className="flex flex-wrap items-center gap-1.5">
              <span className="text-text-subtle">Name</span>
              <span className="font-medium text-text-primary">{handle}</span>
              <span className="inline-block rounded px-1.5 py-0.5 text-[10px] bg-accent-2/15 text-accent-2">
                teammate
              </span>
              {input.isolation === "worktree" && (
                <span className="inline-block rounded px-1.5 py-0.5 text-[10px] bg-panel-2 text-text-3">
                  worktree
                </span>
              )}
            </p>
          )}
          {!!input.description && <p className="text-text-secondary font-medium">{s(input.description)}</p>}
          {!!input.subagent_type && <p className="text-text-subtle">Type: {s(input.subagent_type)}</p>}
          {!!input.prompt && <MiniMarkdown content={s(input.prompt)} maxHeight="max-h-48" />}
        </div>
      );
    }
    case "SendMessage":
      return <SendMessageDetails input={input} />;
    case "ToolSearch":
      return (
        <div className="space-y-0.5">
          <p className="font-mono text-text-secondary">{s(input.query)}</p>
          {!!input.max_results && <p className="text-text-subtle">Max results: {s(input.max_results)}</p>}
        </div>
      );
    case "WebFetch":
      return (
        <div className="space-y-0.5">
          <a href={s(input.url)} target="_blank" rel="noopener noreferrer" className="font-mono text-primary hover:underline break-all flex items-center gap-1">
            <Globe className="size-3 shrink-0" />
            {s(input.url)}
          </a>
          {!!input.prompt && <p className="text-text-subtle">{truncate(s(input.prompt), 100)}</p>}
        </div>
      );
    case "AskUserQuestion": {
      const qs = (input.questions as Array<{ id?: string; question: string; header?: string; options: Array<{ label: string; description?: string; preview?: string }>; multiSelect?: boolean }>) ?? [];
      const answers = (input.answers as Record<string, string>) ?? {};
      return (
        <div className="space-y-2">
          {qs.map((q, i) => (
            <div key={i} className="space-y-0.5">
              <p className="text-text-primary font-medium">{q.header ? `${q.header}: ` : ""}{q.question}</p>
              <div className="flex flex-wrap gap-1">
                {q.options.map((opt, oi) => {
                  const answer = answers[q.id ?? q.question] ?? answers[q.question] ?? "";
                  const isSelected = answer.split(", ").includes(opt.label);
                  return (
                    <span key={oi} className={`inline-block rounded px-1.5 py-0.5 text-xs border ${
                      isSelected ? "border-primary bg-primary/20 text-text-primary" : "border-border text-text-subtle"
                    }`}>
                      {opt.label}
                    </span>
                  );
                })}
              </div>
              {(answers[q.id ?? q.question] ?? answers[q.question]) && (
                <p className="text-foreground text-xs">Answer: {answers[q.id ?? q.question] ?? answers[q.question]}</p>
              )}
              {/* The preview of each option, kept readable after the card has been answered — it is
                  often the plan the answer agreed to. */}
              {q.options.filter((opt) => opt.preview?.trim()).map((opt, oi) => (
                <details key={`p${oi}`} className="text-xs">
                  <summary className="cursor-pointer text-text-subtle">Preview · {opt.label}</summary>
                  <pre className="mt-1 max-h-80 overflow-auto whitespace-pre-wrap break-words rounded border border-border bg-background px-2 py-1.5 font-mono text-[11px] text-text-primary">{opt.preview!.trim()}</pre>
                </details>
              ))}
            </div>
          ))}
        </div>
      );
    }
    case "ScheduleWakeup": {
      const secs = Number(input.delaySeconds) || 0;
      return (
        <div className="space-y-1">
          <p className="text-text-secondary">
            <Clock className="size-3 inline mr-1" />
            Wake in <span className="font-medium text-text-primary">{formatDelay(secs)}</span>
            <span className="text-text-subtle"> ({secs}s)</span>
          </p>
          {!!input.reason && <p className="text-text-secondary italic">{s(input.reason)}</p>}
          {!!input.prompt && (
            <div>
              <p className="text-text-subtle text-[10px] mb-0.5">Prompt on wake</p>
              <MiniMarkdown content={s(input.prompt)} maxHeight="max-h-48" />
            </div>
          )}
        </div>
      );
    }
    case "TaskCreate":
      return (
        <div className="space-y-1">
          <p className="text-text-primary font-medium">{s(input.subject)}</p>
          {!!input.description && <p className="text-text-subtle">{s(input.description)}</p>}
          {!!input.activeForm && <p className="text-text-subtle italic">{s(input.activeForm)}</p>}
        </div>
      );
    case "TaskUpdate":
      return (
        <div className="flex items-center gap-1.5">
          <span className="font-mono text-text-secondary">#{s(input.taskId)}</span>
          <TaskStatusBadge status={s(input.status)} />
        </div>
      );
    case "TaskStop":
      return (
        <div className="flex items-center gap-1.5">
          <span className="font-mono text-text-secondary">#{s(input.taskId)}</span>
          <TaskStatusBadge status="stopped" />
        </div>
      );
    case "ImageGen":
      // The picture is the card. Dumping the input as JSON put the file path on
      // screen a third time — the thumbnail and the result line already carry
      // it — and buried the one part worth reading, the prompt, inside quoting
      // and escaped newlines.
      return (
        <div className="space-y-1">
          {!!input.prompt && (
            <p className="text-text-secondary whitespace-pre-wrap">{s(input.prompt)}</p>
          )}
          {input.transparentBackground === true && (
            <p className="text-text-subtle">Transparent background</p>
          )}
        </div>
      );
    default:
      return (
        <pre className="overflow-x-auto text-text-secondary font-mono whitespace-pre-wrap break-all">
          {JSON.stringify(input, null, 2)}
        </pre>
      );
  }
}

/** Small status pill for Task* cards — mirrors TodoDetails colors (stopped = neutral). */
function TaskStatusBadge({ status }: { status: string }) {
  const cls = status === "completed"
    ? "text-success border-success/30 bg-success/10"
    : status === "in_progress"
      ? "text-warning border-warning/30 bg-warning/10"
      : "text-text-subtle border-border bg-surface";
  return <span className={`inline-block rounded px-1.5 py-0.5 text-[10px] border ${cls}`}>{status}</span>;
}

/** Todo list display with checkboxes */
function TodoDetails({ todos }: { todos: Array<{ content: string; status: string }> }) {
  if (useClaudeCodeLook()) return <ClassicTodoList todos={todos} />;
  return <TaskRows rows={todos.map((todo, i) => ({ key: String(i), status: todo.status, text: todo.content }))} />;
}

/** Render tool result with smart formatting — markdown for Agent, collapsible JSON for others */
function ToolResultView({ toolName, output, isError, title = `${toolName} output`, projectName, choiceKey, classic }: {
  toolName: string;
  output: string;
  isError?: boolean;
  title?: string;
  projectName?: string;
  choiceKey?: string;
  /** The "Claude Code" look: a rule above each part, and its own folding of raw output. */
  classic?: boolean;
}) {
  const [showRaw, setShowRaw] = useState(false);
  const section = classic ? "border-t border-border pt-1.5" : "tl-section";

  // For Agent/Task results: try to extract text content from JSON array result
  const agentContent = useMemo(() => {
    if (toolName !== "Agent" && toolName !== "Task") return null;
    try {
      const parsed = JSON.parse(output);
      if (Array.isArray(parsed)) {
        // SDK returns [{type:"text", text:"..."}, ...] — extract text blocks
        const texts = parsed
          .filter((item: any) => item.type === "text" && item.text)
          .map((item: any) => item.text)
          .join("\n\n");
        if (texts) return texts;
      }
      if (typeof parsed === "string") return parsed;
    } catch {
      // Not JSON — might be plain text
      if (output && !output.startsWith("[{")) return output;
    }
    return null;
  }, [toolName, output]);

  // SendMessage answers with a JSON status object nested inside the SDK's text block —
  // a raw dump would be JSON inside JSON, so collapse it to one delivery line.
  // Declared after every hook above so the hook order stays stable.
  if (toolName === "SendMessage" && parseSendMessageResult(output)) {
    return classic ? <SendMessageOutcomeView output={output} /> : <div className="tl-section"><SendMessageOutcomeView output={output} /></div>;
  }

  // Agent with extracted markdown content
  if (agentContent) {
    return (
      <div className={`${section} space-y-1`}>
        <MiniMarkdown content={agentContent} maxHeight="max-h-60" />
        {/* Toggle to show raw JSON */}
        <button
          type="button"
          onClick={() => setShowRaw(!showRaw)}
          className="flex items-center gap-1 text-[10px] text-text-subtle hover:text-text-secondary transition-colors"
        >
          <Code className="size-3" />
          {showRaw ? "Hide" : "Show"} raw
        </button>
        {showRaw && (
          <pre className="overflow-x-auto text-text-subtle font-mono max-h-40 whitespace-pre-wrap break-all text-[10px]">
            {output}
          </pre>
        )}
      </div>
    );
  }

  if (classic) return <CollapsibleOutput output={output} />;
  return <ToolOutput output={output} error={isError} title={title} projectName={projectName} choiceKey={choiceKey} />;
}

/** Render subagent child events — nested tool_use/tool_result + text.
 *  Exported so the team member window can replay a teammate's whole work
 *  session with the same step rendering the inline Agent card uses.
 *  `className` overrides the container so a full-height surface can drop the
 *  card's fixed max-height. */
export function SubagentChildren({ events, projectName, className, variant = "chat", running = false }: {
  /** The agent these belong to is still at work. */
  running?: boolean;
  events: ChatEvent[];
  projectName?: string;
  className?: string;
  /** Forwarded to every child `ToolCard` — see its own doc comment. */
  variant?: "chat" | "window";
}) {
  const groups = groupEvents(events).filter((g) => g.kind === "text" || (g.kind === "tool" && g.tool.type === "tool_use")) as
    ({ kind: "text"; content: string } | ToolItem)[];

  const containerRef = useRef<HTMLDivElement>(null);
  const userScrolledRef = useRef(false);

  // Follow newest step as it streams in, unless the user scrolled up to read.
  useEffect(() => {
    if (containerRef.current && !userScrolledRef.current) {
      containerRef.current.scrollTop = containerRef.current.scrollHeight;
    }
  }, [groups.length]);

  return (
    <div
      ref={containerRef}
      onScroll={(e) => {
        const el = e.currentTarget;
        userScrolledRef.current = el.scrollTop + el.clientHeight < el.scrollHeight - 20;
      }}
      className={className ?? "border-l-2 border-accent/20 pl-2 space-y-1 mt-1 max-h-64 md:max-h-96 overflow-y-auto"}
    >
      {groups.map((g, i) => {
        if (g.kind === "text") {
          return (
            <div key={`st-${i}`} className="text-text-secondary text-[11px]">
              <MiniMarkdown content={g.content} maxHeight="max-h-24" />
            </div>
          );
        }
        return (
          <ToolCard
            key={(g.tool.type === "tool_use" && g.tool.toolUseId) || `sc-${i}`}
            tool={g.tool}
            result={g.result}
            completed={!running}
            impliedDone={g.impliedDone}
            projectName={projectName}
            variant={variant}
          />
        );
      })}
    </div>
  );
}

/** Lazy wrapper — keeps highlight.js out of the main chunk until an Edit card renders */
// Kick off the diff-preview chunk at module load (not first Edit card): the async
// Suspense resolve otherwise grows the card from its skeleton to the full diff on
// first paint, reflowing the row and jerking the virtualized transcript on scroll.
const editDiffImport = import("./edit-diff-preview");
const LazyEditDiffPreview = lazy(() => editDiffImport);
function EditDiffPreview(props: { oldStr: string; newStr: string; filePath?: string }) {
  return (
    <Suspense fallback={<div className="animate-pulse h-8 bg-muted rounded" />}>
      <LazyEditDiffPreview {...props} />
    </Suspense>
  );
}

function truncate(str?: string, max = 50): string {
  if (!str) return "";
  return str.length > max ? str.slice(0, max) + "…" : str;
}

/** Format seconds as human-readable delay, e.g. 1800 → "30m", 90 → "1m 30s" */
function formatDelay(seconds: number): string {
  if (!Number.isFinite(seconds) || seconds <= 0) return "0s";
  const h = Math.floor(seconds / 3600);
  const m = Math.floor((seconds % 3600) / 60);
  const sec = Math.round(seconds % 60);
  const parts: string[] = [];
  if (h) parts.push(`${h}h`);
  if (m) parts.push(`${m}m`);
  if (sec || parts.length === 0) parts.push(`${sec}s`);
  return parts.join(" ");
}
