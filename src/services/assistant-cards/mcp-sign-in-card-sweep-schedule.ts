/**
 * When the MCP sign-in cards are checked against the configuration (`mcp-sign-in-card-sweep.ts`):
 * a minute after the cards start, a minute after a sign-in card is made or names another chat, and
 * every half hour while one is open. Asking a project starts a Claude CLI with every MCP server it
 * configures, so nothing runs while no sign-in card is open, and two sweeps never overlap.
 */
import { configService } from "../config.service.ts";
import { createLogger } from "../logger.ts";
import { projectKey } from "../project-name-for-path.ts";
import { mcpStatusProbe } from "../mcp-oauth/mcp-status-probe.ts";
import { isLegacyMcpSignInCard, isMcpSignInCard, MCP_SIGN_IN_NOTICE_KIND } from "../../shared/mcp-sign-in-card.ts";
import type { McpSignInChat } from "../../shared/assistant-cards.ts";
import { assistantClock } from "../assistant-wake/assistant-clock.ts";
import { assistantCards, type AssistantCards } from "./assistant-cards.service.ts";
import { getCardRow, listOpenCardRows, type CardRow } from "./assistant-cards-db.ts";
import { commitExhausted, readSystemCommit } from "../system-commit.ts";
import { belowFreeGB, memoryGuardSettings } from "../../shared/memory-guard.ts";
import { sweepMcpSignInCards, type McpSignInSweepDeps } from "./mcp-sign-in-card-sweep.ts";

const log = createLogger("assistant-cards");

export const MCP_SIGN_IN_SWEEP_EVERY_MS = 30 * 60_000;
export const MCP_SIGN_IN_SWEEP_SOON_MS = 60_000;

const openSignInCards = (): CardRow[] => listOpenCardRows([MCP_SIGN_IN_NOTICE_KIND, "approval"]).filter(isMcpSignInCard);

export const LEGACY_SIGN_IN_CARD_NOTE = "Closed: signing in to an MCP server no longer waits on you. Sign in from Settings or the chat when you need it.";

/**
 * Closes the sign-in cards an older PPM filed as approvals (counted as waiting on the user, with
 * nothing to answer them). Run when the cards start; answers how many it closed.
 */
export function closeLegacyMcpSignInCards(cards: Pick<AssistantCards, "transition">, now: () => number): number {
  let closed = 0;
  for (const row of listOpenCardRows(["approval"])) {
    if (!isLegacyMcpSignInCard(row)) continue;
    if (cards.transition(row.id, "resolved", { by: "ppm", channel: "ppm", at: now(), note: LEGACY_SIGN_IN_CARD_NOTE }).ok) closed++;
  }
  return closed;
}

/**
 * A chat's folder: the one it was recorded with while PPM still lists that project, else (a card
 * made before chats were recorded) the project the card was filed under, else the project of that
 * name. Null once PPM lists none of them: a project that was removed configures nothing.
 */
function projectPathOf(chat: McpSignInChat, card: CardRow): string | null {
  const projects = configService.get("projects");
  if (chat.projectPath) {
    const key = projectKey(chat.projectPath);
    return projects.find((p) => projectKey(p.path) === key)?.path ?? null;
  }
  if (card.projectKey && chat.sessionId === card.sessionId) {
    const filed = projects.find((p) => projectKey(p.path) === card.projectKey);
    if (filed) return filed.path;
  }
  return projects.find((p) => p.name === chat.projectName)?.path ?? null;
}

/** Free commit under the user's block threshold (Settings → AI Provider): no probe starts then. */
async function memoryLow(): Promise<boolean> {
  const commit = await readSystemCommit();
  if (!commit) return false;
  return commitExhausted(commit) || belowFreeGB(commit.freeMB, memoryGuardSettings(configService.get("ai")).blockFreeGB);
}

const liveDeps: McpSignInSweepDeps = {
  openSignInCards,
  current: getCardRow,
  projectPathOf,
  serversIn: (path) => mcpStatusProbe.status(path),
  memoryLow,
  close: (id, note) => { assistantCards.transition(id, "resolved", { by: "ppm", channel: "ppm", at: assistantClock.now(), note }); },
  keepChats: (id, chats) => { assistantCards.patchPayload(id, { mcpChats: chats }, "changed"); },
};

let running = false;

/** One sweep, unless one is running already (then null); never throws. */
async function runSweep(deps: McpSignInSweepDeps): Promise<{ closed: number; trimmed: number } | null> {
  if (running) return null;
  running = true;
  try {
    if (deps.openSignInCards().length === 0) return { closed: 0, trimmed: 0 };
    const result = await sweepMcpSignInCards(deps);
    if (result.closed || result.trimmed) log.info(`MCP sign-in cards: ${result.closed} closed, ${result.trimmed} trimmed (no longer configured, or working again)`);
    return result;
  } catch (e) {
    log.warn(`could not check the open MCP sign-in cards: ${(e as Error).message}`);
    return null;
  } finally {
    running = false;
  }
}

/** A sweep now, against the live cards and configuration (tests and fixtures). */
export const runMcpSignInCardSweepNow = (): Promise<{ closed: number; trimmed: number } | null> => runSweep(liveDeps);

/** Starts the sweeps; the function it answers stops them. */
export function startMcpSignInCardSweep(deps: McpSignInSweepDeps = liveDeps): () => void {
  let soon: ReturnType<typeof setTimeout> | null = null;
  const run = async (): Promise<void> => { await runSweep(deps); };
  const runSoon = (): void => {
    if (soon) return;
    soon = setTimeout(() => { soon = null; void run(); }, MCP_SIGN_IN_SWEEP_SOON_MS);
    (soon as { unref?: () => void }).unref?.();
  };

  const every = setInterval(() => { void run(); }, MCP_SIGN_IN_SWEEP_EVERY_MS);
  (every as { unref?: () => void }).unref?.();
  const stopListening = assistantCards.onChange((card, change) => {
    if (change === "created" || change === "changed") if (card.status === "open" && isMcpSignInCard(card)) runSoon();
  });
  runSoon();
  return () => {
    clearInterval(every);
    if (soon) clearTimeout(soon);
    soon = null;
    stopListening();
  };
}
