import { textResult, type Json } from "../mcp-http-endpoint.ts";
import {
  DEFAULT_MEMORY_WAIT_HOURS, MAX_MEMORY_WAIT_FREE_GB, MAX_MEMORY_WAIT_HOURS, MAX_MEMORY_WAIT_NOTE_CHARS,
  MEMORY_WAIT_TOOL, MIN_MEMORY_WAIT_FREE_GB,
} from "../../shared/memory-wait-tool.ts";
import type { MemoryWaits } from "../memory-guard/memory-waits.ts";
import type { CollabCaller } from "./collab-context.ts";
import { jsonResult } from "./collab-status.ts";

/**
 * `memory_wait`: the calling chat asks PPM to wake it once the machine has at least `free_gb` GB of
 * free memory (commit), then ends its turn. While it waits, PPM releases its Claude CLI and MCP
 * servers (`idle-subprocess-release.ts`, `memory_wait`), and the memory guard sends it a message
 * when the amount is free or the wait runs out (`memory-waits.ts`). Only the caller's own chat:
 * nothing is delivered to anyone else, so none of the send policy applies.
 */

export function memoryWaitToolDefinition() {
  return {
    name: MEMORY_WAIT_TOOL,
    description:
      "Wait for free memory without holding this chat's process. Call it when a heavy job (tests, a type check, a build, "
      + "an e2e or release run) needs more free memory than the machine has now, or when PPM held a heavy command for "
      + "low memory. Then END YOUR TURN: PPM sends you a message once at least `free_gb` GB is free (or when the wait "
      + "runs out), and meanwhile frees this chat's Claude process and MCP servers (~1.2 GB). Never wait for memory with "
      + "a sleep loop, a background watcher or Monitor: a chat with background work keeps its process, and that memory "
      + "is often exactly what you are waiting for. Calling it again replaces your wait; `free_gb: 0` cancels it. "
      + "Chats are woken one at a time, oldest wait first.",
    inputSchema: {
      type: "object",
      properties: {
        free_gb: {
          type: "number",
          description: `Wake me once at least this many GB of memory (commit) are free, ${MIN_MEMORY_WAIT_FREE_GB}–${MAX_MEMORY_WAIT_FREE_GB}; 0 cancels my wait.`,
        },
        hours: {
          type: "number",
          description: `Give up after this many hours and wake me anyway (default ${DEFAULT_MEMORY_WAIT_HOURS}, at most ${MAX_MEMORY_WAIT_HOURS}).`,
        },
        note: {
          type: "string",
          description: `What you will run once woken; PPM hands it back to you in the wake message (at most ${MAX_MEMORY_WAIT_NOTE_CHARS} characters).`,
        },
      },
      required: ["free_gb"],
      additionalProperties: false,
    },
  };
}

export interface MemoryWaitDeps {
  waits: Pick<MemoryWaits, "set" | "clear" | "get">;
  /** Free commit now in MB; null when it cannot be read. */
  readFreeMB(): Promise<number | null>;
  now(): number;
}

const gb = (mb: number) => Math.round((mb / 1024) * 10) / 10;

export async function memoryWaitTool(deps: MemoryWaitDeps, caller: CollabCaller, args: Record<string, unknown>): Promise<Json> {
  const freeGB = args.free_gb;
  if (typeof freeGB !== "number" || !Number.isFinite(freeGB)) return textResult("`free_gb` must be a number of GB.", true);
  if (freeGB === 0) {
    const had = deps.waits.clear(caller.sessionId);
    return jsonResult({ status: had ? "cancelled" : "not_waiting", message: had ? "Your memory wait is cancelled." : "You had no memory wait." });
  }
  if (freeGB < MIN_MEMORY_WAIT_FREE_GB || freeGB > MAX_MEMORY_WAIT_FREE_GB) {
    return textResult(`\`free_gb\` must be from ${MIN_MEMORY_WAIT_FREE_GB} to ${MAX_MEMORY_WAIT_FREE_GB}, or 0 to cancel.`, true);
  }
  const hours = args.hours === undefined ? DEFAULT_MEMORY_WAIT_HOURS : args.hours;
  if (typeof hours !== "number" || !Number.isFinite(hours) || hours <= 0 || hours > MAX_MEMORY_WAIT_HOURS) {
    return textResult(`\`hours\` must be more than 0 and at most ${MAX_MEMORY_WAIT_HOURS}.`, true);
  }
  if (args.note !== undefined && typeof args.note !== "string") return textResult("`note` must be text.", true);
  const note = typeof args.note === "string" && args.note.trim() ? args.note.trim().slice(0, MAX_MEMORY_WAIT_NOTE_CHARS) : undefined;

  const freeMB = await deps.readFreeMB();
  if (freeMB !== null && freeMB >= freeGB * 1024) {
    deps.waits.clear(caller.sessionId);
    return jsonResult({
      status: "free_now", free_now_gb: gb(freeMB),
      message: `${gb(freeMB)} GB is free already, at least the ${freeGB} GB you asked for: go on now, no wait was set.`,
    });
  }
  const now = deps.now();
  const expiresAt = now + Math.round(hours * 3_600_000);
  deps.waits.set({
    sessionId: caller.sessionId, projectName: caller.projectName, providerId: caller.providerId,
    freeGB, ...(note ? { note } : {}), since: now, expiresAt,
  });
  return jsonResult({
    status: "waiting", free_gb: freeGB, ...(freeMB !== null ? { free_now_gb: gb(freeMB) } : {}),
    wake_by: new Date(expiresAt).toISOString(),
    message: `Waiting for ${freeGB} GB free${freeMB !== null ? ` (${gb(freeMB)} GB now)` : ""}. End your turn now, and start no watcher `
      + `or loop: PPM frees this chat's process while it waits and sends you a message once the memory is free, or by ${new Date(expiresAt).toISOString()} at the latest.`,
  });
}

/** The live dependencies: the server's waits and the machine's commit. */
export async function liveMemoryWaitDeps(): Promise<MemoryWaitDeps> {
  const { liveMemoryWaits } = await import("../memory-guard/memory-waits.ts");
  const { readSystemCommit } = await import("../system-commit.ts");
  return {
    waits: await liveMemoryWaits(),
    readFreeMB: async () => (await readSystemCommit())?.freeMB ?? null,
    now: () => Date.now(),
  };
}
