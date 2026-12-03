/**
 * `schedule_propose_script`: the PPM Assistant proposes a script schedule in a registered project.
 * The same proposal rules and the same card as a chat's `session_schedule_propose_script`
 * (`src/services/schedule-proposals/`). The card is allowed only in PPM (`reviewInPpm`), never from
 * Telegram — the channel the user talks to the Assistant on most — so the call never waits on it:
 * the proposal is kept as a deferred card (`deferred-approvals/`), the tool answers `pending` at
 * once, and the outcome reaches this Assistant chat later as a message from PPM. A turn PPM
 * started with nobody in it (a watch report) proposes nothing, as before.
 */
import type { Json } from "../mcp-http-endpoint.ts";
import { getSessionProvider } from "../db.service.ts";
import { isUnattendedTurn, UNATTENDED_TURN_REFUSAL } from "../chat-control/chat-control.ts";
import { ASSISTANT_PROJECT_NAME } from "../../shared/assistant-project.ts";
import { resolveAssistantProject } from "./assistant-project-scope.ts";
import { errorResult, jsonResult } from "./assistant-tool-output.ts";
import type { ToolContext } from "./assistant-tool-family.ts";
import { defaultProviderOf, registeredProjects, type ScheduleDeps } from "./assistant-schedule-shape.ts";
import { parseScriptProposal } from "../schedule-proposals/script-proposal.ts";
import { scriptProposalSummary, type ProposalCardDeps } from "../schedule-proposals/script-proposal-card.ts";
import { liveProposalCardDeps } from "../schedule-proposals/script-proposal-create.ts";
import type { NewDeferredApproval, ProposeResult } from "../deferred-approvals/deferred-approvals.service.ts";
import { scriptProposalDedupeKey, type ScriptProposalPayload } from "../deferred-approvals/deferred-script-proposal.ts";
import type { SessionCollabScheduleApproval } from "../../shared/session-collab.ts";

export interface ProposeScriptDeps extends ScheduleDeps {
  card?: () => ProposalCardDeps;
  /** Keeps the card as a deferred one (`deferredApprovals.propose`); the live store when left out. */
  defer?: (input: NewDeferredApproval) => ProposeResult;
  /** Whether PPM started this turn with nobody in it; `isUnattendedTurn` when left out. */
  unattended?: (sessionId: string) => boolean;
}

async function liveDefer(input: NewDeferredApproval): Promise<ProposeResult> {
  const { deferredApprovals } = await import("../deferred-approvals/deferred-approvals-live.ts");
  return deferredApprovals.propose(input);
}

export async function scheduleProposeScript(ctx: ToolContext, args: Record<string, unknown>, deps: ProposeScriptDeps = {}): Promise<Json> {
  const projects = registeredProjects(deps);
  if (args.project === undefined) return errorResult("`project` is required: the registered project whose folder the script runs in.");
  const project = resolveAssistantProject(args.project, () => projects);
  if (!project.ok) return errorResult(project.error);
  const { project: _project, ...rest } = args;
  const provider = defaultProviderOf(deps);
  const parsed = parseScriptProposal(rest, { name: project.value.name, path: project.value.path }, provider,
    projects.map((p) => p.path), "a registered project's folder");
  if (!parsed.ok) return errorResult(parsed.error);
  const proposal = parsed.proposal;

  if ((deps.unattended ?? isUnattendedTurn)(ctx.sessionId)) return errorResult(UNATTENDED_TURN_REFUSAL);

  const summary = scriptProposalSummary(proposal, provider, (deps.card ?? liveProposalCardDeps)());
  const card: SessionCollabScheduleApproval = { kind: "schedule", action: "create_script", summary };
  const payload: ScriptProposalPayload = { proposal, providerId: provider };
  const input: NewDeferredApproval = {
    sessionId: ctx.sessionId, projectName: ASSISTANT_PROJECT_NAME, projectPath: "",
    providerId: getSessionProvider(ctx.sessionId) ?? provider,
    kind: "create_script", input: card, payload, dedupeKey: scriptProposalDedupeKey(proposal, provider),
  };
  const deferred = deps.defer ? deps.defer(input) : await liveDefer(input);
  if (!deferred.ok) return errorResult(deferred.error);
  return jsonResult({
    pending: true, card: deferred.id, project: project.value.name, expiresAt: new Date(deferred.expiresAt).toISOString(),
    note: (deferred.existing ? "This proposal already waits for the user; no second card was made. " : "")
      + "Nothing is created yet. The card waits in PPM (in this Assistant chat), the only place it can be allowed: tell "
      + "the user so in one line — it cannot be allowed from Telegram. Do not wait for it and do not propose it again. "
      + "PPM tells you in a message when the user allows or denies it, or after a day with no answer.",
  });
}
