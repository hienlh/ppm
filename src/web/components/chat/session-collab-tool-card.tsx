/**
 * The card for the `ppm-sessions` tools: which session was created or messaged, whether the AI is
 * still waiting for it to answer (with Stop waiting, which lets the chat go on), the answer once it
 * came or why none did, a hand-off nobody waits on as "sent · awaiting reply", and an Open button
 * that takes the user to that session. `session_status` lists each session it asked about.
 */
import { useEffect, useState, type ReactNode } from "react";
import { CheckCircle2, MessageSquare, Search, UserPlus } from "@/lib/icons";
import type { ToolStatus } from "@/lib/tool-status";
import { ToolLine, statusWord } from "./tool-line";
import { CardChevron, CardStatusIcon, useClaudeCodeLook } from "./classic/status";
import { TEXT_CONTROL_HEIGHT } from "@/lib/control-size";
import { cn } from "@/lib/utils";
import { useSessionListStore } from "@/stores/session-list-store";
import { useProjectRef } from "@/stores/session-list-sync-triggers";
import { openLinkedSession, providerLabel, stopWaiting } from "@/lib/session-collab-client";
import {
  routedToText, sentAwaitingReply, sessionCollabCardState, sessionCollabToolResult, sessionStatusText, stoppedCallText, waitEndedText,
  withLiveStatus, type SessionCollabToolCall,
} from "@/lib/session-collab-tool-call";
import { useLinkedSessionStatus } from "@/hooks/use-linked-sessions";
import { useChatLookup } from "@/hooks/use-chat-lookup";
import { tabToolResultText } from "@/lib/tab-tool-call";
import type { SessionStatus } from "../../../shared/session-collab";
import { isAssistantProject } from "../../../shared/assistant-project";
import { MarkdownContent } from "./message-markdown";
import { ProviderBadge } from "./provider-selector";
import { SendTarget } from "./session-collab-send-target";
import { useAgentSessionContext } from "./agent-session-context";
import { useIsMobile } from "@/hooks/use-is-mobile";
import { modelDisplayName } from "@/lib/model-display-name";

/** A session's title and provider as the session list knows them, for a target named by id only. */
export function useKnownSession(sessionId: string | undefined): { title?: string; providerId?: string } {
  return useSessionListStore((s) => {
    if (!sessionId) return EMPTY;
    for (const entry of Object.values(s.byProject)) {
      const hit = entry.sessions.find((x) => x.id === sessionId);
      if (hit) return hit;
    }
    return EMPTY;
  });
}
const EMPTY: { title?: string; providerId?: string } = {};

/** Why Open session is off, by where the chat lookup stands. */
const OPEN_BLOCKED = {
  idle: "PPM does not know which project this chat is in, so it cannot be opened.",
  loading: "Looking up which project this chat is in…",
  unknown: "PPM does not list this chat (no recent activity, or its project is not registered), so it cannot be opened.",
  failed: "Could not look this chat up, so it cannot be opened. Reloading the page tries again.",
} as const;

