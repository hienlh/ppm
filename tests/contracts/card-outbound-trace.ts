// Runs the card outbound gate (`createCardOutbound`) of a TypeScript checkout (PPM_TS_REF, else ~/Projects/ppm) with a fake store,
// clock and sink and prints, per step, what went to the phone, what the gate wrote into the store, and how many timers it holds.
// Usage: PPM_HOME=$(mktemp -d) PPM_TS_REF=<ts checkout> bun card-outbound-trace.ts card-outbound-traces/<name>.json \
//   | grep -v -E '^\[[a-z-]+\] ' > card-outbound-traces/<name>.golden.json
// (a newer reference's logger writes its `[assistant-cards] …` lines to stdout; they are not part of the golden).
// The Rust gate (ppm-server/src/assistant/card_outbound.rs, `card_outbound_trace` tests) replays the same scenario and must print the same.
// The goldens were re-recorded against main 2f33397f9 and came out unchanged.
import { readFileSync } from "node:fs";

const REF = process.env.PPM_TS_REF ?? "/home/thawngho/Projects/ppm";
await import(`${REF}/tests/test-setup.ts`);
const { createCardOutbound } = await import(`${REF}/src/services/assistant-cards/card-outbound.ts`);

// The kinds `listUnsentWaitingCardRows` catches up (every waiting kind since TS 9adc07422).
const { WAITING_CARD_KINDS: WAITING } = await import(`${REF}/src/shared/assistant-cards.ts`);

const scenario = JSON.parse(readFileSync(process.argv[2]!, "utf8")) as { start: number; noUnsent?: boolean; steps: Array<Record<string, any>> };

let t = scenario.start;
const timers: Array<{ id: number; at: number; fn: () => void; live: boolean }> = [];
const clock = {
  now: () => t,
  setTimer(fn: () => void, ms: number) {
    const timer = { id: timers.length, at: t + Math.max(0, ms), fn, live: true };
    timers.push(timer);
    return () => { timer.live = false; };
  },
};

const rows = new Map<string, any>();
let order = 0;
let quietEnd: number | null = null;
let quietThrows = false;
let unsentThrows = false;
let ready = true;
let phone = new Set<string>();
let listener: ((card: any, change: string) => void) | null = null;
const calls: any[] = [];

const deps: any = {
  cards: {
    onChange(fn: (card: any, change: string) => void) { listener = fn; return () => { if (listener === fn) listener = null; }; },
    toCard: (row: any) => ({ ...row }),
  },
  clock,
  quietEnd: () => { if (quietThrows) throw new Error("unreadable"); return quietEnd; },
  held: () => [...rows.values()].filter((r) => r.outbound === "held").sort((a, b) => a.createdAt - b.createdAt || a.order - b.order),
  ...(scenario.noUnsent ? {} : {
    unsentWaiting: () => {
      if (unsentThrows) throw new Error("unreadable");
      return [...rows.values()].filter((r) => (r.outbound === "pending" || r.outbound === "skipped") && r.status === "open"
        && WAITING.includes(r.kind) && !r.payload.queued).sort((a, b) => a.createdAt - b.createdAt || a.order - b.order);
    },
  }),
  row: (id: string) => rows.get(id) ?? null,
  setOutbound: (id: string, outbound: string, at: number) => { const r = rows.get(id); if (r) { r.outbound = outbound; } calls.push({ outbound: id, to: outbound, at }); },
  answersPhone: (card: any) => phone.has(card.id),
};

const gate = createCardOutbound(deps);
const sink = {
  ready: () => ready,
  send: (cards: any[], header?: string) => calls.push({ send: cards.map((c) => c.id), ...(header !== undefined ? { header } : {}) }),
  changed: (card: any) => calls.push({ changed: card.id }),
  overdue: (card: any) => calls.push({ overdue: card.id }),
  listHeld: (card: any) => calls.push({ listHeld: card.id }),
};

const out: any[] = [];
for (const [n, step] of scenario.steps.entries()) {
  switch (step.op) {
    case "card":
      rows.set(step.label, { id: step.label, kind: step.kind, status: step.status ?? "open", payload: step.payload ?? {}, answer: step.answer ?? null, sessionId: step.session ?? null,
        outbound: step.outbound ?? "pending", createdAt: step.createdAt ?? t, order: order++ });
      break;
    case "set": Object.assign(rows.get(step.card), step.fields); break;
    case "quiet": quietEnd = step.end; quietThrows = step.throws === true; break;
    case "ready": ready = step.value; break;
    case "phone": phone = new Set(step.labels); break;
    case "unsentThrows": unsentThrows = step.value; break;
    case "event": { if (step.fields) Object.assign(rows.get(step.card), step.fields); listener?.({ ...rows.get(step.card) }, step.change); break; }
    case "advance": {
      const target = t + step.ms;
      for (;;) {
        const due = timers.filter((x) => x.live && x.at <= target).sort((a, b) => a.at - b.at || a.id - b.id)[0];
        if (!due) break;
        t = Math.max(t, due.at);
        due.live = false;
        due.fn();
      }
      t = target;
      break;
    }
    case "attach": gate.attach(sink); break;
    case "detach": gate.detach(step.other ? {} : sink); break;
    case "flush": gate.flush(); break;
    case "catchUp": gate.catchUp(); break;
    default: throw new Error(`unknown op ${step.op}`);
  }
  out.push({
    step: n, op: step.op, calls: calls.splice(0), timers: timers.filter((x) => x.live).map((x) => x.at),
    outbound: Object.fromEntries([...rows.values()].map((r) => [r.id, r.outbound])), listening: listener !== null,
  });
}
process.stdout.write(`${JSON.stringify(out, null, 1)}\n`, () => process.exit(0));
