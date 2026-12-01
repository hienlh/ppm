import type { SandboxMode, AskForApproval } from "./codex-protocol.ts";

/**
 * Codex thread/start permission knobs derived from PPM's existing permissionMode.
 * Codex's "approval mode" preset (Ask / Approve-for-me / Full access) is the same
 * mental model as Claude Code permission modes, so we reuse permissionMode rather
 * than introducing a separate sandbox axis.
 */
export interface CodexPermission {
  sandbox: SandboxMode;
  approvalPolicy: AskForApproval;
}

/**
 * Full access, with the always-ask limits on (Settings → Approvals → "Always-ask limits also in
 * Bypass"): `untrusted` rather than `never`, so codex brings every command outside its trusted
 * read-only set to PPM, which answers at once unless the command hits a hard limit (a message to
 * people, production, a hard-to-recover delete, money, secrets), as it does for Claude.
 */
const BYPASS_WITH_LIMITS: CodexPermission = { sandbox: "danger-full-access", approvalPolicy: "untrusted" };

const MAP: Record<string, CodexPermission> = {
  // Full access, nothing asked: Bypass as it always was, unless the limits above are turned on.
  bypassPermissions: { sandbox: "danger-full-access", approvalPolicy: "never" },
  // Smart: workspace writes allowed, and every command outside codex's trusted read-only set comes
  // to PPM, which runs it at once, asks the judge or shows a card by the same rules as Claude's.
  // `on-request` would let the model run anything inside the sandbox unasked, hard limits included
  // (`git reset --hard`, reading `~/.ssh`).
  acceptEdits: { sandbox: "workspace-write", approvalPolicy: "untrusted" },
  // Ask: read-only sandbox, and every command outside codex's trusted read-only set asks.
  default: { sandbox: "read-only", approvalPolicy: "untrusted" },
  // Plan — read-only, never act.
  plan: { sandbox: "read-only", approvalPolicy: "never" },
};

/**
 * A design session's acceptEdits: file edits stay inside the workspace, and any command
 * outside codex's trusted read-only set asks first. `on-request` would let the model run
 * arbitrary commands in the sandbox unasked, which is the opposite of the design default
 * ("edits yes, shell asks"). Residual, and accepted: codex still auto-runs its trusted
 * read-only commands (`cat`, `ls`, …) and its sandbox can read outside the workspace.
 */
const DESIGN_ACCEPT_EDITS: CodexPermission = { sandbox: "workspace-write", approvalPolicy: "untrusted" };

/**
 * A PPM Assistant session, whatever mode was asked for: nothing may be written, and any
 * command outside codex's trusted read-only set comes to the user as an approval card. The
 * read-only sandbox also has no network, so an approved-looking command cannot reach out on
 * its own. Residual, and accepted: codex still runs its trusted read-only commands (`cat`,
 * `ls`, …) unasked and can read outside the registered projects with them — there is no
 * per-path rule to give it — so with codex the guard against leaking what it reads is that
 * every way out (web, shell, writes, messages) asks first. A command approval the read-only
 * check (`assistant-shell-decision.ts`) shows only reads is accepted without a card, and a file
 * change is declined without one unless the user lets the Assistant act on its own.
 */
export const ASSISTANT_PERMISSION: CodexPermission = { sandbox: "read-only", approvalPolicy: "untrusted" };

/**
 * `TurnStartParams.sandboxPolicy`, in the shape codex-cli 0.163's app-server schema gives it
 * (`codex app-server generate-json-schema`): `readOnly`, or `workspaceWrite` with absolute
 * `writableRoots` and `networkAccess` (both optional there, both always sent here).
 */
export type CodexTurnSandboxPolicy =
  | { type: "readOnly" }
  | { type: "workspaceWrite"; writableRoots: string[]; networkAccess: false };

/**
 * The approval and sandbox policy an Assistant session sends with every `turn/start`. A turn's
 * override persists into later turns, so each turn names its own. `writableRoots` is non-null
 * only for "act on its own" (a turn the user started, with the switch on): the turn may then
 * write in those folders — the registered projects that hold nothing private — and asks only to
 * escalate. Every other turn, and one with no such project, is back on the profile above.
 * Neither has network access. Codex also keeps the session's own working folder (the
 * Assistant's empty scratch folder) and the temp folder writable under `workspaceWrite`.
 */
export function assistantTurnPolicy(writableRoots: readonly string[] | null): { approvalPolicy: AskForApproval; sandboxPolicy: CodexTurnSandboxPolicy } {
  return writableRoots && writableRoots.length > 0
    ? { approvalPolicy: "on-request", sandboxPolicy: { type: "workspaceWrite", writableRoots: [...writableRoots], networkAccess: false } }
    : { approvalPolicy: ASSISTANT_PERMISSION.approvalPolicy, sandboxPolicy: { type: "readOnly" } };
}

/**
 * Pure map from PPM permissionMode → codex {sandbox, approvalPolicy}. Unknown → bypass.
 * `hardLimitsInBypass`: the user's switch; Bypass then brings commands to PPM for the limits.
 */
export function permissionModeToCodex(
  mode?: string, opts?: { designSession?: boolean; assistantSession?: boolean; hardLimitsInBypass?: boolean },
): CodexPermission {
  if (opts?.assistantSession) return ASSISTANT_PERMISSION;
  if (opts?.designSession && mode === "acceptEdits") return DESIGN_ACCEPT_EDITS;
  const permission = (mode && MAP[mode]) || MAP.bypassPermissions!;
  return permission === MAP.bypassPermissions && opts?.hardLimitsInBypass ? BYPASS_WITH_LIMITS : permission;
}

/** Bypass with nothing checked: codex asks PPM for nothing, so the user's MCP servers are left as they set them. */
export function isUncheckedBypass(permission: CodexPermission): boolean {
  return permission.sandbox === "danger-full-access" && permission.approvalPolicy === "never";
}
