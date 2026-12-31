/**
 * A task's page on a desktop (variant-3 screen 02): content and history on the left, the working
 * session and every property on the right. Below 760px of its own width (an ~800px floating
 * window, a narrow split) the two columns stack, so nothing overflows sideways. Every edit goes
 * through `useTaskWrite`, which keeps the preview tab and offers "Tell the manager now?".
 */
import { useCallback, useState } from "react";
import { useManagerChats } from "@/hooks/use-manager-chats";
import { askManagerAboutTask } from "@/lib/ppm-tasks/ask-manager-about-task";
import { taskManagerChat } from "@/lib/ppm-tasks/task-chat-buttons";
import { keepTaskTab, openTaskChat, workingProvider } from "@/lib/ppm-tasks/open-task-tab";
import { minimizeTaskWindow, openTask } from "@/lib/ppm-tasks/open-task";
import type { TaskPatch } from "../../../shared/ppm-tasks";
import type { TaskDetailResponse, TaskProjectSettings } from "../../../shared/ppm-tasks-api";
import { TaskDetailHeader } from "./task-detail-header";
import { TaskResultCard } from "./task-result-card";
import { TaskRemindersCard } from "./task-reminders-card";
import { milestoneScheduleIds } from "../../../shared/ppm-tasks-timed";
import { TaskMilestonesCard } from "./task-milestones-card";
import { TaskWakeWarningsBanner } from "./task-wake-warnings-banner";
import { TaskNotesCard } from "./task-notes-card";
import { TaskDecisionCard } from "./task-decision-card";
import { TaskLinksCard } from "./task-links-card";
import { TaskChildrenCard } from "./task-children-card";
import { WorkNotesSection } from "@/components/work-notes/work-notes-section";
import { TaskHistoryTimeline } from "./task-history-timeline";
import { TaskPropertiesPanel } from "./task-properties-panel";
import { TaskWorkingSessionBlock } from "./task-working-session-block";
import { TaskNewDialog } from "./task-new-dialog";
import { TaskProjectSettingsDialog } from "./settings/task-project-settings-dialog";
import { TaskManagerPromptHost } from "./task-manager-prompt-toast";
import { useTaskConfirm } from "./task-confirm-dialog";
import { useTaskWrite } from "./use-task-write";

const NO_PROJECTS: never[] = [];

/** A write's fields, the decision's options included. */
type TaskEdit = TaskPatch & { decision?: { question?: string | null; options: string[] } };

/** What the task tab hands to the page it renders (the desktop page now; P6 adds the phone page). */
export interface TaskDetailViewProps {
  detail: TaskDetailResponse;
  settings: TaskProjectSettings | null;
  /** The tab still shows the task as a preview (replaced by the next selection). */
  preview: boolean;
  /** The phone page is drawn inside the bottom sheet (`TaskSheet`) rather than as a tab. */
  sheet?: {
    onClose: () => void;
    onExpand: () => void;
    /** Called before the page opens a chat, which shows behind the sheet. */
    onLeave: () => void;
  };
}