export function SessionCollabToolCard({ call, toolUseId, output, isError, done, status, below, projectName }: {
  call: SessionCollabToolCall;
  toolUseId?: string;
  output?: string;
  isError: boolean;
  done: boolean;
  status: ToolStatus;
  below?: ReactNode;
  projectName?: string;
}) {
  const [expanded, setExpanded] = useState(false);
  const classic = useClaudeCodeLook();
  const isMobile = useIsMobile();
  const chat = useAgentSessionContext();
  const project = chat?.projectName || projectName || "";
  const result = output === undefined || isError ? null : sessionCollabToolResult(output);
  const rawText = output === undefined ? "" : tabToolResultText(output);

  // A send about another project that PPM took to that project's manager (ppm/475), read even when it was refused.
  const routedTo = output === undefined ? undefined : sessionCollabToolResult(output)?.routedTo;
  const routedProject = routedTo?.project ?? (call.tool === "send_to_session" && !call.sessionId ? call.forProject : undefined);
  const targetId = call.tool === "create_session" ? result?.sessionId : call.tool === "send_to_session" && !routedProject ? call.sessionId : undefined;
  const known = useKnownSession(targetId);
  // The Assistant has no project to look a chat up in, and a call still waiting has answered nothing that names one:
  // ask PPM which project, provider and title the id belongs to. In a project's own chat the list above already knows.
  const inAssistant = isAssistantProject(project);
  const lookup = useChatLookup(targetId, !!targetId && !result?.project && (inAssistant || !known.title));
  const found = lookup.state === "found" ? lookup.chat : undefined;
  const title = routedProject ? `${routedProject}'s manager` : result?.title ?? known.title ?? found?.title ?? (call.tool === "create_session" ? call.title : undefined);
  const providerId = result?.providerId ?? known.providerId ?? found?.providerId ?? (call.tool === "create_session" ? call.provider : undefined) ?? chat?.providerId;
  // A create shows the model and effort the new chat was given, so a pick made at creation is seen without a separate card.
  // The model goes by its short name ("Opus 5.5", not "claude-opus-5-5"): the raw id is what got cut to "cla…" on the line.
  const pickModel = call.tool === "create_session" ? result?.model ?? call.model : undefined;
  const pick = call.tool === "create_session"
    ? [pickModel ? modelDisplayName(pickModel) : undefined, result?.effort ?? call.effort].filter((v): v is string => !!v).join(" · ")
    : "";
  const kind = call.tool === "create_session" && (providerId === "codex" || result?.routed) ? result?.kind ?? call.kind : undefined;
  const state = sessionCollabCardState(call, { done, isError, hasOutput: output !== undefined });
  const waiting = state === "waiting";
  const stopped = state === "stopped";
  const stoppedWait = stopped && call.tool !== "session_status" && call.wait;
  const reply = result?.reply;
  const sent = sentAwaitingReply(call, result);
  const interrupted = reply && !reply.replied && reply.reason === "interrupted";

  const role = call.tool === "create_session" ? call.role : undefined;
  const verb = call.tool === "create_session" ? (role ? "Created agent" : "Created") : call.tool === "send_to_session" ? (routedProject ? "Routed to" : "Message to") : "Session status";
  const Icon = call.tool === "create_session" ? UserPlus : call.tool === "send_to_session" ? MessageSquare : Search;
  // The PPM Assistant's calls reach other projects: the server names the target's project, and a
  // target with none named is never opened in the Assistant's own.
  const targetProject = result?.project ?? found?.projectName ?? (inAssistant ? null : project || null);
  const open = (sessionId: string, provider: string | undefined, name?: string, turnId?: string) => {
    if (targetProject) void openLinkedSession({ projectName: targetProject, providerId: provider ?? "", sessionId, title: name, turnId });
  };
  // Open is offered only once the chat's project is known; until then (or when it never is) the button says why, never nothing.
  const openBlocked = targetId && !targetProject ? OPEN_BLOCKED[lookup.state === "found" ? "unknown" : lookup.state] : undefined;
  // A target the session list has not loaded yet has no title to show: ask the store for its project's list.
  const targetRef = useProjectRef(targetId && !title && !inAssistant ? targetProject ?? undefined : undefined);
  useEffect(() => { if (targetRef) void useSessionListStore.getState().ensure(targetRef); }, [targetRef]);
  // A message still out (waiting for the reply, or handed to the tool): who it went to and what it said.
  const targetLine = call.tool === "send_to_session" && (waiting || state === "running") && !!call.message;

  const lineMeta = [
    sent ? <span key="sent" className="max-md:hidden" data-collab-sent="">sent · awaiting reply</span> : null,
    reply?.replied ? <span key="replied" className="text-success max-md:hidden">replied</span> : null,
    interrupted ? <span key="waiting" className="max-md:hidden">stopped waiting</span> : null,
    reply && !reply.replied && !interrupted ? <span key="none" className="text-warning-ink max-md:hidden">no reply</span> : null,
    stopped ? <span key="stopped" className="max-md:hidden">{stoppedWait ? "wait cancelled" : "Stopped"}</span> : null,
  ].filter(Boolean);
  // "Sent · awaiting reply" sits beside the title from md up and only under it on a phone: counting it on a wide screen
  // drew an empty block under the line that pushed the row off its centre.
  const sentUnder = sent && isMobile;
  const hasUnder = targetLine || !!openBlocked || waiting || sentUnder || !!result?.routed || (isError && !!rawText) || (!!reply && !reply.replied) || stopped || !!reply?.replied;

  // What stays in sight under the header whether or not the card is open.
  const under = hasUnder && (
    <div className={classic ? "space-y-2 px-2.5 pb-2" : "tl-below"}>
      {targetLine && call.tool === "send_to_session" && (
        <SendTarget
          title={title ?? (lookup.state === "loading" ? "Looking up this chat…" : targetId ? `Chat ${targetId.slice(0, 8)}` : "Chat")}
          project={routedProject ? null : targetProject}
          message={call.message}
          onOpen={targetId && targetProject ? () => open(targetId, providerId, title) : undefined}
        />
      )}
      {openBlocked && <p className="text-text-subtle" data-collab-open-blocked={lookup.state}>{openBlocked}</p>}
      {waiting && (
        <WaitingLine
          // A create's new session is not known until it answers: Stop waiting then ends every wait of this chat.
          onStop={chat?.sessionId && project ? () => stopWaiting(project, chat.sessionId, call.tool === "send_to_session" ? call.sessionId : undefined) : undefined}
        />
      )}
      {sentUnder && <p className="text-text-subtle">Sent · awaiting reply. Its answer comes in as a message.</p>}
      {result?.routed && (
        <p className="text-warning break-words select-text" data-collab-routed="">Asked for on Codex, started on Claude: the Codex week is down to its reserve for images, video and scripts. {result.routed.reason}</p>
      )}
      {routedTo && (
        <p className={`break-words select-text ${routedTo.state === "delivered" ? "text-text-subtle" : "text-warning"}`} data-collab-routed-to={routedTo.state}>
          {routedToText(routedTo)}
        </p>
      )}
      {isError && rawText && !routedTo && <p className="text-error whitespace-pre-wrap break-words select-text">{rawText}</p>}
      {reply && !reply.replied && <p className="text-text-subtle" data-collab-no-reply={reply.reason}>{waitEndedText(reply)}</p>}
      {stopped && (
        <p className="text-text-subtle" {...(stoppedWait ? { "data-collab-no-reply": "cancelled" } : { "data-collab-no-result": "" })}>
          {stoppedCallText(call)}
        </p>
      )}
      {reply?.replied && (
        <ReplyBlock text={reply.text} projectName={project}
          onOpen={targetId && targetProject ? () => open(targetId, providerId, title, reply.turnId) : undefined} />
      )}
    </div>
  );
  const details = (
    <>
      {role && (
        <p className="text-text-subtle" data-collab-role="">
          Agent role: <span className="text-text">{role.title}</span>{role.department ? ` · ${role.department}` : ""}
          {result && !result.agent && " · not made an agent"}
        </p>
      )}
      {call.tool === "create_session" && call.task && <Excerpt label="Task" text={call.task} />}
      {role?.rules && <Excerpt label="Rules" text={role.rules} />}
      {result?.note && <p className="text-warning whitespace-pre-wrap break-words" data-collab-note="">{result.note}</p>}
      {call.tool === "send_to_session" && call.message && <Excerpt label="Message" text={call.message} />}
      {result?.status && call.tool !== "session_status" && <StatusLine status={result.status} />}
      {result?.sessions?.map((s) => (
        <StatusLine key={s.sessionId} status={s} onOpen={targetProject ? () => open(s.sessionId, s.providerId, s.title) : undefined} />
      ))}
      {!result && !isError && rawText && <pre className="max-h-60 overflow-auto whitespace-pre-wrap break-words font-mono text-text-subtle">{rawText}</pre>}
    </>
  );

  if (classic) {
    const card = (
      <div data-tool-ref={toolUseId} data-tool-status={status} data-session-collab-card={call.tool} className="rounded-[11px] border border-info/30 overflow-hidden text-xs bg-panel">
        <div className="flex items-center min-w-0">
          <button
            type="button"
            onClick={() => setExpanded(!expanded)}
            aria-expanded={expanded}
            className="flex items-center gap-2.5 px-2.5 py-2 flex-1 min-w-0 text-left can-hover:hover:bg-panel-2/40 transition-colors"
          >
            <span className="inline-flex items-center justify-center size-6 rounded-[7px] shrink-0 bg-info/15 text-info">
              <Icon className="size-3.5" />
            </span>
            <span className="flex min-w-0 items-center gap-1.5 text-text font-medium">
              <span className="shrink-0">{verb}</span>
              {call.tool !== "session_status" && title && <span className="min-w-0 truncate text-text-subtle">{title}</span>}
              {call.tool !== "session_status" && providerId && <ProviderBadge providerId={providerId} />}
              {pick && <span data-collab-pick="" className="shrink-0 truncate text-[10px] text-text-subtle">{pick}</span>}
              {kind && (
                <span data-collab-kind={kind} className="shrink-0 rounded-full border border-border px-1.5 text-[10px] leading-4 text-text-subtle">{kind}</span>
              )}
              {call.tool === "session_status" && result?.sessions && (
                <span className="text-text-subtle">· {result.sessions.length} {result.sessions.length === 1 ? "session" : "sessions"}</span>
              )}
            </span>
            <span className="ml-auto flex items-center gap-2 shrink-0">
              {/* Below md the header has no room for a label beside the title and badge (it ran over
                  the badge): each state says itself in the line under the header there instead. */}
              {sent && <span className="text-[10px] text-text-subtle max-md:hidden" data-collab-sent="">sent · awaiting reply</span>}
              {reply?.replied && <span className="text-[10px] text-success max-md:hidden">replied</span>}
              {interrupted && <span className="text-[10px] text-text-subtle max-md:hidden">stopped waiting</span>}
              {reply && !reply.replied && !interrupted && <span className="text-[10px] text-warning max-md:hidden">no reply</span>}
              {(stopped || status === "stopped" || status === "no-result") && (
                <span className="text-[10px] text-warning max-md:hidden">{stoppedWait ? "wait cancelled" : statusWord(status) ?? "Stopped"}</span>
              )}
              {stopped ? <CardStatusIcon status="stopped" />
                : status !== "error" && (sent || interrupted) ? <CheckCircle2 className="size-3.5 text-text-3" />
                  : <CardStatusIcon status={status} />}
              <CardChevron open={expanded} />
            </span>
          </button>
          {targetId && (
            <button
              type="button"
              onClick={() => open(targetId, providerId, title)}
              disabled={!!openBlocked}
              title={openBlocked ?? `Open ${title ?? "the session"}`}
              className={cn("shrink-0 mr-1 px-2.5 rounded-md text-primary font-medium can-hover:hover:bg-accent-wash transition-colors disabled:opacity-50 disabled:cursor-default disabled:hover:bg-transparent", TEXT_CONTROL_HEIGHT)}
            >
              Open session
            </button>
          )}
        </div>
        {under}
        {expanded && <div className="px-2.5 pb-2 space-y-1.5 select-text">{details}</div>}
      </div>
    );
    return below ? <div>{card}{below}</div> : card;
  }

  return (
    <ToolLine
      icon={Icon}
      name={
        <>
          {verb}{" "}
          {call.tool !== "session_status" && title && <span>{title} </span>}
          {call.tool !== "session_status" && providerId && <ProviderBadge providerId={providerId} size="sm" className="tl-badge" />}
          {pick && <span data-collab-pick="" className="tl-quiet"> {pick}</span>}
          {kind && (
            <span data-collab-kind={kind} className="tl-chip">{kind}</span>
          )}
          {call.tool === "session_status" && result?.sessions && (
            <>· {result.sessions.length} {result.sessions.length === 1 ? "session" : "sessions"}</>
          )}
        </>
      }
      meta={lineMeta.length > 0 ? lineMeta : undefined}
      status={status}
      open={expanded}
      onToggle={() => setExpanded(!expanded)}
      toolUseId={toolUseId}
      attrs={{ "data-session-collab-card": call.tool }}
      actions={targetId ? (
        <button type="button" onClick={() => open(targetId, providerId, title)} disabled={!!openBlocked} title={openBlocked ?? `Open ${title ?? "the session"}`} className="tl-act">
          Open session
        </button>
      ) : undefined}
      below={under || below ? <>{under}{below && <div className="tl-mark">{below}</div>}</> : undefined}
    >
      <div className="tl-section space-y-1.5">{details}</div>
    </ToolLine>
  );
}

