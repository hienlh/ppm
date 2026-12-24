/**
 * The Agent/Task card's line in chat: description (or teammate handle), current step, step count,
 * and a tap that opens the live session window/sheet. No inline expansion, tap only.
 */
import type { ReactNode } from "react";
import { Bot, ChevronRight, Users } from "@/lib/icons";
import { cn } from "@/lib/utils";
import { usePrefersCoarsePointer } from "@/components/os-explorer/use-coarse-long-press";
import { CardStatusIcon, useClaudeCodeLook } from "./classic/status";
import { formatStepCount } from "@/lib/agent-step-summary";
import type { ToolStatus } from "@/lib/tool-status";
import { ToolLine, statusWord } from "./tool-line";

export interface AgentCardSummaryProps {
  /** Teammate handle, when the card is addressable via SendMessage — leads the row. */
  handle: string | null;
  /** input.description/prompt, shown when there is no handle. */
  description: string;
  stepCount: number;
  lastStep?: string;
  status: ToolStatus;
  /** A launched background agent that has not reported back — distinct from `status === "running"`,
   *  which also covers an ordinary still-executing call. */
  bgRunning?: boolean;
  toolUseId?: string;
  below?: ReactNode;
  onOpen: () => void;
}

export function AgentCardSummary({
  handle, description, stepCount, lastStep, status, bgRunning, toolUseId, below, onOpen,
}: AgentCardSummaryProps) {
  const classic = useClaudeCodeLook();
  // A touch screen needs the 44 px target whatever its width.
  const coarse = usePrefersCoarsePointer();
  const word = statusWord(status);
  const meta = [
    bgRunning ? <span key="background">in background</span> : null,
    stepCount > 0 ? <span key="steps">{formatStepCount(stepCount)}</span> : null,
    status === "error" ? <span key="failed">Failed</span> : null,
    word ? <span key="word">{word}</span> : null,
  ].filter(Boolean);

  if (classic) {
    const Icon = handle ? Users : Bot;
    const card = (
      <button
        type="button"
        onClick={onOpen}
        data-tool-ref={toolUseId}
        data-tool-status={status}
        className={cn(
          "flex w-full items-center gap-2.5 rounded-[11px] border border-border bg-panel px-2.5 text-left text-xs",
          "transition-colors hover:bg-panel-2/40",
          coarse ? "min-h-[44px] py-2" : "py-2",
        )}
        title={handle ? `Open ${handle}'s session` : "Open agent session"}
      >
        <span className={cn(
          "inline-flex items-center justify-center size-6 rounded-[7px] shrink-0",
          handle ? "bg-accent-2/15 text-accent-2" : "bg-accent-wash text-primary",
        )}>
          <Icon className="size-3.5" />
        </span>

        <span className="min-w-0 flex-1 truncate">
          {handle
            ? <span className="font-medium text-text-primary">{handle}</span>
            : <span className="font-medium text-text">{description || "Agent"}</span>}
          {!!lastStep && (
            <span className="text-text-subtle"> · {lastStep}</span>
          )}
        </span>

        <span className="ml-auto flex items-center gap-2 shrink-0 text-text-3">
          {bgRunning && <span className="text-[10px] text-primary">running…</span>}
          {word && <span className="text-[10px] text-warning">{word}</span>}
          {stepCount > 0 && <span className="font-mono text-[10px]">{formatStepCount(stepCount)}</span>}
          <CardStatusIcon status={status} />
          <ChevronRight className="size-3" />
        </span>
      </button>
    );
    return below ? <div>{card}{below}</div> : card;
  }

  return (
    <ToolLine
      icon={handle ? Users : Bot}
      name={<>Agent <span>{handle || description}</span>{!!lastStep && <> · {lastStep}</>}</>}
      meta={meta.length > 0 ? meta : undefined}
      status={status}
      opens
      onToggle={onOpen}
      title={handle ? `Open ${handle}'s session` : "Open agent session"}
      toolUseId={toolUseId}
      below={below ? <div className="tl-mark">{below}</div> : undefined}
    />
  );
}
