/**
 * A message another PPM session's AI sent into this chat. The person did not write it, so it is
 * drawn apart from their own bubbles — its own colours, on the left, headed with who sent it — and
 * offers only Copy and Copy turn link: there is nothing of the person's to edit or fork.
 *
 * Drawn from the message's own block: no request, and the same size on every render. The header
 * opens the sending session at the turn the message was sent from. {@link PeerBubble} is the same
 * frame for a message Claude Code itself carried, which names no chat to open.
 */
import type { ReactNode } from "react";
import { MessageSquare } from "@/lib/icons";
import { cn } from "@/lib/utils";
import type { ChatMessage } from "../../../types/chat";
import type { FromSessionReference } from "../../../shared/chat-from-session";
import type { AssistantProvenance } from "../../../shared/assistant-provenance";
import type { TurnReference } from "../../../shared/chat-turn-ref";
import { normalizeFromSessionTitle } from "../../../shared/chat-from-session";
import { openLinkedSession, providerLabel } from "@/lib/session-collab-client";
import { MarkdownContent } from "./message-markdown";
import { CollapsibleMessageBody } from "./collapsible-message-body";
import { MessageActionBar } from "./message-action-bar";
import { CopyTurnLinkButton } from "./copy-turn-link-button";
import { ProviderBadge } from "./provider-selector";
import { TurnRefChipRow } from "./turn-ref-chip";
import { useAssistantDisplayName } from "@/stores/assistant-name-store";

const STARTED_BY_TEXT: Record<AssistantProvenance["startedBy"], string> = {
  user_ppm: "started by you in PPM",
  user_telegram: "started by you on Telegram",
  ppm: "started by PPM on a report",
};

/** One line saying how the Assistant's turn behind this message started, as PPM recorded it. */
export function provenanceLine(p: AssistantProvenance, name = "PPM Assistant"): string {
  return `Asked by ${name} · ${STARTED_BY_TEXT[p.startedBy]}${p.untrusted ? " · other text in that turn" : ""}`;
}

/**
 * Who a message is from: the PPM Assistant by its name; another project's manager chat as
 * "<title> · manager of <project>"; a message PPM routed from another project with that project and how it
 * came; any other session by its title. `kind` is read as a plain string because the manager kind is newer than the
 * shared reference's type.
 */
export function fromSessionSenderName(from: { kind?: string; via?: string; title: string; projectName: string }, assistantName: string): string {
  if (from.kind === "assistant") return assistantName;
  if (from.kind === "manager") return `${from.title} · manager of ${from.projectName}`;
  // PPM took another project's message here (ppm/475): who wrote it, and that PPM or that manager passed it on.
  if (from.kind === "routed") {
    if (from.via === "auto") return `${from.title} · manager of ${from.projectName} · passed on by PPM`;
    if (from.via === "forward") return `${from.title} · manager of ${from.projectName} · passed on`;
    return `${from.title} · ${from.projectName}`;
  }
  return from.title;
}

