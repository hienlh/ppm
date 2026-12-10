/**
 * Remembered approvals as every screen sees them: the rules the user made, what a card offers to
 * remember, and the one line a chat shows when a rule approved a request without a card.
 */
import type { ApprovalRuleKind } from "./remembered-approval-pattern.ts";

/** A card suggests remembering its kind of request after the user approved it this many times by hand. */
export const REMEMBER_SUGGEST_AFTER = 3;

/** What a card offers to remember, worked out on the server. */
export interface CardRememberOffer {
  /** "Run `git status`", "Open a new chat in this project". */
  label: string;
  /** The user approved this same kind by hand {@link REMEMBER_SUGGEST_AFTER} times: say so on the card. */
  suggest: boolean;
}

export interface RememberedApprovalRule {
  id: string;
  projectName: string;
  kind: ApprovalRuleKind;
  pattern: string;
  label: string;
  createdAt: number;
  /** `chat`, `assistant_card` or `telegram`: where the press that made it came from. */
  createdVia: string;
  lastUsedAt: number | null;
  useCount: number;
}

/** `GET /api/approval-rules`. */
export interface RememberedApprovalsState {
  enabled: boolean;
  rules: RememberedApprovalRule[];
  /** "Always-ask limits also in Bypass": off, Bypass runs every tool with no card. */
  hardLimitsInBypass: boolean;
}

/** The chat event a rule's approval leaves in the conversation, in place of a card. */
/**
 * What ran a call without a card: a rule the user made, or Smart approvals — a read-only call, an
 * edit inside the project, Bypass, or the judge (the only one the chat marks as "AI-approved").
 */
export type SmartApprovalSource = "rule" | "read_only" | "project_edit" | "pr_discussion" | "bypass" | "judge";

export interface AutoApprovedEvent {
  type: "auto_approved";
  requestId: string;
  tool: string;
  /** Absent on events written before Smart approvals: a rule. */
  source?: SmartApprovalSource;
  /** The rule, when a rule approved it. */
  ruleId?: string;
  /** What the rule approves ("Run `git status`"), or the judge's reason. */
  label: string;
  /** The judge's reason, shown when the "AI-approved" mark is opened. */
  reason?: string;
  /** The tool call the judge's verdict was for, when PPM could tell: what the mark is pinned to. */
  toolUseId?: string;
}

/**
 * A call Smart's judge let run, as the greeting carries it (`session_state.aiApproved`): read back
 * from the session trace, so the mark survives a reload and shows on every device.
 */
export interface AiApprovedMark {
  toolUseId: string;
  tool: string;
  reason: string;
  requestId: string;
}

/** The `/ws/global` event telling every tab the rules or the switch changed. */
export const REMEMBERED_APPROVALS_CHANGED_EVENT = "approvals:rules_changed";
