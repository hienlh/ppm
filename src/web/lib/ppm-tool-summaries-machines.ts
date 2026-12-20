/**
 * The card line of the PPM Assistant's `machines_status` tool (ppm/404 P2): what PPM last read about this
 * machine and the watched ones, e.g. "HIEN-PC 10.8 GB free commit, not short · D: low · hienlh-mbp online".
 * Reads the tool's JSON answer; an error or an answer it cannot read gives the plain name.
 */
import { isObj, joinParts, jsonAnswer, labelFor, oneLine, str, type Args, type PpmToolContext, type PpmToolSummary } from "./ppm-tool-summary-types";

const gb = (mb: unknown): string | undefined => (typeof mb === "number" && Number.isFinite(mb) ? `${(mb / 1024).toFixed(1)} GB` : undefined);

function memoryPart(host: string | undefined, memory: unknown): string | undefined {
  if (!isObj(memory)) return undefined;
  if (str(memory.error)) return joinParts(host, "memory unknown");
  const free = gb(memory.freeCommitMB) ? `${gb(memory.freeCommitMB)} ${str(memory.judged) ?? "free commit"}` : gb(memory.freeRamMB) ? `${gb(memory.freeRamMB)} free RAM` : undefined;
  const hint = str(memory.hint) ?? "";
  // The verdict first, so a narrow card that cuts the line still shows it.
  const verdict = hint.includes("NOT short") ? "not short" : hint.includes("IS short") ? "short" : undefined;
  const said = [verdict, free].filter(Boolean).join(", ");
  return said ? `${host ? `${host} ` : ""}${said}` : undefined;
}

function lowDisks(disks: unknown): string | undefined {
  if (!isObj(disks) || !Array.isArray(disks.drives)) return undefined;
  const low = disks.drives.filter((d): d is Args => isObj(d) && d.low === true).map((d) => str(d.name)).filter(Boolean);
  return low.length ? `${low.join(", ")} low` : undefined;
}

function machines(watched: unknown): string | undefined {
  if (!isObj(watched)) return undefined;
  if (str(watched.error)) return "machines unknown";
  if (!Array.isArray(watched.machines)) return undefined;
  const each = watched.machines.filter(isObj).map((m) => joinParts(str(m.name), str(m.state))?.replace(" · ", " "));
  return each.length ? each.join(", ") : undefined;
}

export function machinesToolSummary(ctx: PpmToolContext): PpmToolSummary | null {
  if (ctx.tool !== "machines_status") return null;
  const label = labelFor(ctx, "Machine status", "Machine status");
  if (!ctx.ok) return { label };
  const answer = jsonAnswer(ctx.text);
  if (!answer) return { label };
  const detail = joinParts(memoryPart(str(answer.host), answer.memory), lowDisks(answer.disks), machines(answer.watchedMachines));
  return detail ? { label, detail: oneLine(detail, 90) } : { label };
}
