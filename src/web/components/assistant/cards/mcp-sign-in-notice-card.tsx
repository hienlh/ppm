/**
 * A chat's call to an MCP server was refused for want of a sign-in. Signing in never waits on the
 * user, so this only tells: which server, which chats ran into it, and where to sign in when they
 * need it (Settings, or the chat's sign-in bar). Dismiss takes it away; nothing else is asked.
 */
import { ExternalLink, KeyRound, X } from "@/lib/icons";
import { dismissAssistantCard } from "@/lib/assistant-cards-api";
import { escapeHiddenCharacters } from "../../../../shared/reveal-hidden-characters";
import type { AssistantCard } from "../../../../shared/assistant-cards";
import { mcpSignInChats } from "../../../../shared/mcp-sign-in-card";
import { CardButton, CardShell } from "./card-shell";
import { openCardManagerChat, useCardAction } from "./use-card-action";

type Props = { card: AssistantCard; onCard?: (card: AssistantCard) => void };

/** How many chats the card names before "and N more". */
const CHATS_SHOWN = 3;

export function McpSignInNoticeCard({ card, onCard }: Props) {
  const { busy, error, run } = useCardAction(onCard);
  const server = card.payload.mcpServer ?? "An MCP server";
  const chats = mcpSignInChats(card);
  const open = card.status === "open";
  return (
    <CardShell
      card={card}
      look={{ label: "Needs a sign-in", Icon: KeyRound, tone: "info" }}
      error={error}
      actions={(
        <CardButton title="Open the chat" onClick={() => openCardManagerChat(card)} disabled={!card.sessionId}>
          <ExternalLink className="size-3.5" />Open chat
        </CardButton>
      )}
      secondary={open ? (
        <CardButton variant="ghost" secondary disabled={busy} onClick={() => void run(() => dismissAssistantCard(card.id, card.payload.rev ?? 0))}>
          <X className="size-3.5" />Dismiss
        </CardButton>
      ) : undefined}
    >
      <p className="text-[13px] text-text-secondary" data-card-mcp-server={server}>
        A call to <b className="font-semibold text-text-primary">{escapeHiddenCharacters(server)}</b> was refused: it is not signed in.
      </p>
      {chats.length > 0 && (
        <ul className="text-xs text-text-subtle" data-card-mcp-chats="">
          {chats.slice(0, CHATS_SHOWN).map((c) => (
            <li key={c.sessionId}>
              Chat <span className="text-text-secondary">“{escapeHiddenCharacters(c.title || c.sessionId.slice(0, 8))}”</span>
              {c.projectName ? <> in {escapeHiddenCharacters(c.projectName)}</> : null}
            </li>
          ))}
          {chats.length > CHATS_SHOWN && <li>…and {chats.length - CHATS_SHOWN} more</li>}
        </ul>
      )}
      <p className="text-xs text-text-subtle">Nothing waits on you: sign in from Settings or the chat's sign-in bar when you need it.</p>
    </CardShell>
  );
}
