/**
 * Pinned, collapsible task tracker for the chat. Shows Claude's Task* state fetched from the BE
 * (rebuilt from the full session JSONL — immune to FE pagination/truncation). Collapsed by
 * default; auto-hides once every task is finished (completed/stopped).
 */
import { useState, useMemo } from "react";
import { ArrowRight, CheckCircle2, ChevronRight, Circle, ListTodo, Square } from "@/lib/icons";
import { useClaudeCodeLook } from "./classic/status";
import { ClassicTasksBar } from "./classic/tasks";
import { cn } from "@/lib/utils";
import type { ChatMessage } from "../../../types/chat";
import type { TaskItem } from "../../../services/task-status-aggregator";
import { useTasks } from "@/hooks/use-tasks";

const TASK_TOOLS = new Set(["TaskCreate", "TaskUpdate", "TaskStop"]);

/** Count Task* tool calls in the visible messages — used to gate + trigger fetches. */
export function countTaskEvents(messages: ChatMessage[]): number {
  let n = 0;
  for (const m of messages) {
    if (!m.events) continue;
    for (const e of m.events) if (e.type === "tool_use" && TASK_TOOLS.has(e.tool)) n++;
  }
  return n;
}

const ICON = {
  completed: { Icon: CheckCircle2, cls: "text-success-ink", word: "done" },
  in_progress: { Icon: ArrowRight, cls: "text-primary", word: "in progress" },
  stopped: { Icon: Square, cls: "text-warning-ink", word: "stopped" },
  pending: { Icon: Circle, cls: "", word: "" },
};
/** `TaskStatus` and whatever else a TodoWrite call wrote. */
type RowStatus = keyof typeof ICON;

/** A to-do list's rows, shared by the pinned bar and a TodoWrite call's line. */
export function TaskRows({ rows, className }: {
  rows: ReadonlyArray<{ key: string; status: string; text: React.ReactNode }>;
  className?: string;
}) {
  return (
    <ul className={className}>
      {rows.map((row) => {
        const status = (row.status in ICON ? row.status : "pending") as RowStatus;
        const { Icon, cls, word } = ICON[status];
        return (
          <li
            key={row.key}
            data-status={status}
            className={cn(
              "grid grid-cols-[15px_minmax(0,1fr)] gap-2 py-0.5 text-xs leading-[18px] text-text-2 max-md:text-[13px] max-md:leading-5",
              status === "in_progress" && "font-medium text-text",
            )}
          >
            <Icon className={cn("mt-px size-[15px] max-md:mt-0.5", cls)} aria-hidden="true" />
            <span className={cn("[overflow-wrap:anywhere]", status === "completed" && "line-through")}>
              {row.text}
              {word && <span className="sr-only"> ({word})</span>}
            </span>
          </li>
        );
      })}
    </ul>
  );
}

export function TaskTracker({
  projectName,
  sessionId,
  messages,
}: {
  projectName?: string;
  sessionId?: string;
  messages: ChatMessage[];
}) {
  const taskEventCount = useMemo(() => countTaskEvents(messages), [messages]);
  const tasks = useTasks(projectName, sessionId, taskEventCount > 0, taskEventCount);

  if (tasks.length === 0) return null;
  // Auto-hide when all work is finished (no pending/in_progress remains).
  if (tasks.every((t) => t.status === "completed" || t.status === "stopped")) return null;
  return <TasksBar tasks={tasks} />;
}

/** The bar itself: closed, it names the task in progress; open, it lists them all. */
export function TasksBar({ tasks }: { tasks: TaskItem[] }) {
  const [open, setOpen] = useState(false);
  const classic = useClaudeCodeLook();
  const completed = tasks.filter((t) => t.status === "completed").length;
  const total = tasks.length;
  const current = tasks.find((t) => t.status === "in_progress");
  const pct = total ? Math.round((completed / total) * 100) : 0;

  if (classic) return <ClassicTasksBar tasks={tasks} open={open} onToggle={() => setOpen((v) => !v)} />;

  return (
    <div className="shrink-0 border-b border-border bg-panel-2" data-tasks-bar="">
      <button
        type="button"
        onClick={() => setOpen((v) => !v)}
        aria-expanded={open}
        className="flex h-9 w-full items-center gap-2 px-4 text-left text-xs text-text-2 hover:bg-surface max-md:h-11 max-md:text-[13px] pointer-coarse:h-11"
      >
        <ListTodo className="size-3.5 shrink-0" aria-hidden="true" />
        <span className="shrink-0 font-medium text-text">Tasks</span>
        <span className="shrink-0">{completed}/{total}</span>
        <span className="min-w-0 flex-1 truncate">{current?.subject}</span>
        <span className="h-1 w-16 shrink-0 overflow-hidden rounded-full bg-border" aria-hidden="true">
          <span className="block h-full bg-success" style={{ width: `${pct}%` }} />
        </span>
        <ChevronRight className={cn("size-3 shrink-0 transition-transform", open && "rotate-90")} aria-hidden="true" />
      </button>
      {open && (
        <TaskRows
          className="max-h-48 overflow-y-auto px-4 pb-2"
          rows={tasks.map((t) => ({
            key: t.id,
            status: t.status,
            text: t.subject || <span className="italic">#{t.id} (no title)</span>,
          }))}
        />
      )}
    </div>
  );
}
