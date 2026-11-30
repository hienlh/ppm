/**
 * The phone's way of reading the chart: one level at a time. A path of node ids from the
 * Assistant down says where the reader is; the list shows that node's reports. Pure, so the chart
 * changing under the reader (a node archived or moved) can only shorten the path, never break it.
 */
import { groupReports, type OrgNode, type OrgReportGroup, type OrgTreeModel } from "./org-tree";

export interface OrgLevel {
  /** Ids from the Assistant (exclusive) to the node in focus, each a report of the one before. */
  path: string[];
  /** The Assistant, then each step of `path`: the breadcrumb. */
  crumbs: OrgNode[];
  current: OrgNode;
  groups: OrgReportGroup[];
  /** The focus node's own chats, when the reader asked for them. */
  chats: OrgNode[];
}

/** The deepest prefix of `path` that is still a chain of reports in `model`. */
export function levelAt(model: OrgTreeModel, path: string[], showChats: boolean): OrgLevel {
  const crumbs: OrgNode[] = [model.root];
  const kept: string[] = [];
  for (const id of path) {
    const at = crumbs[crumbs.length - 1]!;
    const next = at.reports.find((r) => r.id === id);
    if (!next) break;
    crumbs.push(next);
    kept.push(id);
  }
  const current = crumbs[crumbs.length - 1]!;
  return {
    path: kept, crumbs, current, groups: groupReports(current, model.departments), chats: showChats ? current.chats : [],
  };
}

export const descend = (path: string[], id: string): string[] => [...path, id];
export const ascend = (path: string[], steps = 1): string[] => path.slice(0, Math.max(0, path.length - steps));

/** Whether a row leads somewhere when tapped: it has reports, or chats the reader asked to see. */
export const hasLevelBelow = (node: OrgNode, showChats: boolean): boolean =>
  node.reports.length > 0 || (showChats && node.chats.length > 0);