export function FromSessionBubble({ from, provenance, text, plainContent, turnRefs, turn, timestamp, projectName, sessionId, providerId }: {
  from: FromSessionReference;
  /** How the PPM Assistant's turn that sent it started; only on its messages to a manager chat. */
  provenance?: AssistantProvenance | null;
  /** The message body without its blocks. */
  text: string;
  /** What Copy copies: the body as the receiving AI read it, blocks removed. */
  plainContent: string;
  turnRefs: TurnReference[] | null;
  turn?: Pick<ChatMessage, "turnId" | "clientId" | "sdkUuid">;
  timestamp: string;
  projectName?: string;
  sessionId?: string;
  providerId?: string;
}) {
  const provider = providerLabel(from.providerId);
  // The PPM Assistant is named as such; its session opens in the Assistant, never in a project.
  const assistantName = useAssistantDisplayName(from.kind === "assistant");
  const sender = fromSessionSenderName(from, assistantName);
  // `openLinkedSession` opens the chat in the project it names, so a manager of another project opens there.
  const openSender = () => void openLinkedSession({
    projectName: from.projectName,
    providerId: from.providerId,
    sessionId: from.sessionId,
    title: from.title,
    turnId: from.turnId,
  });

  return (
    <SenderFrame
      marker={{ "data-from-session": from.sessionId }}
      text={text}
      projectName={projectName}
      timestamp={timestamp}
      copyText={plainContent}
      actions={turn && projectName && sessionId && (providerId === "claude" || providerId === "codex") && (
        <CopyTurnLinkButton message={turn} projectName={projectName} sessionId={sessionId} providerId={providerId} />
      )}
      header={(
        <>
          <button
            type="button"
            onClick={openSender}
            title={from.kind === "assistant" ? "Open the PPM Assistant" : from.turnId ? `Open "${from.title}" at the turn that sent this` : `Open "${from.title}"`}
            className={cn(HEADER, "transition-colors can-hover:hover:bg-info/10")}
          >
            <SenderName name={sender} providerId={from.providerId} provider={provider} />
          </button>
          {provenance && (
            <p className="-mt-1 mb-1 text-xs text-text-subtle" data-provenance={provenance.startedBy}>
              {provenanceLine(provenance, assistantName)}
            </p>
          )}
          {turnRefs && turnRefs.length > 0 && <TurnRefChipRow refs={turnRefs} currentProject={projectName} />}
        </>
      )}
    />
  );
}

/**
 * A message another Claude Code session sent with its own `SendMessage`, outside PPM's session tools: PPM cannot tell
 * which chat that is, so the header opens nothing, and it says how the message came.
 */
export function PeerBubble({ peer, timestamp, projectName }: { peer: NonNullable<ChatMessage["peer"]>; timestamp: string; projectName?: string }) {
  return (
    <SenderFrame
      marker={{ "data-peer-message": "" }}
      text={peer.text}
      projectName={projectName}
      timestamp={timestamp}
      copyText={peer.text}
      header={(
        <div className={HEADER}>
          {/* No provider word: the label says it, and a phone has no room for both beside the name. */}
          <SenderName name={normalizeFromSessionTitle(peer.name)} providerId="claude" />
          <span className="shrink-0 opacity-80">via Claude Code</span>
        </div>
      )}
    />
  );
}

const HEADER = "-mx-1 flex min-h-11 w-[calc(100%+0.5rem)] min-w-0 items-center gap-1.5 rounded-md px-1 text-left text-xs text-info md:min-h-8";

function SenderName({ name, providerId, provider }: { name: string; providerId: string; provider?: string }) {
  return (
    <>
      <MessageSquare className="size-3.5 shrink-0" />
      <span className="shrink-0">From:</span>
      <span className="min-w-0 truncate font-semibold">{name}</span>
      <span className="shrink-0 opacity-70">·</span>
      <ProviderBadge providerId={providerId} />
      {provider && <span className="shrink-0 opacity-80">{provider}</span>}
    </>
  );
}

/** The frame both kinds of sender share: their colours, on the left, a header, the folding body and Copy. */
function SenderFrame({ marker, header, text, projectName, timestamp, copyText, actions }: {
  marker: Record<`data-${string}`, string>;
  header: ReactNode;
  text: string;
  projectName?: string;
  timestamp: string;
  copyText: string;
  actions?: ReactNode;
}) {
  return (
    <div className="flex flex-col items-start gap-1" {...marker}>
      <div
        style={{ borderRadius: "var(--rad) var(--rad) var(--rad) 4px" }}
        className="max-w-[85%] min-w-0 border border-info/30 bg-info/10 px-3 pb-2 text-sm text-text shadow-sm"
      >
        {header}
        {/* Folds like the person's own bubble; the header above stays visible. Raw HTML off:
            the text was written by another session's AI. */}
        {text && (
          <CollapsibleMessageBody
            watch={text}
            className="min-w-0 break-words select-text"
            toggleClassName="text-info/80 can-hover:hover:text-info"
          >
            <MarkdownContent content={text} projectName={projectName} rawHtml={false} />
          </CollapsibleMessageBody>
        )}
      </div>
      <MessageActionBar timestamp={timestamp} content={copyText}>
        {actions}
      </MessageActionBar>
    </div>
  );
}
