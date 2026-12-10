/**
 * The handed-off work checker (plan decision 11). One unref'd timer for every project ticks each
 * minute; a task is looked at when its project's interval has passed since its last check, or
 * sooner when a decision falls due. A look is one `liveState` call, one positioned read of what the
 * child's transcript gained, and a listing of its subagents' transcripts — the child is never sent
 * anything: no turn, no answer to a card.
 *
 * Findings worth telling (stalled, finished without a result; see the classifier's backoff) are
 * gathered per project and told in one unattended wake of its manager chat. When the manager cannot
 * be woken — none, or its wake budget is spent — one Assistant card says the same instead (its phone
 * copy waits out quiet hours). A busy manager is asked again each tick, and after 15 tries the card
 * goes out instead.
 *
 * The same tick tells what `child-chat-alerts.ts` found about the manager's chats themselves — a turn
 * that failed, a memory wait that lasts — through the same wake and fallback, and keeps a chat's
 * memory wait from reading as "went idle" (`waiting_memory`).
 */
import { createLogger } from "../../logger.ts";
import { getDb, resolveMigratedSession } from "../../db.service.ts";
import { listTasksNeedingCheck } from "../ppm-tasks-read.ts";
import type { ChildCheckState, TaskView } from "../../../shared/ppm-tasks.ts";
import { checkDue, classifyChildCheck, shouldAlert, storedCheckState, WENT_IDLE, type CheckMemory } from "./child-check-classifier.ts";
import { judgeProgress, parseRecentForms, readAppended } from "./transcript-progress-reader.ts";
import { findingKey, quotableLines, type Finding } from "./child-check-findings.ts";
import { liveChildCheckEnv, type ChildCheckEnv } from "./child-check-env.ts";
import { createChatAlerts } from "./child-chat-alerts.ts";
import { createFindingTeller } from "./child-check-teller.ts";
import type { MemoryWait } from "../../memory-guard/memory-waits.ts";

export type { ChildCheckEnv } from "./child-check-env.ts";
export { MAX_BUSY_TRIES } from "./child-check-teller.ts";

const log = createLogger("ppm-tasks");
export const CHECK_TICK_MS = 60_000;

interface CheckRow {
  task_id: string; session_id: string; state: ChildCheckState; checked_at: number; last_progress_at: number | null;
  transcript_offset: number | null; recent_forms_json: string | null; alerts: number; last_alert_at: number | null; last_alert_state: ChildCheckState | null;
}

const toMemory = (r: CheckRow): CheckMemory => ({
  state: r.state, checkedAt: r.checked_at, lastProgressAt: r.last_progress_at,
  alerts: r.alerts, lastAlertAt: r.last_alert_at, lastAlertState: r.last_alert_state,
});

const maxOrNull = (...values: Array<number | null | undefined>): number | null => {
  const known = values.filter((v): v is number => typeof v === "number");
  return known.length ? Math.max(...known) : null;
};

