/**
 * `/team` on Telegram: the agent org chart as one message that edits itself, with no AI turn. View
 * only — nothing a button does writes anything.
 *
 * - The deck holds only where the user is (project filter, page, the member opened); every redraw
 *   reads the chart again (`buildOrgView`, what `GET /api/org` answers), so it never shows a member
 *   the chart no longer has.
 * - Every redraw mints the message's buttons as one new group and drops the last one, so a second
 *   press on an old keyboard is "no longer valid". Decks live in memory: after a restart a press
 *   says "send /team again".
 * - Edits go through the send queue with one key per message, so a burst of presses folds into the
 *   newest edit; the first message is sent with `ifMaybeSent: "drop"` — a second copy of a list
 *   that edits itself would only confuse which one is live.
 * - The command exists only while the agent org chart is switched on.
 */
import { buildOrgView, liveOrgViewEnv } from "../org/org-view.ts";
import { isOrgEnabled } from "../org/org-settings.ts";
import { escapeTelegramHtml, truncateText } from "../notification-format.ts";
import { createLogger } from "../logger.ts";
import type { OrgView } from "../../shared/org.ts";
import type { InlineKeyboardButton } from "../telegram/telegram-types.ts";
import type { BridgeAction, TeamPress } from "./assistant-telegram-actions.ts";
import type { ButtonCodes } from "./assistant-telegram-button-codes.ts";
import type { CardDetail } from "./assistant-telegram-card-kinds.ts";
import { chatLink, placeLink, type PlacedLink } from "./assistant-telegram-links.ts";
import { notificationLink } from "../notification-link.ts";
import { notificationPath } from "../notification-format.ts";
import { outcomeOf, sendMessageTask, type AssistantTelegramSendQueue } from "./assistant-telegram-send-queue.ts";
import { drawTeam, findTeamRow, type TeamDeckView } from "./assistant-telegram-team-draw.ts";
import { teamDetail } from "./assistant-telegram-team-facts.ts";
import { pageOf, teamProjectNames, teamRows, type TeamRow } from "./assistant-telegram-team-list.ts";

/** The links a deck draws: Open in PPM on the detail card, and each listed member's chat. */
interface DeckLinks {
  detail: PlacedLink | null;
  rows: Map<string, string>;
}

const log = createLogger("assistant-telegram");

/** Most decks held at once; the oldest goes first. */
export const MAX_TEAM_DECKS = 50;
export const TEAM_GONE_TOAST = "This list is no longer open — send /team again.";
export const TEAM_OFF_TEXT = "The team view is not available. Turn on the agent org chart in PPM first.";

export interface TeamDeps {
  queue: AssistantTelegramSendQueue;
  codes: ButtonCodes<BridgeAction>;
  /** Whether the agent org chart is on; tests pin it. */
  enabled?: () => boolean;
  /** The chart as `GET /api/org` answers it; tests hand in their own. */
  loadView?: () => Promise<OrgView>;
  /** The link that opens a chat of a project in PPM. */
  chatLink?: (project: string, providerId: string | null, sessionId: string) => Promise<string>;
  /** How much of a project's members may reach the phone, by the project's folder. */
  detail?: (projectPath: string) => CardDetail;
}

interface TeamDeck extends TeamDeckView {
  id: string;
  chatId: string;
  messageId: number | null;
  /** Pages the last drawing had, for the paging buttons. */
  pages: number;
  /** Bumped on every render, so its buttons get a group of their own. */
  seq: number;
}

const groupOf = (deck: TeamDeck): string => `team:${deck.id}:${deck.seq}`;

/** Edits the deck's message in place; a newer edit for the chat replaces one still waiting. */
export function editTeamMessage(queue: AssistantTelegramSendQueue, chatId: string, messageId: number, html: string, rows: InlineKeyboardButton[][]): void {
  let attempts = 0;
  queue.enqueue(chatId, {
    key: `team:${chatId}:${messageId}`, final: true, label: "team deck",
    run: async (client) => outcomeOf(await client.editMessageText(chatId, messageId, html, {
      final: true, replyMarkup: { inline_keyboard: rows },
    }), ++attempts),
  });
}

export class AssistantTelegramTeam {
  private readonly decks = new Map<string, TeamDeck>();
  /** The newest `/team` call per chat: an older one that finishes after it is dropped. */
  private readonly latestShow = new Map<string, number>();
  private showCount = 0;

  constructor(private readonly deps: TeamDeps) {}

