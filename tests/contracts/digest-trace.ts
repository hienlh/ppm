// Runs a morning-digest scenario through the pinned TypeScript service (b22b8718 at ~/Projects/ppm) and prints the trace.
// Usage: PPM_HOME=$(mktemp -d) bun digest-trace.ts digest-traces/<name>.json > digest-traces/<name>.golden.json
// The Rust service (ppm-server/src/assistant/digest.rs, `digest_trace` tests) replays the same scenario and must print the same trace.
import { readFileSync } from "node:fs";
import { createAssistantDigest, type DigestDeps, type DigestManager } from "/home/thawngho/Projects/ppm/src/services/assistant-digest/assistant-digest.service.ts";
import { parseDigestRun, type DigestRun } from "/home/thawngho/Projects/ppm/src/services/assistant-digest/digest-state.ts";
import type { AssistantClock } from "/home/thawngho/Projects/ppm/src/services/assistant-wake/assistant-clock.ts";

const scenario = JSON.parse(readFileSync(process.argv[2]!, "utf8")) as { start: string; steps: Array<Record<string, any>> };

class FakeClock implements AssistantClock {
  t = Date.parse(scenario.start);
  timers: Array<{ id: number; at: number; fn: () => void; live: boolean }> = [];
  private next = 0;
  now() { return this.t; }
  setTimer(fn: () => void, ms: number) {
    const timer = { id: this.next++, at: this.t + Math.max(0, ms), fn, live: true };
    this.timers.push(timer);
    return () => { timer.live = false; };
  }
  get liveCount() { return this.timers.filter((x) => x.live).length; }
  async advance(ms: number, settle: () => Promise<void>) {
    const target = this.t + ms;
    for (;;) {
      const due = this.timers.filter((x) => x.live && x.at <= target).sort((a, b) => a.at - b.at || a.id - b.id)[0];
      if (!due) break;
      this.t = Math.max(this.t, due.at);
      due.live = false;
      due.fn();
      await settle();
    }
    this.t = target;
  }
}

const clock = new FakeClock();
let log: any[] = [];
let settings = { digest: { enabled: true, time: "08:00" }, zone: "Asia/Ho_Chi_Minh" as string | undefined };
let managers: DigestManager[] = [];
let main: string | null = "main";
let askMode = "started";
let stateText: string | null = null;
let failStateWrite = false;
let listener: ((id: string) => void) | null = null;
const cards = new Map<string, string>();
let cardNo = 0;
let askNo = 0;

const canonical = (id: string) => id.replace(/-old$/, "");

const deps: DigestDeps = {
  clock,
  settings: () => settings as any,
  managers: () => managers,
  mainSession: () => main,
  state: {
    read: () => parseDigestRun(stateText),
    write: (run: DigestRun) => {
      if (failStateWrite && run.cardId) { failStateWrite = false; throw new Error("disk"); }
      stateText = JSON.stringify(run);
    },
  },
  deliverAsk: async (manager, from) => {
    log.push({ e: "ask", project: manager.projectKey, session: manager.sessionId, from });
    if (askMode === "error") throw new Error("cannot deliver");
    return { clientMessageId: `cm-${++askNo}`, started: askMode === "started" };
  },
  onTurnBound: (l) => { listener = l; return () => { if (listener === l) listener = null; }; },
  existingCard: (date) => cards.get(date) ?? null,
  createCard: (card) => {
    const id = `card-${++cardNo}`;
    cards.set((card.payload as any).date, id);
    log.push({ e: "card", id, card });
    return { id };
  },
  canonical,
  waitingTasks: (key) => {
    if (key === "bad") throw new Error("task store unreadable");
    return key === "shop" ? { waiting: [{ ref: "ppm/1", title: "Ship", label: "Waiting on you", mine: true, until: null }], waitingMine: 1 } : {};
  },
  resurfaced: () => [{ ref: "ppm/9", title: "back" } as any],
  voiceLearned: () => { throw new Error("voice words unreadable"); },
  journalSuggestions: () => [],
};

let digest = createAssistantDigest(deps);
const settle = async () => { await digest.settled(); await new Promise((r) => setTimeout(r, 4)); };
const mgr = (m: any): DigestManager => ({
  projectKey: m.key, projectName: m.name, projectPath: `/p/${m.key}`, sessionId: m.session, providerId: "claude", digest: m.digest !== false, titleOnly: !!m.titleOnly,
});

const out: any[] = [];
for (const [n, step] of scenario.steps.entries()) {
  log = [];
  switch (step.op) {
    case "cfg": settings = { digest: { enabled: step.enabled ?? true, time: step.time ?? "08:00" }, zone: step.zone }; break;
    case "managers": managers = step.managers.map(mgr); break;
    case "main": main = step.value; break;
    case "askMode": askMode = step.value; break;
    case "failStateWrite": failStateWrite = true; break;
    case "start": void digest.start(); break;
    case "stop": digest.stop(); break;
    case "restart": digest.stop(); digest = createAssistantDigest(deps); void digest.start(); break;
    case "rearm": digest.rearm(); break;
    case "advance": await clock.advance(step.ms, settle); break;
    case "bound": listener?.(step.id); break;
    case "answer": {
      try { const r = digest.answer(step.session, step.items); log.push({ e: "answer", session: step.session, ...r }); }
      catch (e) { log.push({ e: "answer", session: step.session, threw: true }); }
      break;
    }
    default: throw new Error(`unknown op ${step.op}`);
  }
  await settle();
  out.push({ step: n, op: step.op, events: log, state: stateText ? JSON.parse(stateText) : null, timers: clock.liveCount, cards: [...cards.values()] });
}
digest.stop();
console.log(JSON.stringify(out, null, 1));
process.exit(0);
