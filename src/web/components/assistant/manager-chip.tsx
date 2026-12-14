/** Project chips open the standalone Waiting window filtered to their project. */
import { AssistantWaitingCounts } from "./waiting-counts";
import { cn } from "@/lib/utils";
import { TEXT_CONTROL_HEIGHT } from "@/lib/control-size";
import { MANAGER_DOT_CLASS, MANAGER_DOT_LABEL, managerDotState } from "@/lib/assistant-manager-chip-state";
import type { ManagerChatSummary } from "../../../shared/assistant-managers";
import { openWaitingWindow } from "./waiting/open-waiting-window";

/** The red count used on chips, the filter rows and the window's own head. */
export function WaitingBadge({ count }: { count: number }) {
  if (count <= 0) return null;
  return (
    <span className="grid h-[18px] min-w-[18px] place-items-center rounded-full bg-error px-[5px] text-[10.5px] font-semibold leading-none text-white">
      {count > 99 ? "99+" : count}
    </span>
  );
}

export function ManagerDot({ manager, waiting }: { manager: Pick<ManagerChatSummary, "phase" | "waiting">; waiting: number }) {
  const state = managerDotState(manager, waiting);
  return <span aria-hidden className={cn("size-2 shrink-0 rounded-full", MANAGER_DOT_CLASS[state])} data-dot={state} />;
}

export function ManagerChip({ manager, waiting }: { manager: ManagerChatSummary; waiting: number }) {
  const state = managerDotState(manager, waiting);
  const label = `Open waiting cards for ${manager.projectName} · ${MANAGER_DOT_LABEL[state]}${waiting ? ` · ${waiting} waiting` : ""}`;
  const showLabel = `Show the ${waiting} card${waiting === 1 ? "" : "s"} from ${manager.projectName} waiting on you`;
  // Both press areas open the same project filter.
  return (
    <span className={cn("group relative flex shrink-0 items-center", TEXT_CONTROL_HEIGHT)} data-manager-chip={manager.projectName}>
      <span
        aria-hidden
        className="pointer-events-none absolute inset-0 rounded-full border border-border bg-panel-2 transition-colors group-hover:border-accent-wash-border"
      />
      <button
        type="button"
        onClick={() => openWaitingWindow({ project: manager.projectName })}
        aria-label={label}
        title={label}
        className={cn(
          "relative flex h-full items-center gap-1.5 whitespace-nowrap pl-2.5 text-xs text-text-secondary transition-colors hover:text-text-primary",
          waiting > 0 ? "pr-1" : "pr-2.5",
        )}
      >
        <ManagerDot manager={manager} waiting={waiting} />
        {manager.projectName}
      </button>
      <button
          type="button"
          onClick={() => openWaitingWindow({ project: manager.projectName })}
          aria-label={showLabel}
          title={showLabel}
          className="relative flex h-full items-center pr-1.5"
          data-manager-chip-count=""
        >
          <AssistantWaitingCounts project={manager.projectName} />
      </button>
    </span>
  );
}
