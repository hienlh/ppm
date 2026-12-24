/** The Tasks bar and a TodoWrite call's list, with their ✓ ▶ ■ ○ marks. */
import { ChevronDown, ChevronRight, ListTodo } from "@/lib/icons";

interface Task { id: string; status: string; subject?: string }

export function ClassicTodoList({ todos }: { todos: Array<{ content: string; status: string }> }) {
  return (
    <div className="space-y-0.5">
      {todos.map((todo, i) => (
        <div key={i} className="flex items-start gap-1.5">
          <span className={`shrink-0 mt-0.5 ${
            todo.status === "completed"
              ? "text-success"
              : todo.status === "in_progress"
                ? "text-warning"
                : "text-text-subtle"
          }`}>
            {todo.status === "completed" ? "✓" : todo.status === "in_progress" ? "▶" : "○"}
          </span>
          <span className={todo.status === "completed" ? "line-through text-text-subtle" : "text-text-secondary"}>
            {todo.content}
          </span>
        </div>
      ))}
    </div>
  );
}

const GLYPH: Record<string, { icon: string; cls: string }> = {
  completed: { icon: "✓", cls: "text-success" },
  in_progress: { icon: "▶", cls: "text-warning" },
  stopped: { icon: "■", cls: "text-text-subtle" },
  pending: { icon: "○", cls: "text-text-subtle" },
};

export function ClassicTasksBar({ tasks, open, onToggle }: { tasks: Task[]; open: boolean; onToggle: () => void }) {
  const completed = tasks.filter((t) => t.status === "completed").length;
  const total = tasks.length;
  const pct = total ? Math.round((completed / total) * 100) : 0;

  return (
    <div className="shrink-0 border-b border-border bg-surface/60 backdrop-blur-sm" data-tasks-bar="">
      <button
        type="button"
        onClick={onToggle}
        aria-expanded={open}
        className="flex items-center gap-2 w-full px-3 min-h-11 text-left text-xs hover:bg-surface transition-colors"
      >
        {open ? <ChevronDown className="size-3.5 shrink-0" /> : <ChevronRight className="size-3.5 shrink-0" />}
        <ListTodo className="size-3.5 shrink-0 text-text-secondary" />
        <span className="text-text-primary font-medium">Tasks</span>
        <span className="text-text-subtle">{completed}/{total} done</span>
        <span className="ml-auto h-1 w-16 rounded-full bg-border overflow-hidden shrink-0">
          <span className="block h-full bg-success/70" style={{ width: `${pct}%` }} />
        </span>
      </button>
      {open && (
        <ul className="px-3 pb-2 space-y-0.5 max-h-48 overflow-y-auto">
          {tasks.map((t) => (
            <TaskRow key={t.id} task={t} />
          ))}
        </ul>
      )}
    </div>
  );
}

function TaskRow({ task }: { task: Task }) {
  const g = GLYPH[task.status] ?? GLYPH.pending!;
  const isActive = task.status === "in_progress";
  return (
    <li className={`flex items-start gap-1.5 text-xs rounded px-1 ${isActive ? "bg-warning/10" : ""}`}>
      <span className={`shrink-0 mt-0.5 ${g.cls}`}>{g.icon}</span>
      <span
        className={
          task.status === "completed"
            ? "line-through text-text-subtle"
            : isActive
              ? "text-text-primary font-medium"
              : "text-text-secondary"
        }
      >
        {task.subject || <span className="text-text-subtle italic">#{task.id} (no title)</span>}
      </span>
    </li>
  );
}
