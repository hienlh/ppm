/**
 * The header line of `find_references` (ppm/245): the symbol, the checkout's folder name and how many uses came back.
 * The counts are read from the answer's second line ("1 declaration, 9 uses in 4 files (7 calls), 3 uses in 1 test file",
 * `tab_tools/references/mod.rs`); an answer that has none leaves the line from the arguments.
 */
import { FIND_REFERENCES_TOOL } from "../../shared/find-references";
import { joinParts, labelFor, oneLine, plural, str, type PpmToolContext, type PpmToolSummary } from "./ppm-tool-summary-types";

const COUNTS = /^\d+ declarations?, (\d+) uses? in \d+ files? \(\d+ calls?\), (\d+) uses? in \d+ test files?$/m;

function found(text: string): string | undefined {
  const m = COUNTS.exec(text);
  if (!m) return undefined;
  const tests = Number(m[2]);
  return `${plural(Number(m[1]) + tests, "use")}${tests ? `, ${tests} in tests` : ""}`;
}

export function referencesToolSummary(ctx: PpmToolContext): PpmToolSummary | null {
  if (ctx.tool !== FIND_REFERENCES_TOOL) return null;
  const symbol = str(ctx.args.symbol);
  const folder = str(ctx.args.folder)?.split(/[\\/]+/).filter(Boolean).pop();
  return {
    label: labelFor(ctx, "Find references", "Found references"),
    detail: joinParts(symbol && oneLine(symbol, 60), folder && oneLine(folder, 40), ctx.ok ? found(ctx.text) : undefined),
  };
}
