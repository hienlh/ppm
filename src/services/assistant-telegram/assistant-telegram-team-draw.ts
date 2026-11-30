/**
 * What a `/team` deck's message shows and the buttons under it. The caller hands in `key`, which
 * mints a button's code; this file only decides what is on screen.
 *
 * - list: the members of the chart in chart order (indented under who they report to), ten to a
 *   page, with a button per member, paging, the project filter and Refresh. Each member's name is a
 *   link that opens its chat straight in PPM, when PPM has a public https address to link to.
 * - detail: one member — who it reports to, its department, what it is working on, its schedules
 *   and rule lines — with Open in PPM, Back and Refresh.
 *
 * A project set to Telegram detail "title" shows an agent's name and state and where it sits in
 * the chart; never a chat title, a task or a schedule. Every string a person or an AI wrote goes
 * through `cleanTelegramText` before a tag is put around it.
 */
import type { OrgChatState, OrgView } from "../../shared/org.ts";
import { escapeTelegramHtml, truncateText } from "../notification-format.ts";
import { redactForTelegram } from "../telegram/telegram-html-format.ts";
import type { InlineKeyboardButton } from "../telegram/telegram-types.ts";
import type { TeamPress } from "./assistant-telegram-actions.ts";
import { cleanTelegramText, type CardDetail } from "./assistant-telegram-card-kinds.ts";
import { isPublicHttpsUrl, type PlacedLink } from "./assistant-telegram-links.ts";
import { orgRuleLineCount } from "./assistant-telegram-team-facts.ts";
import { pageOf, TEAM_PAGE_SIZE, teamProjectNames, teamRows, type TeamRow } from "./assistant-telegram-team-list.ts";
import { inRows } from "./assistant-telegram-task-card.ts";
import { buttonText } from "./assistant-telegram-task-common.ts";

export type TeamKeyMaker = (text: string, press: Omit<TeamPress, "kind" | "ref">) => InlineKeyboardButton;

/** What a deck is looking at; `page` and the filter survive a refresh. */
export interface TeamDeckView {
  projectName: string | null;
  page: number;
  detail: { sessionId: string } | null;
}

export interface TeamDrawContext {
  view: OrgView;
  /** How much of a project's members may reach the phone. */
  detailOf(projectName: string): CardDetail;
  /** The link that opens the member in PPM, for the detail card (null when none was made). */
  link: PlacedLink | null;
  /** The chat links of the list's members, by session id; only public https links are drawn. */
  rowLinks?: ReadonlyMap<string, string>;
  /** A note above the card ("That agent is no longer on the team."). */
  note?: string;
}

const STATE_ICON: Record<OrgChatState, string> = { working: "🟢", needs: "🔴", idle: "⚪" };
const STATE_WORD: Record<OrgChatState, string> = { working: "working", needs: "needs you", idle: "idle" };
const LEGEND = "🟢 working · 🔴 needs you · ⚪ idle";
const FILTER_PROJECTS_MAX = 11;
const ROLE_MAX = 40;
const CHAT_TITLE_MAX = 50;

/** The member the deck's detail card names, if it is still on the team. */
export function findTeamRow(view: OrgView, sessionId: string): TeamRow | null {
  return teamRows(view, null).find((r) => r.sessionId === sessionId) ?? null;
}

export function drawTeam(deck: TeamDeckView, ctx: TeamDrawContext, key: TeamKeyMaker): { html: string; rows: InlineKeyboardButton[][]; view: TeamDeckView } {
  const counter = { hidden: 0 };
  // Redacted before it is cut: a cut through a secret leaves a prefix no pattern recognises.
  const clean = (text: string, max: number) => cleanTelegramText(truncateText(redactForTelegram(text).replace(/\s+/g, " "), max), counter);
  if (deck.detail) {
    const row = findTeamRow(ctx.view, deck.detail.sessionId);
    if (row) return { ...detailCard(row, ctx, key, clean), view: deck };
    // The member left the team since the card was drawn: back to the list, with a word about it.
    deck = { ...deck, detail: null };
    ctx = { ...ctx, note: "That agent is no longer on the team." };
  }
  return { ...listCard(deck, ctx, key, clean), view: deck };
}

type Clean = (text: string, max: number) => string;

