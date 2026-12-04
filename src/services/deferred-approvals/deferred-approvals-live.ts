/**
 * The live wiring of deferred cards (`deferred-approvals.service.ts`):
 *
 * - kept in the file beside the database the server runs on;
 * - shown: every device showing the chat refreshes its list (`/ws/global`), and the chat's server
 *   listeners hear `ppm_only_card_shown` — the PPM Assistant's "Waiting on you" and Telegram then
 *   carry it as a card answered only in PPM, with a link to the chat;
 * - left: `approval_resolved`, which takes that card off the Assistant and Telegram;
 * - told: the outcome goes into the asking chat as a `ppm_ui` message, which waits for a running
 *   turn to end and opens its own. That turn counts as one PPM started (`markTurnUnattended`):
 *   nothing in it may ask the user for anything, since nobody may be there.
 */
import { randomUUID } from "node:crypto";
import { createLogger } from "../logger.ts";
import { getDb, resolveMigratedSession } from "../db.service.ts";
import { assistantClock } from "../assistant-wake/assistant-clock.ts";
import { chatLifecycle } from "../chat-control/chat-lifecycle.ts";
import { chatControl, markTurnUnattended } from "../chat-control/chat-control.ts";
import { DEFERRED_APPROVALS_CHANGED_EVENT, DEFERRED_ID_PREFIX, type DeferredApprovalsChangedEvent } from "../../shared/deferred-approvals.ts";
import { createDeferredApprovals, type DeferredExecution } from "./deferred-approvals.service.ts";
import {
  deferredApprovalsFileFor, fileDeferredApprovalsStore, memoryDeferredApprovalsStore, type DeferredApprovalRecord, type DeferredApprovalsStore,
} from "./deferred-approvals-store.ts";
import { executeScriptProposal } from "./deferred-script-proposal.ts";

const log = createLogger("deferred-approvals");

/** Client ids of the outcome messages this module sent, so their turn can be marked as PPM's. */
const RESULT_ID_PREFIX = "deferred-result-";
const resultMessages = new Set<string>();
let bindingsHeard = false;

async function listenForResultTurns(): Promise<void> {
  if (bindingsHeard) return;
  bindingsHeard = true;
  const { onTurnBinding } = await import("../../server/ws/chat.ts");
  onTurnBinding((binding) => {
    const id = binding.clientMessageId;
    if (!id || !resultMessages.delete(id)) return;
    markTurnUnattended(binding.turnId);
  });
}

/** The store beside the database, picked when first used: importing this opens no database. */
function storeForDb(): DeferredApprovalsStore {
  let picked: DeferredApprovalsStore | null = null;
  const store = (): DeferredApprovalsStore => {
    if (picked) return picked;
    let file: string | null = null;
    try { file = deferredApprovalsFileFor(getDb().filename); } catch { file = null; }
    picked = file ? fileDeferredApprovalsStore(file) : memoryDeferredApprovalsStore();
    return picked;
  };
  return { load: () => store().load(), save: (records) => store().save(records) };
}

function broadcast(r: DeferredApprovalRecord): void {
  void import("../../server/ws/global.ts").then(({ broadcastGlobalEvent }) => {
    broadcastGlobalEvent({ type: DEFERRED_APPROVALS_CHANGED_EVENT, projectName: r.projectName, sessionId: r.sessionId } satisfies DeferredApprovalsChangedEvent);
  }).catch((e) => log.warn(`card ${r.id}: devices not told: ${(e as Error).message}`));
}

/** What the card asked for, as the chat is reminded of it. */
function what(r: DeferredApprovalRecord): string {
  const name = (r.payload as { proposal?: { name?: unknown } } | null)?.proposal?.name;
  return r.kind === "create_script" ? `the script schedule${typeof name === "string" ? ` "${name}"` : ""} you proposed` : "the request you made";
}

async function execute(r: DeferredApprovalRecord): Promise<DeferredExecution> {
  if (r.kind !== "create_script") return { status: "failed", message: `PPM does not know how to carry out a "${r.kind}" card.` };
  const [{ registeredProjects, defaultProviderOf, projectOfFolder }, create, { announceSchedulesChanged }] = await Promise.all([
    import("../assistant-mcp/assistant-schedule-shape.ts"),
    import("../schedule-proposals/script-proposal-create.ts"),
    import("../session-schedules/session-schedules-changed.ts"),
  ]);
  return executeScriptProposal(r, {
    projectRegistered: (path) => !!projectOfFolder(path, registeredProjects({})),
    providerId: () => defaultProviderOf({}),
    staleReason: create.proposalStaleReason,
    create: create.createProposedSchedule,
    changed: announceSchedulesChanged,
  });
}

