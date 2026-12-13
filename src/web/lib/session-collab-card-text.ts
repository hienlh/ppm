/**
 * The words of a session-collaboration card that depend on what the card carries: each answer's
 * button label and the pair-limit card's count. Kept apart from the card component so they are
 * tested without React.
 */
import type {
  SessionCollabAnswer, SessionCollabApprovalInput, SessionCollabPairLimitApproval,
} from "../../shared/session-collab";

export function answerLabel(input: SessionCollabApprovalInput, answer: SessionCollabAnswer): string {
  if (answer === "deny") return "Deny";
  if (answer === "allow_session") return input.kind === "pair_limit" && input.task ? `Allow until ${input.task.ref} closes` : "Allow for this session";
  return input.kind === "pair_limit" ? `Allow ${input.grant} more` : "Allow once";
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
