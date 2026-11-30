/**
 * The header line of the journal tools (`journal_append`, `journal_read`, `journal_write_section`,
 * `work_stats`), read from the call's arguments and from what they answer (`journal-tools.ts`),
 * with the page the call wrote or read to open.
 */
import { joinParts, jsonAnswer, isObj, labelFor, oneLine, plural, str, type PpmToolContext, type PpmToolSummary } from "./ppm-tool-summary-types";
import type { JournalEntryKind } from "../../shared/journal";

/** The entry's kind as the card names it (the page itself says it in the journal's language). */
const KIND: Record<JournalEntryKind, string> = { done: "Done", decision: "Decision", blocker: "Blocker", note: "Note" };

const DAY = /^\d{4}-\d{2}-\d{2}$/;
/** `Added to <project>'s journal for <day>:` */
const ADDED = /^Added to (.+)'s journal for (\d{4}-\d{2}-\d{2}):/;
/** `Wrote the "<section>" section of <project>'s journal for <day> (revision n).` */
const WROTE = /^Wrote the "(.+)" section of (.+)'s journal for (\d{4}-\d{2}-\d{2})/;

const dayArg = (v: unknown): string | undefined => {
  const s = str(v);
  return s && (DAY.test(s) || s === "today" || s === "yesterday") ? s : undefined;
};

/** What days a read or stats call asked for: "2026-11-27", "2026-11-20 → 2026-11-27", or nothing (today). */
function rangeOf(args: PpmToolContext["args"]): string | undefined {
  const day = dayArg(args.day);
  if (day) return day;
  const from = dayArg(args.from);
  const to = dayArg(args.to);
  return from ? `${from} → ${to ?? "today"}` : undefined;
}

function append(ctx: PpmToolContext): PpmToolSummary {
  const kind = str(ctx.args.kind);
  const label = kind && kind in KIND ? KIND[kind as JournalEntryKind] : undefined;
  const text = str(ctx.args.text);
  const m = ctx.ok ? ADDED.exec(ctx.text.trim()) : null;
  return {
    label: labelFor(ctx, "Add to journal", "Added to journal"),
    detail: joinParts(label, text && oneLine(text, 80)),
    ...(m ? { journal: { project: m[1]!, day: m[2]! } } : {}),
  };
}

function read(ctx: PpmToolContext): PpmToolSummary {
  const all = ctx.args.project === "all";
  const pages = ctx.ok ? (ctx.text.match(/^## .+\(revision \d+\)$/gm) ?? []).length : undefined;
  const day = dayArg(ctx.args.day);
  return {
    label: labelFor(ctx, "Read journal", "Read journal"),
    detail: joinParts(all ? "all projects" : undefined, rangeOf(ctx.args) ?? "today"),
    badge: pages === undefined ? undefined : pages === 0 ? "nothing written" : plural(pages, "page"),
    ...(ctx.ok && day && DAY.test(day) ? { journal: { day, ...(all ? { project: "all" } : {}) } } : {}),
  };
}

function writeSection(ctx: PpmToolContext): PpmToolSummary {
  const section = str(ctx.args.section);
  const m = ctx.ok ? WROTE.exec(ctx.text.trim()) : null;
  const day = m?.[3] ?? dayArg(ctx.args.day);
  const text = typeof ctx.args.text === "string" ? ctx.args.text : undefined;
  return {
    label: labelFor(ctx, "Write journal section", "Wrote journal section"),
    detail: joinParts(section && `“${oneLine(section, 40)}”`, day, text !== undefined && !text.trim() ? "emptied" : undefined),
    ...(m ? { journal: { project: m[2]!, day: m[3]! } } : {}),
  };
}

function stats(ctx: PpmToolContext): PpmToolSummary {
  const answer = ctx.ok ? jsonAnswer(ctx.text) : null;
  const chats = isObj(answer?.chats) && Array.isArray(answer.chats.chats) ? answer.chats.chats.length + (Number(answer.chats.more) || 0) : undefined;
  const tasks = isObj(answer?.tasks) && answer.tasks.enabled === true ? answer.tasks : null;
  const count = (v: unknown) => (Array.isArray(v) ? v.length : 0);
  const taskLine = tasks && joinParts(
    count(tasks.overdue) ? `${count(tasks.overdue)} overdue` : undefined,
    count(tasks.stuck) ? `${count(tasks.stuck)} stuck` : undefined,
    count(tasks.waiting) ? `${count(tasks.waiting)} waiting` : undefined,
  );
  const range = answer && str(answer.from) && str(answer.to)
    ? (answer.from === answer.to ? str(answer.from) : `${str(answer.from)} → ${str(answer.to)}`)
    : rangeOf(ctx.args) ?? "today";
  return {
    label: labelFor(ctx, "Get work stats", "Read work stats"),
    detail: joinParts(range, taskLine || undefined),
    badge: chats === undefined ? undefined : plural(chats, "chat"),
  };
}

export function journalToolSummary(ctx: PpmToolContext): PpmToolSummary | null {
  switch (ctx.tool) {
    case "journal_append": return append(ctx);
    case "journal_read": return read(ctx);
    case "journal_write_section": return writeSection(ctx);
    case "work_stats": return stats(ctx);
    default: return null;
  }
}
