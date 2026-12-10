import type { ApprovalSummary } from "../../shared/assistant-approval";
import { normalizeClaudeQuestions, questionsFromWire, type NormalizedQuestion } from "../../shared/approval-questions";
import type { CardRememberOffer } from "../../shared/remembered-approvals";
import { isHardLimitCategory, type HardLimitHit } from "../../shared/hard-limit-category";

/**
 * The approval card a chat shows, read from the server's `approval_request` and from
 * `session_state.pendingApproval`. The server is the authority on which card is waiting: a
 * greeting that says none (`null`) takes the card away — after a restart nothing waits on it,
 * and a card left up would let a click look as if it ran something.
 */

export interface ApprovalRequest {
  requestId: string;
  tool: string;
  input: unknown;
  /** Set on a PPM Assistant endpoint card: what will happen, as the server built it. */
  summary?: ApprovalSummary;
  /** Set on a question card: its questions, the same shape whichever provider asked. */
  questions?: NormalizedQuestion[];
  /** What "Allow & remember" would remember, worked out by the server; absent when it offers nothing. */
  remember?: CardRememberOffer;
  /** The Smart hard limits the call hits, worked out by the server: why it asks even in Bypass. */
  hardLimits?: HardLimitHit[];
  /** Set on a Claude tool card: what "Allow for this chat" / "Always allow in this project" covers. */
  rule?: { label: string; project: boolean };
}

function hardLimitsFromWire(raw: unknown): HardLimitHit[] | undefined {
  if (!Array.isArray(raw)) return undefined;
  const hits = raw.filter((h): h is HardLimitHit => !!h && typeof h === "object"
    && isHardLimitCategory((h as { category?: unknown }).category) && typeof (h as { reason?: unknown }).reason === "string");
  return hits.length ? hits : undefined;
}

function rememberFromWire(raw: unknown): CardRememberOffer | undefined {
  if (!raw || typeof raw !== "object") return undefined;
  const r = raw as Record<string, unknown>;
  return typeof r.label === "string" && r.label ? { label: r.label, suggest: r.suggest === true } : undefined;
}

function summaryFromWire(raw: unknown): ApprovalSummary | undefined {
  if (!raw || typeof raw !== "object") return undefined;
  const s = raw as Partial<ApprovalSummary>;
  if (typeof s.headline !== "string" || !Array.isArray(s.facts)) return undefined;
  return {
    headline: s.headline,
    facts: s.facts.filter((f) => f && typeof f.label === "string" && typeof f.value === "string")
      .map((f) => ({ label: f.label, value: f.value, ...(f.tone === "warning" ? { tone: "warning" as const } : {}) })),
    ...(s.body && typeof s.body.text === "string" && typeof s.body.label === "string"
      ? { body: { label: s.body.label, text: s.body.text, format: s.body.format === "sql" ? "sql" as const : "text" as const } } : {}),
    ...(typeof s.statementCount === "number" ? { statementCount: s.statementCount } : {}),
    ...(typeof s.warning === "string" ? { warning: s.warning } : {}),
  };
}

/** The card a wire event describes, or null when it describes none. */
export function approvalFromWire(raw: unknown): ApprovalRequest | null {
  if (!raw || typeof raw !== "object") return null;
  const r = raw as Record<string, unknown>;
  if (typeof r.requestId !== "string" || !r.requestId) return null;
  const summary = summaryFromWire(r.summary);
  const questions = questionsFromWire(r.questions);
  const remember = rememberFromWire(r.remember);
  const hardLimits = hardLimitsFromWire(r.hardLimits);
  const rule = r.rule && typeof r.rule === "object" && typeof (r.rule as { label?: unknown }).label === "string"
    ? { label: (r.rule as { label: string }).label, project: (r.rule as { project?: unknown }).project === true }
    : undefined;
  return {
    requestId: r.requestId, tool: typeof r.tool === "string" ? r.tool : "Tool", input: r.input,
    ...(summary ? { summary } : {}),
    ...(questions ? { questions } : {}),
    ...(remember ? { remember } : {}),
    ...(hardLimits ? { hardLimits } : {}),
    ...(rule ? { rule } : {}),
  };
}

/** A question card's questions: as the server normalized them, else read off Claude's tool input. */
export function approvalQuestions(approval: Pick<ApprovalRequest, "input" | "questions">): NormalizedQuestion[] {
  return approval.questions ?? normalizeClaudeQuestions(approval.input);
}

/**
 * Whether an approval request has a card of its own in the message list. Only a question does:
 * its tool call is dropped from the stream and the request carries the questions and, once
 * answered, the answers. Any other request belongs to a tool call whose own card is already in
 * the list and shows how it ended; the waiting request is drawn apart from the messages (the
 * approval card), and history never holds it. A second card for the same call showed it twice,
 * marked done whatever the answer was.
 */
export function approvalDrawsAsCard(event: { type?: unknown; tool?: unknown }): boolean {
  return event.type === "approval_request" && event.tool === "AskUserQuestion";
}

/**
 * The card to show after a `session_state` greeting: the one it names, none when it says none,
 * the current one when the greeting does not say (an older server).
 */
export function approvalAfterGreeting(current: ApprovalRequest | null, state: Record<string, unknown>): ApprovalRequest | null {
  if (!("pendingApproval" in state)) return current;
  return approvalFromWire(state.pendingApproval);
}
