/**
 * The agent team as a tree, built from `GET /api/org`: the PPM Assistant on top, each project's
 * manager chat under it, agents under whoever they report to, and the chats an org chat started
 * beside its agents. Pure — the desktop chart and the phone's level-by-level list both read this,
 * so they cannot disagree about who sits where.
 */
import {
  type OrgChatInfo, type OrgChatState, type OrgDepartment, type OrgIcon, type OrgMemberView, type OrgView,
} from "../../../shared/org";

export const ASSISTANT_NODE_ID = "assistant";

export type OrgNodeKind = "assistant" | "manager" | "agent" | "chat";

export interface OrgNode {
  /** The chat's session id; `ASSISTANT_NODE_ID` for the Assistant root. */
  id: string;
  kind: OrgNodeKind;
  sessionId: string | null;
  providerId: string | null;
  projectName: string | null;
  /** The chat's title, else the agent's. */
  name: string;
  /** The agent's title, or what the node is; null for a plain chat. */
  subtitle: string | null;
  /** Agent icon; null for a chat (drawn as a speech bubble) and for the Assistant. */
  icon: OrgIcon | null;
  state: OrgChatState;
  schedules: number;
  currentTask: OrgChatInfo["currentTask"];
  archived: boolean;
  departmentId: string | null;
  member: OrgMemberView | null;
  parentId: string | null;
  /** Chats in this node's subtree (itself included) that wait on the user. */
  needs: number;
  /** Managers and agents reporting here. */
  reports: OrgNode[];
  /** Chats this org chat started, newest first (up to the server's cap). */
  chats: OrgNode[];
  /** Chats it started beyond those listed. */
  moreChats: number;
}

export interface OrgTreeModel {
  root: OrgNode;
  nodes: Map<string, OrgNode>;
  departments: Map<string, OrgDepartment>;
  /** Project facts the forms need: name, path and whether it has a manager. */
  projects: Array<{ name: string; managerSessionId: string | null; departments: OrgDepartment[] }>;
  enabled: boolean;
}

export interface OrgTreeOptions {
  /** Only this project's part of the chart; null for all of them. */
  project?: string | null;
  showArchived?: boolean;
}

function blank(partial: Partial<OrgNode> & Pick<OrgNode, "id" | "kind" | "name">): OrgNode {
  return {
    sessionId: null, providerId: null, projectName: null, subtitle: null, icon: null, state: "idle", schedules: 0,
    currentTask: null, archived: false, departmentId: null, member: null, parentId: null, needs: 0, reports: [], chats: [], moreChats: 0,
    ...partial,
  };
}

function chatNode(info: OrgChatInfo, projectName: string, parentId: string): OrgNode {
  return blank({
    id: info.sessionId, kind: "chat", name: info.chatTitle?.trim() || "Chat", sessionId: info.sessionId, providerId: info.providerId,
    projectName, state: info.state, schedules: info.schedules, currentTask: info.currentTask, parentId,
  });
}

/** Counts, bottom-up, the chats in each subtree that wait on the user. */
function countNeeds(node: OrgNode): number {
  let n = node.state === "needs" ? 1 : 0;
  for (const r of node.reports) n += countNeeds(r);
  for (const c of node.chats) n += c.state === "needs" ? 1 : 0;
  node.needs = n;
  return n;
}

