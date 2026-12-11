import type { McpSignInChat } from "../../shared/assistant-cards.ts";
import { mcpSignInChats } from "../../shared/mcp-sign-in-card.ts";
import type { McpServerState } from "../mcp-oauth/mcp-oauth-redirect.ts";
import type { CardRow } from "./assistant-cards-db.ts";

/**
 * Closes the MCP sign-in cards that no longer ask for anything: the server was taken out of the
 * configuration the chat's project sees, or it works again (signed in from a terminal, which PPM's
 * own sign-in hook never hears of).
 *
 * A sign-in card is otherwise closed only by a sign-in finished in PPM, so a server moved from the
 * user's configuration to one project's left a card in every other project's chats that nothing
 * could close short of a restart. The configuration is the authority: each project a card names is
 * asked once per sweep (`mcpStatusProbe`, cached). A card standing for several chats loses the ones
 * whose project no longer has the server and closes once none is left. A project that cannot be
 * asked leaves its chats on the card, never dropped by guess.
 */

export const MCP_NOT_CONFIGURED_NOTE = "No longer configured for the chat's project";
export const mcpWorksAgainNote = (server: string): string => `${server} works again`;

export interface McpSignInSweepDeps {
  /** The sign-in cards still open. */
  openSignInCards(): CardRow[];
  /** The folder a chat of `card` runs in; null when PPM no longer lists its project. */
  projectPathOf(chat: McpSignInChat, card: CardRow): string | null;
  /** The MCP servers a chat in `projectPath` would see. Throws when it cannot be asked. */
  serversIn(projectPath: string): Promise<McpServerState[]>;
  close(cardId: string, note: string): void;
  /** Keeps only `chats` on the card. */
  keepChats(cardId: string, chats: McpSignInChat[]): void;
}

type Verdict = "keep" | "not_configured" | "works";

function verdictFor(server: string, servers: McpServerState[] | null): Verdict {
  if (!servers) return "keep";
  const found = servers.find((s) => s.name === server);
  if (!found || found.status === "disabled") return "not_configured";
  if (found.status === "connected") return "works";
  return "keep";
}

/** How many cards it closed and how many it trimmed. */
export async function sweepMcpSignInCards(deps: McpSignInSweepDeps): Promise<{ closed: number; trimmed: number }> {
  const cards = deps.openSignInCards().filter((row) => row.payload.mcpServer);
  // One question per project, however many cards and chats name it; null when it could not be asked.
  const asked = new Map<string, Promise<McpServerState[] | null>>();
  const serversIn = (path: string) => {
    let answer = asked.get(path);
    if (!answer) {
      answer = deps.serversIn(path).catch(() => null);
      asked.set(path, answer);
    }
    return answer;
  };

  let closed = 0;
  let trimmed = 0;
  for (const card of cards) {
    const server = card.payload.mcpServer!;
    const chats = mcpSignInChats(card);
    if (!chats.length) continue;
    const verdicts = await Promise.all(chats.map(async (chat): Promise<Verdict> => {
      const path = deps.projectPathOf(chat, card);
      if (!path) return "not_configured";
      return verdictFor(server, await serversIn(path));
    }));
    const kept = chats.filter((_, i) => verdicts[i] === "keep");
    if (kept.length === chats.length) continue;
    if (kept.length === 0) {
      deps.close(card.id, verdicts.includes("works") ? mcpWorksAgainNote(server) : MCP_NOT_CONFIGURED_NOTE);
      closed++;
    } else {
      deps.keepChats(card.id, kept);
      trimmed++;
    }
  }
  return { closed, trimmed };
}
