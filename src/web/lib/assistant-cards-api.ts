/**
 * PPM Assistant's cards over HTTP: the paged list, the waiting counts, and the user's answers. The
 * server checks every card's kind and status itself; a card answered elsewhere comes back as an
 * error, and the next `assistant:card` event shows who answered it.
 */
import { api, ApiError } from "@/lib/api-client";
import { getDeviceId } from "@/lib/device-id";
import { getChatClientId } from "@/lib/chat-client-id";
import type { AssistantCard, AssistantCardsPage, AssistantWaiting } from "../../shared/assistant-cards";
import type { CardVoiceReply } from "@/lib/card-voice-reply";
import type { RulesChangeReview } from "../../shared/rules-change-review";

export const ASSISTANT_CARD_EVENT = "assistant:card";
export const ASSISTANT_WAITING_EVENT = "assistant:waiting_changed";

export function fetchAssistantCards(q: { before?: number; limit?: number; project?: string } = {}): Promise<AssistantCardsPage> {
  const params = new URLSearchParams();
  if (q.before !== undefined) params.set("before", String(q.before));
  params.set("limit", String(q.limit ?? 30));
  if (q.project) params.set("project", q.project);
  return api.get<AssistantCardsPage>(`/api/assistant/cards?${params}`);
}

/** Every card still waiting on the user, oldest first: the cards behind the waiting counts. */
export const fetchOpenAssistantCards = (): Promise<{ cards: AssistantCard[] }> =>
  api.get<{ cards: AssistantCard[] }>("/api/assistant/cards/open");

/** The open MCP sign-in notices: no waiting card, but a chat's sign-in bar shows them. */
export const fetchMcpSignInNotices = (): Promise<{ cards: AssistantCard[] }> =>
  api.get<{ cards: AssistantCard[] }>("/api/assistant/cards/mcp-sign-in");

export const fetchAssistantWaiting =(): Promise<AssistantWaiting> => api.get<AssistantWaiting>("/api/assistant/waiting");

export function answerAssistantCard(id: string, body: { decision?: "allow" | "deny"; answersById?: Record<string, string[]>; remember?: boolean }) {
  // The tab's id: a manager's `open_for_user` opens on the tab its card was answered from.
  return api.post<{ card: AssistantCard; stale?: true }>(`/api/assistant/cards/${encodeURIComponent(id)}/answer`, { ...body, clientId: getChatClientId() });
}

export const dismissAssistantCard = (id: string, rev = 0) =>
  api.post<{ card: AssistantCard }>(`/api/assistant/cards/${encodeURIComponent(id)}/dismiss`, { rev });

/** One time a card can be snoozed to, as the server offers it in the user's zone. */
export interface SnoozeChoice { id: string; at: number; label: string; detail: string; afterDeadline: boolean }

/** The times a card can be snoozed to now, its deadline (an approval that expires) and the zone they are read in. */
export const fetchSnoozeChoices = (id: string): Promise<{ choices: SnoozeChoice[]; expiresAt?: number | null; zone: string }> =>
  api.get(`/api/assistant/cards/snooze-choices?card=${encodeURIComponent(id)}`);

/** The snoozed cards, the soonest back first: the "Snoozed" section. */
export const fetchSnoozedCards = (): Promise<{ cards: AssistantCard[]; zone?: string }> =>
  api.get<{ cards: AssistantCard[]; zone?: string }>("/api/assistant/cards/open?snoozed=1");

/** The cards answered in words whose answer the manager still owes, the oldest reply first. */
export const fetchAwaitingCards = (): Promise<{ cards: AssistantCard[] }> =>
  api.get<{ cards: AssistantCard[] }>("/api/assistant/cards/open?awaiting=1");

/**
 * Snoozes a card to one of the offered times (`choice`) or a time picked by hand (`until`, ms). It answers nothing: the
 * chat that asked keeps waiting. A time after the card's deadline is refused unless `confirmPastDeadline`.
 */
export const snoozeAssistantCard = (id: string, body: { choice?: string; until?: number; rev?: number; confirmPastDeadline?: boolean }) =>
  api.post<{ card: AssistantCard }>(`/api/assistant/cards/${encodeURIComponent(id)}/snooze`, body);

/** Show now / Undo: a snoozed card waits again, on top. */
export const unsnoozeAssistantCard = (id: string) =>
  api.post<{ card: AssistantCard }>(`/api/assistant/cards/${encodeURIComponent(id)}/unsnooze`);

/** Brings back a card its author withdrew: it waits on the user again. */
export const restoreAssistantCard = (id: string) =>
  api.post<{ card: AssistantCard }>(`/api/assistant/cards/${encodeURIComponent(id)}/restore`);

/** "Let them keep talking" on a pause card between two AI chats: reopens them and tells each sender to resend. */
export const resumeAiPair = (id: string) =>
  api.post<{ card: AssistantCard }>(`/api/assistant/cards/${encodeURIComponent(id)}/resume-pair`);

/** What a bulk dismissal of old reports did (or, as a dry run, would do). */
export interface DismissReportsResult { count: number; ids: string[]; left: number; dryRun: boolean; batch?: string }

/**
 * Dismisses every done/failed report filed more than `olderThan` days ago, in one project or all.
 * The server never touches a card that waits for an answer, whatever is asked. `dryRun` counts only.
 */
export const dismissOldReports = (body: { olderThan: number; project?: string; kinds?: ("done" | "failed")[]; dryRun?: boolean }) =>
  api.post<DismissReportsResult>("/api/assistant/cards/dismiss-reports", body);

/** Brings back the reports a bulk dismissal took (its batch). */
export const restoreDismissedReports = (batch: string) =>
  api.post<{ count: number; ids: string[]; skipped: string[] }>("/api/assistant/cards/restore-reports", { batch });