  private enabled(): boolean {
    try { return (this.deps.enabled ?? isOrgEnabled)(); } catch { return false; }
  }

  private loadView(): Promise<OrgView> {
    return this.deps.loadView ? this.deps.loadView() : liveOrgViewEnv().then(buildOrgView);
  }

  /** `/team [project]`: a new deck, sent as a new message. */
  show(chatId: string, args: string, reply: (html: string) => void): void {
    this.showAsync(chatId, args, reply).catch((e) => {
      log.warn(`/team failed for chat ${chatId}: ${(e as Error).message}`);
      reply("⚠️ Something went wrong; see PPM's log.");
    });
  }

  private async showAsync(chatId: string, args: string, reply: (html: string) => void): Promise<void> {
    if (!this.enabled()) return reply(escapeTelegramHtml(TEAM_OFF_TEXT));
    const call = ++this.showCount;
    this.latestShow.set(chatId, call);
    const view = await this.loadView();
    if (this.latestShow.get(chatId) !== call) return;
    let projectName: string | null = null;
    const asked = args.trim();
    if (asked) {
      const names = teamProjectNames(view);
      projectName = names.find((n) => n.toLowerCase() === asked.toLowerCase()) ?? null;
      if (!projectName) {
        const list = names.map((n) => `<code>${escapeTelegramHtml(n)}</code>`).join(", ");
        return reply(`No project called "${escapeTelegramHtml(truncateText(asked, 60))}" has a team.${list ? ` Try: ${list}.` : ""}`);
      }
    }
    // One deck per chat: an older one's buttons would only hold codes the bot's other cards need.
    this.forgetChat(chatId);
    this.evictOldest();
    const deck: TeamDeck = { id: crypto.randomUUID().slice(0, 12), chatId, messageId: null, projectName, page: 0, detail: null, pages: 1, seq: 0 };
    this.decks.set(deck.id, deck);
    const links = await this.linksFor(deck, view);
    // A newer /team (or a disconnect) replaced this deck while the links were made.
    if (this.latestShow.get(chatId) !== call || this.decks.get(deck.id) !== deck) return;
    const { html, rows } = this.draw(deck, view, links);
    this.deps.queue.enqueue(chatId, sendMessageTask(this.deps.queue, chatId, { html, ...(rows.length ? { markup: { inline_keyboard: rows } } : {}) }, {
      label: "team deck", ifMaybeSent: "drop",
      onSent: (sent) => { deck.messageId = sent.message_id; },
      onDropped: () => { this.dropDeck(deck.id); },
    }));
  }

  /** The chat was disconnected, or asked for a new deck: its decks and their buttons go. */
  forgetChat(chatId: string): void {
    for (const deck of [...this.decks.values()]) if (deck.chatId === chatId) this.dropDeck(deck.id);
  }

  stop(): void {
    for (const id of [...this.decks.keys()]) this.dropDeck(id);
    this.latestShow.clear();
  }

  get size(): number {
    return this.decks.size;
  }

  private dropDeck(id: string): void {
    const deck = this.decks.get(id);
    if (!deck) return;
    this.decks.delete(id);
    this.deps.codes.dropGroup(groupOf(deck));
  }

  private evictOldest(): void {
    while (this.decks.size >= MAX_TEAM_DECKS) this.dropDeck(this.decks.keys().next().value!);
  }

  /** Acts on a deck button; the toast to show. */
  async press(chatId: string, press: TeamPress, group: string): Promise<string> {
    const deck = this.decks.get(press.ref);
    if (!deck || deck.chatId !== chatId) {
      this.deps.codes.dropGroup(group);
      return TEAM_GONE_TOAST;
    }
    if (press.op === "position") return `Page ${deck.page + 1} of ${deck.pages}`;
    if (group !== groupOf(deck)) return "This button is no longer valid.";
    if (!this.enabled()) {
      this.dropDeck(deck.id);
      return "The team view is turned off.";
    }
    let view: OrgView;
    try {
      view = await this.loadView();
    } catch (e) {
      // The buttons stay as they are: nothing was changed, and a press may be tried again.
      log.warn(`/team press ${press.op} in chat ${chatId}: could not read the chart: ${(e as Error).message}`);
      return "Could not read the team; see PPM's log.";
    }
    // The deck may have been replaced or forgotten while the chart was read.
    if (this.decks.get(deck.id) !== deck || group !== groupOf(deck)) return "This button is no longer valid.";
    // Spent now, so a second press on this keyboard that raced the first one is refused.
    this.deps.codes.dropGroup(group);
    try {
      const toast = this.act(deck, press, view);
      await this.redraw(deck, view);
      return toast;
    } catch (e) {
      log.warn(`/team press ${press.op} in chat ${chatId} failed: ${(e as Error).message}`);
      return "Something went wrong; see PPM's log.";
    }
  }

