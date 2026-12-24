/**
 * The header line of the memory tools (`memory_search`, `memory_read`, `memory_write`, `memory_forget`,
 * on ppm-tabs), read from the call's arguments and the text `ppm-server/src/tab_tools/memory.rs` answers.
 * An answer that cannot be read leaves a line from the arguments alone; a failure keeps that line too,
 * and the card shows the error under it.
 */
import { labelFor, oneLine, str, type PpmToolContext, type PpmToolSummary } from "./ppm-tool-summary-types";

const MEMORY_TOOLS = new Set(["memory_search", "memory_read", "memory_write", "memory_forget"]);

/** `- m-1 · project · claude · 0.91 · name — description`: one memory per line of a search answer. */
const HIT_LINE = /^- \S+ · /;

function searchLine(ctx: PpmToolContext): PpmToolSummary {
  const label = labelFor(ctx, "Search memory", "Searched memory");
  const query = str(ctx.args.query);
  const asked = query ? `"${oneLine(query, 50)}"` : undefined;
  if (!ctx.ok) return { label, detail: asked };
  const lines = ctx.text.split("\n");
  const hits = lines.filter((l) => HIT_LINE.test(l)).length;
  const clear = !lines.some((l) => l.startsWith("No memory clearly matches") || l.startsWith("No memory matches"));
  const found = hits === 0 || !clear ? "nothing clear" : `${hits} ${hits === 1 ? "memory" : "memories"}`;
  return { label, detail: [asked, found].filter(Boolean).join(" · ") };
}

/** The `name:` line of a read answer, else the id asked for. */
function readLine(ctx: PpmToolContext): PpmToolSummary {
  const id = str(ctx.args.id);
  const name = ctx.ok ? /^name: (.+)$/m.exec(ctx.text)?.[1] : undefined;
  return { label: labelFor(ctx, "Read memory", "Read memory"), detail: oneLine(name ?? id ?? "", 60) || undefined };
}

function writeLine(ctx: PpmToolContext): PpmToolSummary {
  const name = str(ctx.args.name);
  const done = ctx.ok ? /^(Created|Updated) memory (\S+)/.exec(ctx.text) : null;
  const label = done ? `${done[1]} memory` : str(ctx.args.id) ? "Update memory" : "Save memory";
  return { label, detail: oneLine(name ?? done?.[2] ?? "", 60) || undefined };
}

function forgetLine(ctx: PpmToolContext): PpmToolSummary {
  const id = str(ctx.args.id);
  return { label: labelFor(ctx, "Archive memory", "Archived memory"), detail: id ? oneLine(id, 40) : undefined };
}

export function memoryToolSummary(ctx: PpmToolContext): PpmToolSummary | null {
  if (!MEMORY_TOOLS.has(ctx.tool)) return null;
  if (ctx.tool === "memory_search") return searchLine(ctx);
  if (ctx.tool === "memory_read") return readLine(ctx);
  if (ctx.tool === "memory_write") return writeLine(ctx);
  return forgetLine(ctx);
}
