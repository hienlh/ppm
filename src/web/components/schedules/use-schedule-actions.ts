/**
 * What a schedule row, card or detail can do: run it now, turn it on or off, dismiss its problem,
 * delete it, and open what it belongs to (its task, its chat, one run where it is in its chat). Every
 * write puts the server's answer into the shared list at once, so the rail's count and dot follow
 * without waiting for the next read.
 */
import { useMemo } from "react";
import { toast } from "sonner";
import { api } from "@/lib/api-client";
import { openChatSession } from "@/lib/open-chat-session";
import { openTurnRef } from "@/lib/open-turn-ref";
import { openAssistant } from "@/components/assistant/open-assistant";
import { openTask } from "@/lib/ppm-tasks/open-task";
import { useSchedulesOverviewStore } from "@/stores/schedules-overview-store";
import { scheduleProblem } from "../../../shared/schedule-attention";
import type { ScheduleOverview } from "../../../types/scheduler";
import { projectLabel } from "@/lib/schedules/schedules-view";
import { scheduleChatOf, type RunChatTarget, type ScheduleChat } from "@/lib/schedules/schedule-chat-targets";

const message = (e: unknown, fallback: string) => (e instanceof Error ? e.message : fallback);

export interface ScheduleActions {
  runNow(s: ScheduleOverview): Promise<void>;
  setEnabled(s: ScheduleOverview, enabled: boolean): Promise<void>;
  dismiss(s: ScheduleOverview): Promise<void>;
  remove(s: ScheduleOverview): Promise<void>;
  openTask(s: ScheduleOverview): void;
  /** The chat the schedule belongs to (`scheduleChatOf`): a reminder's chat, its owner, a prompt's own chat. */
  openChat(s: ScheduleOverview): void;
  /** One run in its chat, at its own turn when that was recorded. */
  openRun(s: ScheduleOverview, target: RunChatTarget): void;
  chatOf(s: ScheduleOverview): ScheduleChat | null;
}

const notAProject = (s: ScheduleOverview) => toast.error(`${projectLabel(s)} is not a project in this PPM any more.`);

function openChatOf(s: ScheduleOverview, sessionId: string, providerId: string, title?: string | null): void {
  void openChatSession({ projectName: projectLabel(s), sessionId, providerId, ...(title ? { title } : {}) })
    .then((ok) => { if (!ok) notAProject(s); });
}

/** The title PPM knows the schedule's chat by, for the tab until the chat loads its own. */
function chatTitle(s: ScheduleOverview, chat: ScheduleChat): string | null {
  if (chat.role === "reminder") return s.target_title ?? null;
  if (chat.role === "owner") return s.owner_title ?? null;
  return null;
}

export function useScheduleActions(): ScheduleActions {
  const put = useSchedulesOverviewStore((s) => s.put);
  const drop = useSchedulesOverviewStore((s) => s.remove);
  const refetch = useSchedulesOverviewStore((s) => s.refetch);

  return useMemo<ScheduleActions>(() => ({
    async runNow(s) {
      try {
        const res = await api.post<{ runId: number | null; wasRunning: boolean }>(`/api/schedules/${s.id}/run-now`);
        if (s.kind === "session") toast.success("Queued: it is sent once its chat is idle");
        else if (res.runId !== null) toast.success(`Run #${res.runId} started${res.wasRunning ? " (the previous run is still going)" : ""}`);
        else toast.success(s.mode === "always-on" ? "Restarting" : "Tick started");
      } catch (e) {
        toast.error(message(e, "Could not run it"));
      }
      void refetch();
    },
    async setEnabled(s, enabled) {
      try {
        put(await api.patch<ScheduleOverview>(`/api/schedules/${s.id}`, { enabled }));
      } catch (e) {
        toast.error(message(e, "Could not change it"));
      }
    },
    async dismiss(s) {
      const problem = scheduleProblem(s);
      if (!problem) return;
      try {
        put(await api.post<ScheduleOverview>(`/api/schedules/${s.id}/dismiss`, { key: problem.key }));
      } catch (e) {
        toast.error(message(e, "Could not dismiss it"));
        void refetch();
      }
    },
    async remove(s) {
      if (!window.confirm(`Delete the schedule "${s.name}"? It will not run again.`)) return;
      try {
        await api.del(`/api/schedules/${s.id}`);
        drop(s.id);
        toast.success("Schedule deleted");
      } catch (e) {
        toast.error(message(e, "Could not delete it"));
      }
    },
    openTask(s) {
      if (s.task) openTask({ id: s.task.id, project: s.task.project, title: s.task.title });
    },
    openChat(s) {
      const chat = scheduleChatOf(s);
      if (!chat) return;
      if (chat.assistant) openAssistant({ sessionId: chat.sessionId, providerId: chat.providerId });
      else openChatOf(s, chat.sessionId, chat.providerId, chatTitle(s, chat));
    },
    openRun(s, target) {
      // `openTurnRef` opens the chat the same way and then asks it to bring that turn on screen.
      // Only Claude and Codex chats can be opened at a turn (their transcripts carry turn ids).
      const providerId = s.provider_id === "claude" || s.provider_id === "codex" ? s.provider_id : null;
      if (target.turnId && providerId) void openTurnRef({ projectName: projectLabel(s), providerId, sessionId: target.sessionId, turnId: target.turnId, title: "" });
      else openChatOf(s, target.sessionId, s.provider_id, s.kind === "session" ? s.target_title : null);
    },
    chatOf: scheduleChatOf,
  }), [put, drop, refetch]);
}