export function TaskDetailDesktop({ detail, settings, preview }: TaskDetailViewProps) {
  const { task, children, linkStates } = detail;
  const [confirm, confirmElement] = useTaskConfirm();
  const write = useTaskWrite(confirm);
  const managers = useManagerChats();
  const [childOpen, setChildOpen] = useState(false);
  const [fieldsOpen, setFieldsOpen] = useState(false);
  const [deciding, setDeciding] = useState(false);
  const { actions, run } = write;

  const patch = useCallback((p: TaskEdit) => run(task.id, () => actions.update(task, p)), [actions, run, task]);
  const setStatus = useCallback((statusId: string) => {
    if (statusId === task.statusId) return;
    const target = settings?.statuses.find((s) => s.id === statusId);
    if (target?.baseGroup === "closed") void run(task.id, () => actions.close(task, { statusId }));
    else if (task.baseGroup === "closed") void run(task.id, () => actions.reopen(task, statusId));
    else patch({ statusId });
  }, [actions, patch, run, settings, task]);
  // A chat the page opens shows in the grid: a task window would cover it, so it goes to the dock.
  const openChat = useCallback((sid: string) => { minimizeTaskWindow(task.id); openTaskChat(task.project, sid, workingProvider(task)); }, [task]);
  // The working chat is often the manager chat, busy with many tasks: that one opens with this task as a chip.
  const openWorkingChat = useCallback((sid: string) => { minimizeTaskWindow(task.id); openTaskChat(task.project, sid, workingProvider(task), task); }, [task]);
  // Start chat may ask first (in this page), so the window goes only once a chat opened.
  const startChat = useCallback(() => void write.startChat(task).then((sid) => { if (sid) minimizeTaskWindow(task.id); }), [task, write]);
  // Ask manager sits in the header; the working-session block then offers Open chat only for a chat
  // the task was handed to, so the two never open the same chat side by side.
  const manager = taskManagerChat(task, managers);
  const askManager = useCallback(() => {
    minimizeTaskWindow(task.id);
    askManagerAboutTask(task, managers);
  }, [task, managers]);

  return (
    // Typing into any field keeps the preview tab: an arrow key in the list must not drop a draft.
    <div className="@container h-full bg-background" data-task-detail={task.id}
      onFocusCapture={(e) => { if ((e.target as HTMLElement).matches("textarea, input")) keepTaskTab(task.id); }}>
      <div className="h-full overflow-y-auto @[760px]:grid @[760px]:grid-cols-[minmax(0,1fr)_300px] @[760px]:overflow-hidden">
        <main className="min-w-0 space-y-3 px-5 py-4 @[760px]:overflow-y-auto">
          <TaskWakeWarningsBanner warnings={detail.wakeWarnings} />
          <TaskDetailHeader task={task} members={settings?.members} preview={preview} hasManager={!!manager}
            onRename={(title) => patch({ title })} onAskManager={askManager}
            onMarkDone={() => void run(task.id, () => actions.close(task, { closedAs: "done" }))}
            onSnooze={(snooze) => void patch(snooze)}
            onReopen={() => void run(task.id, () => actions.reopen(task))} />
          {(task.type === "decision" || task.decision) && (
            <TaskDecisionCard task={task} busy={deciding}
              onChoose={(optionId) => { setDeciding(true); void write.decide(task, optionId).finally(() => setDeciding(false)); }}
              onEditOptions={(decision) => patch({ decision })} />
          )}
          <TaskRemindersCard taskId={task.id} exclude={milestoneScheduleIds(task.milestones)} />
          <TaskMilestonesCard milestones={task.milestones} onSave={(milestones) => patch({ milestones })} />
          <TaskResultCard task={task} onSave={(result) => patch({ result })} />
          <TaskNotesCard task={task} onSave={patch} />
          <TaskLinksCard task={task} linkStates={linkStates} jiraSite={detail.jiraSite} onOpenChat={openChat}
            onAdd={async (link) => !!(await run(task.id, () => actions.addLink(task, link)))}
            onRemove={(link) => void run(task.id, () => actions.removeLink(task, link))} />
          <TaskChildrenCard children={children} members={settings?.members} onOpen={(c) => openTask(c)} onAdd={() => setChildOpen(true)} />
          {children.length > 0 && (
            <WorkNotesSection key={task.id} projectName={task.project} workKind="task" workRef={task.id} version={String(task.updatedAt)} />
          )}
          <TaskHistoryTimeline taskId={task.id} names={{ statuses: settings?.statuses, members: settings?.members }}
            onUndo={async (e) => { await run(task.id, () => actions.undo(task.id, e.id)); }} />
        </main>
        <aside className="space-y-4 border-t border-border-soft bg-panel px-4 py-4 @[760px]:overflow-y-auto @[760px]:border-l @[760px]:border-t-0">
          <TaskWorkingSessionBlock task={task} working={task.workingSession} onOpen={openWorkingChat} onStartChat={startChat}
            managerSessionId={manager?.sessionId ?? null} />
          <TaskPropertiesPanel task={task} settings={settings} onPatch={patch} onStatus={setStatus}
            onOpenTask={(id) => openTask({ id, project: task.project, title: "Task" })} onManageFields={() => setFieldsOpen(true)} />
        </aside>
      </div>
      <TaskNewDialog open={childOpen} onOpenChange={setChildOpen} scope="project" project={task.project} projects={NO_PROJECTS}
        parent={task} onCreated={(c) => openTask(c, { keep: true })} />
      <TaskProjectSettingsDialog open={fieldsOpen} onOpenChange={setFieldsOpen} project={task.project} initialSection="fields" />
      {confirmElement}
      <TaskManagerPromptHost />
    </div>
  );
}
