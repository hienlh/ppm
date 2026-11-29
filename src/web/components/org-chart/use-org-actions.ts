/**
 * What a button on the chart does to a node that is not a form: open its chat or task, archive or
 * restore it. A refused write shows the server's own message in a toast; success shows nothing,
 * because the chart redraws itself from `org:changed`.
 */
import { useMemo } from "react";
import { toast } from "sonner";
import { openChatSession } from "@/lib/open-chat-session";
import { openTask } from "@/lib/ppm-tasks/open-task";
import { openAssistant } from "@/components/assistant/open-assistant";
import { archiveOrgMember, orgErrorText, restoreOrgMember } from "@/lib/org/org-api";
import { ASSISTANT_NODE_ID, type OrgNode } from "@/lib/org/org-tree";

export interface OrgActions {
  openChat(node: OrgNode): void;
  openTask(node: OrgNode): void;
  archive(node: OrgNode): Promise<void>;
  restore(node: OrgNode): Promise<void>;
}

async function attempt(fn: () => Promise<unknown>): Promise<void> {
  try {
    await fn();
  } catch (e) {
    toast.error(orgErrorText(e));
  }
}

export function useOrgActions(): OrgActions {
  return useMemo<OrgActions>(() => ({
    openChat(node) {
      if (node.id === ASSISTANT_NODE_ID || !node.sessionId || !node.projectName || !node.providerId) { openAssistant(); return; }
      void openChatSession({ projectName: node.projectName, sessionId: node.sessionId, providerId: node.providerId, title: node.name })
        .then((ok) => { if (!ok) toast.error(`${node.projectName} is not a project in this PPM any more.`); });
    },
    openTask(node) {
      if (node.currentTask && node.projectName) openTask({ id: node.currentTask.id, project: node.projectName, title: node.currentTask.title });
    },
    archive: (node) => attempt(() => archiveOrgMember(node.id)),
    restore: (node) => attempt(() => restoreOrgMember(node.id)),
  }), []);
}
