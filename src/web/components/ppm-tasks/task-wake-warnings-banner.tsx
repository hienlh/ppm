/**
 * The top of a task's page when one of its times in the next 24 h has nothing to wake a chat in
 * the hour before it (`wakeWarnings` on the task's detail): one line per time, in the server's
 * words. Nothing is drawn while there is none. The messages are plain text.
 */
import { TriangleAlert } from "@/lib/icons";
import { cn } from "@/lib/utils";
import type { TaskWakeWarning } from "../../../shared/ppm-tasks-timed";

export function TaskWakeWarningsBanner({ warnings, className }: { warnings: readonly TaskWakeWarning[] | undefined; className?: string }) {
  if (!warnings?.length) return null;
  return (
    <div role="status" data-task-wake-warnings="" className={cn("flex items-start gap-2.5 rounded-lg border border-warning/45 bg-warning/12 px-3 py-2", className)}>
      <TriangleAlert aria-hidden className="mt-0.5 size-4 shrink-0 text-warning" />
      <div className="min-w-0 flex-1">
        <p className="text-[13px] font-semibold text-text">{warnings.length === 1 ? "Nothing will wake a chat for this time" : "Nothing will wake a chat for these times"}</p>
        <ul className="mt-0.5 space-y-0.5">
          {warnings.map((w) => (
            <li key={`${w.label}:${w.atMs}`} data-task-wake-warning="" className="break-words text-xs text-text-2 [overflow-wrap:anywhere]">{w.message}</li>
          ))}
        </ul>
      </div>
    </div>
  );
}
