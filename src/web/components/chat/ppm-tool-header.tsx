/**
 * The header parts of a card for one of PPM's own tools (tasks, session history, schedules,
 * reports, the Assistant's and the design tools): the chip, the readable line, and the buttons that
 * open what the call named — a task's quick view (the same one a task chip opens) or a chat.
 * Drawn by `ToolCard` in `tool-cards.tsx`; the line itself is `ppmToolSummary` (`@/lib/ppm-tool-call`).
 */
import { useRef, useState } from "react";
import { toast } from "sonner";
import { BookOpen, CalendarClock, ClipboardList, History, ListTodo, Loader2, Palette, Search, Send, ShieldCheck, Sparkles, Undo2, Users, Wrench } from "@/lib/icons";
import { api } from "@/lib/api-client";
import { openJournal } from "@/lib/journal/open-journal";
import { specsApi } from "@/lib/api-specs";
import { openSpecChat } from "@/lib/open-spec-chat";
import { cn } from "@/lib/utils";
import { TEXT_CONTROL_HEIGHT } from "@/lib/control-size";
import { openLinkedSession } from "@/lib/session-collab-client";
import { lookupTasksByCode } from "@/lib/ppm-tasks/task-code-lookup";
import type { TaskTabTarget } from "@/lib/ppm-tasks/open-task-tab";
import type { PpmToolIcon, PpmToolSummary } from "@/lib/ppm-tool-call";
import { TaskChipPeek } from "@/components/ppm-tasks/peek/task-chip-peek";
import { isAssistantProject } from "../../../shared/assistant-project";
import { ADMIN_UNLOCK_RISK_TEXT } from "../../../shared/console-host";
import { useAgentSessionContext } from "./agent-session-context";
import { useKnownSession } from "./session-collab-tool-card";

const CHIPS: Record<PpmToolIcon, { Icon: React.ElementType; cls: string }> = {
  task: { Icon: ListTodo, cls: "bg-accent-wash text-primary" },
  search: { Icon: Search, cls: "bg-info/15 text-info" },
  turns: { Icon: History, cls: "bg-info/15 text-info" },
  schedule: { Icon: CalendarClock, cls: "bg-warning/15 text-warning" },
  report: { Icon: Send, cls: "bg-info/15 text-info" },
  assistant: { Icon: Sparkles, cls: "bg-accent-2/15 text-accent-2" },
  design: { Icon: Palette, cls: "bg-accent-2/15 text-accent-2" },
  org: { Icon: Users, cls: "bg-accent-2/15 text-accent-2" },
  mode: { Icon: ShieldCheck, cls: "bg-warning/15 text-warning" },
  journal: { Icon: BookOpen, cls: "bg-accent-wash text-primary" },
  spec: { Icon: ClipboardList, cls: "bg-accent-wash text-primary" },
  tool: { Icon: Wrench, cls: "bg-panel-2 text-text-2" },
};

/** The chip a PPM tool's card shows: one icon per tool family. */
export function ppmToolChip(icon: PpmToolIcon): { Icon: React.ElementType; cls: string } {
  return CHIPS[icon];
}

/** The line inside the header button: the readable name, then what the call was about. */
export function PpmToolSummaryText({ summary }: { summary: PpmToolSummary }) {
  const known = useKnownSession(summary.session?.sessionId);
  const title = summary.session && known.title ? known.title : undefined;
  const detail = [summary.detail, title].filter(Boolean).join(" · ");
  return (
    <span data-ppm-tool-summary="">
      {summary.label}
      {detail && <span className="text-text-subtle"> {detail}</span>}
    </span>
  );
}

