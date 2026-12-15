/**
 * One quiet line under a chat's last turn when the scorecard graded it rough or failed (ppm/154):
 * "Rough run · 2 tool errors · you corrected it". A clean turn shows nothing; the next message
 * clears it. "Runs" opens the Learning window on this project.
 */
import { Gauge } from "@/lib/icons";
import { describeRunOutcome, showsRunLine, type RunOutcome } from "../../../shared/run-outcome";
import { openLearning } from "@/components/learning/open-learning";

export function RunOutcomeLine({ outcome }: { outcome: RunOutcome | null }) {
  if (!showsRunLine(outcome)) return null;
  return (
    <div
      role="status"
      data-testid="run-outcome-line"
      data-grade={outcome.grade}
      className="flex shrink-0 items-center gap-1.5 px-4 pb-1 pt-0.5 text-xs text-text-subtle max-md:text-[13px]"
    >
      <Gauge className={outcome.grade === "failed" ? "size-3.5 shrink-0 text-error" : "size-3.5 shrink-0 text-warning"} />
      <span className="min-w-0 flex-1 truncate" title={describeRunOutcome(outcome)}>{describeRunOutcome(outcome)}</span>
      <button
        type="button"
        className="shrink-0 text-text-secondary transition-colors hover:text-text-primary max-md:min-h-11 max-md:px-2"
        onClick={() => openLearning({ project: outcome.project })}
      >
        Runs
      </button>
    </div>
  );
}
