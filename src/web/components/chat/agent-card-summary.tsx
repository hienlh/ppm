/**
 * The Agent/Task card's line in chat: description (or teammate handle), current step, step count,
 * and a tap that opens the live session window/sheet. No inline expansion, tap only.
 */
import type { ReactNode } from "react";
import { Bot, Users } from "@/lib/icons";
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
  const word = statusWord(status);
  const meta = [
    bgRunning ? <span key="background">in background</span> : null,
    stepCount > 0 ? <span key="steps">{formatStepCount(stepCount)}</span> : null,
    status === "error" ? <span key="failed">Failed</span> : null,
    word ? <span key="word">{word}</span> : null,
  ].filter(Boolean);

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
