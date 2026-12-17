/**
 * Manager rules cards: a note (one muted line, the lines it quotes behind a disclosure) and a held
 * change waiting on the user, shown as every line it adds and removes in file order. When the
 * card's stored copy is the whole change, uncut (`rulesComplete`, decided by the server), Approve
 * acts on it. Otherwise the card reads the whole change from its layer and shows it, scrollable,
 * with Approve on it (`rules-change-review.tsx`); only when that cannot be read does the card send
 * the user to the screen where the change is decided. Revert is always offered: it keeps the rules
 * in force. The rules routes decide (a hash no longer waiting is refused); the card follows their event.
 */
import { Check, Layers, Loader2, MessageCircle, ScrollText, Settings, Undo2, Users } from "@/lib/icons";
import { openManagerChat } from "../open-manager-chat";
import { useChatJumpStore } from "@/stores/chat-jump-store";
import { Button } from "@/components/ui/button";
import { TEXT_BUTTON } from "@/lib/control-size";
import { decideChildRulesChange, decideGlossaryChange, decideRulesChange } from "@/lib/assistant-cards-api";
import { decideRulesLayer } from "@/components/org-rules/org-rules-api";
import type { OrgRuleScope } from "../../../../shared/org-rules";
import { CHILD_RULES_SCOPE, GLOSSARY_SCOPE, type AssistantCard } from "../../../../shared/assistant-cards";
import { CardButton, CardShell, cardTime } from "./card-shell";
import { useCardAction } from "./use-card-action";
import { useCardWindow } from "./card-window-context";
import { useCardReplyHost } from "./card-reply-host";
import { ChangeLine, type Change } from "./rules-change-line";
import { openRulesChangeScreen, RulesChangeFull, useRulesChangeReview, type LoadedRulesChange } from "./rules-change-review";
import { actCap } from "../waiting/waiting-inbox-model";

type Props = { card: AssistantCard; onCard?: (card: AssistantCard) => void };

/** The Rules screen of the agent org chart, for a note that points at it. Loaded on use like the settings above. */
const openOrgRulesFor = (project: string) => {
  void import("@/components/org-rules/open-org-rules").then(({ openOrgRules }) => openOrgRules({ project })).catch(() => {});
};

const DIFF_CLASS = "max-h-48 overflow-auto whitespace-pre-wrap break-words rounded-lg border border-border bg-panel-2 py-1 font-mono text-xs";

function Lines({ changes }: { changes: Change[] }) {
  if (!changes.length) return null;
  return (
    <pre className={DIFF_CLASS} data-card-diff="">
      {changes.map((c, i) => <ChangeLine key={i} change={c} />)}
    </pre>
  );
}

/** A note's lines: removed first, then added (a note quotes, it never asks for a decision). */
const noteChanges = (p: AssistantCard["payload"]): Change[] => [
  ...(p.removed ?? []).map((line) => ({ op: "remove" as const, line })),
  ...(p.added ?? []).map((line) => ({ op: "add" as const, line })),
];

/** A note about the team (an agent an AI created or changed without asking): each field as it was and as it is. */
function TeamFacts({ team }: { team: NonNullable<AssistantCard["payload"]["teamChange"]> }) {
  return (
    <ul className="pl-5" data-testid="team-note-facts">
      {team.facts.map((f, i) => (
        <li key={i}>
          <span className="text-text-3">{f.label}:</span> {f.from === null ? f.to : <>{f.from} <span className="text-text-3">→</span> {f.to}</>}
        </li>
      ))}
    </ul>
  );
}

export function RulesNoteCard({ card }: Props) {
  const changes = noteChanges(card.payload);
  const team = card.payload.teamChange;
  return (
    <div className="w-full px-1 text-xs text-text-subtle" data-assistant-card="rules_note" data-card-status={card.status} {...(team ? { "data-team-note": "" } : {})}>
      {/* The head reads like every other card's: kind and project on one line, the time at its end;
          what happened on its own line below, whole, never cut to fit beside them. */}
      <p className="flex min-w-0 items-center gap-1.5" data-note-head="">
        {team ? <Users className="size-3.5 shrink-0" /> : <ScrollText className="size-3.5 shrink-0" />}
        <span className="shrink-0 whitespace-nowrap font-medium">{team ? (team.heading ?? "Team changed") : "Rules updated"}</span>
        {card.projectName && (
          <span className="min-w-0 truncate rounded-full border border-border bg-panel-2 px-2 py-0.5 font-medium text-text-primary" data-note-project="">
            {card.projectName}
          </span>
        )}
        <time className="ml-auto shrink-0 pl-1 tabular-nums">{cardTime(card.createdAt)}</time>
      </p>
      <p className="break-words pl-5 pt-0.5 font-medium text-text-secondary" data-note-title="">{card.title}</p>
      {card.body && <p className="pl-5">{card.body}</p>}
      {team && <TeamFacts team={team} />}
      {team && (
        <div className="pl-5 pt-1">
          <Button
            variant="outline" className={TEXT_BUTTON} data-testid="team-note-open-chat"
            onClick={() => void openManagerChat({
              projectName: team.project, sessionId: team.agentSessionId,
              chat: { title: team.agentTitle, providerId: team.providerId ?? "claude" },
            })}
          >
            <MessageCircle className="size-3.5" />Open chat
          </Button>
        </div>
      )}
      {card.payload.openRules && (
        <div className="pl-5 pt-1">
          <Button variant="outline" className={TEXT_BUTTON} onClick={() => openOrgRulesFor(card.payload.openRules!.project)} data-testid="rules-note-open-rules">
            <Layers className="size-3.5" />Open rules
          </Button>
        </div>
      )}
      {changes.length > 0 && (
        <details className="pl-5">
          <summary className="cursor-pointer py-1">Show the lines</summary>
          <Lines changes={changes} />
        </details>
      )}
    </div>
  );
}

