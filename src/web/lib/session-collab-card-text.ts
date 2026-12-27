/**
 * The words of a session-collaboration card that depend on what the card carries: each answer's
 * button label, the pair-limit card's count and a create card's kind of work. Kept apart from the card component so they are
 * tested without React.
 */
import {
  BROWSER_GRANT_HOURS_DEFAULT,
  type SessionCollabAnswer, type SessionCollabApprovalInput, type SessionCollabCreateApproval, type SessionCollabPairLimitApproval,
} from "../../shared/session-collab";

export function answerLabel(input: SessionCollabApprovalInput, answer: SessionCollabAnswer): string {
  if (answer === "deny") return "Deny";
  if (answer === "allow_session") return input.kind === "pair_limit" && input.task ? `Allow until ${input.task.ref} closes` : "Allow for this session";
  if (input.kind === "browser") return `Allow this chat for ${browserGrantHours(input)} hours`;
  return input.kind === "pair_limit" ? `Allow ${input.grant} more` : "Allow once";
}

/** How many hours one Allow on a browser card lasts, as the card says it. */
export function browserGrantHours(input: { grantHours?: number }): number {
  return typeof input.grantHours === "number" && input.grantHours > 0 ? input.grantHours : BROWSER_GRANT_HOURS_DEFAULT;
}

/**
 * The pair-limit card's count, after "This session and <target>": counted within the window when
 * the card names one, since the user last wrote in either otherwise (an older server).
 */
export function pairLimitCountText(input: Pick<SessionCollabPairLimitApproval, "sent" | "limit" | "windowMinutes">): string {
  const counted = typeof input.windowMinutes === "number" && Number.isFinite(input.windowMinutes) && input.windowMinutes > 0
    ? `in the last ${input.windowMinutes} minute${input.windowMinutes === 1 ? "" : "s"}`
    : "since you last wrote in either";
  return `have sent each other ${input.sent} of ${input.limit} automatic messages ${counted}.`;
}

const WORK_KIND_LABELS: Record<string, string> = {
  media: "Images, video or audio",
  script: "Script writing",
  "codex-only": "Only Codex can do it",
  code: "Code",
  test: "Tests",
  review: "Review",
  ops: "Operations",
};

/** What the creator says the work is, with its reason when it gave one; null when the card says nothing. */
export function workKindText(input: Pick<SessionCollabCreateApproval, "workKind" | "kindReason">): string | null {
  if (!input.workKind) return null;
  const label = WORK_KIND_LABELS[input.workKind] ?? input.workKind;
  return input.kindReason ? `${label} (${input.kindReason})` : label;
}