/**
 * A wait in flight: the chat reads nothing else until it ends, so the user can let it go on. Any
 * message sent to the chat ends the wait too; the other session keeps working either way.
 */
function WaitingLine({ onStop }: { onStop?: () => Promise<number> }) {
  const [busy, setBusy] = useState(false);
  const [notice, setNotice] = useState<string | null>(null);
  const stop = async () => {
    if (!onStop || busy) return;
    setBusy(true);
    setNotice(null);
    try {
      // Once a wait ended, the call's answer replaces this line; 0 means there was none to end yet
      // (the call is still behind a card PPM asked the user first) or it was already over.
      if ((await onStop()) === 0) setNotice("Nothing to stop yet: the call is still waiting for a card to be answered.");
    } catch {
      setNotice("Could not stop the wait; try again.");
    } finally {
      setBusy(false);
    }
  };
  return (
    <div className="flex items-center gap-2">
      <p className="flex-1 min-w-0 text-text-subtle" data-collab-waiting="">
        {notice ?? "Waiting for its reply. A message to this chat also ends the wait."}
      </p>
      {onStop && (
        <button
          type="button"
          onClick={() => void stop()}
          disabled={busy}
          className={cn("shrink-0 px-2.5 rounded-md border border-border text-text font-medium can-hover:hover:bg-panel-2 disabled:opacity-60 transition-colors", TEXT_CONTROL_HEIGHT)}
        >
          Stop waiting
        </button>
      )}
    </div>
  );
}

