/** Single-run execution for scheduled agents: session reuse, stream drain, bounded output. */
import { chatService } from "./chat.service.ts";
import { setScheduleSessionId } from "./scheduler-db.service.ts";
import type { Schedule, RunResult } from "../types/scheduler.ts";
import { createLogger } from "./logger.ts";
import { BoundedBuffer } from "./bounded-buffer.ts";

const log = createLogger("scheduler");

const CONTEXT_ROTATION_THRESHOLD = 80; // % of the context window used before a fresh session is started

/** Resume the schedule's persistent session, or create one and persist its id. */
export async function ensureScheduleSession(schedule: Schedule): Promise<string> {
  let resumeError: string | null = null;
  if (schedule.session_id) {
    try {
      await chatService.resumeSession(schedule.provider_id, schedule.session_id);
      return schedule.session_id;
    } catch (e) {
      // Stale/deleted session — fall through and create a fresh one
      resumeError = (e as Error).message;
    }
  }
  const session = await chatService.createSession(schedule.provider_id, {
    projectPath: schedule.project_path,
    title: `Schedule: ${schedule.name}`,
  });
  setScheduleSessionId(schedule.id, session.id);
  // The schedule's earlier context is gone and its session id changed.
  if (resumeError !== null) log.warn(`Schedule ${schedule.id}: resume of session ${schedule.session_id} failed (${resumeError}) — created new session ${session.id}`);
  else log.info(`Schedule ${schedule.id}: created session ${session.id}`);
  return session.id;
}

/** Execute one schedule run: send prompt, drain stream until done, enforce wall-clock timeout. */
export async function runScheduleOnce(schedule: Schedule, sessionId: string, onTurnStarted?: (turnId: string) => void): Promise<RunResult> {
  const buffer = new BoundedBuffer();
  const errors: string[] = [];
  let contextWindowPct: number | undefined;
  let costUsd: number | undefined;
  let resultSubtype: string | undefined;
  let turnId: string | undefined;
  let timedOut = false;

  const killer = setTimeout(() => {
    timedOut = true;
    try { chatService.abortQuery(schedule.provider_id, sessionId, "scheduler-timeout", "scheduler"); } catch { /* best-effort */ }
  }, schedule.timeout_ms);

  try {
    const stream = chatService.sendMessage(schedule.provider_id, sessionId, schedule.prompt, {
      permissionMode: schedule.permission_mode,
      ...(schedule.max_turns != null && { maxTurns: schedule.max_turns }),
      origin: "scheduler",
    });
    for await (const event of stream) {
      if (event.type === "text") {
        buffer.append(event.content);
      } else if (event.type === "turn_started") {
        // The first one names this prompt's turn: the run's row is told at once, so a run still
        // going (or one that then throws) can already be opened where it is.
        if (!turnId) {
          turnId = event.turnId;
          try { onTurnStarted?.(turnId); } catch (e) { log.warn(`schedule ${schedule.id}: could not record its turn: ${(e as Error).message}`); }
        }
      } else if (event.type === "error") {
        errors.push(event.message);
      } else if (event.type === "done") {
        contextWindowPct = event.contextWindowPct;
        costUsd = event.costUsd;
        resultSubtype = event.resultSubtype;
        break; // streaming-input sessions stay open after done — must break, not drain to end
      }
    }
  } finally {
    clearTimeout(killer);
  }

  if (timedOut) errors.push(`Timed out after ${schedule.timeout_ms}ms (aborted)`);
  const failed = errors.length > 0 || (resultSubtype != null && resultSubtype !== "success");
  const result: RunResult = {
    status: failed ? "error" : "done",
    output: buffer.toString(),
    contextWindowPct,
    costUsd,
    error: failed ? (errors.join("\n") || `result: ${resultSubtype}`) : undefined,
    ...(turnId && { turnId }),
  };

  // Rotate to a fresh session when context is nearly full — after the run, never
  // mid-stream, so one logical task is not split across sessions. Next run resumes new id.
  if (contextWindowPct != null && contextWindowPct > CONTEXT_ROTATION_THRESHOLD) {
    try {
      const fresh = await chatService.createSession(schedule.provider_id, {
        projectPath: schedule.project_path,
        title: `Schedule: ${schedule.name}`,
      });
      setScheduleSessionId(schedule.id, fresh.id);
      result.rotatedToSessionId = fresh.id;
      log.info(`rotated session for schedule ${schedule.id} (ctx ${contextWindowPct}%)`);
    } catch (e) {
      log.warn(`session rotation failed for ${schedule.id}: ${(e as Error).message}`);
    }
  }

  await notifyRunFinished(schedule, result);
  return result;
}

/**
 * Push/Telegram summary. Queued, not awaited to delivery: the dispatcher may hold it for the
 * notification delay, and which channels are on is its call, not this run's.
 */
async function notifyRunFinished(schedule: Schedule, result: RunResult): Promise<void> {
  try {
    const { notificationService } = await import("./notification.service.ts");
    const duration = result.costUsd != null ? ` · $${result.costUsd.toFixed(4)}` : "";
    const body = result.status === "error"
      ? `Failed: ${(result.error ?? "unknown error").slice(0, 300)}`
      : `${result.output.slice(0, 500) || "(no output)"}${duration}`;
    void notificationService.broadcast("schedule", {
      title: `Schedule: ${schedule.name} — ${result.status}`,
      body,
      project: await projectNameFor(schedule.project_path),
      sessionId: schedule.session_id ?? "",
    });
  } catch (e) {
    // Notify failures must not poison the run record
    log.warn(`notify failed for ${schedule.id}: ${(e as Error).message}`);
  }
}

/** A schedule stores its project's path; links address projects by name. "" when it is not a registered project. */
async function projectNameFor(projectPath: string): Promise<string> {
  try {
    const { projectService } = await import("./project.service.ts");
    return projectService.resolve(projectPath).name;
  } catch {
    return "";
  }
}