/** The user's OK on a needs-decision card, for the exact draft it showed (its hash), or none. */
/**
 * How a press is made: `rev`, the card's version the button was drawn for (a press on an older one
 * is refused), and `confirmed`, the second press on a button that cannot be undone.
 */
export interface PressOptions { rev?: number; confirmed?: boolean }

const pressExtras = (opts: PressOptions) => ({
  ...(opts.rev !== undefined ? { rev: opts.rev } : {}),
  ...(opts.confirmed ? { confirmed: true } : {}),
});

export const okAssistantCard = (id: string, draftSha256: string | null, opts: PressOptions = {}) =>
  api.post<{ card: AssistantCard; to: "manager" | "assistant"; projectName?: string }>(
    `/api/assistant/cards/${encodeURIComponent(id)}/ok`, { draftSha256, ...pressExtras(opts), deviceId: getDeviceId(), clientId: getChatClientId() });

/** The user's press on one of a card's choices, named by its id; the server reads the label from the card. */
export const chooseAssistantCardOption = (id: string, optionId: string, opts: PressOptions = {}) =>
  api.post<{ card: AssistantCard; to: "manager" | "assistant"; projectName?: string }>(
    `/api/assistant/cards/${encodeURIComponent(id)}/choose`, { optionId, ...pressExtras(opts), deviceId: getDeviceId(), clientId: getChatClientId() });

/** The user's press on a multi-select card's Send: the ticked options by id; the server checks the set against the card's limits. */
export const chooseAssistantCardOptions = (id: string, optionIds: readonly string[], opts: PressOptions = {}) =>
  api.post<{ card: AssistantCard; to: "manager" | "assistant"; projectName?: string }>(
    `/api/assistant/cards/${encodeURIComponent(id)}/choose`, { optionIds, ...pressExtras(opts), deviceId: getDeviceId(), clientId: getChatClientId() });

/**
 * The user's own words to a card's manager chat; `force` after the user confirmed a stale card
 * (it is sent even if the card closed meanwhile). `confirmAge` confirms only the card's age: a card
 * someone answered meanwhile is still refused, so a confirmed reply never becomes a second answer.
 * Pictures go as their bytes (base64): the server checks and stores them itself, and takes no path.
 * A spoken reply names its recording with the upload route's receipt (`opts.voice`); `text` is
 * then the transcript.
 */
export const replyToAssistantCard = (
  id: string, text: string, force = false, images: ReadonlyArray<{ data: string; mediaType: string }> = [],
  opts: { confirmAge?: boolean; voice?: CardVoiceReply["voice"] } = {},
) =>
  api.post<{ card: AssistantCard; to: "manager" | "assistant"; projectName?: string }>(
    `/api/assistant/cards/${encodeURIComponent(id)}/reply`, {
      text, ...(force ? { force: true } : {}), ...(opts.confirmAge ? { confirmAge: true } : {}), deviceId: getDeviceId(), clientId: getChatClientId(),
      ...(images.length ? { images: images.map(({ data, mediaType }) => ({ data, mediaType })) } : {}),
      ...(opts.voice ? { voice: opts.voice } : {}),
    });

/** What a refused OK or reply said back: the card as it is now, and a question to ask the user. */
export function cardRefusal(e: unknown): { error: string; question?: string; card?: AssistantCard } {
  const message = e instanceof Error ? e.message : String(e);
  const body = e instanceof ApiError && e.body && typeof e.body === "object" ? (e.body as { data?: { question?: unknown; card?: unknown } }).data : undefined;
  return {
    error: message,
    ...(typeof body?.question === "string" ? { question: body.question } : {}),
    ...(body?.card ? { card: cardFromEvent({ card: body.card }) ?? undefined } : {}),
  };
}

/** A held rules change: approve or revert it, naming the change by its hash (the rules route). */
export const decideRulesChange = (projectName: string, action: "approve" | "revert", hash: string) =>
  api.post<unknown>(`/api/assistant/managers/${encodeURIComponent(projectName)}/rules/decision`, { action, hash });

/** A held edit of a project's card glossary (`.ppm/glossary.md`): approve it, or put the approved glossary back. */
export const decideGlossaryChange = (projectName: string, action: "approve" | "revert", hash: string) =>
  api.post<unknown>(`/api/assistant/managers/${encodeURIComponent(projectName)}/glossary/decision`, { action, hash });

/** A held edit of a project's rules for child chats (`.ppm/child.md`): approve it, or put the approved rules back. */
export const decideChildRulesChange = (projectName: string, action: "approve" | "revert", hash: string) =>
  api.post<unknown>(`/api/assistant/managers/${encodeURIComponent(projectName)}/child-rules/decision`, { action, hash });

/** A `rules_change` card and its held change read whole from the layer, for review before Approve. */
export const fetchRulesChangeReview = (cardId: string, signal?: AbortSignal) =>
  api.get<{ card: AssistantCard; change: RulesChangeReview }>(`/api/assistant/cards/${encodeURIComponent(cardId)}/rules-change`, { signal });

/** A card from an event's detail, or null when it is not one. */
export function cardFromEvent(detail: unknown): AssistantCard | null {
  const card = detail && typeof detail === "object" ? (detail as { card?: unknown }).card : null;
  if (!card || typeof card !== "object") return null;
  const c = card as AssistantCard;
  return typeof c.id === "string" && typeof c.kind === "string" && typeof c.createdAt === "number" ? c : null;
}

export const fetchAssistantCard = (id: string): Promise<{ card: AssistantCard }> => api.get(`/api/assistant/cards/${encodeURIComponent(id)}`);