export function createChildCheckRunner(env: ChildCheckEnv = liveChildCheckEnv) {
  const alerts = createChatAlerts({
    now: () => env.now(), target: (id) => env.chatTarget?.(id) ?? null, resolve: resolveMigratedSession,
    busy: (id) => { const live = env.liveState(id); return !!(live?.running || live?.card); },
  });
  const { tell, retry } = createFindingTeller(env, (f) => alerts.told(f));
  let ticking = false;
  let timer: ReturnType<typeof setInterval> | null = null;
  let offLifecycle: Array<() => void> = [];

  /** Looks at one task's child; stores what it saw and returns a finding when one is due. */
  async function checkOne(
    task: TaskView, row: CheckRow | null, now: number, intervalMs: number, memoryWait: boolean,
  ): Promise<{ finding: Finding | null; moved: boolean }> {
    const id = task.workingSessionId!;
    const handedOffAt = task.handedOffAt!;
    const exists = env.sessionExists(id);
    const live = exists ? env.liveState(id) : null;
    const providerId = env.providerOf(id);
    const where = exists ? await env.locate(id, providerId, intervalMs) : null;
    const read = where ? readAppended(where.path, row?.transcript_offset ?? 0, providerId, handedOffAt) : null;
    const subagents = where?.subagentsDir ? await env.subagentActivity(where.subagentsDir) : null;
    const judged = judgeProgress(read?.lines ?? [], parseRecentForms(row?.recent_forms_json ?? null), now, 3 * intervalMs);
    // Work the main transcript does not show: a subagent writing since the last look (it counts as
    // progress whatever it wrote), or a record of a kind the reader does not know.
    const subagentProgress = subagents !== null && subagents > (row?.checked_at ?? handedOffAt) ? subagents : null;
    const progressAt = maxOrNull(judged.progressAt, read?.unknown ? now : null, subagentProgress);
    const lastProgressAt = maxOrNull(row?.last_progress_at, progressAt);
    const verdict = classifyChildCheck({
      exists, card: !!live?.card, running: !!live?.running, memoryWait, lastProgressAt,
      lastActivityAt: maxOrNull(read?.mtimeMs, subagents), handedOffAt, now, intervalMs,
    });
    getDb().query(
      `INSERT INTO task_child_checks (task_id, session_id, state, checked_at, last_progress_at, transcript_offset, recent_forms_json, alerts, last_alert_at, last_alert_state)
       VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
       ON CONFLICT (task_id) DO UPDATE SET session_id = excluded.session_id, state = excluded.state, checked_at = excluded.checked_at,
         last_progress_at = excluded.last_progress_at, transcript_offset = excluded.transcript_offset, recent_forms_json = excluded.recent_forms_json`,
    ).run(task.id, id, storedCheckState(verdict.state), now, lastProgressAt, read?.offset ?? row?.transcript_offset ?? null, JSON.stringify(judged.recent),
      row?.alerts ?? 0, row?.last_alert_at ?? null, row?.last_alert_state ?? null);
    const memory = { alerts: row?.alerts ?? 0, lastAlertAt: row?.last_alert_at ?? null, lastAlertState: row?.last_alert_state ?? null };
    let finding: Finding | null = null;
    if (shouldAlert(verdict, memory, now, intervalMs)) {
      const fresh = quotableLines(read?.lines ?? []);
      finding = {
        task, projectKey: task.projectKey, sessionId: id, chatTitle: env.chatTitle(id),
        state: storedCheckState(verdict.state), reason: verdict.reason, since: verdict.since,
        // A retry's read starts after the lines the first try saw: quote those again.
        quoted: fresh.length ? fresh : retry.get(task.id)?.quoted ?? [],
      };
    } else {
      retry.delete(task.id); // nothing to tell any more (progress resumed, or a card came up)
    }
    return { finding, moved: row?.state !== storedCheckState(verdict.state) };
  }

  async function tick(): Promise<void> {
    if (ticking) return;
    ticking = true;
    try {
      const now = env.now();
      const db = getDb();
      const needing = listTasksNeedingCheck();
      const rows = new Map<string, CheckRow>((db.query("SELECT * FROM task_child_checks").all() as CheckRow[]).map((r) => [r.task_id, r]));
      const wanted = new Set(needing.map((n) => n.task.id));
      // A result, a close, a delete or a return to the manager ends the checks: the row goes.
      for (const taskId of rows.keys()) if (!wanted.has(taskId)) { db.query("DELETE FROM task_child_checks WHERE task_id = ?").run(taskId); retry.delete(taskId); }
      for (const key of retry.keys()) if (!key.startsWith("chat:") && !wanted.has(key)) retry.delete(key);
      const waits = (await env.memoryWaits?.()) ?? [];
      const waiting = new Set(waits.map((w) => resolveMigratedSession(w.sessionId)));
      const findings = new Map<string, Finding[]>();
      const moved = new Set<string>();
      for (const { task, intervalMin } of needing) {
        if (!task.workingSessionId || task.handedOffAt === null) continue;
        const intervalMs = intervalMin * 60_000;
        let row = rows.get(task.id) ?? null;
        if (row && resolveMigratedSession(row.session_id) !== task.workingSessionId) {
          // Handed to another chat: a new hand-off, its own alert count.
          db.query("DELETE FROM task_child_checks WHERE task_id = ?").run(task.id);
          retry.delete(task.id);
          row = null;
        }
        if (!retry.has(task.id) && !checkDue(row ? toMemory(row) : null, task.handedOffAt, now, intervalMs)) continue;
        try {
          const child = resolveMigratedSession(task.workingSessionId);
          const memoryWait = waiting.has(child) || (env.recentlyWoken?.(child) ?? false);
          const { finding, moved: m } = await checkOne(task, row, now, intervalMs, memoryWait);
          if (m) moved.add(task.projectKey);
          if (finding) findings.set(task.projectKey, [...(findings.get(task.projectKey) ?? []), finding]);
        } catch (e) {
          log.warn(`check of task ${task.id} failed: ${(e as Error).message}`);
        }
      }
      await addChatFindings(findings, waits);
      for (const [projectKey, list] of findings) {
        try { await tell(projectKey, list, now); } catch (e) { log.warn(`telling the manager of ${projectKey} failed: ${(e as Error).message}`); }
      }
      if (moved.size) env.emit([...moved]);
    } finally {
      ticking = false;
    }
  }

  /**
   * The chat alerts' findings join their project's. A task's "went idle" about a chat they speak
   * for (a failure told now, or told before with nobody writing to the chat since) is dropped, so
   * the manager hears of one stopped chat once; a stall or a deleted chat is still told.
   */
  async function addChatFindings(findings: Map<string, Finding[]>, waits: readonly MemoryWait[]): Promise<void> {
    const chat = await alerts.collect(waits, () => env.freeMB?.() ?? Promise.resolve(null));
    if (chat.news.length) {
      try { env.tellAssistant?.(chat.news); } catch (e) { log.warn(`telling the Assistant about memory waits failed: ${(e as Error).message}`); }
    }
    const spoken = new Set(chat.findings.map((f) => f.sessionId));
    const repeats = (f: Finding): boolean => {
      if (f.state !== "finished_no_report" || f.reason !== WENT_IDLE) return false;
      const id = resolveMigratedSession(f.sessionId);
      return spoken.has(id) || alerts.covers(id);
    };
    for (const [projectKey, list] of findings) {
      const kept = list.filter((f) => !repeats(f));
      if (kept.length) findings.set(projectKey, kept); else findings.delete(projectKey);
    }
    const keys = new Set(chat.findings.map(findingKey));
    for (const key of retry.keys()) if (key.startsWith("chat:") && !keys.has(key)) retry.delete(key);
    for (const f of chat.findings) findings.set(f.projectKey, [...(findings.get(f.projectKey) ?? []), f]);
  }

  return {
    tick,
    start(): void {
      if (timer) return;
      if (env.lifecycle) {
        offLifecycle = [
          env.lifecycle.on("turn_ended", (p) => alerts.turnEnded(p)),
          env.lifecycle.on("user_message", (p) => alerts.userMessage(p.sessionId)),
          env.lifecycle.on("woken", (p) => alerts.woken(p)),
          env.lifecycle.on("approval_shown", (p) => alerts.cardShown(p.sessionId)),
          env.lifecycle.on("migrated", (p) => alerts.migrated(p.oldSessionId, p.newSessionId)),
        ];
      }
      timer = setInterval(() => { void tick().catch((e) => log.warn(`task checks failed: ${(e as Error).message}`)); }, CHECK_TICK_MS);
      timer.unref?.();
    },
    stop(): void {
      if (timer) clearInterval(timer);
      timer = null;
      for (const off of offLifecycle) off();
      offLifecycle = [];
    },
  };
}

export type ChildCheckRunner = ReturnType<typeof createChildCheckRunner>;