export const deferredApprovals = createDeferredApprovals({
  store: storeForDb(),
  now: () => assistantClock.now(),
  setTimer: (fn, ms) => assistantClock.setTimer(fn, ms),
  newId: () => `${DEFERRED_ID_PREFIX}${randomUUID()}`,
  canonical: (sessionId) => resolveMigratedSession(sessionId),
  execute,
  shown(r) {
    broadcast(r);
    chatLifecycle.emit("ppm_only_card_shown", {
      sessionId: r.sessionId, requestId: r.id, kind: "review_in_ppm",
      ...(r.input.kind === "schedule" ? { title: r.input.summary.headline } : {}),
      projectName: r.projectName, providerId: r.providerId, projectPath: r.projectPath,
    });
  },
  resolved(r, approved, reason) {
    broadcast(r);
    chatLifecycle.emit("approval_resolved", {
      sessionId: r.sessionId, requestId: r.id, approved, reason: reason === "expired" ? "expired" : "answered",
    });
  },
  async tell(r, text) {
    await sendPpmNotice(r.sessionId, r.projectName, r.providerId,
      `PPM, about ${what(r)} (its card was shown at ${new Date(r.createdAt).toISOString()}): ${text}`);
  },
});

/**
 * Tells a chat, as a message from PPM, how one of its deferred cards ended. The turn it opens is
 * PPM's, with nobody in it (`markTurnUnattended`). Throws when the message could not be delivered.
 */
async function sendPpmNotice(sessionId: string, projectName: string, providerId: string, message: string): Promise<void> {
  const control = chatControl();
  if (!control) throw new Error("no chat control yet");
  await listenForResultTurns();
  const clientMessageId = `${RESULT_ID_PREFIX}${randomUUID()}`;
  resultMessages.add(clientMessageId);
  while (resultMessages.size > 200) resultMessages.delete(resultMessages.values().next().value!);
  const sent = await control.sendUserMessage(sessionId, message, { origin: "ppm_ui", projectName, providerId, clientMessageId });
  if (!sent.ok) {
    resultMessages.delete(clientMessageId);
    throw new Error(sent.error);
  }
}

/** What a chat is told when the record of its deferred card is gone (the file lost, restored or unreadable). */
export const LOST_CARD_NOTICE = "its record was lost (PPM could not read it back), so it no longer waits and nothing "
  + "will be created from it. Propose it again if it is still wanted.";

/**
 * Server start: deferred cards are armed again (overdue ones expire, and their chats are told).
 * The file is not in `ppm backup` (it lives beside the database, not in it), and an unreadable
 * one is set aside, so its cards can be lost. Each card the Assistant still mirrors but the file
 * no longer knows is then closed, and the chat that proposed it is told, since it was promised a
 * message about it. A card the file knows as decided was told already; its mirror just closes.
 */
export async function startDeferredApprovals(): Promise<void> {
  deferredApprovals.start();
  try {
    const [{ listOpenCardRows }, { assistantCards }, { getSessionProvider }] = await Promise.all([
      import("../assistant-cards/assistant-cards-db.ts"),
      import("../assistant-cards/assistant-cards.service.ts"),
      import("../db.service.ts"),
    ]);
    for (const row of listOpenCardRows(["approval"])) {
      const requestId = row.payload.requestId;
      if (row.payload.answerInPpm !== "review_in_ppm" || !requestId || deferredApprovals.waiting(requestId)) continue;
      const lost = !deferredApprovals.has(requestId);
      assistantCards.transition(row.id, "resolved", {
        by: "ppm", channel: "ppm", at: assistantClock.now(),
        note: lost
          ? "This card's record was lost, so it no longer waits and nothing will be created from it."
          : "This card ended while PPM was down.",
      });
      log.info(`card ${row.id}: mirror of ${lost ? "lost" : "ended"} deferred card ${requestId} closed`);
      if (!lost || !row.sessionId) continue;
      const card = assistantCards.toCard(row);
      const providerId = row.payload.chat?.providerId ?? getSessionProvider(row.sessionId) ?? "claude";
      try {
        await sendPpmNotice(row.sessionId, card.projectName ?? "", providerId, `PPM, about the card you proposed earlier ("${card.title}"): ${LOST_CARD_NOTICE}`);
      } catch (e) {
        log.warn(`card ${row.id}: the chat of lost deferred card ${requestId} could not be told: ${(e as Error).message}`);
      }
    }
  } catch (e) {
    log.warn(`mirrors of lost deferred cards not checked: ${(e as Error).message}`);
  }
}
