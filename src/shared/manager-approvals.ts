/**
 * A project's manager chat acting in Spec mode for the user (`src/services/manager-approvals/`):
 * the tools every manager chat is given (they act only once the user allowed it on a card), and
 * the shapes the browser reads.
 */

/** On `/ws/global` (`{ type, projectName }`) whenever a manager's spec history or right changes. */
export const MANAGER_SPEC_ACTIONS_CHANGED_EVENT = "assistant:manager_spec_actions_changed";

export const MANAGER_SPEC_STATUS_TOOL = "manager_spec_status";
export const MANAGER_SPEC_REVIEW_TOOL = "manager_spec_review";
export const MANAGER_SPEC_TASK_TOOL = "manager_spec_task";
export const MANAGER_SPEC_RUN_TOOL = "manager_spec_run";
export const MANAGER_SPEC_SETUP_TOOL = "manager_spec_setup";

export const MANAGER_SPEC_TOOLS: readonly string[] = [
  MANAGER_SPEC_STATUS_TOOL, MANAGER_SPEC_REVIEW_TOOL, MANAGER_SPEC_TASK_TOOL, MANAGER_SPEC_RUN_TOOL, MANAGER_SPEC_SETUP_TOOL,
];

export const isManagerSpecTool = (name: string): boolean => MANAGER_SPEC_TOOLS.includes(name);

/** The longest reason a manager may give; shown to the user in the history and the journal. */
export const MANAGER_ACTION_REASON_MAX = 500;

/**
 * How long a submitted spec document is kept off the user's phone (its "Chat completed" push held
 * back) to give the manager the chance to review it first: past it the push goes as it always did.
 */
export const MANAGER_APPROVAL_HOLD_MS = 5 * 60_000;

/** What the manager did, as the history names it. */
export const MANAGER_SPEC_ACTIONS = [
  "approve", "request_changes", "leave_to_user", "run_task", "reset_task", "run_all", "stop", "check_suite",
  "set_checks", "attach", "create", "grant", "revoke",
] as const;
export type ManagerSpecAction = (typeof MANAGER_SPEC_ACTIONS)[number];

/** One action the manager took, as the history lists it. */
export interface ManagerActionRecord {
  id: number;
  projectKey: string;
  managerSessionId: string;
  specSlug: string;
  action: ManagerSpecAction;
  phase: string | null;
  taskId: string | null;
  /** What else was decided or found (the task's state before a reset, a run's mode). */
  detail: Record<string, unknown> | null;
  summary: string;
  reason: string;
  at: number;
  undoneAt: number | null;
}

/** Who approved a spec phase, kept on the approval itself; absent: the user, in PPM. */
export interface SpecApprovalBy {
  kind: "manager";
  sessionId: string;
  reason: string;
}