function listCard(deck: TeamDeckView, ctx: TeamDrawContext, key: TeamKeyMaker, clean: Clean): { html: string; rows: InlineKeyboardButton[][] } {
  const names = teamProjectNames(ctx.view);
  // A filter on a project that has no one any more shows that, rather than quietly widening.
  const all = teamRows(ctx.view, deck.projectName);
  const { rows, page, pages } = pageOf(all, deck.page);
  deck.page = page;

  const head = `👥 <b>Team</b>${deck.projectName ? ` · ${clean(deck.projectName, 40)}` : ""}${pages > 1 ? ` · ${page + 1} / ${pages}` : ""}`;
  const lines: string[] = [head];
  if (ctx.note) lines.push(`<i>${clean(ctx.note, 120)}</i>`);
  if (!all.length) {
    lines.push("", deck.projectName ? "No one is on this project's team yet." : "No one is on the team yet.");
  } else {
    let project: string | null = null;
    rows.forEach((row, i) => {
      if (deck.projectName === null && row.projectName !== project) {
        project = row.projectName;
        lines.push("", `<b>${clean(project, 40)}</b>`);
      }
      lines.push(rowLine(row, page * TEAM_PAGE_SIZE + i + 1, ctx.detailOf(row.projectName), clean, ctx.rowLinks?.get(row.sessionId)));
    });
    lines.push("", LEGEND);
  }

  const members = rows.map((row) => key(buttonText(`${STATE_ICON[row.state]} ${row.role}`, 22), { op: "open", sessionId: row.sessionId }));
  const paging = pages > 1 ? [[key("‹", { op: "prev" }), key(`${page + 1} / ${pages}`, { op: "position" }), key("›", { op: "next" })]] : [];
  return { html: lines.join("\n"), rows: [...inRows(members, 2), ...paging, ...filterRows(deck, names, key), [key("↻ Refresh", { op: "refresh" })]] };
}

function rowLine(row: TeamRow, n: number, detail: CardDetail, clean: Clean, link: string | undefined): string {
  // A visible branch mark: Telegram may trim or collapse plain leading spaces.
  const indent = row.depth > 0 ? `${"  ".repeat(row.depth - 1)}└ ` : "";
  // Telegram refuses a whole message over a link it does not accept, so only a public https one is drawn.
  const name = `<b>${clean(row.role, ROLE_MAX)}</b>`;
  const named = link && isPublicHttpsUrl(link) ? `<a href="${escapeTelegramHtml(link)}">${name}</a>` : name;
  const parts = [`${STATE_ICON[row.state]} ${named}`];
  if (detail === "full" && row.chatTitle) parts.push(clean(row.chatTitle, CHAT_TITLE_MAX));
  parts.push(STATE_WORD[row.state]);
  if (row.childChats > 0) parts.push(`+${row.childChats} chat${row.childChats === 1 ? "" : "s"}`);
  return `${indent}${n}. ${parts.join(" · ")}`;
}

function filterRows(deck: TeamDeckView, names: string[], key: TeamKeyMaker): InlineKeyboardButton[][] {
  const selected = deck.projectName;
  // With a filter set the row stays, so "All" is always one tap away.
  if (names.length < 2 && selected === null) return [];
  const mark = (on: boolean, text: string) => (on ? `● ${text}` : text);
  // The selected project's chip is always shown, even when it falls past the first chips.
  const shown = names.slice(0, FILTER_PROJECTS_MAX);
  if (selected !== null && !shown.includes(selected)) shown.splice(Math.max(0, FILTER_PROJECTS_MAX - 1), 1, selected);
  const buttons = [
    key(mark(selected === null, "All"), { op: "filter", projectName: null }),
    ...shown.map((n) => key(mark(selected === n, buttonText(n, 20)), { op: "filter", projectName: n })),
  ];
  return inRows(buttons, 4);
}

function detailCard(row: TeamRow, ctx: TeamDrawContext, key: TeamKeyMaker, clean: Clean): { html: string; rows: InlineKeyboardButton[][] } {
  const full = ctx.detailOf(row.projectName) === "full";
  const lines = [`${STATE_ICON[row.state]} <b>${clean(row.role, ROLE_MAX)}</b> · ${STATE_WORD[row.state]}`];
  if (ctx.note) lines.push(`<i>${clean(ctx.note, 120)}</i>`);
  if (full && row.chatTitle) lines.push(clean(row.chatTitle, CHAT_TITLE_MAX * 2));
  lines.push("", `Project: ${clean(row.projectName, 40)}`, `Reports to: ${clean(row.reportsTo, ROLE_MAX)}`);
  if (row.departmentName) lines.push(`Department: ${clean(row.departmentName, 40)}`);
  if (full) {
    lines.push(`Working on: ${row.currentTask ? `${clean(row.currentTask.ref, 40)} ${clean(row.currentTask.title, 120)}` : "nothing right now"}`);
    lines.push(`Schedules: ${row.schedules}`);
  }
  const rules = orgRuleLineCount(row.sessionId);
  lines.push(`Rules: ${rules} line${rules === 1 ? "" : "s"}`);
  if (row.childChats > 0) lines.push(`Chats it started: ${row.childChats}`);
  if (ctx.link?.inline) lines.push("", ctx.link.inline);

  const open = ctx.link?.button ? [[ctx.link.button]] : [];
  return { html: lines.join("\n"), rows: [...open, [key("‹ Back", { op: "back" }), key("↻ Refresh", { op: "refresh" })]] };
}