/** Where the change is decided when the card cannot show it whole: the button's words. */
const screenLabel = (card: AssistantCard) => (card.payload.rulesScope ? "Open in Rules" : "Open in Settings");

export function RulesChangeCard({ card, onCard, initialReview, onDecided }: Props & {
  /** The change already loaded (the `/rules-change/<id>` page), so the card does not ask again. */
  initialReview?: LoadedRulesChange | null;
  /** Called once Approve or Revert went through. */
  onDecided?: () => void;
}) {
  const { busy, error, run } = useCardAction(onCard);
  const windowCard = useCardWindow();
  const { replyTo } = useCardReplyHost();
  const hash = card.payload.rulesHash;
  const whole = card.payload.rulesComplete === true;
  const scope = card.payload.rulesScope;
  // The stored copy is not the whole change: read it whole from the layer while the card waits.
  const review = useRulesChangeReview(!whole && card.status === "open" && hash ? card.id : null, initialReview ?? null);
  const fresh = review.data?.change ?? null;
  const shown = fresh?.waiting && (fresh.changes || fresh.proposed !== null) ? fresh : null;
  const canApprove = whole || shown !== null;
  const decide = (action: "approve" | "revert") => {
    if (!hash) return;
    // A layer other than a managed project's is decided through the org rules; the manager's own change through its project.
    // A held edit of a project file (glossary, child rules) is decided by that file through its project.
    const heldFile = scope?.kind === GLOSSARY_SCOPE ? decideGlossaryChange : scope?.kind === CHILD_RULES_SCOPE ? decideChildRulesChange : null;
    const work = heldFile
      ? card.projectName ? () => heldFile(card.projectName!, action, hash) : null
      : scope
      ? () => decideRulesLayer({ kind: scope.kind as OrgRuleScope["kind"], id: scope.id }, action, hash)
      : card.projectName ? () => decideRulesChange(card.projectName!, action, hash) : null;
    if (!work) return;
    void run(async () => {
      const result = await work();
      onDecided?.();
      return result;
    });
  };
  return (
    <CardShell
      card={card}
      look={{ label: "Rules change waiting", Icon: ScrollText, tone: "need" }}
      error={error}
      actions={(
        <>
          {canApprove || review.loading ? (
            <CardButton act="approve" keyHint={actCap("approve")} variant="primary" disabled={busy || !hash || !canApprove} onClick={() => decide("approve")}>
              {review.loading ? <Loader2 className="size-3.5 animate-spin" /> : <Check className="size-3.5" />}Approve change
            </CardButton>
          ) : (
            <CardButton variant="primary" onClick={() => openRulesChangeScreen(card)}>
              {scope ? <Layers className="size-3.5" /> : <Settings className="size-3.5" />}{screenLabel(card)}
            </CardButton>
          )}
          {/* In the inbox the change can also be sent back: the words go to the card's chat and the rules stay as they are. */}
          {windowCard && (
            <CardButton act="changes" keyHint={actCap("changes")} disabled={!card.sessionId} onClick={() => replyTo(card)}>
              <MessageCircle className="size-3.5" />Ask for changes
            </CardButton>
          )}
          <CardButton act="decline" keyHint={actCap("decline")} variant="danger" disabled={busy || !hash} onClick={() => decide("revert")}>
            <Undo2 className="size-3.5" />Revert
          </CardButton>
        </>
      )}
      secondary={canApprove && !whole ? (
        <CardButton secondary onClick={() => openRulesChangeScreen(card)}>
          {scope ? <Layers className="size-3.5" /> : <Settings className="size-3.5" />}{screenLabel(card)}
        </CardButton>
      ) : undefined}
    >
      {!windowCard && <h4 className="text-sm font-semibold">{card.title}</h4>}
      {card.body && <p className="text-text-secondary">{card.body}</p>}
      {card.payload.sourceMessage && card.projectName && (
        <CardButton secondary onClick={() => {
          const source = card.payload.sourceMessage!;
          useChatJumpStore.getState().jump({ sessionId: source.sessionId, messageId: source.messageId, turnId: source.turnId });
          void openManagerChat({ projectName: source.project ?? card.projectName!, sessionId: source.sessionId,
            chat: { title: "Source instruction", providerId: source.providerId ?? "claude" } });
        }}>View source message</CardButton>
      )}
      {shown ? <RulesChangeFull change={shown} /> : <Lines changes={card.payload.changes ?? []} />}
      {!whole && card.status === "open" && !shown && (
        <p className="text-xs text-text-secondary" data-rules-incomplete="">
          {review.loading
            ? "Loading the whole change…"
            : review.error
            ? `The card shows part of the change and the rest could not be loaded (${review.error}). ${screenLabel(card)} to see it whole and decide.`
            : fresh && !fresh.waiting
            ? "This change is no longer waiting: it was decided, replaced or edited."
            : fresh?.baseChanged
            ? "The rules in force changed after this was proposed, so approving it would undo that change unseen. Revert it and have it proposed again."
            : fresh && !fresh.changes && fresh.proposed === null
            ? `The proposed file has no rule lines left: approving it would remove every rule. ${screenLabel(card)} to look at it.`
            : `The card shows part of the change. ${screenLabel(card)} to see it whole and decide.`}
        </p>
      )}
      <p className="text-xs text-text-secondary">The rules in force stay as they are until you choose.</p>
    </CardShell>
  );
}
