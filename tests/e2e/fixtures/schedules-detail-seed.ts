/**
 * The demo data of the Schedules details e2e (`tests/e2e/schedules-detail-e2e.mjs`): one project
 * with three chats written as real-shaped Claude transcripts, and one schedule of each kind whose
 * chat the details pane has to open.
 *
 * - "mail-watch": a script on a 6-field cron (`0 *\/3 * * * *`), owned by the "QL Mail" chat, whose
 *   runs are ticks with no chat at all.
 * - "Deploy check": a reminder into the long "Deploy chat", whose runs were turns 12 and 30 of that
 *   chat (turn ids kept) and one older run from before turn ids were kept.
 * - "Nightly digest": a prompt schedule nobody owns, so Open chat opens the chat its runs go into.
 */
import { mkdirSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { getDb, setSessionMetadata, setSessionProvider, setSessionTitle } from "../../../src/services/db.service";
import { insertFinishedRun, insertSchedule, insertScheduleRun, updateSchedule } from "../../../src/services/scheduler-db.service";
import { nextFireAt } from "../../../src/services/scheduler-timing";
import { ClaudeTranscript } from "./session-turn-refs-transcripts/claude-transcript";
import { claudeSlug } from "./session-turn-refs-transcripts/seed-sessions";

const hex12 = (n: number) => n.toString(16).padStart(12, "0");
const MIN = 60_000;
export const DEPLOY_TURNS = 40;
export const RUN_TURNS = [12, 30] as const;

interface Chat { id: string; title: string; turnIds: string[] }

function writeChat(claudeProjects: string, project: string, path: string, chat: { id: string; title: string; prefix: string }, turns: number, prompt: (k: number) => string): Chat {
  const start = Date.now() - (turns + 5) * 10 * MIN;
  const t = new ClaudeTranscript(chat.id, path, start);
  const turnIds: string[] = [];
  for (let k = 1; k <= turns; k++) {
    const promptId = `${chat.prefix}-0000-4000-8000-${hex12(k)}`;
    turnIds.push(promptId);
    t.turn({
      promptId, minute: k * 10, prompt: prompt(k),
      answer: `Answer ${k}.\n\n${"Everything checked out and nothing needs doing right now. ".repeat(3)}\n\n- first point\n- second point`,
    });
  }
  const dir = join(claudeProjects, claudeSlug(path));
  mkdirSync(dir, { recursive: true });
  writeFileSync(join(dir, `${chat.id}.jsonl`), t.toString());
  setSessionMetadata(chat.id, project, path);
  setSessionProvider(chat.id, "claude");
  setSessionTitle(chat.id, chat.title);
  return { id: chat.id, title: chat.title, turnIds };
}

/** Stamps a run with when it started and ended, `minutesAgo` before now. */
function at(runId: number, minutesAgo: number): void {
  const started = new Date(Date.now() - minutesAgo * MIN);
  getDb().query("UPDATE schedule_runs SET started_at = ?, ended_at = ? WHERE id = ?")
    .run(started.toISOString().replace("T", " ").slice(0, 19), new Date(started.getTime() + 20_000).toISOString(), runId);
}

export function seedSchedulesDetail({ alpha, claudeProjects }: { alpha: string; claudeProjects: string }) {
  const owner = writeChat(claudeProjects, "alpha", alpha, { id: "0a0a0a0a-1111-4111-8111-000000000001", title: "QL Mail: watch Gmail and Outlook", prefix: "0a0a0a0a" }, 3,
    (k) => `Mail question ${k}`);
  const deploy = writeChat(claudeProjects, "alpha", alpha, { id: "0d0d0d0d-2222-4222-8222-000000000002", title: "Deploy chat", prefix: "0d0d0d0d" }, DEPLOY_TURNS,
    (k) => ((RUN_TURNS as readonly number[]).includes(k) ? `Check the deploy (scheduled run at turn ${k})` : `Deploy question ${k}`));
  const digest = writeChat(claudeProjects, "alpha", alpha, { id: "0e0e0e0e-3333-4333-8333-000000000003", title: "Schedule: Nightly digest", prefix: "0e0e0e0e" }, 4,
    (k) => `Summarise the day (run ${k})`);

  const mailWatch = insertSchedule({
    name: "mail-watch", cron_expr: "0 */3 * * * *", provider_id: "claude", project_path: alpha, permission_mode: "bypassPermissions",
    prompt: "", kind: "script", mode: "tick", script: "export default async function tick(ctx) { ctx.log('checked'); }",
    created_by_session_id: owner.id, timezone: "Europe/London",
  });
  for (const [i, minutesAgo] of [2, 5, 8].entries()) {
    const id = insertFinishedRun(mailWatch, { status: "done", startedAt: Date.now() - minutesAgo * MIN, output: `tick ${i + 1}: 0 new mails`, error: null });
    at(id, minutesAgo);
  }

  const deployCheck = insertSchedule({
    name: "Deploy check", cron_expr: "0 9 * * *", provider_id: "claude", project_path: alpha, permission_mode: "bypassPermissions",
    prompt: "Check the deploy", kind: "session", mode: "tick", target_session_id: deploy.id, timezone: "Asia/Saigon",
  });
  const runOf = (turn: number) => deploy.turnIds[turn - 1]!;
  const newest = insertScheduleRun(deployCheck, deploy.id, "done", runOf(30));
  at(newest, 60);
  const middle = insertScheduleRun(deployCheck, deploy.id, "done", runOf(12));
  at(middle, 26 * 60);
  const older = insertScheduleRun(deployCheck, deploy.id, "done");
  at(older, 50 * 60);

  const nightly = insertSchedule({
    name: "Nightly digest", cron_expr: "30 22 * * *", provider_id: "claude", project_path: alpha, permission_mode: "acceptEdits",
    prompt: "Summarise the day", kind: "prompt", mode: "tick",
  });
  updateSchedule(nightly, { session_id: digest.id });
  const digestRun = insertScheduleRun(nightly, digest.id, "done", digest.turnIds[1]!);
  at(digestRun, 3 * 60);

  for (const id of [mailWatch, deployCheck, nightly]) {
    const row = getDb().query("SELECT cron_expr, timezone FROM schedules WHERE id = ?").get(id) as { cron_expr: string; timezone: string | null };
    updateSchedule(id, { next_fire_at: nextFireAt(row.cron_expr, row.timezone) });
  }
  return {
    ids: { mailWatch, deployCheck, nightly },
    runs: { newest, middle, older, digest: digestRun },
    chats: { owner, deploy, digest },
  };
}