  private act(deck: TeamDeck, press: TeamPress, view: OrgView): string {
    switch (press.op) {
      case "prev":
      case "next": {
        const pages = pageOf(teamRows(view, deck.projectName), 0).pages;
        deck.page = (deck.page + (press.op === "prev" ? pages - 1 : 1)) % pages;
        deck.detail = null;
        return `Page ${deck.page + 1} of ${pages}`;
      }
      case "filter":
        deck.projectName = press.projectName ?? null;
        deck.page = 0;
        deck.detail = null;
        return deck.projectName ?? "All projects";
      case "open":
        if (press.sessionId && findTeamRow(view, press.sessionId)) {
          deck.detail = { sessionId: press.sessionId };
          return "Open";
        }
        deck.detail = null;
        return "That agent is no longer on the team.";
      case "back":
        deck.detail = null;
        return "Back";
      case "refresh":
        return "Refreshed";
      default:
        return "This button is no longer valid.";
    }
  }

  private async redraw(deck: TeamDeck, view: OrgView): Promise<void> {
    if (deck.messageId === null) return;
    const links = await this.linksFor(deck, view);
    // A newer deck (or a disconnect) replaced this one while the links were made.
    if (this.decks.get(deck.id) !== deck) return;
    const { html, rows } = this.draw(deck, view, links);
    editTeamMessage(this.deps.queue, deck.chatId, deck.messageId, html, rows);
  }

  /**
   * Open in PPM for the member the detail card shows; on the list, a link per member of the page,
   * each opening that agent's chat straight in PPM.
   */
  private async linksFor(deck: TeamDeck, view: OrgView): Promise<DeckLinks> {
    const make = this.deps.chatLink ?? chatLink;
    const urlOf = async (row: TeamRow): Promise<string | null> => {
      try {
        return await make(row.projectName, row.providerId, row.sessionId);
      } catch (e) {
        log.warn(`/team: no link for a member of ${row.projectName}: ${(e as Error).message}`);
        return null;
      }
    };
    const shown = deck.detail ? findTeamRow(view, deck.detail.sessionId) : null;
    if (shown) {
      const url = await urlOf(shown);
      return { detail: url ? placeLink(url) : null, rows: new Map() };
    }
    // PPM's address is looked up once per page, not per member: finding it may run the Tailscale CLI.
    const page = pageOf(teamRows(view, deck.projectName), deck.page).rows;
    let base: string | null = null;
    if (!this.deps.chatLink) {
      try { base = (await notificationLink({ path: "/", project: "", sessionId: "" })).replace(/\/+$/, ""); } catch (e) {
        log.warn(`/team: no PPM address for the member links: ${(e as Error).message}`);
        return { detail: null, rows: new Map() };
      }
    }
    const rows = new Map<string, string>();
    for (const row of page) {
      const url = base !== null
        ? `${base}${notificationPath({ project: row.projectName, sessionId: row.sessionId, ...(row.providerId ? { providerId: row.providerId } : {}) })}`
        : await urlOf(row);
      if (url) rows.set(row.sessionId, url);
    }
    return { detail: null, rows };
  }

  /** The deck's message as it stands, with a fresh group of buttons. */
  private draw(deck: TeamDeck, view: OrgView, links: DeckLinks): { html: string; rows: InlineKeyboardButton[][] } {
    this.deps.codes.dropGroup(groupOf(deck));
    deck.seq++;
    const group = groupOf(deck);
    const detailOf = (projectName: string): CardDetail => {
      const path = view.projects.find((p) => p.name === projectName)?.path;
      if (!path) return "title";
      try { return (this.deps.detail ?? teamDetail)(path); } catch { return "title"; }
    };
    const drawn = drawTeam(deck, { view, detailOf, link: links.detail, rowLinks: links.rows }, (text, press) =>
      ({ text, callback_data: this.deps.codes.mint(deck.chatId, group, { kind: "team", ref: deck.id, ...press }) }));
    deck.page = drawn.view.page;
    deck.detail = drawn.view.detail;
    deck.pages = pageOf(teamRows(view, deck.projectName), deck.page).pages;
    return { html: drawn.html, rows: drawn.rows };
  }
}
