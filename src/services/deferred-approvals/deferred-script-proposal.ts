/**
 * A script schedule proposal as a deferred card: what is stored with it, how two proposals of the
 * same schedule are told apart from two different ones, and what happens once the user allows it.
 *
 * Allowing re-checks everything the card was built on, as the held call used to right after the
 * answer: the file it came from and the default provider must be unchanged, and the project folder
 * must still be registered. Only then is the very proposal the card showed saved.
 */
import { createHash } from "node:crypto";
import type { Schedule } from "../../types/scheduler.ts";
import type { ScriptScheduleProposal } from "../schedule-proposals/script-proposal.ts";
import type { DeferredApprovalRecord } from "./deferred-approvals-store.ts";
import type { DeferredExecution } from "./deferred-approvals.service.ts";

/** What a `create_script` card stores. */
export interface ScriptProposalPayload {
  proposal: ScriptScheduleProposal;
  /** The default provider the card named; a different one now makes the card stale. */
  providerId: string;
}

/**
 * The same schedule proposed again while its card waits gets that card, not a second: everything
 * the card shows counts, the folder included.
 */
export function scriptProposalDedupeKey(p: ScriptScheduleProposal, providerId: string): string {
  const shown = {
    name: p.name, mode: p.mode, cron: p.cron, timezone: p.timezone, script: p.script, inputs: p.inputs,
    inputValues: p.inputValues, timeoutMs: p.timeoutMs, permissionMode: p.permissionMode, folder: p.project.path,
    file: p.file, providerId,
  };
  return createHash("sha256").update(JSON.stringify(shown)).digest("hex");
}

export interface ScriptExecutorDeps {
  /** Whether `path` is still a registered project's folder. */
  projectRegistered(path: string): boolean;
  /** The default provider now. */
  providerId(): string;
  /** Why the proposal no longer matches what the card showed; null when it does. */
  staleReason(p: ScriptScheduleProposal, providerShown: string, providerNow: string): string | null;
  create(p: ScriptScheduleProposal, providerId: string, createdBy: string): { ok: true; schedule: Schedule } | { ok: false; error: string };
  /** A schedule changed: re-arm the scheduler and refresh open lists. */
  changed(): void;
}

const isPayload = (v: unknown): v is ScriptProposalPayload =>
  !!v && typeof v === "object" && !!(v as ScriptProposalPayload).proposal && typeof (v as ScriptProposalPayload).providerId === "string";

/** Carries out an allowed `create_script` card. */
export function executeScriptProposal(r: DeferredApprovalRecord, deps: ScriptExecutorDeps): DeferredExecution {
  if (!isPayload(r.payload)) return { status: "failed", message: "The stored proposal is unreadable, so nothing was created. Propose it again." };
  const { proposal, providerId } = r.payload;
  const name = `"${proposal.name}"`;
  if (!deps.projectRegistered(proposal.project.path)) {
    return { status: "stale", message: `The user allowed the script schedule ${name}, but its project folder is no longer registered in PPM, so nothing was created.` };
  }
  const stale = deps.staleReason(proposal, providerId, deps.providerId());
  if (stale) {
    return { status: "stale", message: `The user allowed the script schedule ${name}, but it no longer matches what the card showed: ${stale} Nothing was created; propose it again if it is still wanted.` };
  }
  const created = deps.create(proposal, providerId, r.sessionId);
  if (!created.ok) return { status: "failed", message: `The user allowed the script schedule ${name}, but it could not be saved: ${created.error}` };
  deps.changed();
  const s = created.schedule;
  const when = s.mode === "always-on" ? "it runs always on" : `cron ${s.cron_expr}${s.timezone ? ` (${s.timezone})` : ""}, next run ${s.next_fire_at ?? "not scheduled yet"}`;
  return {
    status: "allowed",
    message: `The user allowed the script schedule ${name}. It was created as schedule #${s.id} in project "${proposal.project.name}" and is on: ${when}. `
      + "Its log is in Settings → Schedules. Pause it with session_schedule_set_enabled, never by deleting and creating it again.",
  };
}