/** Buttons beside the header: open the task it named, open the chat it named. Nothing when it named neither. */
export function PpmToolLinks({ summary, projectName }: { summary: PpmToolSummary; projectName?: string }) {
  const chat = useAgentSessionContext();
  const project = chat?.projectName || projectName || "";
  const journalProject = summary.journal ? summary.journal.project ?? (isAssistantProject(project) ? "" : project) : "";
  // The Undo is drawn only in the Assistant's own chat: another chat's tool of the same name is not this tool.
  const undo = summary.undo && isAssistantProject(project) ? summary.undo : undefined;
  if (!summary.task && !summary.spec && !summary.session && !journalProject && !undo) return null;
  return (
    <span className="flex shrink-0 items-center gap-1 pr-1">
      {summary.task && <TaskCodeButton code={summary.task} project={project} />}
      {summary.spec && <OpenSpecButton spec={summary.spec} project={project} />}
      {summary.journal && journalProject && <OpenJournalButton project={journalProject} day={summary.journal.day} />}
      {undo && <UndoAdminUnlockButton mode={undo.mode} expect={undo.expect} />}
      {summary.session && <OpenChatButton session={summary.session} project={project} chatProviderId={chat?.providerId} />}
    </span>
  );
}

const LINK_BUTTON = cn(
  "inline-flex min-h-0! min-w-0 max-w-[10rem] items-center gap-1 rounded-md px-2 text-primary font-medium transition-colors can-hover:hover:bg-accent-wash",
  TEXT_CONTROL_HEIGHT,
);

/**
 * Puts Remote Desktop's admin-unlock mode back, after the Assistant changed it. The person's own press. It asks what
 * Settings asks when it would let the owner's Tailscale devices in without a passkey, and the server refuses it
 * (409) when the setting is no longer what the card left (`expect`), so an old card cannot undo a newer choice.
 */
function UndoAdminUnlockButton({ mode, expect }: { mode: "passkey" | "tailscale-device"; expect: "passkey" | "tailscale-device" }) {
  const [state, setState] = useState<"idle" | "confirming" | "busy" | "done">("idle");
  if (state === "done") return <span className="shrink-0 px-2 text-text-subtle" data-testid="admin-unlock-undone">Undone</span>;
  const undo = async () => {
    setState("busy");
    try {
      await api.put("/api/console-host/admin-unlock", { mode, expect });
      setState("done");
    } catch (e) {
      setState("idle");
      toast.error("Not undone", { description: e instanceof Error ? e.message : String(e) });
    }
  };
  if (state === "confirming") {
    return (
      <span className="flex min-w-0 flex-col gap-1 px-2 py-1" role="alertdialog" aria-label="Let your own Tailscale devices in without a passkey" data-testid="admin-unlock-undo-confirm">
        <span className="whitespace-normal text-text-2">{ADMIN_UNLOCK_RISK_TEXT}</span>
        <span className="flex gap-1">
          <button type="button" onClick={() => void undo()} data-testid="admin-unlock-undo-yes" className={LINK_BUTTON}>Skip the passkey on my devices</button>
          <button type="button" onClick={() => setState("idle")} data-testid="admin-unlock-undo-no" className={LINK_BUTTON}>Cancel</button>
        </span>
      </span>
    );
  }
  return (
    <button type="button" disabled={state === "busy"} onClick={() => (mode === "tailscale-device" ? setState("confirming") : void undo())} data-testid="admin-unlock-undo" className={LINK_BUTTON}>
      {state === "busy" ? <Loader2 className="size-3 animate-spin" /> : <Undo2 className="size-3" />} Undo
    </button>
  );
}

