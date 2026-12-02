/**
 * The console host's own figures for the stats box: what the service says it sends (`stats`,
 * about once a second) and the round trip the viewer measures with `ping`/`pong`. The box's first
 * line is what this browser receives; this is the second, so the two can be read side by side
 * when the picture lags (a full send queue, frames dropped on the machine, or a slow path).
 */
import type { RemoteViewerStatsExtra } from "../remote-viewer-contract";
import type { ConsoleServiceStats } from "./use-console-host-connection";

export function consoleStatsExtra(stats: ConsoleServiceStats | null, rttMs: number | null): RemoteViewerStatsExtra | null {
  if (!stats && rttMs === null) return null;
  const parts: string[] = [];
  const data: Record<string, string | number> = {};
  if (stats) {
    parts.push(`machine ${Math.round(stats.fps)} fps`, `${Math.round(stats.kbps)} kbps`, stats.encoder, `queue ${Math.round(stats.queueMs)} ms`);
    if (stats.dropped > 0) parts.push(`dropped ${stats.dropped}`);
    Object.assign(data, {
      "service-fps": stats.fps, "service-kbps": stats.kbps, "service-encoder": stats.encoder,
      "queue-ms": stats.queueMs, dropped: stats.dropped,
    });
  }
  if (rttMs !== null) {
    parts.push(`round trip ${rttMs} ms`);
    data["rtt-ms"] = rttMs;
  }
  return { line: parts.join(" · "), data };
}
