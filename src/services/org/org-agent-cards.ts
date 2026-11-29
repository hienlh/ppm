/**
 * What the cards for the AI's org-chart changes say: a new agent (`create_session` with a `role`)
 * and a change to an existing one (`org_member_update`). Built by the server from input it has
 * already checked — titles and departments as they will be stored, the superior by its chat's name
 * — so the card states the change, never the AI's own account of it. Pure.
 */
import type { ApprovalSummary } from "../../shared/assistant-approval.ts";

const PROVIDER_LABELS: Record<string, string> = { claude: "Claude", codex: "Codex" };

const MODE_LABELS: Record<string, string> = {
  plan: "Plan", default: "Ask", acceptEdits: "Accept edits", bypassPermissions: "Bypass permissions",
};

const BYPASS_WARNING = "This agent runs every tool without asking: once it exists it will not ask you before acting.";

export interface CreateAgentCardInput {
  projectName: string;
  title: string;
  icon: string;
  /** The department's name, or null for none. */
  department: string | null;
  /** Whom the new agent reports to, as the chart will show it ("PPM Assistant", "Manager", an agent's title). */
  reportsTo: string;
  /** Who is asking: the calling chat's title, or "the PPM Assistant". */
  askedBy: string;
  providerId: string;
  permissionMode: string;
  /** The first task, in full. */
  task: string;
  /** The rules the new agent starts with in its own layer, in full; null for none. */
  rules: string | null;
}

export function createAgentSummary(i: CreateAgentCardInput): ApprovalSummary {
  const bypass = i.permissionMode === "bypassPermissions";
  const body = i.rules
    ? { label: "Task, then the rules it starts with", text: `${i.task}\n\n--- Rules for this agent ---\n${i.rules}`, format: "text" as const }
    : { label: "Task", text: i.task, format: "text" as const };
  return {
    headline: `Create the agent "${i.title}" in ${i.projectName}: a chat with a lasting role in the team`,
    facts: [
      { label: "Project", value: i.projectName },
      { label: "Title", value: i.title },
      { label: "Icon", value: i.icon },
      ...(i.department ? [{ label: "Department", value: i.department }] : []),
      { label: "Reports to", value: i.reportsTo },
      { label: "Asked by", value: i.askedBy },
      { label: "Runs on", value: `${PROVIDER_LABELS[i.providerId] ?? i.providerId} · ${MODE_LABELS[i.permissionMode] ?? i.permissionMode}` },
      ...(bypass ? [{ label: "Warning", value: BYPASS_WARNING, tone: "warning" as const }] : []),
    ],
    body,
    ...(bypass ? { warning: BYPASS_WARNING } : {}),
  };
}

/** One field that changes, as the card shows it: `from` → `to`. */
export interface MemberChange {
  label: string;
  from: string;
  to: string;
}

export interface UpdateMemberCardInput {
  projectName: string;
  /** The agent, by its title. */
  agent: string;
  askedBy: string;
  changes: MemberChange[];
}

export function updateMemberSummary(i: UpdateMemberCardInput): ApprovalSummary {
  return {
    headline: `Change the agent "${i.agent}" in ${i.projectName}`,
    facts: [
      { label: "Project", value: i.projectName },
      { label: "Asked by", value: i.askedBy },
      ...i.changes.map((c) => ({ label: c.label, value: `${c.from} → ${c.to}` })),
    ],
  };
}
