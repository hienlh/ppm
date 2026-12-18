/**
 * The compact tool row (ppm/152, Claude Code 2.1.346's new look): one line per call and the first
 * lines of what it answered under it, the call's input one click away behind "Request".
 * Only for the tools whose output is the point: MCP tools, web fetch and search, and Grep. Shell
 * commands follow their own setting (`shellCommandStyle`: bordered card by default, or the
 * terminal block in `bash-block.tsx`). Read and Edit keep their own cards (a file name, a diff).
 */

const ROW_TOOLS = new Set(["WebFetch", "WebSearch", "Grep"]);
/** Claude: `mcp__<server>__<tool>`. Codex: `<server>:<tool>`. */
const CLAUDE_MCP = /^mcp__(.+?)__(.+)$/;
const CODEX_MCP = /^([A-Za-z0-9_.-]+):([A-Za-z0-9_.-]+)$/;

export interface McpName { server: string; tool: string }

/** The server and tool of an MCP tool name, or null for a built-in tool. */
export function mcpToolName(toolName: string): McpName | null {
  const m = CLAUDE_MCP.exec(toolName) ?? CODEX_MCP.exec(toolName);
  return m ? { server: m[1]!, tool: m[2]! } : null;
}

/** Whether `toolName` is drawn as a compact row. PPM's own tools have their own cards first. */
export function usesToolRow(toolName: string): boolean {
  return ROW_TOOLS.has(toolName) || mcpToolName(toolName) !== null;
}

/** "slack-relia-mcp" → "Slack-relia-mcp", "conversations_history" → "conversations history". */
export function mcpLabel(name: McpName): { server: string; tool: string } {
  const server = name.server ? name.server[0]!.toUpperCase() + name.server.slice(1) : name.server;
  return { server, tool: name.tool.replace(/_/g, " ") };
}

/** Lines shown before "N more lines": four on a desktop, three on a phone. */
export const PREVIEW_LINES = { desktop: 4, phone: 3 } as const;

/**
 * Characters shown before the output folds, whatever the line count: an MCP answer can be one line of
 * several thousand characters (a JSON string, a CSV cell), which `PREVIEW_LINES` alone never cut.
 */
export const PREVIEW_CHARS = { desktop: 600, phone: 400 } as const;

/**
 * An MCP tool answers `[{"type":"text","text":"…"}, …]`. When every block is text, the blocks' text
 * joined by a blank line (real line breaks, not `\\n`); null for anything else (images, other JSON, plain text).
 */
export function textBlocksOf(output: string): string | null {
  const t = output.trimStart();
  if (!t.startsWith("[")) return null;
  let parsed: unknown;
  try { parsed = JSON.parse(t); } catch { return null; }
  if (!Array.isArray(parsed) || parsed.length === 0) return null;
  const texts: string[] = [];
  for (const b of parsed) {
    if (!b || typeof b !== "object" || (b as { type?: unknown }).type !== "text" || typeof (b as { text?: unknown }).text !== "string") return null;
    texts.push((b as { text: string }).text);
  }
  return texts.join("\n\n");
}

/** The Bash terminal block shows more before folding: a command's output is read top to bottom. */
export const TERMINAL_PREVIEW_LINES = { desktop: 8, phone: 6 } as const;

/**
 * The first `limit` lines of `output` and how many are left. A trailing newline is not a line,
 * and leading blank lines are skipped so the preview starts with something to read.
 */
export function previewLines(output: string, limit: number): { shown: string; more: number; total: number } {
  const lines = output.replace(/\r\n/g, "\n").replace(/\n+$/, "").split("\n");
  const first = lines.findIndex((l) => l.trim() !== "");
  const body = first < 0 ? [] : lines.slice(first);
  return { shown: body.slice(0, limit).join("\n"), more: Math.max(0, body.length - limit), total: body.length };
}

/** "3 more lines", "1 more line", with thousands separated. */
export function moreLinesLabel(n: number): string {
  return `${n.toLocaleString("en-US")} more ${n === 1 ? "line" : "lines"}`;
}

/** The last `limit` lines of a command still running: the newest output is the news. */
export function tailLines(output: string, limit: number): string {
  const lines = output.replace(/\r\n/g, "\n").replace(/\n+$/, "").split("\n");
  return lines.slice(-limit).join("\n");
}

/** Output larger than this opens cut, with a note: a tab keeps its content in the saved layout. */
export const OPEN_IN_TAB_MAX_CHARS = 1_000_000;

/** What "Open in tab" puts in the tab: the whole output, or its first megabyte and a note. */
export function openInTabContent(output: string): string {
  if (output.length <= OPEN_IN_TAB_MAX_CHARS) return output;
  return `${output.slice(0, OPEN_IN_TAB_MAX_CHARS)}\n\n… cut at ${OPEN_IN_TAB_MAX_CHARS.toLocaleString("en-US")} characters of ${output.length.toLocaleString("en-US")}`;
}