export function buildOrgTree(view: OrgView, opts: OrgTreeOptions = {}): OrgTreeModel {
  const root = blank({
    id: ASSISTANT_NODE_ID, kind: "assistant", name: "PPM Assistant", subtitle: "Assistant for every project",
    sessionId: view.assistant.sessionId,
  });
  const nodes = new Map<string, OrgNode>([[root.id, root]]);
  const departments = new Map<string, OrgDepartment>();
  const projects: OrgTreeModel["projects"] = [];

  for (const project of view.projects) {
    projects.push({ name: project.name, managerSessionId: project.manager?.sessionId ?? null, departments: project.departments });
    for (const d of project.departments) departments.set(d.id, d);
    if (opts.project && opts.project !== project.name) continue;

    const managerId = project.manager?.sessionId ?? null;
    const placed = new Map<string, OrgNode>();
    if (project.manager) {
      const own = project.members.find((m) => m.sessionId === managerId) ?? null;
      const node = blank({
        id: project.manager.sessionId, kind: "manager", sessionId: project.manager.sessionId, providerId: project.manager.providerId,
        projectName: project.name, name: project.manager.chatTitle?.trim() || own?.title || `${project.name} manager`,
        subtitle: own?.title ?? `Manager of ${project.name}`, icon: own?.icon ?? "users", state: project.manager.state,
        schedules: project.manager.schedules, currentTask: project.manager.currentTask, departmentId: own?.departmentId ?? null,
        member: own, archived: own?.archivedAt != null, parentId: ASSISTANT_NODE_ID,
      });
      placed.set(node.id, node);
    }
    for (const m of project.members) {
      if (m.sessionId === managerId) continue;
      if (m.archivedAt !== null && !opts.showArchived) continue;
      placed.set(m.sessionId, blank({
        id: m.sessionId, kind: "agent", sessionId: m.sessionId, providerId: m.providerId, projectName: project.name,
        name: m.chatTitle?.trim() || m.title, subtitle: m.title, icon: m.icon, state: m.state, schedules: m.schedules,
        currentTask: m.currentTask, archived: m.archivedAt !== null, departmentId: m.departmentId, member: m,
      }));
    }

    // Parents first, links afterwards, so an agent whose superior is not drawn falls back to the manager.
    const fallback = managerId ? placed.get(managerId) ?? root : root;
    const parentOf = new Map<string, OrgNode>();
    for (const node of placed.values()) {
      if (node.kind === "manager") { parentOf.set(node.id, root); continue; }
      const to = node.member?.reportsTo;
      const asked = to?.kind === "member" && to.sessionId ? placed.get(to.sessionId) : to?.kind === "manager" ? placed.get(managerId ?? "") : undefined;
      parentOf.set(node.id, asked && asked !== node ? asked : to?.kind === "assistant" ? root : fallback);
    }
    // A chain that loops (never sent by the server) is cut by hanging its member under the fallback.
    for (const node of placed.values()) {
      let at: OrgNode | undefined = parentOf.get(node.id);
      for (let i = 0; at && at !== root && i < 64; i++) {
        if (at === node) { parentOf.set(node.id, fallback === node ? root : fallback); break; }
        at = parentOf.get(at.id);
      }
    }
    for (const node of placed.values()) {
      const parent = parentOf.get(node.id)!;
      node.parentId = parent.id;
      parent.reports.push(node);
      nodes.set(node.id, node);
    }
    const listedPerParent = new Map<string, number>();
    for (const c of project.children) {
      const parent = placed.get(c.parentSessionId);
      if (!parent) continue;
      const node = chatNode(c, project.name, parent.id);
      parent.chats.push(node);
      nodes.set(node.id, node);
      listedPerParent.set(parent.id, (listedPerParent.get(parent.id) ?? 0) + 1);
    }
    for (const parent of placed.values()) {
      parent.moreChats = Math.max(0, (project.childCounts[parent.id] ?? 0) - (listedPerParent.get(parent.id) ?? 0));
    }
  }
  countNeeds(root);
  return { root, nodes, departments, projects, enabled: view.enabled };
}

export interface OrgReportGroup {
  /** Null for the reports that belong to no department. */
  department: OrgDepartment | null;
  nodes: OrgNode[];
}

/**
 * A node's reports grouped by department, departments in first-seen order, the rest last. A report
 * in its superior's own department joins the rest: it is drawn inside the region its superior already
 * sits in, so the department reads as one region with its name once, not a second region nested in
 * the first. Reports in two different branches still get a region each, under each superior.
 */
export function groupReports(node: OrgNode, departments: Map<string, OrgDepartment>): OrgReportGroup[] {
  const groups = new Map<string, OrgReportGroup>();
  const loose: OrgNode[] = [];
  for (const r of node.reports) {
    const dept = r.departmentId ? departments.get(r.departmentId) : undefined;
    if (!dept || dept.id === node.departmentId) { loose.push(r); continue; }
    const g = groups.get(dept.id) ?? { department: dept, nodes: [] };
    g.nodes.push(r);
    groups.set(dept.id, g);
  }
  const out = [...groups.values()];
  if (loose.length) out.push({ department: null, nodes: loose });
  return out;
}

/** Ids of everything below `node` (reports, recursively); chats are leaves and not included. */
export function descendantIds(node: OrgNode): Set<string> {
  const out = new Set<string>();
  const walk = (n: OrgNode) => { for (const r of n.reports) { out.add(r.id); walk(r); } };
  walk(node);
  return out;
}

export interface OrgTreeCounts { members: number; working: number; needs: number }

/** Managers and agents shown (the Assistant and chats are not "members"), and what they are doing. */
export function countTree(model: OrgTreeModel): OrgTreeCounts {
  let members = 0;
  let working = 0;
  for (const n of model.nodes.values()) {
    if (n.kind === "chat" || n.kind === "assistant") continue;
    members += 1;
    if (n.state === "working") working += 1;
  }
  return { members, working, needs: model.root.needs };
}

/** The projects a filter chip row offers, with how many members each has. */
export function projectChips(view: OrgView): Array<{ name: string; count: number }> {
  return view.projects.map((p) => ({
    name: p.name,
    count: p.members.filter((m) => m.archivedAt === null && m.sessionId !== p.manager?.sessionId).length + (p.manager ? 1 : 0),
  }));
}
