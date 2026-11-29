/**
 * The `/team` list as plain data: the members of the org chart in chart order with their depth, so
 * the drawing code only words them. Pure — it reads an `OrgView` (what `GET /api/org` answers) and
 * nothing else, which is how `/team` lists exactly the members the chart shows.
 *
 * Chart order, per project: the manager first, then the agents under it by department (agents with
 * no department last, then in creation order), each followed by the agents that report to it. An
 * agent that reports to the Assistant or to a superior that is not in the list hangs under the
 * manager. Archived agents are not part of the team and are left out. Child chats are not rows:
 * each org chat only carries how many it started.
 */
import type { OrgChatState, OrgMemberView, OrgProjectView, OrgView } from "../../shared/org.ts";

/** Rows on one page of the list. */
export const TEAM_PAGE_SIZE = 10;

export interface TeamRow {
  sessionId: string;
  providerId: string;
  projectName: string;
  /** The project's manager chat; its `role` is "Manager" unless it also holds an agent row. */
  isManager: boolean;
  /** The agent's title, or "Manager". */
  role: string;
  /** PPM's title for the chat; null when it has none yet. */
  chatTitle: string | null;
  state: OrgChatState;
  /** 0 for a root of the project, one more per level of "reports to". */
  depth: number;
  /** Child chats the node started, for the "+N chats" it carries. */
  childChats: number;
  schedules: number;
  currentTask: { ref: string; title: string } | null;
  departmentName: string | null;
  /** Who it reports to, worded ("Manager", "PPM Assistant", an agent's title). */
  reportsTo: string;
}

/** The projects that have anyone in them, in chart order. */
export function teamProjectNames(view: OrgView): string[] {
  return view.projects.filter((p) => p.manager || p.members.some((m) => m.archivedAt === null)).map((p) => p.name);
}

/** Every row of the chart for the filter's project (null: all projects), in chart order. */
export function teamRows(view: OrgView, projectName: string | null): TeamRow[] {
  return view.projects
    .filter((p) => projectName === null || p.name === projectName)
    .flatMap(projectRows);
}

interface Node {
  sessionId: string;
  member: OrgMemberView | null;
}

function projectRows(project: OrgProjectView): TeamRow[] {
  const members = project.members.filter((m) => m.archivedAt === null);
  const byId = new Map(members.map((m) => [m.sessionId, m]));
  const managerId = project.manager?.sessionId ?? null;
  const departmentName = (id: string | null) => project.departments.find((d) => d.id === id)?.name ?? null;

  const nodes: Node[] = [];
  if (managerId) nodes.push({ sessionId: managerId, member: byId.get(managerId) ?? null });
  const rest = members.filter((m) => m.sessionId !== managerId);

  // Who hangs under whom: a member under the member it reports to, anyone else under the manager.
  const parentOf = (m: OrgMemberView): string | null => {
    const to = m.reportsTo;
    if (to.kind === "member" && to.sessionId && to.sessionId !== m.sessionId && byId.has(to.sessionId)) return to.sessionId;
    return managerId;
  };
  const sorted = (list: OrgMemberView[]) => [...list].sort((a, b) => {
    const da = departmentName(a.departmentId);
    const db = departmentName(b.departmentId);
    if (da === db) return 0;
    if (da === null) return 1;
    if (db === null) return -1;
    return da.localeCompare(db);
  });

  const out: TeamRow[] = [];
  const seen = new Set<string>();
  const label = (id: string | null, kind: OrgMemberView["reportsTo"]["kind"]): string => {
    if (kind === "assistant") return "PPM Assistant";
    if (kind === "manager") return "Manager";
    return (id && byId.get(id)?.title) || "another agent";
  };
  const emit = (node: Node, depth: number): void => {
    if (seen.has(node.sessionId)) return;
    seen.add(node.sessionId);
    const m = node.member;
    const info = m ?? project.manager!;
    out.push({
      sessionId: node.sessionId,
      providerId: m?.providerId ?? info.providerId,
      projectName: project.name,
      isManager: node.sessionId === managerId,
      role: node.sessionId === managerId && !m ? "Manager" : m!.title,
      chatTitle: info.chatTitle,
      state: info.state,
      depth,
      childChats: project.childCounts[node.sessionId] ?? 0,
      schedules: info.schedules,
      currentTask: info.currentTask ? { ref: info.currentTask.ref, title: info.currentTask.title } : null,
      departmentName: departmentName(m?.departmentId ?? null),
      reportsTo: node.sessionId === managerId ? "PPM Assistant" : label(m!.reportsTo.sessionId, m!.reportsTo.kind),
    });
    for (const child of sorted(rest.filter((r) => parentOf(r) === node.sessionId))) emit({ sessionId: child.sessionId, member: child }, depth + 1);
  };

  for (const n of nodes) emit(n, 0);
  // With no manager the agents hang from the top; a cycle among them is cut where it closes.
  const top = managerId ? 1 : 0;
  for (const m of sorted(rest.filter((r) => parentOf(r) === null))) emit({ sessionId: m.sessionId, member: m }, top);
  for (const m of sorted(rest)) emit({ sessionId: m.sessionId, member: m }, top);
  return out;
}

/** One page of rows, the page number clamped to what exists. */
export function pageOf<T>(rows: readonly T[], page: number): { rows: T[]; page: number; pages: number } {
  const pages = Math.max(1, Math.ceil(rows.length / TEAM_PAGE_SIZE));
  const at = Math.min(Math.max(0, page), pages - 1);
  return { rows: rows.slice(at * TEAM_PAGE_SIZE, (at + 1) * TEAM_PAGE_SIZE), page: at, pages };
}