/** A task's code as a button: the task's quick view, as a task chip opens it. */
function TaskCodeButton({ code, project }: { code: string; project: string }) {
  const [target, setTarget] = useState<TaskTabTarget | null>(null);
  const [busy, setBusy] = useState(false);
  const anchorRef = useRef<HTMLElement | null>(null);

  const open = async () => {
    if (target) { setTarget(null); return; }
    setBusy(true);
    try {
      // A bare `#12` is the chat's own project's task; with no project (the Assistant) it must name one task only.
      const context = isAssistantProject(project) ? null : project || null;
      const found = (await lookupTasksByCode(code, context)) ?? [];
      if (found.length > 1) { toast.error(`Several projects have a task ${code}`); return; }
      const task = found[0];
      if (!task) { toast.error(`No task ${code} found`); return; }
      setTarget({ id: task.id, project: task.project, title: task.title, number: task.number });
    } finally {
      setBusy(false);
    }
  };

  return (
    <>
      <button
        type="button"
        ref={(el) => { anchorRef.current = el; }}
        onClick={(e) => { e.stopPropagation(); void open(); }}
        title={`Show task ${code}`}
        aria-haspopup="dialog"
        aria-expanded={!!target}
        data-ppm-tool-task={code}
        className={LINK_BUTTON}
      >
        {busy ? <Loader2 className="size-3.5 shrink-0 animate-spin" /> : <ListTodo className="size-3.5 shrink-0" />}
        <span className="truncate font-mono text-[11.5px]">{code}</span>
      </button>
      {target && <TaskChipPeek key={target.id} target={target} anchorRef={anchorRef} onClose={() => setTarget(null)} />}
    </>
  );
}

/** Opens a spec: its chat, with the spec beside it. */
function OpenSpecButton({ spec, project }: { spec: NonNullable<PpmToolSummary["spec"]>; project: string }) {
  const [busy, setBusy] = useState(false);
  const target = spec.project ?? (isAssistantProject(project) ? null : project || null);
  if (!target) return null;
  const open = async () => {
    setBusy(true);
    try {
      const view = await specsApi.get(target, spec.slug);
      if (!view.sessionId) { toast.error("This spec has no chat yet"); return; }
      await openSpecChat(target, view.sessionId, view.title, undefined, { showSpec: true });
    } catch (e) {
      toast.error("Could not open the spec", { description: e instanceof Error ? e.message : String(e) });
    } finally {
      setBusy(false);
    }
  };
  return (
    <button type="button" disabled={busy} onClick={(e) => { e.stopPropagation(); void open(); }} title={`Open spec ${spec.slug}`} data-ppm-tool-spec={spec.slug} className={LINK_BUTTON}>
      {busy ? <Loader2 className="size-3.5 shrink-0 animate-spin" /> : <ClipboardList className="size-3.5 shrink-0" />}
      <span className="truncate text-[11.5px]">Spec</span>
    </button>
  );
}

/** Opens the journal page a call wrote or read. */
function OpenJournalButton({ project, day }: { project: string; day: string }) {
  return (
    <button
      type="button"
      onClick={(e) => { e.stopPropagation(); openJournal({ project, day }); }}
      title={`Open the journal for ${day}`}
      data-ppm-tool-journal={day}
      className={LINK_BUTTON}
    >
      <BookOpen className="size-3.5 shrink-0" />
      <span className="truncate text-[11.5px]">Journal</span>
    </button>
  );
}

/** Opens the chat a call named, in its own project when the tool said which. */
function OpenChatButton({ session, project, chatProviderId }: {
  session: NonNullable<PpmToolSummary["session"]>;
  project: string;
  chatProviderId?: string;
}) {
  const known = useKnownSession(session.sessionId);
  // A call from the PPM Assistant names other projects; with none named, the chat is not opened in the Assistant's.
  const target = session.project ?? (isAssistantProject(project) ? null : project || null);
  if (!target) return null;
  const providerId = session.providerId ?? known.providerId ?? chatProviderId ?? "";
  return (
    <button
      type="button"
      onClick={(e) => {
        e.stopPropagation();
        void openLinkedSession({ projectName: target, providerId, sessionId: session.sessionId, title: known.title, turnId: session.turnId });
      }}
      title={`Open ${known.title ?? "the chat"}`}
      data-ppm-tool-open-chat={session.sessionId}
      className={LINK_BUTTON}
    >
      Open chat
    </button>
  );
}
