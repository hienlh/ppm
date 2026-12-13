/**
 * Claude's own to-do list (its TaskCreate / TaskUpdate / TaskStop tools), as the server rebuilds it
 * from a session's transcript and answers it at `GET /api/project/:name/chat/sessions/:id/tasks`.
 * Not PPM Tasks, which live in `ppm-tasks.ts`.
 */

export type TaskStatus = "pending" | "in_progress" | "completed" | "stopped";

export interface TaskItem {
  /** The `#N` id Claude's TaskCreate result names. */
  id: string;
  subject: string;
  status: TaskStatus;
}