/** The other session's answer: two lines until opened. */
function ReplyBlock({ text, projectName, onOpen }: { text: string; projectName: string; onOpen?: () => void }) {
  const [open, setOpen] = useState(false);
  return (
    <div className="rounded-md border border-border bg-background/60 px-2 py-1.5" data-collab-reply="">
      <div className={cn("text-text-secondary break-words select-text", !open && "line-clamp-2 max-h-11 overflow-hidden has-[:is(table,pre)]:[mask-image:linear-gradient(to_bottom,black_45%,transparent)]")}>
        <MarkdownContent content={text} projectName={projectName} rawHtml={false} />
      </div>
      <div className="mt-1 flex gap-3">
        <button type="button" onClick={() => setOpen(!open)} className={cn("text-primary/80 can-hover:hover:text-primary", TEXT_CONTROL_HEIGHT)}>
          {open ? "Show less" : "Show reply"}
        </button>
        {onOpen && (
          <button type="button" onClick={onOpen} className={cn("text-primary/80 can-hover:hover:text-primary", TEXT_CONTROL_HEIGHT)}>
            Open the turn that replied
          </button>
        )}
      </div>
    </div>
  );
}

function Excerpt({ label, text }: { label: string; text: string }) {
  return (
    <div>
      <p className="text-text-3">{label}</p>
      <p className="whitespace-pre-wrap break-words text-text-secondary line-clamp-6">{text}</p>
    </div>
  );
}

/** One session's line: what the tool reported, with its phase as the session is now. */
function StatusLine({ status: reported, onOpen }: { status: SessionStatus; onOpen?: () => void }) {
  const status = withLiveStatus(reported, useLinkedSessionStatus(reported.sessionId));
  const body = (
    <>
      <ProviderBadge providerId={status.providerId} />
      <span className="min-w-0 truncate font-medium text-text">{status.title}</span>
      <span className="shrink-0 text-text-subtle">· {sessionStatusText(status)}</span>
      {status.unreadReplies > 0 && <span className="shrink-0 text-info">· {status.unreadReplies} unread</span>}
    </>
  );
  if (!onOpen) {
    return <p className="flex min-w-0 items-center gap-1.5" title={providerLabel(status.providerId)}>{body}</p>;
  }
  return (
    <button type="button" onClick={onOpen} className="flex w-full min-w-0 items-center gap-1.5 rounded-md text-left can-hover:hover:bg-panel-2/40">
      {body}
    </button>
  );
}
