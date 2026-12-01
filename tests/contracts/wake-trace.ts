// Runs a wake-queue scenario through the pinned TypeScript queue (b22b8718 at ~/Projects/ppm) and prints the trace.
// Usage: PPM_HOME=$(mktemp -d) bun wake-trace.ts wake-traces/<name>.json > wake-traces/<name>.golden.json
// The Rust queue (ppm-server/src/assistant/wake.rs, `wake_trace` tests) replays the same scenario and must print the same trace.
import { readFileSync } from "node:fs";
import { AssistantWakeQueue, type WakeItem, type WakeSource } from "/home/thawngho/Projects/ppm/src/services/assistant-wake/assistant-wake-queue.ts";
import { createChatLifecycle } from "/home/thawngho/Projects/ppm/src/services/chat-control/chat-lifecycle.ts";

const scenario = JSON.parse(readFileSync(process.argv[2]!, "utf8")) as { steps: Array<Record<string, any>> };
const lifecycle = createChatLifecycle();
let clock = 1_000_000;
let quiet = false;
let live: any = null;
let items: Array<{ key: string; urgent: boolean; capExempt: boolean; kind: string }> = [];
let retry = false;
let next: string = "ok";
let log: any[] = [];

const toItem = (i: typeof items[number]): WakeItem => ({
  key: i.key, at: 0, urgent: i.urgent, capExempt: i.capExempt,
  ...(i.kind === "watch" ? { watch: { watchId: i.key } as any } : { news: { kind: i.kind, key: i.key } as any }),
});
const keysOf = (list: WakeItem[]) => list.map((i) => i.key);
const drop = (list: WakeItem[]) => { items = items.filter((i) => !list.some((d) => d.key === i.key)); };

const source: WakeSource = {
  name: "fake",
  sessions: () => (items.length ? ["a1"] : []),
  pending: () => items.map(toItem),
  delivered: (id, list, text) => { log.push({ e: "delivered", id, text, keys: keysOf(list) }); drop(list); },
  failed: (id, list) => { log.push({ e: "failed", id, keys: keysOf(list) }); return retry; },
  ended: (id, list, by) => { log.push({ e: "ended", id, by, keys: keysOf(list) }); drop(list); },
};

const control: any = {
  liveState: () => live,
  sendUserMessage: async (id: string, text: string, opts: any) => {
    log.push({
      e: "send", id, text, watch: (opts.watchEvents ?? []).map((w: any) => w.watchId),
      news: (opts.wakeNews ?? []).map((n: any) => n.key),
    });
    const mode = next; next = "ok";
    if (mode === "busy") return { ok: false, error: "busy" };
    if (mode.startsWith("error:")) return { ok: false, error: mode.slice(6) };
    if (mode === "early") lifecycle.emit("turn_ended", turnEnded(id, { outcome: "done", text: "early answer" }));
    return { ok: true, sessionId: mode.startsWith("rename:") ? mode.slice(7) : id };
  },
};

const turnEnded = (sessionId: string, s: any) => ({
  sessionId, outcome: s.outcome ?? "done", finalText: s.text ?? undefined, error: s.error ?? undefined, cancelledBy: s.cancelledBy ?? undefined,
  projectName: "__assistant__", providerId: "claude",
}) as any;

const queue = new AssistantWakeQueue({
  control: () => control, lifecycle, now: () => clock, provider: () => "claude", quiet: () => quiet,
  tickMs: 1e9, retryDelayMs: 60_000, turnTimeoutMs: 20 * 60_000,
  interruptWaits: (id) => { log.push({ e: "interrupt", id }); },
});
queue.addSource(source);
queue.start();

const settle = () => new Promise((r) => setTimeout(r, 15));
const out: any[] = [];
for (const [n, step] of scenario.steps.entries()) {
  log = [];
  switch (step.op) {
    case "setQuiet": quiet = step.value; break;
    case "setLive": live = step.running === undefined ? null : { running: step.running, card: step.card ? {} : undefined, providerId: "claude" }; break;
    case "setItems": items = step.items.map((i: any) => ({ key: i.key, urgent: !!i.urgent, capExempt: !!i.capExempt, kind: i.kind ?? "watch" })); break;
    case "sourceRetry": retry = step.value; break;
    case "nextSend": next = step.value; break;
    case "advance": clock += step.ms; break;
    case "pump": await queue.pump(step.session); break;
    case "tick": queue.tick(); break;
    case "turnEnded": lifecycle.emit("turn_ended", turnEnded(step.session, step)); break;
    case "approvalResolved": lifecycle.emit("approval_resolved", { sessionId: step.session } as any); break;
    case "migrated": lifecycle.emit("migrated", { oldSessionId: step.old, newSessionId: step.new } as any); break;
    default: throw new Error(`unknown op `);
  }
  await settle();
  out.push({ step: n, op: step.op, events: log, reporting: ["a1", "a2"].filter((id) => queue.reporting(id)) });
}
queue.stop();
console.log(JSON.stringify(out, null, 1));
process.exit(0);
