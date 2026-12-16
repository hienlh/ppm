/**
 * "What's contributing to your limits usage?" (ppm/180): the server's answer from `GET /api/usage/contributing`, and the
 * rows the popover draws from it. Shares are 0-1 of the account's usage over the range, weighed by cost, and overlap.
 */
import { api } from "./api-client";

export type ContributingRange = "day" | "week";

export interface UsageContributing {
  range: ContributingRange;
  turns: number;
  unknownAccountTurns: number;
  contextThresholdTokens: number;
  causes: Array<{ key: "context" | "idle" | string; share: number }>;
  mcp: Array<{ server: string; share: number }>;
}

export interface ContributingRow {
  key: string;
  pct: number;
  title: string;
  /** The command that helps, shown under the title ("run /context"). */
  hint: string;
  /** Says what was counted, on hover. */
  detail: string;
}

export function fetchUsageContributing(range: ContributingRange, accountId: string | null, signal?: AbortSignal): Promise<UsageContributing> {
  const account = accountId ? `&account=${encodeURIComponent(accountId)}` : "";
  return api.get<UsageContributing>(`/api/usage/contributing?range=${range}${account}`, { signal });
}

/** A share as the whole percent the popover shows; anything under half a percent is not worth a row. */
export function sharePct(share: number): number {
  return Math.round(Math.max(0, Math.min(1, share)) * 100);
}

function thousands(tokens: number): string {
  return tokens >= 1000 ? `${Math.round(tokens / 1000)}k` : String(tokens);
}

/** The causes with something to say, largest first, each with the command that helps. */
export function causeRows(data: UsageContributing): ContributingRow[] {
  const rows: ContributingRow[] = [];
  for (const c of data.causes) {
    const pct = sharePct(c.share);
    if (pct < 1) continue;
    if (c.key === "context") {
      rows.push({
        key: c.key, pct, title: "See what fills your context", hint: "run /context",
        detail: `Turns run with ${thousands(data.contextThresholdTokens)}+ tokens in context`,
      });
    } else if (c.key === "idle") {
      rows.push({
        key: c.key, pct, title: "Compact before you step away", hint: "run /compact",
        detail: "Turns that wrote the whole context again after the chat sat idle past its cache window",
      });
    }
  }
  return rows.sort((a, b) => b.pct - a.pct);
}

/** The MCP servers worth a row, largest first. */
export function mcpRows(data: UsageContributing): Array<{ server: string; pct: number }> {
  return data.mcp.map((m) => ({ server: m.server, pct: sharePct(m.share) })).filter((m) => m.pct >= 1);
}

export function rangeNote(range: ContributingRange): string {
  return range === "day" ? "Last 24h · shares overlap" : "Last 7 days · shares overlap";
}
