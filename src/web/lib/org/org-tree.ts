/**
 * The agent team as a tree, built from `GET /api/org`: the PPM Assistant on top, each project's
 * manager chat under it, agents under whoever they report to, and the chats an org chat started
 * beside its agents. Pure — the desktop chart and the phone's level-by-level list both read this,
 * so they cannot disagree about who sits where.
 */
import {
  type OrgChatInfo, type OrgChatState, type OrgChildChat, type OrgDepartment, type OrgIcon, type OrgMemberView, type OrgView,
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
  /** Chats this org chat started, the ones in use first, then newest (up to the server's cap). */
  chats: OrgNode[];
  /** Chats it started beyond those listed. */
  moreChats: number;
  /** Of every chat it started, how many are in use (running, waiting, scheduled or active this week). */
  activeChats: number;
  /** For a chat: whether it is in use. */
  inUse: boolean;
  /** For a chat: when it last did anything, ms. */
  lastActiveAt: number | null;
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
    activeChats: 0, inUse: false, lastActiveAt: null,
    ...partial,
  };
}

function chatNode(info: OrgChildChat, projectName: string, parentId: string): OrgNode {
  return blank({
    id: info.sessionId, kind: "chat", name: info.chatTitle?.trim() || "Chat", sessionId: info.sessionId, providerId: info.providerId,
    projectName, state: info.state, schedules: info.schedules, currentTask: info.currentTask, parentId,
    // An older server sends no flag: what it can still tell is a chat that is busy or scheduled.
    inUse: info.inUse ?? (info.state !== "idle" || info.schedules > 0),
    lastActiveAt: typeof info.lastActiveAt === "number" ? info.lastActiveAt : null,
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
      parent.activeChats = project.activeChildCounts?.[parent.id] ?? parent.chats.filter((c) => c.inUse).length;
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

export interface OrgTreeCounts {
  /** Managers and agents shown (the Assistant and chats are not "members"). */
  members: number;
  managers: number;
  agents: number;
  working: number;
  needs: number;
  /** Chats the members started that are in use; chats are not members. */
  chatsInUse: number;
}

/** Who is on the team shown, what they are doing, and how many of their chats are in use. */
export function countTree(model: OrgTreeModel): OrgTreeCounts {
  let managers = 0;
  let agents = 0;
  let working = 0;
  let chatsInUse = 0;
  for (const n of model.nodes.values()) {
    if (n.kind === "chat" || n.kind === "assistant") continue;
    if (n.kind === "manager") managers += 1;
    else agents += 1;
    if (n.state === "working") working += 1;
    chatsInUse += n.activeChats;
  }
  return { members: managers + agents, managers, agents, working, needs: model.root.needs, chatsInUse };
}

/** A node's chats split for display: the ones in use, and the older ones folded under "Show all". */
export function splitChats(node: OrgNode): { inUse: OrgNode[]; older: OrgNode[]; total: number; notListed: number } {
  const inUse = node.chats.filter((c) => c.inUse);
  const older = node.chats.filter((c) => !c.inUse);
  return { inUse, older, total: node.chats.length + node.moreChats, notListed: node.moreChats };
}

const plural = (n: number, word: string) => `${n} ${word}${n === 1 ? "" : "s"}`;

/**
 * "N agents · M chats" for a manager or an agent: the agents reporting straight to it and the chats
 * it started that are in use, never added together; null for the Assistant, for a chat, and when
 * both are 0 (a line saying "0 agents · 0 chats" tells the reader nothing).
 */
export function nodeCountsText(node: OrgNode): string | null {
  if (node.kind === "chat" || node.kind === "assistant") return null;
  if (node.reports.length === 0 && node.activeChats === 0) return null;
  return `${plural(node.reports.length, "agent")} · ${plural(node.activeChats, "chat")}`;
}

/** What a folded chat list says: the chats in use when there are any, else how many older ones wait. */
export function chatsPillText(node: OrgNode): string {
  const total = node.chats.length + node.moreChats;
  return node.activeChats > 0 ? `${plural(node.activeChats, "chat")} in use` : `${plural(total, "older chat")}`;
}

/** The projects a filter chip row offers, with how many members each has. */
export function projectChips(view: OrgView): Array<{ name: string; count: number }> {
  return view.projects.map((p) => ({
    name: p.name,
    count: p.members.filter((m) => m.archivedAt === null && m.sessionId !== p.manager?.sessionId).length + (p.manager ? 1 : 0),
  }));
}
